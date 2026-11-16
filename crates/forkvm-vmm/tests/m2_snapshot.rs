//! M2 acceptance (MILESTONES.md): Full checkpoint of a cold-booted env, one
//! File-backed spawn; state equivalence, clock, paths, parent keeps working.
//!
//! ```bash
//! FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm --test m2_snapshot -- --nocapture
//! ```

mod common;
use common::*;
use forkvm_vmm::{Env, MemBackend, VmConfig};
use std::time::{Duration, Instant};

#[test]
fn m2_checkpoint_and_file_backed_spawn() {
    if !kvm_tests_enabled() {
        return;
    }
    let ctx = ctx();
    let mut parent = Env::create(&ctx, &image(), &VmConfig::new(2, 512)).expect("boot");

    // --- state before the checkpoint ---------------------------------------
    let marker = random_hex(32);
    sh(&parent, &format!("echo {marker} > /root/marker"));
    start_counter(&parent);
    start_hold(&parent, 64);
    let sha_before = query_hold(&parent, "USR1")["sha"].as_str().expect("sha").to_string();
    sh(&parent, "rm -f /root/hold.out");
    let counter_at_snapshot = counter(&parent);

    // --- checkpoint (Full, D3) ----------------------------------------------
    let t = Instant::now();
    let node = parent.checkpoint(&ctx).expect("checkpoint");
    println!("checkpoint took {:?}: {:?}", t.elapsed(), node.timings);
    assert!(node.flat_mem.is_some(), "a Full snapshot must give a flat memory file");
    assert_eq!(node.depth, 1);
    assert_eq!(parent.chain_top, Some(node.top_layer));
    assert!(node.dir(&ctx).join("vmstate").is_file() && node.dir(&ctx).join("rootfs.ext4").is_file());
    assert!(node.dir(&ctx).join("node.json").is_file());

    // --- parent continues to work -------------------------------------------
    assert_eq!(sh(&parent, "cat /root/marker"), marker);
    assert_counter_advances(&parent);
    // Diverge the parent after the snapshot; the child must not see this.
    sh(&parent, "echo parent-only > /root/after_snapshot; echo parent-only > /dev/shm/after_snapshot");

    // Let wall time pass so an unfixed guest clock would be visibly behind.
    std::thread::sleep(Duration::from_secs(3));

    // --- spawn (File backend) -----------------------------------------------
    let t = Instant::now();
    let child = node.spawn(&ctx, MemBackend::File).expect("spawn");
    println!("spawn took {:?}: {:?}", t.elapsed(), child.timings);

    // Clock: within 1 s of the host after PostFork.
    let guest: f64 = sh(&child, "date +%s.%N").parse().unwrap();
    let skew = guest - host_now();
    println!("child clock skew after PostFork: {skew:+.3} s");
    assert!(skew.abs() < 1.0, "child clock skew {skew}");

    // State equivalence: disk, tmpfs, running shell loop, process memory.
    assert_eq!(sh(&child, "cat /root/marker"), marker, "marker differs in child");
    let c = assert_counter_advances(&child);
    assert!(c >= counter_at_snapshot, "child counter {c} is behind the snapshot value {counter_at_snapshot}");
    let sha_child = query_hold(&child, "USR1")["sha"].as_str().expect("sha").to_string();
    assert_eq!(sha_child, sha_before, "64 MiB held by the guest Python process changed across the fork");
    assert_eq!(sh(&child, "cat /run/forkvm/env_id"), child.id);
    assert_eq!(
        sh(&child, "ls /root/after_snapshot /dev/shm/after_snapshot 2>/dev/null | wc -l"),
        "0",
        "child sees parent's later writes"
    );

    // Paths (D2 / A1): the child's Firecracker opened its own disk.
    let files = open_data_files(&ctx, child.pid);
    println!("child open files: {files:?}");
    assert!(files.contains(&format!("envs/{}/rootfs.ext4", child.id)), "{files:?}");
    assert!(
        !files.iter().any(|f| f.starts_with(&format!("envs/{}/", parent.id))),
        "child holds a parent file: {files:?}"
    );

    // Parent is still alive and independent.
    assert_counter_advances(&parent);
    assert_eq!(query_hold(&parent, "USR1")["sha"].as_str(), Some(sha_before.as_str()));
    assert_eq!(sh(&parent, "ls /root/hold.out | wc -l"), "1");

    // --- teardown: everything is reclaimed -----------------------------------
    let layer_mem = ctx.layer_mem_path(&node.top_layer);
    let node_dir = node.dir(&ctx);
    assert!(layer_mem.is_file());
    child.destroy(&ctx).expect("destroy child");
    parent.destroy(&ctx).expect("destroy parent");
    assert!(layer_mem.is_file(), "the node still pins its layer");
    node.drop_node(&ctx).expect("drop node");
    assert!(!layer_mem.exists() && !node_dir.exists(), "layer or node dir left behind");
    assert!(ctx.store.lock().unwrap().is_empty());
}
