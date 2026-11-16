//! M4 acceptance (MILESTONES.md): fork-of-fork through the layer chain and
//! the uffd pager; rebase oracle, deep state equivalence, sibling isolation,
//! flattening, GC, pager failure.
//!
//! ```bash
//! sg kvm -c "FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm --test m4_deep -- --nocapture"
//! ```

mod common;
use common::*;
use forkvm_vmm::{Ctx, Env, FlattenPolicy, Flattener, MemBackend, Node, VmConfig};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// The tests share `$FORKVM_DATA/layers` and assert on its contents.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn layer_files(ctx: &Ctx) -> BTreeSet<String> {
    match std::fs::read_dir(ctx.data.join("layers")) {
        Ok(d) => d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect(),
        Err(_) => BTreeSet::new(),
    }
}

fn files_equal(a: &Path, b: &Path) -> bool {
    let (mut fa, mut fb) = (File::open(a).unwrap(), File::open(b).unwrap());
    if fa.metadata().unwrap().len() != fb.metadata().unwrap().len() {
        return false;
    }
    let (mut ba, mut bb) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    loop {
        let n = fa.read(&mut ba).unwrap();
        if n == 0 {
            return true;
        }
        fb.read_exact(&mut bb[..n]).unwrap();
        if ba[..n] != bb[..n] {
            return false;
        }
    }
}

/// Correctness oracle: `Chain::materialize` of a depth-4 diff chain equals
/// `snapshot-editor edit-memory rebase` of each diff, in order, onto a copy
/// of the base. Validates D6 / I1 on the real filesystem (A4).
#[test]
fn m4_materialize_matches_snapshot_editor_rebase() {
    if !kvm_tests_enabled() {
        return;
    }
    let _g = serial();
    let ctx = ctx();
    let mut parent = Env::create(&ctx, &image(), &VmConfig::new(2, 512)).expect("boot");
    let base = parent.checkpoint(&ctx).expect("base checkpoint");
    parent.destroy(&ctx).expect("destroy parent");

    let mut env = base.spawn(&ctx, MemBackend::Uffd).expect("uffd spawn from base");
    let mut diffs: Vec<Node> = Vec::new();
    for level in 1..=4u32 {
        // Distinct memory writes at each level: fresh tmpfs pages, plus an
        // overwrite of part of the previous level's pages.
        sh(&env, &format!("dd if=/dev/urandom of=/dev/shm/level_{level} bs=1M count=6 status=none"));
        if level > 1 {
            sh(
                &env,
                &format!("dd if=/dev/urandom of=/dev/shm/level_{} bs=1M count=2 conv=notrunc status=none", level - 1),
            );
        }
        let node = env.checkpoint(&ctx).expect("diff checkpoint");
        assert!(node.flat_mem.is_none());
        assert_eq!(node.depth as u32, level + 1);
        println!(
            "level {level}: layer of {} pages, {:?} snapshot write",
            node.timings.layer_pages, node.timings.snapshot_write
        );
        assert!(node.timings.layer_pages >= 6 * 256, "layer is smaller than the 6 MiB just written");
        if level == 2 {
            // Continue in a restore of a restore, so the chain crosses a spawn.
            let next = node.spawn(&ctx, MemBackend::Uffd).expect("uffd spawn at level 2");
            std::mem::replace(&mut env, next).destroy(&ctx).expect("destroy");
        }
        diffs.push(node);
    }
    let sums = sh(&env, "sha256sum /dev/shm/level_*");

    let top = diffs.last().unwrap();
    let chain = ctx.store.lock().unwrap().chain(&top.top_layer).expect("chain");
    assert_eq!(chain.depth(), 5);
    // The incrementally built owner table equals one built from scratch.
    assert!(*top.table == chain.owner_table(), "cached owner table differs from a rebuilt one");

    let ours = ctx.data.join("cache/m4_oracle_ours.mem");
    let oracle = ctx.data.join("cache/m4_oracle_rebase.mem");
    chain.materialize(&ours).expect("materialize");
    std::fs::copy(chain.layers()[0].mem_path(), &oracle).expect("copy base");
    for layer in &chain.layers()[1..] {
        let out = Command::new("snapshot-editor")
            .args(["edit-memory", "rebase", "--memory-path"])
            .arg(&oracle)
            .arg("--diff-path")
            .arg(layer.mem_path())
            .output()
            .expect("run snapshot-editor");
        assert!(out.status.success(), "snapshot-editor rebase failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    let equal = files_equal(&ours, &oracle);
    std::fs::remove_file(&ours).unwrap();
    std::fs::remove_file(&oracle).unwrap();
    assert!(equal, "materialised chain differs from the snapshot-editor rebase result");
    drop(chain);

    // And a spawn through the whole chain sees exactly the same tmpfs content.
    let check = top.spawn(&ctx, MemBackend::Uffd).expect("spawn from top");
    assert_eq!(sh(&check, "sha256sum /dev/shm/level_*"), sums);
    check.destroy(&ctx).unwrap();

    env.destroy(&ctx).unwrap();
    for n in diffs {
        n.drop_node(&ctx).unwrap();
    }
    base.drop_node(&ctx).unwrap();
    assert!(ctx.store.lock().unwrap().is_empty());
}

fn set_level(env: &Env, key: &str, value: &str) {
    env.write_file("/root/hold.set", 0o644, format!("{{\"{key}\": \"{value}\"}}").as_bytes()).expect("write hold.set");
    let got = query_hold(env, "USR2");
    assert_eq!(got["levels"][key].as_str(), Some(value));
}

fn assert_levels(env: &Env, expected: &BTreeMap<String, String>, sha: &str) {
    let got = query_hold(env, "USR1");
    assert_eq!(got["sha"].as_str(), Some(sha), "held bytes changed in env {}", env.id);
    for (k, v) in expected {
        assert_eq!(got["levels"][k].as_str(), Some(v.as_str()), "memory: level {k} wrong in env {}", env.id);
        assert_eq!(&sh(env, &format!("cat /root/level_{k}")), v, "disk: level {k} wrong in env {}", env.id);
    }
}

/// Deep state equivalence (d = 1…8), sibling isolation at depth 5,
/// flattening (D5), and GC down to the base layer.
#[test]
fn m4_deep_fork_chain_isolation_flatten_and_gc() {
    if !kvm_tests_enabled() {
        return;
    }
    let _g = serial();
    let ctx = Arc::new(ctx());
    let files_before = layer_files(&ctx);

    let mut env = Env::create(&ctx, &image(), &VmConfig::new(2, 512)).expect("boot");
    start_hold(&env, 16);
    let sha = query_hold(&env, "USR1")["sha"].as_str().unwrap().to_string();
    let mut nodes: Vec<Node> = Vec::new();
    let mut expected: BTreeMap<String, String> = BTreeMap::new();

    for d in 1..=8u32 {
        let value = random_hex(16);
        set_level(&env, &d.to_string(), &value);
        sh(&env, &format!("echo {value} > /root/level_{d}"));
        expected.insert(d.to_string(), value);

        let t = Instant::now();
        let (node, mut kids) = env.fork(&ctx, 2).expect("fork");
        println!(
            "depth {d}: fork(2) {:?}; layer {} pages, snapshot write {:?}, ingest {:?}; child load {:?}, first reply {:?}, backend {}",
            t.elapsed(),
            node.timings.layer_pages,
            node.timings.snapshot_write,
            node.timings.layer_ingest,
            kids[0].timings.snapshot_load,
            kids[0].timings.first_reply,
            if kids[0].session.is_some() { "Uffd" } else { "File" }
        );
        assert_eq!(node.depth as u32, d);
        // D3/D5: only the first fork (Full snapshot) gives File-backed children.
        assert_eq!(kids[0].session.is_some(), d > 1, "unexpected backend at depth {d}");

        if d == 5 {
            // Sibling isolation at depth: two children of the depth-5 node.
            for (i, k) in kids.iter().enumerate() {
                sh(k, &format!("echo sib{i} > /root/sib; echo sib{i} > /dev/shm/sib; sync"));
                set_level(k, "sib", &format!("sib{i}"));
            }
            for (i, k) in kids.iter().enumerate() {
                assert_eq!(sh(k, "cat /root/sib"), format!("sib{i}"), "disk write leaked between siblings");
                assert_eq!(sh(k, "cat /dev/shm/sib"), format!("sib{i}"), "tmpfs write leaked between siblings");
                assert_eq!(query_hold(k, "USR1")["levels"]["sib"].as_str(), Some(format!("sib{i}").as_str()));
            }
            assert_eq!(sh(&env, "ls /root/sib /dev/shm/sib 2>/dev/null | wc -l"), "0", "parent sees a sibling's write");
            assert!(query_hold(&env, "USR1")["levels"]["sib"].is_null());
        }

        // Continue in one child; the other child and the old env go away
        // (their chains must stay intact for the survivor: I5/I6).
        let next = kids.remove(0);
        for k in kids {
            k.destroy(&ctx).expect("destroy sibling");
        }
        std::mem::replace(&mut env, next).destroy(&ctx).expect("destroy parent env");
        assert_levels(&env, &expected, &sha);
        nodes.push(node);
    }
    println!("depth 8 reached: all {} levels present in memory and on disk", expected.len());
    if let Some(s) = &env.session {
        println!("final env pager stats: {:?}", s.stats());
    }
    assert_eq!(ctx.store.lock().unwrap().len(), 8);

    // --- flattening (D5) -------------------------------------------------------
    // Direct: the depth-8 node becomes a base; a File-backed spawn sees everything.
    let mut deep = nodes.pop().unwrap();
    assert!(deep.needs_flatten(&FlattenPolicy { fanout: 2, depth: 16 }), "2 spawns should meet fanout 2");
    assert!(!deep.needs_flatten(&FlattenPolicy::default()));
    let t = Instant::now();
    deep.flatten(&ctx).expect("flatten");
    println!("flatten of the depth-8 node took {:?}", t.elapsed());
    assert_eq!((deep.depth, deep.default_backend()), (1, MemBackend::File));
    let flat_child = deep.spawn(&ctx, MemBackend::File).expect("spawn from flattened node");
    assert!(flat_child.session.is_none());
    assert_levels(&flat_child, &expected, &sha);
    // A fork below the flattened node starts a new, short chain.
    let mut flat_child = flat_child;
    let below = flat_child.checkpoint(&ctx).expect("checkpoint below flattened node");
    assert_eq!(below.depth, 2);
    let below_child = below.spawn(&ctx, MemBackend::Uffd).expect("uffd spawn below flattened node");
    assert_levels(&below_child, &expected, &sha);
    below_child.destroy(&ctx).unwrap();
    flat_child.destroy(&ctx).unwrap();
    below.drop_node(&ctx).unwrap();

    // Background flattener with a depth policy: the depth-7 node qualifies.
    let node7 = Arc::new(RwLock::new(nodes.pop().unwrap()));
    let flattener = Flattener::start(ctx.clone(), FlattenPolicy { fanout: 100, depth: 4 }).expect("flattener");
    assert!(flattener.maybe_submit(&node7));
    flattener.shutdown();
    let node7 = Arc::try_unwrap(node7).ok().expect("flattener released the node").into_inner().unwrap();
    assert_eq!((node7.depth, node7.default_backend()), (1, MemBackend::File));
    let mut expected7 = expected.clone();
    expected7.remove("8");
    let c7 = node7.spawn(&ctx, MemBackend::File).expect("spawn from background-flattened node");
    assert_levels(&c7, &expected7, &sha);
    assert_eq!(sh(&c7, "ls /root/level_8 2>/dev/null | wc -l"), "0");
    c7.destroy(&ctx).unwrap();

    // The surviving env was spawned from the depth-8 node *before* it was
    // flattened; its session still serves the old chain (I6).
    assert_levels(&env, &expected, &sha);

    // --- GC: destroy all envs, drop all nodes except the base --------------------
    env.destroy(&ctx).expect("destroy last env");
    deep.drop_node(&ctx).unwrap();
    node7.drop_node(&ctx).unwrap();
    let base = nodes.remove(0);
    for n in nodes {
        n.drop_node(&ctx).unwrap();
    }
    let base_files: BTreeSet<String> =
        ["mem", "fvl"].iter().map(|ext| format!("{}.{ext}", forkvm_pager::layer::id_hex(&base.top_layer))).collect();
    let now: BTreeSet<String> = layer_files(&ctx).difference(&files_before).cloned().collect();
    assert_eq!(now, base_files, "layers/ must contain only the base layer files");
    assert_eq!(ctx.store.lock().unwrap().len(), 1);
    base.drop_node(&ctx).unwrap();
    assert_eq!(layer_files(&ctx), files_before);
}

/// Pager failure: a session that ends as failed kills its Firecracker
/// process, so no VM is left hanging on a fault nobody will serve.
#[test]
fn m4_pager_failure_kills_firecracker() {
    if !kvm_tests_enabled() {
        return;
    }
    let _g = serial();
    let ctx = ctx();
    let mut parent = Env::create(&ctx, &image(), &VmConfig::new(2, 512)).expect("boot");
    let base = parent.checkpoint(&ctx).expect("checkpoint");
    let mut child = base.spawn(&ctx, MemBackend::Uffd).expect("uffd spawn");
    sh(&child, "true");
    assert!(!child.has_exited());

    let err = child.session.take().expect("uffd env has a session").abort();
    println!("session ended with: {err}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !child.has_exited() {
        assert!(
            Instant::now() < deadline,
            "Firecracker (pid {}) still running after its pager session failed",
            child.pid
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // The parent is unaffected.
    sh(&parent, "true");

    child.destroy(&ctx).unwrap();
    parent.destroy(&ctx).unwrap();
    base.drop_node(&ctx).unwrap();
    assert!(ctx.store.lock().unwrap().is_empty());
}
