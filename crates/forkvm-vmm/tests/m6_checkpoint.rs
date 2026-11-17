//! M6 task 3 acceptance (HANDOFF "M6 plan"): the ADR-004 checkpoint order
//! and invariant I8. KVM-gated: runs only with `FORKVM_KVM_TESTS=1`.
//!
//! ```bash
//! sg kvm -c "FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm --test m6_checkpoint -- --nocapture"
//! ```

mod common;
use common::{ctx, image, kvm_tests_enabled, sh};
use forkvm_proto::Request;
use forkvm_vmm::{agent_client, Ctx, Env, MemBackend, Node, VmConfig};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Both tests boot VMs; run them one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

/// Guest writer: every iteration first checks that every page of its 16 MiB
/// buffer still holds the previous stamp (any page lost or changed in place,
/// e.g. across a checkpoint, is counted in /dev/shm/selfcheck), then stamps
/// the counter into each page, then into a tmpfs file and a disk file (page
/// cache).
const WRITER: &str = r#"import ctypes, os
size = 16 << 20
buf = bytearray(size)
addr = ctypes.addressof((ctypes.c_char * size).from_buffer(buf))
with open("/dev/shm/addr.tmp", "w") as f:
    f.write(f"{addr} {size}")
os.replace("/dev/shm/addr.tmp", "/dev/shm/addr")
n = 0
errs = 0
while True:
    if n > 0:
        bad = sum(1 for off in range(0, size, 4096) if buf[off:off + 8] != b)
        if bad:
            errs += bad
            with open("/dev/shm/selfcheck.tmp", "w") as f:
                f.write(f"{errs} {n}")
            os.replace("/dev/shm/selfcheck.tmp", "/dev/shm/selfcheck")
    n += 1
    # Slice assignment, not struct.pack_into: pack_into zero-fills the target
    # before writing, so a SIGSTOP between the two leaves a 0 stamp (HANDOFF Z5).
    b = n.to_bytes(8, "little")
    for off in range(0, size, 4096):
        buf[off:off + 8] = b
    for path in ("/dev/shm/ctr", "/root/ctr"):
        with open(path + ".tmp", "w") as f:
            f.write(str(n))
        os.replace(path + ".tmp", path)
"#;

/// Digest of the writer's state: process state letter, both counter files,
/// min/max page stamp, sha256 of the whole buffer (read via /proc/<pid>/mem),
/// and the writer's self-check error count.
const DIGEST: &str = r#"import hashlib, sys
pid = int(sys.argv[1])
addr, size = map(int, open("/dev/shm/addr").read().split())
with open(f"/proc/{pid}/mem", "rb") as f:
    f.seek(addr)
    buf = f.read(size)
state = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()[0]
stamps = [int.from_bytes(buf[i:i + 8], "little") for i in range(0, size, 4096)]
shm = open("/dev/shm/ctr").read().strip()
disk = open("/root/ctr").read().strip()
try:
    errs = open("/dev/shm/selfcheck").read().split()[0]
except FileNotFoundError:
    errs = "0"
print(state, shm, disk, min(stamps), max(stamps), hashlib.sha256(buf).hexdigest(), errs)
"#;

fn base_node(ctx: &Ctx) -> Node {
    let mut cold = Env::create(ctx, &image(), &VmConfig::new(2, 512)).expect("boot");
    let base = cold.checkpoint(ctx).expect("base checkpoint");
    cold.destroy(ctx).expect("destroy cold env");
    base
}

fn start_writer(env: &Env) -> String {
    env.write_file("/root/writer.py", 0o644, WRITER.as_bytes()).expect("write writer.py");
    env.write_file("/root/digest.py", 0o644, DIGEST.as_bytes()).expect("write digest.py");
    let pid = sh(env, "nohup python3 /root/writer.py >/dev/null 2>&1 & echo $!");
    let t = Instant::now();
    while sh(env, "cat /dev/shm/ctr 2>/dev/null || echo 0").parse::<u64>().unwrap_or(0) < 3 {
        assert!(t.elapsed() < Duration::from_secs(30), "writer did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    pid
}

/// SIGSTOP the writer and wait until it is stopped; return its digest.
fn stop_and_digest(env: &Env, pid: &str) -> String {
    sh(env, &format!("kill -STOP {pid}"));
    let t = Instant::now();
    loop {
        let d = sh(env, &format!("python3 /root/digest.py {pid}"));
        if d.starts_with("T ") {
            return d;
        }
        assert!(t.elapsed() < Duration::from_secs(10), "writer not stopped: {d}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A stopped writer's state is internally consistent: every page holds the
/// iteration recorded in the tmpfs counter or the one being stamped when it
/// stopped, and the writer never found a page that changed under it.
fn assert_consistent(tag: &str, d: &str) {
    let c = field(d, 1);
    assert!(field(d, 3) >= c && field(d, 4) <= c + 1, "{tag}: page stamps outside iterations {c}/{}: {d}", c + 1);
    assert_eq!(field(d, 6), 0, "{tag}: the writer saw pages change under it: {d}");
}

fn field(digest: &str, i: usize) -> u64 {
    digest.split_whitespace().nth(i).and_then(|s| s.parse().ok()).unwrap_or_else(|| panic!("digest {digest:?}"))
}

fn exec_raw(vsock: &Path, cmd: &str) -> std::io::Result<String> {
    let req = Request::Exec {
        argv: vec!["sh".into(), "-c".into(), cmd.into()],
        cwd: None,
        env: Default::default(),
        timeout_ms: 5_000,
        stdin_b64: None,
    };
    let r = agent_client::collect_exec(agent_client::request(
        vsock,
        &req,
        Duration::from_secs(5),
        Some(Duration::from_secs(8)),
    )?)?;
    Ok(String::from_utf8_lossy(&r.stdout).trim().to_string())
}

/// Wait for the checkpoint in flight to reach "paused, snapshot written,
/// disk reflinked" (a new `nodes/<nid>/rootfs.ext4` appears), then SIGCONT
/// the writer over vsock, bypassing the env lock on purpose (D4 forbids this
/// in the orchestrator; here it is the point). Returns (counter seen by the
/// parent after the CONT, whether `node.json` was still missing then).
fn cont_during_ingest(nodes: PathBuf, before: HashSet<String>, vsock: PathBuf, pid: String, c0: u64) -> (u64, bool) {
    let t = Instant::now();
    let dir = loop {
        let found = fs::read_dir(&nodes)
            .expect("read nodes/")
            .flatten()
            .map(|e| e.path())
            .find(|p| !before.contains(&name(p)) && p.join("rootfs.ext4").exists());
        if let Some(d) = found {
            break d;
        }
        assert!(t.elapsed() < Duration::from_secs(30), "checkpoint never reached the reflink");
        std::thread::sleep(Duration::from_millis(2));
    };
    // Connections made before the snapshot reset are dropped (F6); retry.
    let t = Instant::now();
    while exec_raw(&vsock, &format!("kill -CONT {pid}")).is_err() {
        assert!(t.elapsed() < Duration::from_secs(10), "could not reach the parent after the resume");
        std::thread::sleep(Duration::from_millis(5));
    }
    loop {
        let v: u64 = exec_raw(&vsock, "cat /dev/shm/ctr").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
        let uncommitted = !dir.join("node.json").exists();
        if v > c0 + 2 {
            return (v, uncommitted);
        }
        assert!(t.elapsed() < Duration::from_secs(10), "writer did not resume in the parent");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn node_names(ctx: &Ctx) -> HashSet<String> {
    fs::read_dir(ctx.data.join("nodes")).unwrap().flatten().map(|e| name(&e.path())).collect()
}

fn layer_names(ctx: &Ctx) -> HashSet<String> {
    fs::read_dir(ctx.data.join("layers")).unwrap().flatten().map(|e| name(&e.path())).collect()
}

/// (b) A guest process keeps writing memory and files while the resumed
/// parent's layer is ingested. A child of the node sees exactly the state at
/// the snapshot; the parent keeps going; a second checkpoint captures the
/// later state.
#[test]
fn parent_writes_during_ingest_stay_out_of_the_node() {
    if !kvm_tests_enabled() {
        return;
    }
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let ctx = ctx();
    let base = base_node(&ctx);
    // Widen the window between resume and commit so the guest's writes
    // provably land in it, whatever the scan costs.
    ctx.inject.ingest_delay_ms.store(1500, Ordering::Relaxed);

    for backend in [MemBackend::File, MemBackend::Uffd] {
        let mut p = base.spawn(&ctx, backend).expect("spawn parent");
        let pid = start_writer(&p);
        let d0 = stop_and_digest(&p, &pid);
        let c0 = field(&d0, 1);
        println!("[{backend:?}] parent before checkpoint 1: {d0}");
        assert_consistent("parent before checkpoint 1", &d0);

        let (nodes, before, vsock, pid2) = (ctx.data.join("nodes"), node_names(&ctx), p.vsock_path(), pid.clone());
        let watcher = std::thread::spawn(move || cont_during_ingest(nodes, before, vsock, pid2, c0));
        let n1 = p.checkpoint(&ctx).expect("checkpoint 1");
        let (seen, uncommitted) = watcher.join().expect("watcher");
        println!(
            "[{backend:?}] parent counter during ingest: {seen} (node uncommitted then: {uncommitted}); timings {:?}",
            n1.timings
        );
        assert!(uncommitted, "the parent's writes were not observed before node.json was written");
        assert!(seen > c0);

        let c = n1.spawn(&ctx, n1.default_backend()).expect("spawn child 1");
        let dc = sh(&c, &format!("python3 /root/digest.py {pid}"));
        println!("[{backend:?}] child of node 1: {dc}");
        assert_eq!(dc, d0, "child of node 1 does not hold exactly the snapshot-time state");
        assert_consistent("child of node 1", &dc);

        let later = sh(&p, "cat /dev/shm/ctr").parse::<u64>().unwrap();
        assert!(later >= seen, "parent went backwards: {later} < {seen}");
        let d1 = stop_and_digest(&p, &pid);
        let c1 = field(&d1, 1);
        assert!(c1 > c0 && c1 >= seen);
        println!("[{backend:?}] parent before checkpoint 2: {d1}");
        // The writer ran through checkpoint 1's resume and ingest, checking
        // every page before each overwrite.
        assert_consistent("parent before checkpoint 2", &d1);
        let n2 = p.checkpoint(&ctx).expect("checkpoint 2");
        let c2 = n2.spawn(&ctx, n2.default_backend()).expect("spawn child 2");
        let dc2 = sh(&c2, &format!("python3 /root/digest.py {pid}"));
        println!("[{backend:?}] child of node 2: {dc2}");
        assert_eq!(dc2, d1, "child of node 2 lacks the state written after checkpoint 1");
        assert_consistent("child of node 2", &dc2);
        // And the parent after checkpoint 2: let it run, then check again.
        sh(&p, &format!("kill -CONT {pid}"));
        let t = Instant::now();
        while sh(&p, "cat /dev/shm/ctr").parse::<u64>().unwrap() < c1 + 20 {
            assert!(t.elapsed() < Duration::from_secs(30), "writer did not resume after checkpoint 2");
            std::thread::sleep(Duration::from_millis(50));
        }
        let d2 = stop_and_digest(&p, &pid);
        println!("[{backend:?}] parent after checkpoint 2: {d2}");
        assert_consistent("parent after checkpoint 2", &d2);

        for e in [c, c2, p] {
            e.destroy(&ctx).expect("destroy");
        }
        n2.drop_node(&ctx).expect("drop n2");
        n1.drop_node(&ctx).expect("drop n1");
    }
    ctx.inject.ingest_delay_ms.store(0, Ordering::Relaxed);
    base.drop_node(&ctx).expect("drop base");
}

/// (c) A checkpoint that fails after `snapshot/create` leaves an env that
/// still execs but refuses checkpoint and fork (I8), and leaves no files
/// behind. A single failed ingest is retried and succeeds.
#[test]
fn failed_checkpoint_breaks_the_chain() {
    if !kvm_tests_enabled() {
        return;
    }
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let ctx = ctx();
    let base = base_node(&ctx);

    for backend in [MemBackend::File, MemBackend::Uffd] {
        let mut env = base.spawn(&ctx, backend).expect("spawn");
        let (nodes0, layers0) = (node_names(&ctx), layer_names(&ctx));
        ctx.inject.fail_ingest.store(2, Ordering::SeqCst); // first attempt and the retry
        let e = env.checkpoint(&ctx).err().expect("checkpoint must fail");
        println!("[{backend:?}] injected failure: {e}");
        assert!(e.to_string().contains("I8"), "{e}");
        assert!(env.chain_broken());
        assert_eq!(ctx.inject.fail_ingest.load(Ordering::SeqCst), 0);
        assert_eq!(node_names(&ctx), nodes0, "failed checkpoint left a node dir");
        assert_eq!(layer_names(&ctx), layers0, "failed checkpoint left layer files");

        assert_eq!(sh(&env, "echo still-running"), "still-running");
        let e = env.checkpoint(&ctx).err().expect("second checkpoint must be refused");
        assert!(e.to_string().contains("I8"), "{e}");
        let e = env.fork(&ctx, 1).err().expect("fork must be refused");
        assert!(e.to_string().contains("I8"), "{e}");
        assert_eq!(node_names(&ctx), nodes0);
        assert_eq!(layer_names(&ctx), layers0);
        env.destroy(&ctx).expect("destroy broken env");

        // One failure: the retry succeeds and the env stays healthy.
        let mut env = base.spawn(&ctx, backend).expect("spawn");
        sh(&env, "echo retry-ok > /root/retry");
        ctx.inject.fail_ingest.store(1, Ordering::SeqCst);
        let node = env.checkpoint(&ctx).expect("checkpoint with one injected failure");
        assert_eq!(ctx.inject.fail_ingest.load(Ordering::SeqCst), 0);
        assert!(!env.chain_broken());
        let child = node.spawn(&ctx, node.default_backend()).expect("spawn from retried node");
        assert_eq!(sh(&child, "cat /root/retry"), "retry-ok");
        let (n2, kids) = env.fork(&ctx, 1).expect("fork after a retried checkpoint");
        for e in kids.into_iter().chain([child, env]) {
            e.destroy(&ctx).expect("destroy");
        }
        n2.drop_node(&ctx).expect("drop");
        node.drop_node(&ctx).expect("drop");
    }
    base.drop_node(&ctx).expect("drop base");
}
