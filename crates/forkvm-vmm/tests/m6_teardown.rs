//! Teardown of Uffd envs (rq2-depth abort of 2026-11-17, HANDOFF task 10c).
//! KVM-gated.
//!
//! ```bash
//! sg kvm -c "FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm --test m6_teardown -- --nocapture"
//! ```

mod common;
use common::{ctx, image, kvm_tests_enabled, sh};
use forkvm_vmm::{Ctx, Env, MemBackend, Node, SpawnOptions, VmConfig};
use std::sync::Mutex;
use std::time::Duration;

static SERIAL: Mutex<()> = Mutex::new(());

/// A Diff node (depth 2), so its spawns are served by a pager session.
fn diff_node(ctx: &Ctx) -> (Node, Node) {
    let mut cold = Env::create(ctx, &image(), &VmConfig::new(2, 512)).expect("boot");
    let base = cold.checkpoint(ctx).expect("base");
    cold.destroy(ctx).expect("destroy");
    let mut e = base.spawn(ctx, MemBackend::File).expect("spawn");
    sh(&e, "echo teardown > /root/marker");
    let n = e.checkpoint(ctx).expect("checkpoint");
    e.destroy(ctx).expect("destroy");
    (base, n)
}

fn no_prefetch() -> SpawnOptions {
    SpawnOptions { prefetch: false, ..Default::default() }
}

/// A deliberate `Env::destroy` while another thread prefetches every page of
/// the guest: the destroy succeeds, the prefetch stops early and quietly.
#[test]
fn destroy_during_prefetch_is_quiet() {
    if !kvm_tests_enabled() {
        return;
    }
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let ctx = ctx();
    let (base, n) = diff_node(&ctx);
    let all: Vec<u64> = (0..512 * 256).collect();
    for (round, delay_ms) in [0u64, 5, 10, 20, 30, 40, 60, 80, 120, 200].into_iter().enumerate() {
        let e = n.spawn_with(&ctx, MemBackend::Uffd, &no_prefetch()).expect("spawn");
        let pf = e.session.as_ref().expect("uffd session").prefetcher();
        let pages = all.clone();
        let worker = std::thread::spawn(move || pf.prefetch(&pages));
        std::thread::sleep(Duration::from_millis(delay_ms));
        let destroyed = e.destroy(&ctx);
        let prefetched = worker.join().expect("prefetch thread");
        println!("round {round} (destroy after {delay_ms} ms): destroy {destroyed:?}, prefetch {prefetched:?}");
        assert!(destroyed.is_ok(), "deliberate destroy reported {destroyed:?}");
        let got = prefetched.expect("prefetch must end quietly when its session stops");
        assert!(got < all.len() as u64 || delay_ms >= 120, "prefetch did not stop early ({got} pages)");
    }
    n.drop_node(&ctx).unwrap();
    base.drop_node(&ctx).unwrap();
}

/// Firecracker killed from outside (not by `destroy`) while a prefetch runs:
/// that is an unexpected death and must surface as an error (ESRCH), not be
/// swallowed. `destroy` afterwards still cleans up.
#[test]
fn unexpected_death_during_prefetch_is_reported() {
    if !kvm_tests_enabled() {
        return;
    }
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let ctx = ctx();
    let (base, n) = diff_node(&ctx);
    let all: Vec<u64> = (0..512 * 256).collect();
    let mut reported = 0;
    for round in 0..5 {
        let e = n.spawn_with(&ctx, MemBackend::Uffd, &no_prefetch()).expect("spawn");
        let pf = e.session.as_ref().expect("uffd session").prefetcher();
        let pages = all.clone();
        let worker = std::thread::spawn(move || pf.prefetch(&pages));
        std::thread::sleep(Duration::from_millis(5));
        // SAFETY: plain kill(2) on our own, not yet reaped, child.
        unsafe { libc::kill(e.pid as libc::pid_t, libc::SIGKILL) };
        let prefetched = worker.join().expect("prefetch thread");
        println!("round {round}: prefetch after external SIGKILL: {prefetched:?}");
        match &prefetched {
            Err(err) => {
                assert_eq!(err.raw_os_error(), Some(libc::ESRCH), "unexpected error kind: {err}");
                reported += 1;
            }
            // The prefetch may have finished before the kill landed.
            Ok(got) => assert_eq!(*got, all.len() as u64, "prefetch stopped early without an error"),
        }
        let _ = e.destroy(&ctx); // may report the session's ESRCH; cleanup must still happen
    }
    assert!(reported > 0, "no round observed the unexpected death");
    n.drop_node(&ctx).unwrap();
    base.drop_node(&ctx).unwrap();
}
