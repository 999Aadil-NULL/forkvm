//! Shared helpers for the KVM-gated acceptance tests.
#![allow(dead_code)]

use forkvm_vmm::{Ctx, Env};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn kvm_tests_enabled() -> bool {
    if std::env::var("FORKVM_KVM_TESTS").as_deref() == Ok("1") {
        return true;
    }
    eprintln!("SKIP: set FORKVM_KVM_TESTS=1 to run KVM tests");
    false
}

pub fn ctx() -> Ctx {
    Ctx::from_env().expect("ctx")
}

pub fn image() -> String {
    std::env::var("FORKVM_IMAGE").unwrap_or_else(|_| "base".into())
}

/// Run a shell command in the guest; panic unless it exits 0. Returns stdout.
pub fn sh(env: &Env, cmd: &str) -> String {
    let r = env.exec(&["sh", "-c", cmd], 60_000).unwrap_or_else(|e| panic!("exec {cmd:?} in env {}: {e}", env.id));
    assert_eq!(
        r.code,
        Some(0),
        "{cmd:?} in env {} failed: {r:?}\nstderr: {}",
        env.id,
        String::from_utf8_lossy(&r.stderr)
    );
    String::from_utf8_lossy(&r.stdout).trim().to_string()
}

/// Poll `cmd` in the guest until it exits 0 (or panic after `timeout`).
pub fn wait_for(env: &Env, cmd: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let r = env.exec(&["sh", "-c", cmd], 10_000).expect("exec");
        if r.code == Some(0) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {cmd:?} in env {}", env.id);
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn random_hex(n: usize) -> String {
    hex(&forkvm_vmm::util::random_bytes(n).unwrap())
}

pub fn host_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64()
}

/// Start a detached background job in the guest (survives the exec).
pub fn background(env: &Env, cmd: &str) {
    let script = format!("nohup sh -c '{cmd}' >/dev/null 2>&1 &");
    assert!(!cmd.contains('\''), "background(): command must not contain single quotes");
    sh(env, &script);
}

/// Files under `$FORKVM_DATA` that the Firecracker process `pid` has open.
pub fn open_data_files(ctx: &Ctx, pid: u32) -> Vec<String> {
    let data = ctx.data.to_string_lossy().into_owned();
    let mut out: Vec<String> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .expect("read /proc/pid/fd")
        .flatten()
        .filter_map(|e| std::fs::read_link(e.path()).ok())
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| p.starts_with(&data))
        .map(|p| p[data.len()..].trim_start_matches('/').to_string())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// `Pss:` of a process in kB (from `/proc/<pid>/smaps_rollup`).
pub fn pss_kb(pid: u32) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).expect("smaps_rollup");
    s.lines()
        .find(|l| l.starts_with("Pss:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse().ok())
        .expect("Pss line")
}

/// The long-lived guest Python process of the M2/M4 state-equivalence tests:
/// holds `mib` MiB of random bytes plus a dict; on SIGUSR1 it writes the
/// sha256 of the bytes and the dict (as JSON) to /root/hold.out; on SIGUSR2
/// it first merges /root/hold.set (JSON object) into the dict.
pub const HOLD_PY: &str = r#"
import hashlib, json, os, signal, time
data = os.urandom(int(os.environ.get("HOLD_MIB", "64")) * 1024 * 1024)
levels = {}
def dump(sig, frm):
    if sig == signal.SIGUSR2:
        with open("/root/hold.set") as f:
            levels.update(json.load(f))
    with open("/root/hold.tmp", "w") as f:
        json.dump({"sha": hashlib.sha256(data).hexdigest(), "levels": levels}, f)
    os.rename("/root/hold.tmp", "/root/hold.out")
signal.signal(signal.SIGUSR1, dump)
signal.signal(signal.SIGUSR2, dump)
with open("/root/hold.pid", "w") as f:
    f.write(str(os.getpid()))
while True:
    time.sleep(0.05)
"#;

pub fn start_hold(env: &Env, mib: u32) {
    env.write_file("/root/hold.py", 0o644, HOLD_PY.as_bytes()).expect("write hold.py");
    background(env, &format!("HOLD_MIB={mib} exec python3 /root/hold.py"));
    wait_for(env, "test -s /root/hold.pid", Duration::from_secs(30));
}

/// Signal the hold process and return its JSON answer.
pub fn query_hold(env: &Env, signal: &str) -> serde_json::Value {
    sh(env, &format!("rm -f /root/hold.out; kill -{signal} $(cat /root/hold.pid)"));
    wait_for(env, "test -s /root/hold.out", Duration::from_secs(30));
    serde_json::from_str(&sh(env, "cat /root/hold.out")).expect("hold.out json")
}

pub fn counter(env: &Env) -> u64 {
    sh(env, "cat /dev/shm/counter").parse().expect("counter value")
}

pub fn start_counter(env: &Env) {
    background(env, "i=0; while true; do i=$((i+1)); echo $i > /dev/shm/counter.tmp; mv /dev/shm/counter.tmp /dev/shm/counter; sleep 0.1; done");
    wait_for(env, "test -s /dev/shm/counter", Duration::from_secs(10));
}

pub fn assert_counter_advances(env: &Env) -> u64 {
    let a = counter(env);
    std::thread::sleep(Duration::from_millis(600));
    let b = counter(env);
    assert!(b > a, "counter in env {} did not advance ({a} -> {b})", env.id);
    b
}
