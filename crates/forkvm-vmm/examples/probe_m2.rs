//! Experiments for HANDOFF "To verify by experiment" A1, A2, A6, A8, A10.
//! Drives Firecracker directly (no `Env::checkpoint` / `Node::spawn`), so it
//! stays valid as a check of the raw behaviour the design depends on.
//!
//! ```bash
//! cargo run -p forkvm-vmm --example probe_m2
//! ```

use forkvm_proto::Request;
use forkvm_vmm::fc_api::FcApi;
use forkvm_vmm::{agent_client, util, Ctx, Env, VmConfig};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn host_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64()
}

fn exec(vsock: &Path, cmd: &str) -> String {
    let req = Request::Exec {
        argv: vec!["sh".into(), "-c".into(), cmd.into()],
        cwd: None,
        env: Default::default(),
        timeout_ms: 10_000,
        stdin_b64: None,
    };
    let r = agent_client::request(vsock, &req, Duration::from_secs(5), Some(Duration::from_secs(12))).expect("exec");
    String::from_utf8_lossy(&agent_client::collect_exec(r).expect("exec result").stdout).trim().to_string()
}

struct RawChild {
    dir: PathBuf,
    proc: Child,
}

impl Drop for RawChild {
    fn drop(&mut self) {
        let _ = self.proc.kill();
        let _ = self.proc.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn spawn_child(ctx: &Ctx, node: &Path, name: &str, clock_realtime: bool) -> (RawChild, Duration, Duration) {
    let dir = ctx.data.join("envs").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    util::reflink(&node.join("rootfs.ext4"), &dir.join("rootfs.ext4")).unwrap();
    let log = fs::File::create(dir.join("fc.log")).unwrap();
    let proc = Command::new(&ctx.firecracker)
        .args(["--api-sock", "api.sock"])
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .unwrap();
    let child = RawChild { dir: dir.clone(), proc };
    let api = FcApi::new(dir.join("api.sock"));
    api.wait_ready(Duration::from_secs(5)).unwrap();
    let t = Instant::now();
    api.call(
        "PUT",
        "/snapshot/load",
        Some(&json!({"snapshot_path": "../../nodes/probe/vmstate",
            "mem_backend": {"backend_type": "File", "backend_path": "../../layers/probe.mem"},
            "track_dirty_pages": true, "clock_realtime": clock_realtime, "resume_vm": true})),
    )
    .unwrap_or_else(|e| panic!("load: {e}\n{}", fs::read_to_string(dir.join("fc.log")).unwrap_or_default()));
    let load = t.elapsed();
    let t = Instant::now();
    agent_client::request(&dir.join("v.sock"), &Request::Ping, Duration::from_secs(5), Some(Duration::from_secs(5)))
        .expect("child ping");
    (child, load, t.elapsed())
}

fn main() {
    let ctx = Ctx::from_env().unwrap();
    let node = ctx.data.join("nodes/probe");
    let mem = ctx.data.join("layers/probe.mem");
    let _ = fs::remove_dir_all(&node);
    let _ = fs::remove_file(&mem);
    fs::create_dir_all(&node).unwrap();

    let parent = Env::create(&ctx, "base", &VmConfig::new(2, 512)).unwrap();
    parent.exec(&["sh", "-c", "echo parent-marker > /root/marker; sync"], 0).unwrap();

    // --- A2: relative snapshot paths that point outside cwd -----------------
    let api = parent.api();
    let t = Instant::now();
    api.pause().unwrap();
    let t_snap = Instant::now();
    api.snapshot_create("Full", "../../nodes/probe/vmstate", "../../layers/probe.mem")
        .expect("A2: snapshot_create with ../../ paths");
    let snap = t_snap.elapsed();
    util::reflink(&parent.dir.join("rootfs.ext4"), &node.join("rootfs.ext4")).unwrap();
    api.resume().unwrap();
    println!(
        "A2: OK, relative ../../ paths accepted. vmstate {} bytes, mem {} bytes (blocks*512 = {}). snapshot_create {:?}, total pause {:?}",
        fs::metadata(node.join("vmstate")).unwrap().len(),
        fs::metadata(&mem).unwrap().len(),
        std::os::unix::fs::MetadataExt::blocks(&fs::metadata(&mem).unwrap()) * 512,
        snap,
        t.elapsed()
    );
    let t = Instant::now();
    parent.ping().expect("parent ping after snapshot");
    println!(
        "    parent answers Ping {:?} after resume; marker = {:?}",
        t.elapsed(),
        exec(&parent.vsock_path(), "cat /root/marker")
    );

    // Let wall time advance so a clock that was not fixed up is visibly behind.
    std::thread::sleep(Duration::from_secs(6));

    // --- A8 + A6 + A1 + A10 -------------------------------------------------
    let (c1, load1, ping1) = spawn_child(&ctx, &node, "probe-c1", true);
    println!("A8: snapshot/load (File) took {load1:?}; first Ping answered {ping1:?} after load returned");
    let v1 = c1.dir.join("v.sock");
    let g: f64 = exec(&v1, "date +%s.%N").parse().unwrap();
    println!("A6: clock_realtime=true : guest - host = {:+.3} s (before PostFork)", g - host_now());

    let (c2, load2, ping2) = spawn_child(&ctx, &node, "probe-c2", false);
    let v2 = c2.dir.join("v.sock");
    let g: f64 = exec(&v2, "date +%s.%N").parse().unwrap();
    println!(
        "A6: clock_realtime=false: guest - host = {:+.3} s (control)   [load {load2:?}, ping {ping2:?}]",
        g - host_now()
    );

    println!("A1: marker in child = {:?}", exec(&v1, "cat /root/marker"));
    exec(&v1, "echo c1 > /root/who; sync");
    exec(&v2, "echo c2 > /root/who; sync");
    println!(
        "    who: c1={:?} c2={:?} parent={:?}",
        exec(&v1, "cat /root/who"),
        exec(&v2, "cat /root/who"),
        exec(&parent.vsock_path(), "cat /root/who 2>&1")
    );
    for (name, pid) in [("parent", parent.pid), ("c1", c1.proc.id()), ("c2", c2.proc.id())] {
        let mut fds = Vec::new();
        for e in fs::read_dir(format!("/proc/{pid}/fd")).unwrap().flatten() {
            if let Ok(t) = fs::read_link(e.path()) {
                let t = t.to_string_lossy().into_owned();
                if t.contains("forkvm-data") {
                    fds.push(t.replace(&ctx.data.to_string_lossy().into_owned(), "$DATA"));
                }
            }
        }
        fds.sort();
        println!("    {name} (pid {pid}) open files under $DATA: {fds:?}");
    }

    // --- A10: how the memory file is mapped --------------------------------
    for (name, pid) in [("c1", c1.proc.id()), ("c2", c2.proc.id())] {
        let maps = fs::read_to_string(format!("/proc/{pid}/maps")).unwrap();
        let lines: Vec<&str> = maps.lines().filter(|l| l.contains("probe.mem")).collect();
        let rollup = fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).unwrap();
        let get = |k: &str| {
            rollup
                .lines()
                .find(|l| l.starts_with(k))
                .map(|l| l.split_whitespace().nth(1).unwrap_or("?").to_string())
                .unwrap_or_default()
        };
        println!("A10: {name} maps: {lines:?}");
        println!(
            "     {name} Rss {} kB, Pss {} kB, Shared_Clean {} kB, Private_Dirty {} kB",
            get("Rss:"),
            get("Pss:"),
            get("Shared_Clean:"),
            get("Private_Dirty:")
        );
    }

    drop(c1);
    drop(c2);
    parent.destroy(&ctx).unwrap();
    let _ = fs::remove_dir_all(&node);
    let _ = fs::remove_file(&mem);
}
