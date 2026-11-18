//! Diagnosis for the rq2-depth abort of 2026-11-17 (HANDOFF task 10b):
//! `forkvm-pager: session failed (No such process); killing pid …` followed
//! by `Env::destroy` returning ESRCH.
//!
//! Builds a Diff chain of depth `--depth` (default 22), then repeatedly
//! spawns a Uffd env from its top node (optionally with prefetch of a
//! recorded trace), runs a first exec, and destroys the env at once — the
//! s-table-pf donor's life cycle. Before each destroy it records whether the
//! Firecracker process was still alive (a teardown race needs it alive; an
//! unexpected death shows as "exited before destroy").
//!
//! ```bash
//! sg kvm -c "cargo run --release -p forkvm-vmm --example probe_teardown -- --rounds 300 [--busy]"
//! ```
//! `--busy`: before each destroy, a guest job keeps allocating fresh memory, so
//! page faults are in flight when Firecracker is killed.
//! ```text
//! ```

use forkvm_vmm::{Ctx, Env, MemBackend, SpawnOptions, VmConfig};
use std::time::{Duration, Instant};

const FIRST_EXEC: &str = "python3 -c 'import json, email; print(len(json.dumps(list(range(1000)))))'";

fn arg(name: &str, default: usize) -> usize {
    let a: Vec<String> = std::env::args().collect();
    a.iter().position(|x| x == name).and_then(|i| a.get(i + 1)?.parse().ok()).unwrap_or(default)
}

fn dirty(env: &Env, mib: u64) {
    let helper =
        "import mmap,sys\nn=int(sys.argv[1])\nm=mmap.mmap(-1,n)\nfor i in range(0,n,4096):\n    m[i]=1\nm.close()";
    let r = env.exec(&["python3", "-c", helper, &(mib << 20).to_string()], 120_000).expect("dirty");
    assert_eq!(r.code, Some(0));
}

fn main() {
    let rounds = arg("--rounds", 300);
    let depth = arg("--depth", 22);
    let busy = std::env::args().any(|a| a == "--busy");
    let ctx = Ctx::from_env().expect("ctx");
    let mut cold = Env::create(&ctx, "base", &VmConfig::new(2, 512)).expect("boot");
    let base = cold.checkpoint(&ctx).expect("base");
    cold.destroy(&ctx).expect("destroy cold");

    // Chain of `depth` levels, like rq2-depth's Uffd schemes.
    let mut nodes = vec![];
    let mut env = base.spawn(&ctx, MemBackend::File).expect("spawn");
    for _ in 1..depth {
        dirty(&env, 16);
        let n = env.checkpoint(&ctx).expect("checkpoint");
        let next = n.spawn(&ctx, MemBackend::Uffd).expect("spawn level");
        env.destroy(&ctx).expect("destroy level");
        env = next;
        nodes.push(n);
    }
    dirty(&env, 16);
    let mut top = env.checkpoint(&ctx).expect("top");
    env.destroy(&ctx).expect("destroy last");
    println!("probe_teardown: chain depth {} (top node {}), {rounds} rounds", top.depth, top.id);

    // A trace for the prefetch rounds (recorded once, as the s-table-pf donor does).
    let donor = top
        .spawn_with(&ctx, MemBackend::Uffd, &SpawnOptions { record_trace: true, ..Default::default() })
        .expect("donor");
    donor.exec(&["sh", "-c", FIRST_EXEC], 60_000).expect("donor exec");
    let trace = donor.take_fault_trace().expect("trace");
    donor.destroy(&ctx).expect("donor destroy");
    top.set_fault_trace(&ctx, trace).expect("set trace");

    let (mut failed, mut exited_before, mut failed_alive) = (0, 0, 0);
    let t0 = Instant::now();
    for round in 0..rounds {
        // Alternate: record-trace donor without prefetch / prefetching spawn.
        let opts = if round % 2 == 0 {
            SpawnOptions { record_trace: true, prefetch: false, ..Default::default() }
        } else {
            SpawnOptions::default()
        };
        let mut e = match top.spawn_with(&ctx, MemBackend::Uffd, &opts) {
            Ok(e) => e,
            Err(err) => {
                println!("round {round}: SPAWN FAILED: {err}");
                failed += 1;
                continue;
            }
        };
        let _ = e.exec(&["sh", "-c", FIRST_EXEC], 60_000);
        if busy {
            // Keep the guest faulting on pages the pager has not installed yet.
            let _ = e.exec(
                &["sh", "-c", "nohup sh -c 'while :; do python3 -c \"x=bytearray(96<<20)\"; done' >/dev/null 2>&1 &"],
                10_000,
            );
            std::thread::sleep(Duration::from_millis(150));
        }
        let pid = e.pid;
        let alive = !e.has_exited();
        if !alive {
            exited_before += 1;
            println!(
                "round {round}: firecracker pid {pid} had EXITED before destroy; fc.log tail:\n{}",
                e.log_tail(15)
            );
        }
        match e.destroy(&ctx) {
            Ok(()) => {}
            Err(err) => {
                failed += 1;
                if alive {
                    failed_alive += 1;
                }
                println!(
                    "round {round}: destroy of env (pid {pid}, alive before destroy: {alive}) returned: {err} [{:?}]",
                    err.raw_os_error()
                );
            }
        }
        if round % 50 == 49 {
            println!("  {} rounds, {:.0} s", round + 1, t0.elapsed().as_secs_f64());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    println!(
        "=== summary: {rounds} rounds; destroy/spawn failures {failed} (of which Firecracker was alive when destroy began: {failed_alive}); Firecracker exited before destroy: {exited_before}"
    );
    top.drop_node(&ctx).unwrap();
    for n in nodes.into_iter().rev() {
        n.drop_node(&ctx).unwrap();
    }
    base.drop_node(&ctx).unwrap();
}
