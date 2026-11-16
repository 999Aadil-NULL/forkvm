//! M1 acceptance (MILESTONES.md): cold boot, exec, timeout, file round-trip,
//! destroy. KVM-gated: runs only with `FORKVM_KVM_TESTS=1`.
//!
//! ```bash
//! FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm --test m1_boot -- --nocapture
//! ```

use forkvm_proto::Reply;
use forkvm_vmm::{util, Ctx, Env, VmConfig};
use std::time::{Duration, Instant};

fn kvm_tests_enabled() -> bool {
    if std::env::var("FORKVM_KVM_TESTS").as_deref() == Ok("1") {
        return true;
    }
    eprintln!("SKIP: set FORKVM_KVM_TESTS=1 to run KVM tests");
    false
}

#[test]
fn m1_boot_exec_files_destroy() {
    if !kvm_tests_enabled() {
        return;
    }
    let ctx = Ctx::from_env().expect("ctx");
    let image = std::env::var("FORKVM_IMAGE").unwrap_or_else(|_| "base".into());

    // --- Boot to first successful Ping in < 10 s (nested). ---
    let t = Instant::now();
    let env = Env::create(&ctx, &image, &VmConfig::new(2, 512)).expect("boot");
    let boot = t.elapsed();
    println!("boot to first Ping: {boot:?} (env {}, pid {})", env.id, env.pid);
    match env.ping().expect("ping") {
        Reply::Pong { agent_version, boot_id, .. } => println!("agent {agent_version}, boot_id {boot_id}"),
        other => panic!("unexpected {other:?}"),
    }
    assert!(boot < Duration::from_secs(10), "boot took {boot:?}");

    // --- exec: separate streams + exit code. ---
    let r = env.exec(&["sh", "-c", "echo hi; echo err >&2; exit 3"], 0).expect("exec");
    assert_eq!(String::from_utf8_lossy(&r.stdout), "hi\n");
    assert_eq!(String::from_utf8_lossy(&r.stderr), "err\n");
    assert_eq!(r.code, Some(3));
    assert!(!r.timed_out);

    // --- timeout kills the process group, no sleep left behind. ---
    let t = Instant::now();
    let r = env.exec(&["sleep", "60"], 500).expect("exec sleep");
    let took = t.elapsed();
    println!("sleep 60 with timeout_ms=500 returned after {took:?}: {r:?}");
    assert!(r.timed_out, "{r:?}");
    assert!(took < Duration::from_secs(3), "took {took:?}");
    let count = env
        .exec(&["sh", "-c", "n=0; for c in /proc/[0-9]*/comm; do [ \"$(cat $c 2>/dev/null)\" = sleep ] && n=$((n+1)); done; echo $n"], 0)
        .expect("count sleeps");
    assert_eq!(String::from_utf8_lossy(&count.stdout).trim(), "0", "sleep process left in guest");

    // --- WriteFile / ReadFile round-trip of 1 MiB random bytes. ---
    let data = util::random_bytes(1 << 20).unwrap();
    env.write_file("/root/m1_blob", 0o600, &data).expect("write_file");
    let back = env.read_file("/root/m1_blob").expect("read_file");
    assert_eq!(back.len(), data.len());
    assert!(back == data, "file content differs after round-trip");
    let sum = env.exec(&["sha256sum", "/root/m1_blob"], 0).expect("sha256sum");
    println!("guest sha256: {}", String::from_utf8_lossy(&sum.stdout).trim());

    // --- destroy: no firecracker process, no env dir. ---
    let (pid, dir) = (env.pid, env.dir.clone());
    env.destroy(&ctx).expect("destroy");
    assert!(!util::pid_alive(pid), "firecracker pid {pid} still exists");
    assert!(!dir.exists(), "env dir {} still exists", dir.display());
}
