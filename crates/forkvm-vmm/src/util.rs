//! Small host helpers: random ids/bytes, reflink copy (D7).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::path::Path;

/// `FICLONE` = `_IOW(0x94, 9, int)` (linux/fs.h).
const FICLONE: libc::c_ulong = 0x4004_9409;

pub fn random_bytes(n: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(buf)
}

/// 16 hex characters from the kernel RNG.
pub fn new_id() -> io::Result<String> {
    Ok(random_bytes(8)?.iter().map(|b| format!("{b:02x}")).collect())
}

/// O(1) copy-on-write clone of `src` to a new file `dst` (`ioctl(FICLONE)`).
/// Fails (no fallback copy) on filesystems without reflink support, so a
/// misconfigured data dir is noticed instead of silently copying gigabytes.
pub fn reflink(src: &Path, dst: &Path) -> io::Result<()> {
    let s = File::open(src)?;
    let d = OpenOptions::new().write(true).create_new(true).open(dst)?;
    // SAFETY: FICLONE takes the source fd as its argument; both fds are open.
    let r = unsafe { libc::ioctl(d.as_raw_fd(), FICLONE as _, s.as_raw_fd()) };
    if r < 0 {
        let e = io::Error::last_os_error();
        drop(d);
        let _ = fs::remove_file(dst);
        return Err(io::Error::new(e.kind(), format!("reflink {} -> {}: {e}", src.display(), dst.display())));
    }
    Ok(())
}

/// True if a process with this pid exists (including zombies).
pub fn pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// Which images `check_data_dir` must find.
pub enum ImageCheck<'a> {
    /// `images/<name>/{vmlinux, rootfs.ext4}`.
    Named(&'a str),
    /// At least one complete image under `images/`.
    Any,
    /// Do not look at images.
    None,
}

/// The mount point (from `/proc/self/mountinfo`) that contains `path`.
fn mount_point_of(path: &Path) -> io::Result<std::path::PathBuf> {
    let path = path.canonicalize()?;
    let info = fs::read_to_string("/proc/self/mountinfo")?;
    let mut best = std::path::PathBuf::from("/");
    for line in info.lines() {
        // Field 5 is the mount point (octal escapes for spaces are rare here).
        let Some(mp) = line.split(' ').nth(4) else { continue };
        let mp = Path::new(mp);
        if path.starts_with(mp) && mp.as_os_str().len() > best.as_os_str().len() {
            best = mp.to_path_buf();
        }
    }
    Ok(best)
}

/// Startup guard for the binaries (`forkvm-orch`, `forkvm-bench`): refuse to
/// run unless `data` lies on a dedicated mount (not on `/`, which is where an
/// unmounted `~/forkvm-data` falls back to after `wsl --shutdown`), reflinks
/// work there (D7), and the required image files exist.
pub fn check_data_dir(data: &Path, images: ImageCheck<'_>) -> io::Result<()> {
    let fix = "run `bash scripts/setup_storage.sh` (needed after every `wsl --shutdown`)";
    let bad = |what: String| io::Error::new(io::ErrorKind::NotFound, format!("{what}; {fix}"));
    if !data.is_dir() {
        return Err(bad(format!("data dir {} does not exist", data.display())));
    }
    let mp = mount_point_of(data)?;
    if mp == Path::new("/") {
        return Err(bad(format!(
            "data dir {} is not on a mounted data filesystem (it is on /: the btrfs loop mount is missing)",
            data.display()
        )));
    }
    let probe = data.join(format!(".forkvm-reflink-check-{}", std::process::id()));
    let clone = probe.with_extension("clone");
    let r = fs::write(&probe, b"forkvm").and_then(|()| reflink(&probe, &clone));
    let _ = fs::remove_file(&probe);
    let _ = fs::remove_file(&clone);
    if let Err(e) = r {
        return Err(bad(format!("reflink does not work in {} ({e})", data.display())));
    }
    let complete = |dir: &Path| dir.join("vmlinux").is_file() && dir.join("rootfs.ext4").is_file();
    match images {
        ImageCheck::Named(name) => {
            let dir = data.join("images").join(name);
            if !complete(&dir) {
                return Err(bad(format!(
                    "image files {}/{{vmlinux, rootfs.ext4}} are missing (or build it: `bash scripts/build_image.sh {name}`)",
                    dir.display()
                )));
            }
        }
        ImageCheck::Any => {
            let any =
                fs::read_dir(data.join("images")).map(|rd| rd.flatten().any(|e| complete(&e.path()))).unwrap_or(false);
            if !any {
                return Err(bad(format!("no complete image under {}/images", data.display())));
            }
        }
        ImageCheck::None => {}
    }
    Ok(())
}
