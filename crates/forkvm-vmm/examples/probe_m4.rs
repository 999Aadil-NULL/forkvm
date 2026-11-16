//! Experiments for HANDOFF "To verify by experiment" A3, A4, A9 (start of M4).
//!
//! ```bash
//! sg kvm -c "cargo run -p forkvm-vmm --example probe_m4"
//! ```

use forkvm_vmm::{Ctx, Env, MemBackend, VmConfig};
use std::process::Command;
use std::time::Instant;

fn sh(env: &Env, cmd: &str) -> String {
    let r = env.exec(&["sh", "-c", cmd], 120_000).expect("exec");
    assert_eq!(r.code, Some(0), "{cmd}: {}", String::from_utf8_lossy(&r.stderr));
    String::from_utf8_lossy(&r.stdout).trim().to_string()
}

fn main() {
    let ctx = Ctx::from_env().unwrap();
    let mut parent = Env::create(&ctx, "base", &VmConfig::new(2, 512)).unwrap();
    let base = parent.checkpoint(&ctx).unwrap();
    let mem_pages = 512u64 * 256;

    // --- A9: faults during a Uffd-backed load ---------------------------------
    let t = Instant::now();
    let mut c1 = base.spawn(&ctx, MemBackend::Uffd).unwrap();
    let st = c1.session.as_ref().unwrap().stats();
    println!(
        "A9: Uffd spawn took {:?} ({:?}); right after the first agent reply: {} faults, {} pages installed of {} ({:.2}%), {} zero pages",
        t.elapsed(),
        c1.timings,
        st.faults,
        st.pages_installed,
        mem_pages,
        100.0 * st.pages_installed as f64 / mem_pages as f64,
        st.zero_pages
    );
    sh(&c1, "true");
    std::thread::sleep(std::time::Duration::from_secs(2));
    let st = c1.session.as_ref().unwrap().stats();
    println!("    after 2 s idle + one exec: {} faults, {} pages installed", st.faults, st.pages_installed);

    // --- A3: what a Diff of a Uffd-restored VM contains ------------------------
    // Known write pattern: 32 MiB of random bytes into tmpfs = 8192 fresh pages.
    sh(&c1, "dd if=/dev/urandom of=/dev/shm/blob bs=1M count=32 status=none");
    let installed_before = c1.session.as_ref().unwrap().stats().pages_installed;
    let n1 = c1.checkpoint(&ctx).unwrap();
    let (layer, base_layer) = {
        let store = ctx.store.lock().unwrap();
        (store.get(&n1.top_layer).unwrap(), store.get(&base.top_layer).unwrap())
    };
    let same_as_base = layer.present_iter().filter(|&p| layer.page(p) == base_layer.page(p)).count();
    println!(
        "A3: diff layer has {} present pages ({} MiB); the pager had installed {} pages; {} present pages are byte-identical to the base",
        layer.present_pages(),
        layer.present_pages() / 256,
        installed_before,
        same_as_base
    );
    println!("    checkpoint timings: {:?}", n1.timings);

    // --- A4: materialised chain vs snapshot-editor rebase ----------------------
    let chain = ctx.store.lock().unwrap().chain(&n1.top_layer).unwrap();
    let ours = ctx.data.join("cache/probe_m4_ours.mem");
    let oracle = ctx.data.join("cache/probe_m4_oracle.mem");
    chain.materialize(&ours).unwrap();
    std::fs::copy(base_layer.mem_path(), &oracle).unwrap();
    let out = Command::new("snapshot-editor")
        .args(["edit-memory", "rebase", "--memory-path"])
        .arg(&oracle)
        .arg("--diff-path")
        .arg(layer.mem_path())
        .output()
        .unwrap();
    assert!(out.status.success(), "snapshot-editor: {}", String::from_utf8_lossy(&out.stderr));
    let same = Command::new("cmp").arg(&ours).arg(&oracle).status().unwrap().success();
    println!("A4: Chain::materialize == snapshot-editor rebase output: {same}");
    let _ = std::fs::remove_file(&ours);
    let _ = std::fs::remove_file(&oracle);

    // A grandchild through the 2-layer chain must see the blob.
    let sum_parent = sh(&c1, "sha256sum /dev/shm/blob | cut -d' ' -f1");
    let c2 = n1.spawn(&ctx, MemBackend::Uffd).unwrap();
    let sum_child = sh(&c2, "sha256sum /dev/shm/blob | cut -d' ' -f1");
    println!("depth-2 spawn sees the 32 MiB tmpfs blob intact: {}", sum_parent == sum_child);
    println!("    c2 pager stats: {:?}", c2.session.as_ref().unwrap().stats());

    // --- A3 control: same idle workload, File vs Uffd backend -------------------
    for backend in [MemBackend::File, MemBackend::Uffd] {
        let mut e = base.spawn(&ctx, backend).unwrap();
        sh(&e, "cat /proc/meminfo /proc/cpuinfo > /dev/null; ls -R /usr/lib > /dev/null");
        std::thread::sleep(std::time::Duration::from_secs(2));
        let stats = e.session.as_ref().map(|s| s.stats());
        let n = e.checkpoint(&ctx).unwrap();
        let l = ctx.store.lock().unwrap().get(&n.top_layer).unwrap();
        let b = ctx.store.lock().unwrap().get(&base.top_layer).unwrap();
        let same = l.present_iter().filter(|&p| l.page(p) == b.page(p)).count();
        println!(
            "A3 control {backend:?}: diff has {} pages, {} byte-identical to base ({:.0}%); pager: {:?}",
            l.present_pages(),
            same,
            100.0 * same as f64 / l.present_pages().max(1) as f64,
            stats.map(|s| (s.faults, s.pages_installed))
        );
        drop((l, b));
        e.destroy(&ctx).unwrap();
        n.drop_node(&ctx).unwrap();
    }

    c2.destroy(&ctx).unwrap();
    c1.destroy(&ctx).unwrap();
    parent.destroy(&ctx).unwrap();
    drop((layer, base_layer, chain));
    n1.drop_node(&ctx).unwrap();
    base.drop_node(&ctx).unwrap();
    println!("store empty after teardown: {}", ctx.store.lock().unwrap().is_empty());
}
