//! M6 task 6 acceptance (HANDOFF "M6 plan"): harness hooks in `forkvm-vmm`
//! (ADR-006 fault traces, ADR-008 snapshot-type pinning). KVM-gated.
//!
//! ```bash
//! sg kvm -c "FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm --test m6_hooks -- --nocapture"
//! ```

mod common;
use common::{ctx, image, kvm_tests_enabled, sh};
use forkvm_vmm::{Ctx, Env, MemBackend, Node, SnapshotMode, SpawnOptions, VmConfig, FAULT_TRACE_FILE};
use std::sync::Mutex;

static SERIAL: Mutex<()> = Mutex::new(());

/// A command that touches a fair amount of guest memory (interpreter, stdlib
/// modules, page cache), with deterministic output.
const WORKLOAD: &str = "python3 -c 'import json, email, http.client, sqlite3, decimal; print(sum(len(json.dumps(list(range(i)))) for i in range(300)))'";

/// Cold boot → Full base; spawn, write a marker, checkpoint → a Diff node
/// (depth 2) whose spawns go through the chain (Uffd).
fn diff_node(ctx: &Ctx) -> (Node, Node) {
    let mut cold = Env::create(ctx, &image(), &VmConfig::new(2, 512)).expect("boot");
    let base = cold.checkpoint(ctx).expect("base");
    cold.destroy(ctx).expect("destroy");
    let mut e = base.spawn(ctx, MemBackend::File).expect("spawn");
    sh(&e, "echo m6-hooks > /root/marker; sync");
    let n = e.checkpoint(ctx).expect("checkpoint");
    e.destroy(ctx).expect("destroy");
    (base, n)
}

/// ADR-006: a donor spawned with trace recording runs a fixed command; its
/// trace is stored on the node; a later Uffd spawn prefetches it, takes fewer
/// demand faults for the same command, and sees the same state.
#[test]
fn fault_trace_recorded_by_donor_is_prefetched_by_later_spawns() {
    if !kvm_tests_enabled() {
        return;
    }
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let ctx = ctx();
    let (base, mut n) = diff_node(&ctx);
    assert!(n.flat_mem.is_none() && n.depth == 2);

    let donor =
        n.spawn_with(&ctx, MemBackend::Uffd, &SpawnOptions { record_trace: true, ..Default::default() }).unwrap();
    let out_donor = sh(&donor, WORKLOAD);
    let donor_stats = donor.session.as_ref().unwrap().stats();
    let trace = donor.take_fault_trace().expect("donor recorded a trace");
    println!("donor: {donor_stats:?}; trace {} pfns", trace.len());
    assert!(trace.len() as u64 <= donor_stats.faults && !trace.is_empty());
    donor.destroy(&ctx).unwrap();

    let len = trace.len();
    n.set_fault_trace(&ctx, trace).unwrap();
    let on_disk = std::fs::metadata(n.dir(&ctx).join(FAULT_TRACE_FILE)).unwrap().len();
    assert_eq!(on_disk, len as u64 * 8);

    let e2 = n.spawn(&ctx, MemBackend::Uffd).unwrap();
    let out2 = sh(&e2, WORKLOAD);
    let st2 = e2.session.as_ref().unwrap().stats();
    println!("prefetched spawn: {st2:?}");
    assert!(st2.prefetched_pages > 0, "no pages prefetched");
    assert!(
        st2.faults < donor_stats.faults,
        "prefetch did not reduce demand faults: {} vs {}",
        st2.faults,
        donor_stats.faults
    );
    assert_eq!(out2, out_donor);
    assert_eq!(sh(&e2, "cat /root/marker"), "m6-hooks");

    // prefetch: false spawns ignore the trace.
    let e3 = n.spawn_with(&ctx, MemBackend::Uffd, &SpawnOptions { prefetch: false, ..Default::default() }).unwrap();
    assert_eq!(e3.session.as_ref().unwrap().stats().prefetched_pages, 0);
    assert_eq!(sh(&e3, "cat /root/marker"), "m6-hooks");

    for e in [e2, e3] {
        e.destroy(&ctx).unwrap();
    }
    n.drop_node(&ctx).unwrap();
    base.drop_node(&ctx).unwrap();
}

/// ADR-008: with `SnapshotMode::AlwaysFull` a checkpoint of a *restored* env
/// is Full: the node is a flat base of depth 1 that spawns File-backed with
/// the right state; the env's next (Diff) checkpoint chains on it.
#[test]
fn always_full_checkpoint_of_a_restored_env() {
    if !kvm_tests_enabled() {
        return;
    }
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut ctx = ctx();
    let (base, n) = diff_node(&ctx);

    for backend in [MemBackend::Uffd, MemBackend::File] {
        let mut p = match backend {
            MemBackend::Uffd => n.spawn(&ctx, MemBackend::Uffd).unwrap(),
            MemBackend::File => base.spawn(&ctx, MemBackend::File).unwrap(),
        };
        sh(&p, "echo full-1 > /root/full; dd if=/dev/urandom of=/dev/shm/blob bs=1M count=8 status=none; sha256sum /dev/shm/blob > /root/blob.sum; sync");
        ctx.snapshot_mode = SnapshotMode::AlwaysFull;
        let full = p.checkpoint(&ctx).expect("Full checkpoint");
        ctx.snapshot_mode = SnapshotMode::Auto;
        println!("[{backend:?} parent] Full node: depth {}, layer pages {}", full.depth, full.timings.layer_pages);
        assert_eq!(full.depth, 1);
        assert!(full.flat_mem.is_some());
        assert_eq!(full.timings.layer_pages, 512 * 256);
        let c = full.spawn(&ctx, MemBackend::File).unwrap();
        assert_eq!(sh(&c, "cat /root/full"), "full-1");
        assert_eq!(sh(&c, "sha256sum /dev/shm/blob"), sh(&p, "cat /root/blob.sum"));
        if backend == MemBackend::Uffd {
            assert_eq!(sh(&c, "cat /root/marker"), "m6-hooks");
        }

        // The env's next checkpoint is a Diff on top of the Full layer.
        sh(&p, "echo full-2 > /root/full2; sync");
        let d = p.checkpoint(&ctx).expect("Diff after Full");
        assert_eq!(d.depth, 2);
        assert!(d.flat_mem.is_none());
        let c2 = d.spawn(&ctx, MemBackend::Uffd).unwrap();
        assert_eq!(sh(&c2, "cat /root/full /root/full2"), "full-1\nfull-2");
        assert_eq!(sh(&c2, "sha256sum /dev/shm/blob"), sh(&p, "cat /root/blob.sum"));

        for e in [c, c2, p] {
            e.destroy(&ctx).unwrap();
        }
        d.drop_node(&ctx).unwrap();
        full.drop_node(&ctx).unwrap();
    }
    n.drop_node(&ctx).unwrap();
    base.drop_node(&ctx).unwrap();
}
