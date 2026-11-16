//! M3 acceptance (MILESTONES.md): 8-way fork of a 512 MiB guest at depth 1;
//! isolation, identity, memory sharing, disk sharing, latency breakdown.
//!
//! ```bash
//! FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm --test m3_fork -- --nocapture
//! ```

mod common;
use common::*;
use forkvm_proto::Reply;
use forkvm_vmm::{Env, MemBackend, VmConfig};
use std::collections::HashSet;
use std::process::Command;
use std::time::{Duration, Instant};

const N: usize = 8;
const MEM_MIB: u64 = 512;

/// Exclusive (unshared) bytes of a file on the btrfs data filesystem.
fn exclusive_bytes(path: &std::path::Path) -> u64 {
    assert!(Command::new("sync").arg(path).status().expect("sync").success());
    let out =
        Command::new("btrfs").args(["filesystem", "du", "--raw"]).arg(path).output().expect("btrfs filesystem du");
    assert!(out.status.success(), "btrfs du failed: {}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8_lossy(&out.stdout);
    let row = text.lines().nth(1).unwrap_or_else(|| panic!("unexpected btrfs du output: {text}"));
    row.split_whitespace()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("unexpected btrfs du row: {row}"))
}

#[test]
fn m3_eight_way_fork() {
    if !kvm_tests_enabled() {
        return;
    }
    let mut ctx = ctx();
    let mut parent = Env::create(&ctx, &image(), &VmConfig::new(2, MEM_MIB as u32)).expect("boot");
    let parent_boot_id = sh(&parent, "cat /proc/sys/kernel/random/boot_id");
    start_counter(&parent);

    // --- fork ------------------------------------------------------------------
    let t = Instant::now();
    let (node, children) = parent.fork(&ctx, N).expect("fork");
    let fork_latency = t.elapsed();
    assert_eq!(children.len(), N);

    // Every child answers Ping.
    for c in &children {
        match c.ping().expect("child ping") {
            Reply::Pong { env_id, .. } => assert_eq!(env_id.as_deref(), Some(c.id.as_str())),
            other => panic!("unexpected {other:?}"),
        }
    }

    // --- latency breakdown (SPEC §4); printed, no threshold (M6 measures) -------
    let tm = node.timings;
    println!("fork(n={N}, {MEM_MIB} MiB, Full snapshot + File backend): {fork_latency:?} to all children answering");
    println!(
        "  checkpoint: pause {:?}, snapshot write {:?}, disk reflink {:?}, layer ingest {:?}, resume {:?} (parent stall {:?}), parent PostFork {:?}, bytes written {}",
        tm.pause, tm.snapshot_write, tm.disk_reflink, tm.layer_ingest, tm.resume, tm.parent_stall, tm.parent_post_fork, tm.bytes_written
    );
    for c in &children {
        println!(
            "  child {}: process start {:?}, snapshot load {:?}, first reply {:?}",
            c.id, c.timings.process_start, c.timings.snapshot_load, c.timings.first_reply
        );
    }

    // --- isolation ---------------------------------------------------------------
    for c in &children {
        sh(c, &format!("echo {0} > /root/who; echo {0} > /dev/shm/who; sync", c.id));
    }
    for c in &children {
        assert_eq!(sh(c, "cat /root/who"), c.id, "disk write leaked between children");
        assert_eq!(sh(c, "cat /dev/shm/who"), c.id, "tmpfs write leaked between children");
        assert_counter_advances(c);
    }
    assert_eq!(sh(&parent, "ls /root/who /dev/shm/who 2>/dev/null | wc -l"), "0", "parent sees a child's write");
    assert_counter_advances(&parent);

    // --- identity ----------------------------------------------------------------
    let env_ids: HashSet<String> = children.iter().map(|c| sh(c, "cat /run/forkvm/env_id")).collect();
    assert_eq!(env_ids.len(), N, "env ids are not unique: {env_ids:?}");
    let randoms: HashSet<String> =
        children.iter().map(|c| sh(c, "head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \\n'")).collect();
    assert_eq!(randoms.len(), N, "/dev/urandom output repeated across children");
    // Documented, not fixed: clones are the same kernel instance.
    for c in &children {
        assert_eq!(sh(c, "cat /proc/sys/kernel/random/boot_id"), parent_boot_id);
    }

    // --- memory sharing: sum of children PSS after idle < 0.5 * N * guest memory ---
    std::thread::sleep(Duration::from_secs(3));
    let pss: Vec<u64> = children.iter().map(|c| pss_kb(c.pid)).collect();
    let total_kb: u64 = pss.iter().sum();
    let limit_kb = N as u64 * MEM_MIB * 1024 / 2;
    println!("children PSS (kB): {pss:?}; sum {} MiB, limit {} MiB", total_kb / 1024, limit_kb / 1024);
    assert!(total_kb < limit_kb, "children use {total_kb} kB PSS, limit {limit_kb} kB");

    // --- disk sharing: exclusive usage per child < 16 MiB after boot-idle ----------
    let excl: Vec<u64> = children.iter().map(|c| exclusive_bytes(&c.dir.join("rootfs.ext4"))).collect();
    println!("children exclusive disk bytes: {excl:?}");
    for (c, e) in children.iter().zip(&excl) {
        assert!(*e < 16 << 20, "child {} has {e} exclusive disk bytes", c.id);
    }

    // --- A5: is the guest RNG reseeded by the restore itself (VMGenID)? -----------
    // Two more clones *without* the host's PostFork entropy. Observation only:
    // the acceptance criterion above is what the design guarantees.
    ctx.post_fork_on_spawn = false;
    let raw: Vec<Env> = (0..2).map(|_| node.spawn(&ctx, MemBackend::File).expect("raw spawn")).collect();
    let r: Vec<String> = raw.iter().map(|c| sh(c, "head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \\n'")).collect();
    println!(
        "A5: urandom of two clones before PostFork {}",
        if r[0] != r[1] { "DIFFERS (consistent with a VMGenID reseed)" } else { "IS IDENTICAL (no reseed observed)" }
    );
    println!("A5: env_id file before PostFork: {:?}", sh(&raw[0], "cat /run/forkvm/env_id 2>&1 || true"));
    ctx.post_fork_on_spawn = true;

    // --- teardown ----------------------------------------------------------------
    let pids: Vec<u32> = children.iter().chain(&raw).map(|c| c.pid).collect();
    for c in children.into_iter().chain(raw) {
        c.destroy(&ctx).expect("destroy child");
    }
    parent.destroy(&ctx).expect("destroy parent");
    let layer_mem = ctx.layer_mem_path(&node.top_layer);
    node.drop_node(&ctx).expect("drop node");
    assert!(!layer_mem.exists());
    assert!(ctx.store.lock().unwrap().is_empty());
    for pid in pids {
        assert!(!forkvm_vmm::util::pid_alive(pid));
    }
}
