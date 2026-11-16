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
