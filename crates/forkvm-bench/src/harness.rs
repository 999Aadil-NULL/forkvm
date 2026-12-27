//! Shared harness pieces: options, the bench data root, run metadata, host
//! state per repetition, CSV output.

use forkvm_vmm::Ctx;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Opts {
    pub host_label: String,
    pub data: Option<PathBuf>,
    pub image: String,
    pub out: PathBuf,
    pub reps: usize,
    pub warmup: usize,
    pub quick: bool,
    pub variants: Option<Vec<String>>,
    pub dirty: Option<Vec<u32>>,
    pub verify_scan: bool,
    /// `--reps` was given (subcommands with another default keep theirs otherwise).
    pub reps_given: bool,
    /// rq3a: trace names (`--traces D1,L1`).
    pub traces: Option<Vec<String>>,
    /// rq3a: branch points to run (default: all of a trace's points).
    pub points: Option<Vec<usize>>,
    /// rq3a: directory of pass-1 scripts (default `$FORKVM_DATA/rq3a/traces`).
    pub scripts: Option<PathBuf>,
    /// rq3a: one extra repetition per mechanism with planted faults.
    pub plant: bool,
    /// rq3a: measured repetitions of (a2) and of (a).
    pub reps_a2: usize,
    pub reps_a: usize,
    /// rq3a: index of this full run (ADR-019: two runs of b, c, a3).
    pub run: u32,
    /// Output file stem (default: the subcommand name).
    pub name: Option<String>,
    pub argv: Vec<String>,
}

impl Opts {
    pub fn parse(args: &[String]) -> Result<Opts, String> {
        let mut o = Opts {
            host_label: String::new(),
            data: None,
            image: "base".into(),
            out: PathBuf::from("results"),
            reps: 100,
            warmup: 3,
            quick: false,
            variants: None,
            dirty: None,
            verify_scan: false,
            reps_given: false,
            traces: None,
            points: None,
            scripts: None,
            plant: false,
            reps_a2: 10,
            reps_a: 3,
            run: 1,
            name: None,
            argv: std::env::args().collect(),
        };
        let mut reps_given = false;
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let mut val = || it.next().cloned().ok_or_else(|| format!("{a} needs a value"));
            match a.as_str() {
                "--host-label" => o.host_label = val()?,
                "--data" => o.data = Some(PathBuf::from(val()?)),
                "--image" => o.image = val()?,
                "--out" => o.out = PathBuf::from(val()?),
                "--reps" => {
                    o.reps = val()?.parse().map_err(|e| format!("--reps: {e}"))?;
                    reps_given = true;
                }
                "--warmup" => o.warmup = val()?.parse().map_err(|e| format!("--warmup: {e}"))?,
                "--quick" => o.quick = true,
                "--verify-scan" => o.verify_scan = true,
                "--traces" => o.traces = Some(val()?.split(',').map(str::to_string).collect()),
                "--points" => {
                    o.points = Some(
                        val()?
                            .split(',')
                            .map(|s| s.parse().map_err(|e| format!("--points: {e}")))
                            .collect::<Result<_, _>>()?,
                    )
                }
                "--scripts" => o.scripts = Some(PathBuf::from(val()?)),
                "--plant" => o.plant = true,
                "--reps-a2" => o.reps_a2 = val()?.parse().map_err(|e| format!("--reps-a2: {e}"))?,
                "--reps-a" => o.reps_a = val()?.parse().map_err(|e| format!("--reps-a: {e}"))?,
                "--run" => o.run = val()?.parse().map_err(|e| format!("--run: {e}"))?,
                "--name" => {
                    let n = val()?;
                    if n.is_empty() || n.contains('/') {
                        return Err("--name must be a plain file stem".into());
                    }
                    o.name = Some(n)
                }
                "--variants" => o.variants = Some(val()?.split(',').map(str::to_string).collect()),
                "--dirty" => {
                    o.dirty = Some(
                        val()?
                            .split(',')
                            .map(|s| s.parse().map_err(|e| format!("--dirty: {e}")))
                            .collect::<Result<_, _>>()?,
                    )
                }
                other => return Err(format!("unknown option {other}")),
            }
        }
        if o.host_label.is_empty() || o.host_label.contains('/') {
            return Err("--host-label is required (no '/')".into());
        }
        if o.quick && !reps_given {
            o.reps = 5;
        }
        o.reps_given = reps_given;
        Ok(o)
    }
}

/// Build the harness `Ctx` on its own data root and make the root usable:
/// `images` symlinked to the main data dir's images, stale env dirs, nodes
/// and layers of an earlier (crashed) bench run removed. Refuses a root that
/// an orchestrator owns or that has live Firecracker processes.
pub fn bench_ctx(opts: &Opts) -> io::Result<Ctx> {
    let mut ctx = Ctx::from_env()?;
    let main_data = ctx.data.clone();
    // Startup guard: a run on an unmounted data dir fails late and confusingly.
    forkvm_vmm::util::check_data_dir(&main_data, forkvm_vmm::util::ImageCheck::Named(&opts.image))?;
    let root = opts.data.clone().unwrap_or_else(|| main_data.join("bench"));
    for d in ["envs", "nodes", "layers"] {
        fs::create_dir_all(root.join(d))?;
    }
    let root = root.canonicalize()?;
    for e in fs::read_dir(root.join("nodes"))?.flatten() {
        if e.path().join("image_base").exists() {
            return Err(io::Error::other(format!(
                "{} looks like an orchestrator's data dir (image base node {}); use a separate --data",
                root.display(),
                e.file_name().to_string_lossy()
            )));
        }
    }
    let live = live_firecrackers(&root.join("envs"))?;
    if live > 0 {
        return Err(io::Error::other(format!(
            "{live} live firecracker process(es) run under {}; is another bench or orchestrator using it?",
            root.join("envs").display()
        )));
    }
    let images = root.join("images");
    if !images.exists() {
        std::os::unix::fs::symlink(main_data.join("images").canonicalize()?, &images)?;
    }
    for d in ["envs", "nodes", "layers"] {
        for e in fs::read_dir(root.join(d))?.flatten() {
            let p = e.path();
            if p.is_dir() {
                fs::remove_dir_all(&p)?;
            } else {
                fs::remove_file(&p)?;
            }
        }
    }
    ctx.data = root;
    Ok(ctx)
}

fn live_firecrackers(envs_dir: &Path) -> io::Result<usize> {
    let mut n = 0;
    for entry in fs::read_dir("/proc")?.flatten() {
        if entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()).is_none() {
            continue;
        }
        let Ok(cwd) = fs::read_link(entry.path().join("cwd")) else { continue };
        let Ok(exe) = fs::read_link(entry.path().join("exe")) else { continue };
        if exe.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("firecracker"))
            && cwd.starts_with(envs_dir)
        {
            n += 1;
        }
    }
    Ok(n)
}

fn cmd_out(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd)
        .args(args)
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

pub fn utc_stamp() -> String {
    cmd_out("date", &["-u", "+%Y%m%dT%H%M%SZ"])
}

/// Run metadata (ARCHITECTURE §10): Firecracker version, host kernel, CPU
/// model, git commit, host label, command line, plus whatever `extra` holds.
pub fn metadata(ctx: &Ctx, opts: &Opts, extra: serde_json::Value) -> serde_json::Value {
    let fc = ctx.firecracker.to_string_lossy().into_owned();
    let cpu = fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("model name"))
                .map(|l| l.split(':').nth(1).unwrap_or("").trim().to_string())
        })
        .unwrap_or_default();
    let commit = cmd_out("git", &["rev-parse", "HEAD"]);
    let dirty = !cmd_out("git", &["status", "--porcelain", "--untracked-files=no"]).is_empty();
    // A run on an uncommitted tree is identified by the hash of `git diff HEAD`
    // (tracked files) plus the list of untracked files under crates/ and scripts/.
    let diff_sha = if dirty {
        let out = Command::new("sh")
            .args(["-c", "{ git diff HEAD; git ls-files --others --exclude-standard crates scripts | xargs -r cat; } | sha256sum"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().next().unwrap_or("").to_string())
            .unwrap_or_default();
        Some(out)
    } else {
        None
    };
    serde_json::json!({
        "host_label": opts.host_label,
        "firecracker": cmd_out(&fc, &["--version"]).lines().next().unwrap_or(""),
        "host_kernel": cmd_out("uname", &["-r"]),
        "cpu_model": cpu,
        "nproc": cmd_out("nproc", &[]),
        "mem_total_kib": meminfo("MemTotal:"),
        "git_commit": commit,
        "git_dirty": dirty,
        "git_diff_sha256": diff_sha,
        "command_line": opts.argv,
        "image": opts.image,
        "data_root": ctx.data,
        "started_utc": utc_stamp(),
        "params": extra,
    })
}

fn meminfo(key: &str) -> u64 {
    fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with(key)).and_then(|l| l.split_whitespace().nth(1)?.parse().ok()))
        .unwrap_or(0)
}

/// Host state recorded with every repetition (ARCHITECTURE §10).
#[derive(Clone, Copy, Debug, Default)]
pub struct HostState {
    pub mem_available_kib: u64,
    pub dirty_kib: u64,
    pub writeback_kib: u64,
    pub load1: f64,
}

impl HostState {
    pub fn now() -> HostState {
        let load1 = fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|s| s.split_whitespace().next()?.parse().ok())
            .unwrap_or(f64::NAN);
        HostState {
            mem_available_kib: meminfo("MemAvailable:"),
            dirty_kib: meminfo("Dirty:"),
            writeback_kib: meminfo("Writeback:"),
            load1,
        }
    }
}

/// CSV with a fixed header; every row is flushed so a crashed run keeps
/// what it measured.
pub struct Csv {
    w: BufWriter<File>,
    cols: usize,
    pub path: PathBuf,
}

impl Csv {
    pub fn create(path: PathBuf, header: &[&str]) -> io::Result<Csv> {
        if let Some(d) = path.parent() {
            fs::create_dir_all(d)?;
        }
        let mut w = BufWriter::new(File::create(&path)?);
        writeln!(w, "{}", header.join(","))?;
        w.flush()?;
        Ok(Csv { w, cols: header.len(), path })
    }

    pub fn row(&mut self, fields: &[String]) -> io::Result<()> {
        assert_eq!(fields.len(), self.cols, "CSV row width");
        assert!(fields.iter().all(|f| !f.contains([',', '\n', '"'])), "CSV fields are plain");
        writeln!(self.w, "{}", fields.join(","))?;
        self.w.flush()
    }
}

/// Output paths for one run of subcommand `name`.
pub fn out_paths(opts: &Opts, name: &str) -> (PathBuf, PathBuf) {
    let dir = opts.out.join(&opts.host_label);
    let stem = format!("{name}-{}", utc_stamp());
    (dir.join(format!("{stem}.csv")), dir.join(format!("{stem}.meta.json")))
}

pub fn ms(d: std::time::Duration) -> String {
    format!("{:.3}", d.as_secs_f64() * 1e3)
}

/// Guest dirty helper: write one byte into every page of `argv[1]` bytes of
/// fresh anonymous memory, then exit. The pages are dirty in the guest's
/// physical memory (and so in the next Diff) whether or not the process lives
/// on. tmpfs is not used because it is capped at half the guest RAM.
pub const DIRTY_HELPER: &str =
    "import mmap,sys\nn=int(sys.argv[1])\nm=mmap.mmap(-1,n)\nfor i in range(0,n,4096):\n    m[i]=1\nm.close()";

/// Dirty `mib` MiB of fresh guest memory (no-op for 0).
pub fn dirty(env: &forkvm_vmm::Env, mib: u32) -> io::Result<()> {
    if mib == 0 {
        return Ok(());
    }
    let n = (mib as u64) << 20;
    let r = env.exec(&["python3", "-c", DIRTY_HELPER, &n.to_string()], 300_000)?;
    if r.code != Some(0) {
        return Err(io::Error::other(format!("dirty helper failed: {}", String::from_utf8_lossy(&r.stderr))));
    }
    Ok(())
}

/// Run a shell command in the guest; error unless it exits 0. Returns stdout.
pub fn sh(env: &forkvm_vmm::Env, cmd: &str, timeout_ms: u64) -> io::Result<String> {
    let r = env.exec(&["sh", "-c", cmd], timeout_ms)?;
    if r.code != Some(0) {
        return Err(io::Error::other(format!("{cmd:?} failed: {}", String::from_utf8_lossy(&r.stderr))));
    }
    Ok(String::from_utf8_lossy(&r.stdout).trim().to_string())
}

/// Cold-boot `image` with `config` and take its Full checkpoint (D3): the
/// fixed starting node of a run.
pub fn base_node(ctx: &Ctx, image: &str, config: &forkvm_vmm::VmConfig) -> io::Result<forkvm_vmm::Node> {
    let mut cold = forkvm_vmm::Env::create(ctx, image, config)?;
    let base = cold.checkpoint(ctx);
    cold.destroy(ctx)?;
    base
}

/// A `kB` field of `/proc/<pid>/smaps_rollup` (e.g. "Pss:"), 0 if unreadable.
pub fn smaps_kib(pid: u32, key: &str) -> u64 {
    fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with(key)).and_then(|l| l.split_whitespace().nth(1)?.parse().ok()))
        .unwrap_or(0)
}

/// `MemAvailable` in KiB.
pub fn mem_available_kib() -> u64 {
    meminfo("MemAvailable:")
}

/// Test hook (not for measurements), armed by a subcommand once its base
/// nodes exist: `FORKVM_BENCH_INJECT_FAIL_INGEST=N` makes the next N layer
/// ingests fail, to exercise per-cell error handling end to end.
pub fn arm_test_injection(ctx: &Ctx) {
    if let Some(n) = std::env::var("FORKVM_BENCH_INJECT_FAIL_INGEST").ok().and_then(|v| v.parse::<u32>().ok()) {
        eprintln!("forkvm-bench: TEST HOOK: the next {n} layer ingest(s) will fail");
        ctx.inject.fail_ingest.store(n, std::sync::atomic::Ordering::SeqCst);
    }
}
