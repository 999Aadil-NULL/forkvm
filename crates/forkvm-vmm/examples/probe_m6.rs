//! Experiments for M6 task 1 (HANDOFF "To verify by experiment" A12, A13, A14).
//! Drives `snapshot/create` directly on spawned envs (not `Env::checkpoint`)
//! so the memory file can be observed after the resume and before any ingest.
//!
//! ```bash
//! sg kvm -c "cargo run --release -p forkvm-vmm --example probe_m6"            # 5 runs x {File, Uffd}
//! sg kvm -c "cargo run --release -p forkvm-vmm --example probe_m6 -- --runs 1"
//! sg kvm -c "cargo run --release -p forkvm-vmm --example probe_m6 -- --case full"   # A12 for Full snapshots
//! ```
//!
//! Per run and parent backend:
//! 1. spawn env `c` from a Full base node; settle.
//! 2. raw pause → Diff `snapshot/create` into `layers/<l1>.mem` + `nodes/<n1>/vmstate`
//!    → reflink rootfs → resume → PostFork. (`c` is never checkpointed through
//!    `Env`, so its own chain state is not touched; it is destroyed at the end.)
//! 3. A12: right after create returns (still paused) and right after resume,
//!    look for the memory file / vmstate in Firecracker's `/proc/<pid>/fd` and `maps`.
//! 4. A13/A14: scan the fresh file with the condition assigned to it
//!    (SEEK as is / fdatasync then SEEK / 2 s later SEEK / FIEMAP first), then
//!    the remaining scanners; compare every bitmap.
//! 5. A12: while a guest job writes 64 MiB into tmpfs (started before step 4),
//!    take sha256 + size + mtime + ctime + SEEK bitmap of the file and vmstate,
//!    wait until 5 s after the job ended, and compare again.
//! 6. second raw Diff (`l2`, `n2`): it must hold the job's pages. Checked end to
//!    end: build nodes n1 (base + l1) and n2 (base + l1 + l2), spawn from each
//!    (Uffd), n1 must not have the tmpfs file, n2 must have it with the same sha256.

use forkvm_pager::layer::{id_hex, new_id};
use forkvm_pager::{Layer, LayerId, OwnerTable};
use forkvm_vmm::fc_api::FcApi;
use forkvm_vmm::{util, CheckpointTimings, Ctx, Env, MemBackend, Node, VmConfig};
use std::fs::{self, File};
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

const PAGE: u64 = 4096;

// ---- scanners ---------------------------------------------------------------

/// Present pages as sorted, merged half-open page ranges.
type Ranges = Vec<(u64, u64)>;

fn push_range(r: &mut Ranges, a: u64, b: u64) {
    if a >= b {
        return;
    }
    if let Some(last) = r.last_mut() {
        if last.1 >= a {
            last.1 = last.1.max(b);
            return;
        }
    }
    r.push((a, b));
}

fn pages(r: &Ranges) -> u64 {
    r.iter().map(|(a, b)| b - a).sum()
}

/// The same loop as `forkvm_pager::layer::extent_bitmap`.
fn scan_seek(f: &File, size: u64) -> (Ranges, u64) {
    let fd = f.as_raw_fd();
    let mut r = Ranges::new();
    let mut pos: i64 = 0;
    let mut extents = 0;
    while (pos as u64) < size {
        // SAFETY: plain lseek on a valid fd.
        let data = unsafe { libc::lseek(fd, pos, libc::SEEK_DATA) };
        if data < 0 {
            let e = std::io::Error::last_os_error();
            assert_eq!(e.raw_os_error(), Some(libc::ENXIO), "SEEK_DATA: {e}");
            break;
        }
        // SAFETY: as above.
        let hole = unsafe { libc::lseek(fd, data, libc::SEEK_HOLE) };
        assert!(hole >= 0, "SEEK_HOLE: {}", std::io::Error::last_os_error());
        let hole = (hole as u64).min(size);
        assert!((data as u64).is_multiple_of(PAGE) && hole.is_multiple_of(PAGE), "I2: [{data}, {hole})");
        push_range(&mut r, data as u64 / PAGE, hole / PAGE);
        extents += 1;
        pos = hole as i64;
    }
    (r, extents)
}

const FS_IOC_FIEMAP: libc::c_ulong = 0xC020_660B;
const FIEMAP_EXTENT_LAST: u32 = 0x1;
const FIEMAP_EXTENT_UNWRITTEN: u32 = 0x800;
const FLAG_NAMES: [(u32, &str); 12] = [
    (0x1, "LAST"),
    (0x2, "UNKNOWN"),
    (0x4, "DELALLOC"),
    (0x8, "ENCODED"),
    (0x80, "DATA_ENCRYPTED"),
    (0x100, "NOT_ALIGNED"),
    (0x200, "DATA_INLINE"),
    (0x400, "DATA_TAIL"),
    (0x800, "UNWRITTEN"),
    (0x1000, "MERGED"),
    (0x2000, "SHARED"),
    (0x4000, "OTHER"),
];

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FiemapExtent {
    fe_logical: u64,
    fe_physical: u64,
    fe_length: u64,
    fe_reserved64: [u64; 2],
    fe_flags: u32,
    fe_reserved: [u32; 3],
}

#[repr(C)]
struct Fiemap<const N: usize> {
    fm_start: u64,
    fm_length: u64,
    fm_flags: u32,
    fm_mapped_extents: u32,
    fm_extent_count: u32,
    fm_reserved: u32,
    fm_extents: [FiemapExtent; N],
}

struct FiemapScan {
    /// Every extent FIEMAP reported.
    all: Ranges,
    /// Extents without UNWRITTEN.
    data: Ranges,
    extents: u64,
    calls: u64,
    /// OR of all flags, and per-flag extent counts.
    flag_counts: Vec<(&'static str, u64)>,
    misaligned: u64,
}

/// FIEMAP without FIEMAP_FLAG_SYNC (a sync would force writeback, i.e. change
/// what is being measured).
fn scan_fiemap(f: &File, size: u64) -> FiemapScan {
    const N: usize = 1024;
    let mut out = FiemapScan { all: vec![], data: vec![], extents: 0, calls: 0, flag_counts: vec![], misaligned: 0 };
    let mut counts = [0u64; FLAG_NAMES.len()];
    let mut start = 0u64;
    'outer: while start < size {
        let mut fm: Box<Fiemap<N>> = Box::new(Fiemap {
            fm_start: start,
            fm_length: size - start,
            fm_flags: 0,
            fm_mapped_extents: 0,
            fm_extent_count: N as u32,
            fm_reserved: 0,
            fm_extents: [FiemapExtent::default(); N],
        });
        // SAFETY: fm is a correctly sized fiemap header followed by N extents.
        let rc = unsafe { libc::ioctl(f.as_raw_fd(), FS_IOC_FIEMAP, &mut *fm as *mut Fiemap<N>) };
        assert_eq!(rc, 0, "FIEMAP: {}", std::io::Error::last_os_error());
        out.calls += 1;
        let n = fm.fm_mapped_extents as usize;
        if n == 0 {
            break;
        }
        for e in &fm.fm_extents[..n] {
            out.extents += 1;
            for (i, (bit, _)) in FLAG_NAMES.iter().enumerate() {
                if e.fe_flags & bit != 0 {
                    counts[i] += 1;
                }
            }
            if !e.fe_logical.is_multiple_of(PAGE) || !e.fe_length.is_multiple_of(PAGE) {
                out.misaligned += 1;
            }
            let a = e.fe_logical / PAGE;
            let b = (e.fe_logical + e.fe_length).min(size).div_ceil(PAGE);
            push_range(&mut out.all, a, b);
            if e.fe_flags & FIEMAP_EXTENT_UNWRITTEN == 0 {
                push_range(&mut out.data, a, b);
            }
            start = e.fe_logical + e.fe_length;
            if e.fe_flags & FIEMAP_EXTENT_LAST != 0 {
                break 'outer;
            }
        }
    }
    out.flag_counts = FLAG_NAMES.iter().zip(counts).filter(|(_, c)| *c > 0).map(|((_, n), c)| (*n, c)).collect();
    out
}

// ---- helpers ----------------------------------------------------------------

fn sh(env: &Env, cmd: &str) -> String {
    let r = env.exec(&["sh", "-c", cmd], 120_000).expect("exec");
    assert_eq!(r.code, Some(0), "{cmd}: {}", String::from_utf8_lossy(&r.stderr));
    String::from_utf8_lossy(&r.stdout).trim().to_string()
}

#[derive(Debug, PartialEq, Eq, Clone)]
struct FileState {
    sha256: String,
    size: u64,
    blocks: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

fn file_state(p: &Path) -> FileState {
    let out = Command::new("sha256sum").arg(p).output().expect("sha256sum");
    let m = fs::metadata(p).expect("metadata");
    FileState {
        sha256: String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap_or("").to_string(),
        size: m.len(),
        blocks: m.blocks(),
        mtime: (m.mtime(), m.mtime_nsec()),
        ctime: (m.ctime(), m.ctime_nsec()),
    }
}

/// Entries of `/proc/<pid>/fd` and `/proc/<pid>/maps` that name any of `names`.
fn fc_refs(pid: u32, names: &[String]) -> Vec<String> {
    let mut hits = vec![];
    if let Ok(rd) = fs::read_dir(format!("/proc/{pid}/fd")) {
        for e in rd.flatten() {
            if let Ok(t) = fs::read_link(e.path()) {
                let t = t.to_string_lossy().into_owned();
                if names.iter().any(|n| t.contains(n.as_str())) {
                    hits.push(format!("fd {}", t));
                }
            }
        }
    }
    let maps = fs::read_to_string(format!("/proc/{pid}/maps")).unwrap_or_default();
    for l in maps.lines() {
        if names.iter().any(|n| l.contains(n.as_str())) {
            hits.push(format!("map {l}"));
        }
    }
    hits
}

/// Raw Diff snapshot of `c` into the real node/layer layout. Returns
/// (stall, snapshot_create time).
fn raw_diff(ctx: &Ctx, c: &Env, nid: &str, lid: &LayerId, refs_paused: &mut Vec<String>) -> (Duration, Duration) {
    let api: FcApi = c.api();
    let node_dir = ctx.data.join("nodes").join(nid);
    fs::create_dir_all(&node_dir).unwrap();
    let names = vec![format!("{}.mem", id_hex(lid)), format!("nodes/{nid}/vmstate")];
    let t = Instant::now();
    api.pause().unwrap();
    let ts = Instant::now();
    api.snapshot_create("Diff", &format!("../../nodes/{nid}/vmstate"), &format!("../../layers/{}.mem", id_hex(lid)))
        .unwrap();
    let snap = ts.elapsed();
    refs_paused.extend(fc_refs(c.pid, &names));
    util::reflink(&c.dir.join("rootfs.ext4"), &node_dir.join("rootfs.ext4")).unwrap();
    api.resume().unwrap();
    (t.elapsed(), snap)
}

#[derive(Clone, Copy, Debug)]
enum Cond {
    SeekAsIs,
    FdatasyncThenSeek,
    Later2sSeek,
    FiemapFirst,
}

struct ScanReport {
    cond: Cond,
    first_ms: f64,
    fdatasync_ms: Option<f64>,
    seek_ms: Vec<f64>,
    fiemap_ms: Vec<f64>,
    seek_extents: u64,
    seek_pages: u64,
    fiemap: FiemapScan,
    equal_data: bool,
    equal_all: bool,
    seek_stable: bool,
}

/// One fresh file: first scan per `cond`, then SEEK, FIEMAP, SEEK, FIEMAP.
fn scan_file(path: &Path, cond: Cond) -> (ScanReport, Ranges) {
    let f = File::open(path).unwrap();
    let size = f.metadata().unwrap().len();
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    let mut fdatasync_ms = None;
    let mut seeks: Vec<(Ranges, u64, f64)> = vec![];
    let mut fiemaps: Vec<(FiemapScan, f64)> = vec![];
    let first_ms;
    match cond {
        Cond::FiemapFirst => {
            let t = Instant::now();
            let s = scan_fiemap(&f, size);
            first_ms = ms(t.elapsed());
            fiemaps.push((s, first_ms));
        }
        _ => {
            match cond {
                Cond::FdatasyncThenSeek => {
                    let t = Instant::now();
                    // SAFETY: valid fd.
                    assert_eq!(unsafe { libc::fdatasync(f.as_raw_fd()) }, 0);
                    fdatasync_ms = Some(ms(t.elapsed()));
                }
                Cond::Later2sSeek => std::thread::sleep(Duration::from_secs(2)),
                _ => {}
            }
            let t = Instant::now();
            let (r, n) = scan_seek(&f, size);
            first_ms = ms(t.elapsed());
            seeks.push((r, n, first_ms));
        }
    }
    for i in 0..4 {
        if (i % 2 == 0) == matches!(cond, Cond::FiemapFirst) {
            let t = Instant::now();
            let (r, n) = scan_seek(&f, size);
            seeks.push((r, n, ms(t.elapsed())));
        } else {
            let t = Instant::now();
            let s = scan_fiemap(&f, size);
            fiemaps.push((s, ms(t.elapsed())));
        }
    }
    let seek0 = seeks[0].0.clone();
    let seek_stable = seeks.iter().all(|s| s.0 == seek0);
    let equal_data = fiemaps.iter().all(|s| s.0.data == seek0);
    let equal_all = fiemaps.iter().all(|s| s.0.all == seek0);
    let seek_extents = seeks[0].1;
    let seek_ms = seeks.iter().map(|s| s.2).collect();
    let fiemap_ms = fiemaps.iter().map(|s| s.1).collect();
    let fiemap = fiemaps.into_iter().next().unwrap().0;
    let rep = ScanReport {
        cond,
        first_ms,
        fdatasync_ms,
        seek_ms,
        fiemap_ms,
        seek_extents,
        seek_pages: pages(&seek0),
        fiemap,
        equal_data,
        equal_all,
        seek_stable,
    };
    (rep, seek0)
}

fn print_scan(tag: &str, r: &ScanReport) {
    let f = |v: &[f64]| v.iter().map(|x| format!("{x:.1}")).collect::<Vec<_>>().join("/");
    println!(
        "    {tag}: cond={:?} first={:.1}ms{} seek[{}]ms fiemap[{}]ms | seek: {} pages, {} extents | fiemap: {} extents in {} calls, flags {:?}, misaligned {} | equal(data)={} equal(all)={} seek_stable={}",
        r.cond,
        r.first_ms,
        r.fdatasync_ms.map(|x| format!(" (fdatasync {x:.1}ms)")).unwrap_or_default(),
        f(&r.seek_ms),
        f(&r.fiemap_ms),
        r.seek_pages,
        r.seek_extents,
        r.fiemap.extents,
        r.fiemap.calls,
        r.fiemap.flag_counts,
        r.fiemap.misaligned,
        r.equal_data,
        r.equal_all,
        r.seek_stable
    );
}

fn make_node(ctx: &Ctx, nid: &str, lid: LayerId, parent: &Node, mem_pages: u64) -> Node {
    let layer =
        Layer::ingest_sparse(&ctx.layer_mem_path(&lid), &ctx.layer_idx_path(&lid), lid, parent.top_layer, mem_pages)
            .expect("ingest");
    let table: OwnerTable = parent.table.child(&layer, parent.depth);
    ctx.store.lock().unwrap().insert(Arc::new(layer)).unwrap();
    Node {
        id: nid.to_string(),
        top_layer: lid,
        table: Arc::new(table),
        flat_mem: None,
        parent: Some(parent.id.clone()),
        config: parent.config.clone(),
        fault_trace: None,
        depth: parent.depth + 1,
        timings: CheckpointTimings::default(),
        spawns: AtomicU32::new(0),
    }
}

#[derive(Default)]
struct Tally {
    a12_pass: u32,
    a12_fail: Vec<String>,
    files: u32,
    a13_equal_data: u32,
    a13_equal_all: u32,
    a13_unstable: u32,
    flags: std::collections::BTreeMap<&'static str, u64>,
    by_cond: std::collections::BTreeMap<String, Vec<f64>>,
    fdatasync: Vec<f64>,
}

/// A12 for a **Full** snapshot (D3: first checkpoint of a cold-booted env,
/// which `Env::checkpoint` now also resumes before ingesting; the file then
/// becomes the node's flat memory file). Same checks as the Diff case, plus
/// a Diff on top of it. Returns the failures of each run.
fn full_case(ctx: &Ctx, runs: usize) -> Vec<String> {
    let mem_pages = 512u64 * 256;
    let mut fails = vec![];
    for run in 0..runs {
        println!("full run {run}");
        let mut failures: Vec<String> = vec![];
        let c = Env::create(ctx, "base", &VmConfig::new(2, 512)).unwrap();
        sh(&c, "true");
        let (n1, l1) = (util::new_id().unwrap(), new_id().unwrap());
        let (mem1, idx1) = (ctx.layer_mem_path(&l1), ctx.layer_idx_path(&l1));
        let node_dir = ctx.data.join("nodes").join(&n1);
        fs::create_dir_all(&node_dir).unwrap();
        let vms1 = node_dir.join("vmstate");
        let names = vec![format!("{}.mem", id_hex(&l1)), format!("nodes/{n1}/vmstate")];
        let api = c.api();
        api.pause().unwrap();
        api.snapshot_create("Full", &format!("../../nodes/{n1}/vmstate"), &format!("../../layers/{}.mem", id_hex(&l1)))
            .unwrap();
        let refs_paused = fc_refs(c.pid, &names);
        util::reflink(&c.dir.join("rootfs.ext4"), &node_dir.join("rootfs.ext4")).unwrap();
        api.resume().unwrap();
        let refs_resumed = fc_refs(c.pid, &names);
        c.post_fork().unwrap();
        sh(
            &c,
            "rm -f /dev/shm/a12 /dev/shm/a12.sum; nohup sh -c 'dd if=/dev/urandom of=/dev/shm/a12 bs=1M count=64 status=none; sha256sum /dev/shm/a12 > /dev/shm/a12.tmp; mv /dev/shm/a12.tmp /dev/shm/a12.sum' >/dev/null 2>&1 &",
        );
        let before = (file_state(&mem1), file_state(&vms1));
        let t = Instant::now();
        while sh(&c, "test -f /dev/shm/a12.sum && echo y || echo n") != "y" {
            assert!(t.elapsed() < Duration::from_secs(60), "guest dd did not finish");
            std::thread::sleep(Duration::from_millis(100));
        }
        let guest_sum = sh(&c, "cut -d' ' -f1 /dev/shm/a12.sum");
        std::thread::sleep(Duration::from_secs(5));
        let after = (file_state(&mem1), file_state(&vms1));
        let refs_later = fc_refs(c.pid, &names);
        println!(
            "    A12 full: refs paused={refs_paused:?} resumed={refs_resumed:?} later={refs_later:?}; mem unchanged={} vmstate unchanged={} (mem blocks {})",
            before.0 == after.0,
            before.1 == after.1,
            after.0.blocks
        );
        if !refs_paused.is_empty() || !refs_resumed.is_empty() || !refs_later.is_empty() {
            failures.push("Firecracker references the Full snapshot files".into());
        }
        if before.0 != after.0 {
            failures.push(format!("Full memory file changed: {:?} -> {:?}", before.0, after.0));
        }
        if before.1 != after.1 {
            failures.push("Full vmstate changed".into());
        }
        // End to end: the Full file as a flat base node, and a Diff on top.
        let layer = Layer::ingest_full(&mem1, &idx1, l1).expect("ingest full");
        ctx.store.lock().unwrap().insert(Arc::new(layer)).unwrap();
        let node1 = Node {
            id: n1.clone(),
            top_layer: l1,
            table: Arc::new(OwnerTable::base(mem_pages)),
            flat_mem: Some(mem1.clone()),
            parent: None,
            config: VmConfig::new(2, 512),
            fault_trace: None,
            depth: 1,
            timings: CheckpointTimings::default(),
            spawns: AtomicU32::new(0),
        };
        let (n2, l2) = (util::new_id().unwrap(), new_id().unwrap());
        let mut refs2 = vec![];
        raw_diff(ctx, &c, &n2, &l2, &mut refs2);
        c.post_fork().unwrap();
        let node2 = make_node(ctx, &n2, l2, &node1, mem_pages);
        let e1f = node1.spawn(ctx, MemBackend::File).unwrap();
        let e1u = node1.spawn(ctx, MemBackend::Uffd).unwrap();
        let e2 = node2.spawn(ctx, MemBackend::Uffd).unwrap();
        let s1f = sh(&e1f, "test -e /dev/shm/a12 && echo present || echo absent");
        let s1u = sh(&e1u, "test -e /dev/shm/a12 && echo present || echo absent");
        let s2 = sh(&e2, "sha256sum /dev/shm/a12 | cut -d' ' -f1");
        println!(
            "    A12 full: children of the Full node see the tmpfs file: File {s1f}, Uffd {s1u}; child of Full+Diff sha256 matches: {}",
            s2 == guest_sum
        );
        if s1f != "absent" || s1u != "absent" {
            failures.push("child of the Full snapshot sees a file written after it".into());
        }
        if s2 != guest_sum {
            failures.push("Diff after a Full snapshot lacks pages written after the resume".into());
        }
        for e in [e1f, e1u, e2, c] {
            e.destroy(ctx).unwrap();
        }
        node2.drop_node(ctx).unwrap();
        node1.drop_node(ctx).unwrap();
        if !failures.is_empty() {
            println!("    A12 full FAIL: {failures:?}");
            fails.push(format!("full run {run}: {failures:?}"));
        }
    }
    fails
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let runs: usize = args.iter().position(|a| a == "--runs").and_then(|i| args.get(i + 1)?.parse().ok()).unwrap_or(5);
    let ctx = Ctx::from_env().unwrap();
    if args.iter().any(|a| a == "full") {
        // `--case full`
        let fails = full_case(&ctx, runs);
        println!("\n=== summary ===\nA12 (Full): {} of {runs} run(s) passed; failures: {fails:?}", runs - fails.len());
        if !fails.is_empty() {
            std::process::exit(1);
        }
        return;
    }
    let mem_pages = 512u64 * 256;
    let mut cold = Env::create(&ctx, "base", &VmConfig::new(2, 512)).unwrap();
    let base = cold.checkpoint(&ctx).unwrap();
    cold.destroy(&ctx).unwrap();
    println!("probe_m6: base node {} (Full), {runs} run(s) x {{File, Uffd}}", base.id);

    let mut tally = Tally::default();
    let mut file_idx = 0usize;
    for run in 0..runs {
        for (bi, backend) in [MemBackend::File, MemBackend::Uffd].into_iter().enumerate() {
            println!("run {run} parent={backend:?}");
            let c = base.spawn(&ctx, backend).unwrap();
            sh(&c, "true");
            std::thread::sleep(Duration::from_millis(500));
            let mut failures: Vec<String> = vec![];

            // --- first raw Diff ---
            let (n1, l1) = (util::new_id().unwrap(), new_id().unwrap());
            let mem1 = ctx.layer_mem_path(&l1);
            let vms1 = ctx.data.join("nodes").join(&n1).join("vmstate");
            let names1 = vec![format!("{}.mem", id_hex(&l1)), format!("nodes/{n1}/vmstate")];
            let mut refs = vec![];
            let (stall, snap) = raw_diff(&ctx, &c, &n1, &l1, &mut refs);
            let refs_resumed = fc_refs(c.pid, &names1);
            c.post_fork().unwrap();
            // Guest job writing 64 MiB into tmpfs, running concurrently with the scans.
            sh(
                &c,
                "rm -f /dev/shm/a12 /dev/shm/a12.sum; nohup sh -c 'dd if=/dev/urandom of=/dev/shm/a12 bs=1M count=64 status=none; sha256sum /dev/shm/a12 > /dev/shm/a12.tmp; mv /dev/shm/a12.tmp /dev/shm/a12.sum' >/dev/null 2>&1 &",
            );
            let cond = [Cond::SeekAsIs, Cond::FdatasyncThenSeek, Cond::Later2sSeek, Cond::FiemapFirst]
                [(run + 2 * bi + file_idx % 2) % 4];
            file_idx += 1;
            let (scan1, bm1) = scan_file(&mem1, cond);
            print_scan("d1 (idle)", &scan1);
            let before = (file_state(&mem1), file_state(&vms1));
            // Wait for the guest job, then 5 s more.
            let t = Instant::now();
            while sh(&c, "test -f /dev/shm/a12.sum && echo y || echo n") != "y" {
                assert!(t.elapsed() < Duration::from_secs(60), "guest dd did not finish");
                std::thread::sleep(Duration::from_millis(100));
            }
            let guest_sum = sh(&c, "cut -d' ' -f1 /dev/shm/a12.sum");
            std::thread::sleep(Duration::from_secs(5));
            let after = (file_state(&mem1), file_state(&vms1));
            let (bm1_after, _) = scan_seek(&File::open(&mem1).unwrap(), mem_pages * PAGE);
            let refs_later = fc_refs(c.pid, &names1);
            println!(
                "    A12 d1: stall {:.1}ms (create {:.1}ms); refs paused={:?} resumed={:?} later={:?}; mem unchanged={} vmstate unchanged={} bitmap unchanged={}",
                stall.as_secs_f64() * 1e3,
                snap.as_secs_f64() * 1e3,
                refs,
                refs_resumed,
                refs_later,
                before.0 == after.0,
                before.1 == after.1,
                bm1 == bm1_after
            );
            if !refs.is_empty() || !refs_resumed.is_empty() || !refs_later.is_empty() {
                failures.push("Firecracker references the snapshot files".into());
            }
            if before.0 != after.0 {
                failures.push(format!("memory file changed: {:?} -> {:?}", before.0, after.0));
            }
            if before.1 != after.1 {
                failures.push(format!("vmstate changed: {:?} -> {:?}", before.1, after.1));
            }
            if bm1 != bm1_after {
                failures.push("memory file extent map changed".into());
            }

            // --- second raw Diff: must contain the job's pages ---
            let (n2, l2) = (util::new_id().unwrap(), new_id().unwrap());
            let mem2 = ctx.layer_mem_path(&l2);
            let mut refs2 = vec![];
            raw_diff(&ctx, &c, &n2, &l2, &mut refs2);
            c.post_fork().unwrap();
            let cond2 = [Cond::SeekAsIs, Cond::FdatasyncThenSeek, Cond::Later2sSeek, Cond::FiemapFirst]
                [(run + 2 * bi + file_idx % 2) % 4];
            file_idx += 1;
            let (scan2, _) = scan_file(&mem2, cond2);
            print_scan("d2 (64 MiB)", &scan2);
            if scan2.seek_pages < 64 * 256 {
                failures.push(format!("second diff has {} pages, fewer than the 16384 written", scan2.seek_pages));
            }

            // End to end: nodes from both diffs, spawned through the chain.
            let node1 = make_node(&ctx, &n1, l1, &base, mem_pages);
            let node2 = make_node(&ctx, &n2, l2, &node1, mem_pages);
            let e1 = node1.spawn(&ctx, MemBackend::Uffd).unwrap();
            let e2 = node2.spawn(&ctx, MemBackend::Uffd).unwrap();
            let s1 = sh(&e1, "test -e /dev/shm/a12 && echo present || echo absent");
            let s2 = sh(&e2, "sha256sum /dev/shm/a12 | cut -d' ' -f1");
            println!(
                "    A12 d2: child of n1 sees tmpfs file: {s1}; child of n2 sha256 matches the parent's: {}",
                s2 == guest_sum
            );
            if s1 != "absent" {
                failures.push("child of the first snapshot sees a file written after it".into());
            }
            if s2 != guest_sum {
                failures.push("child of the second snapshot lacks the pages written after the first resume".into());
            }
            for e in [e1, e2] {
                e.destroy(&ctx).unwrap();
            }
            c.destroy(&ctx).unwrap();
            node2.drop_node(&ctx).unwrap();
            node1.drop_node(&ctx).unwrap();

            for s in [&scan1, &scan2] {
                tally.files += 1;
                tally.a13_equal_data += s.equal_data as u32;
                tally.a13_equal_all += s.equal_all as u32;
                tally.a13_unstable += (!s.seek_stable) as u32;
                for (n, k) in &s.fiemap.flag_counts {
                    *tally.flags.entry(n).or_default() += k;
                }
                tally.by_cond.entry(format!("{:?}", s.cond)).or_default().push(s.first_ms);
                if let Some(x) = s.fdatasync_ms {
                    tally.fdatasync.push(x);
                }
            }
            if failures.is_empty() {
                tally.a12_pass += 1;
            } else {
                println!("    A12 FAIL: {failures:?}");
                tally.a12_fail.push(format!("run {run} {backend:?}: {failures:?}"));
            }
        }
    }
    base.drop_node(&ctx).unwrap();

    println!("\n=== summary ===");
    println!("A12: {} of {} run(s) passed; failures: {:?}", tally.a12_pass, runs * 2, tally.a12_fail);
    println!(
        "A13: {} fresh diff files; FIEMAP(non-UNWRITTEN) == SEEK on {}; FIEMAP(all) == SEEK on {}; SEEK unstable across rescans on {}; FIEMAP flags seen (extent counts): {:?}",
        tally.files, tally.a13_equal_data, tally.a13_equal_all, tally.a13_unstable, tally.flags
    );
    for (c, v) in &tally.by_cond {
        let mut v = v.clone();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "A14: first scan, {c}: n={} values(ms)={:?}",
            v.len(),
            v.iter().map(|x| format!("{x:.1}")).collect::<Vec<_>>()
        );
    }
    println!("A14: fdatasync(ms) = {:?}", tally.fdatasync.iter().map(|x| format!("{x:.1}")).collect::<Vec<_>>());
    if !tally.a12_fail.is_empty() {
        std::process::exit(1);
    }
}
