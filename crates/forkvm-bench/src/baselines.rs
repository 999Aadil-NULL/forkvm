//! `baselines` (SPEC §2 RQ1 baselines): time from "start" to "a command can
//! run inside", for
//! - `fc-cold-boot`: Firecracker cold boot to the agent's first Ping;
//! - `fc-naive-full-copy`: Full snapshot restore with a full copy of the
//!   memory file per clone (`cp --reflink=never`, then File load) — the
//!   naive clone;
//! - `forkvm-file`: spawn from the Full base node, File backend, shared page
//!   cache (the clone half of a depth-1 fork; rq1-latency has the fork);
//! - `forkvm-uffd-deep`: spawn from a depth-8 Diff chain, Uffd backend;
//! - `docker`, `docker-criu`: `scripts/baselines/{docker.sh, criu.sh}`; rows
//!   say `not_runnable` with the scripts' reason when they cannot run (A11),
//!   they are never dropped.
//!
//! Spawn-type baselines end at the agent's PostFork reply, the same point as
//! SPEC §4's fork latency.

use crate::harness::{self, bench_ctx, Csv, HostState, Opts};
use forkvm_vmm::{Ctx, Env, MemBackend, Node, VmConfig};
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicU32;
use std::time::{Duration, Instant};

const HEADER: &[&str] =
    &["baseline", "rep", "warmup", "status", "latency_ms", "detail", "mem_available_kib", "dirty_kib", "load1"];
const DEEP: u16 = 8;

fn script(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/baselines").join(name)
}

/// Run a baseline script: `Ok(Ok(ms))` or `Ok(Err(reason))` for not runnable.
fn run_script(name: &str) -> io::Result<Result<f64, String>> {
    let out = Command::new("bash").arg(script(name)).output()?;
    let line = String::from_utf8_lossy(&out.stdout).lines().last().unwrap_or("").to_string();
    Ok(match line.split_once(' ') {
        Some(("ok", v)) => v.trim().parse::<f64>().map_err(|e| format!("bad output {line:?}: {e}")),
        Some(("not_runnable", why)) => Err(why.trim().to_string()),
        _ => Err(format!("script failed: {line:?} {}", String::from_utf8_lossy(&out.stderr).trim())),
    })
}

fn clean(s: &str) -> String {
    s.replace([',', '\n', '"'], " ").chars().take(240).collect()
}

/// A Diff chain of `depth` layers on `base` (each level dirties 4 MiB).
fn deep_node(ctx: &Ctx, base: &Node, depth: u16) -> io::Result<(Vec<Node>, Env)> {
    let mut env = base.spawn(ctx, MemBackend::File)?;
    let mut nodes = vec![];
    for _ in 1..depth {
        harness::dirty(&env, 4)?;
        let n = env.checkpoint(ctx)?;
        let next = n.spawn(ctx, MemBackend::Uffd)?;
        env.destroy(ctx)?;
        env = next;
        nodes.push(n);
    }
    Ok((nodes, env))
}

fn naive_copy(ctx: &Ctx, base: &Node) -> io::Result<Duration> {
    let flat = base.flat_mem.clone().ok_or_else(|| io::Error::other("base node has no flat file"))?;
    let copy = ctx.data.join("layers").join(format!("naive-{}.mem", forkvm_vmm::util::new_id()?));
    let t = Instant::now();
    let st = Command::new("cp").arg("--reflink=never").arg(&flat).arg(&copy).status()?;
    if !st.success() {
        return Err(io::Error::other("cp failed"));
    }
    // A view of the base node whose flat file is the private copy.
    let view = Node {
        id: base.id.clone(),
        top_layer: base.top_layer,
        table: base.table.clone(),
        flat_mem: Some(copy.clone()),
        parent: None,
        config: base.config.clone(),
        fault_trace: None,
        depth: base.depth,
        timings: Default::default(),
        spawns: AtomicU32::new(0),
    };
    let env = view.spawn(ctx, MemBackend::File);
    let took = t.elapsed();
    let r = env.and_then(|e| e.destroy(ctx));
    let _ = fs::remove_file(&copy);
    r.map(|_| took)
}

pub fn run(opts: &Opts) -> io::Result<()> {
    let reps = if !opts.reps_given && !opts.quick { 30 } else { opts.reps };
    let warmup = if opts.quick { 1 } else { opts.warmup };
    let config = VmConfig::new(2, 512);
    let ctx = bench_ctx(opts)?;
    let (csv_path, meta_path) = harness::out_paths(opts, "baselines");
    let meta = harness::metadata(
        &ctx,
        opts,
        serde_json::json!({"subcommand": "baselines", "measured_reps": reps, "warmup": warmup,
            "guest": {"vcpus": 2, "mem_mib": 512}, "deep_depth": DEEP,
            "end_point": "agent PostFork reply (Firecracker) / `docker exec true` returns (Docker)",
            "docker_image": "ubuntu:24.04 (scripts/baselines/docker.sh)"}),
    );
    fs::create_dir_all(meta_path.parent().unwrap_or(&opts.out))?;
    fs::write(&meta_path, serde_json::to_vec_pretty(&meta).map_err(io::Error::other)?)?;
    let mut csv = Csv::create(csv_path, HEADER)?;
    eprintln!("baselines: {} + {} repetitions -> {}", warmup, reps, csv.path.display());
    let base = harness::base_node(&ctx, &opts.image, &config)?;
    let (deep_nodes, deep_env) = deep_node(&ctx, &base, DEEP)?;
    let mut deep_env = deep_env;
    let deep = deep_env.checkpoint(&ctx)?;
    deep_env.destroy(&ctx)?;
    let mut not_runnable: Vec<&str> = vec![];
    let r = (|| {
        for rep in 0..warmup + reps {
            let warm = u8::from(rep < warmup).to_string();
            let row = |b: &str, res: Result<f64, String>, h: HostState, csv: &mut Csv| {
                // A not-runnable row is never a warm-up: it is recorded once and
                // must survive the warm-up filter of the summaries.
                let (status, lat, detail, w) = match res {
                    Ok(v) => ("ok".to_string(), format!("{v:.3}"), String::new(), warm.clone()),
                    Err(why) => ("not_runnable".to_string(), String::new(), clean(&why), "0".to_string()),
                };
                csv.row(&[
                    b.into(),
                    rep.to_string(),
                    w,
                    status,
                    lat,
                    detail,
                    h.mem_available_kib.to_string(),
                    h.dirty_kib.to_string(),
                    format!("{:.2}", h.load1),
                ])
            };
            let h = HostState::now();
            let t = Instant::now();
            let e = Env::create(&ctx, &opts.image, &config)?;
            let took = t.elapsed();
            e.destroy(&ctx)?;
            row("fc-cold-boot", Ok(took.as_secs_f64() * 1e3), h, &mut csv)?;

            let h = HostState::now();
            let took = naive_copy(&ctx, &base)?;
            row("fc-naive-full-copy", Ok(took.as_secs_f64() * 1e3), h, &mut csv)?;

            for (name, node, backend) in
                [("forkvm-file", &base, MemBackend::File), ("forkvm-uffd-deep", &deep, MemBackend::Uffd)]
            {
                let h = HostState::now();
                let t = Instant::now();
                let e = node.spawn(&ctx, backend)?;
                let took = t.elapsed();
                e.destroy(&ctx)?;
                row(name, Ok(took.as_secs_f64() * 1e3), h, &mut csv)?;
            }

            for (name, file) in [("docker", "docker.sh"), ("docker-criu", "criu.sh")] {
                if not_runnable.contains(&name) {
                    continue;
                }
                let h = HostState::now();
                let res = run_script(file)?;
                if res.is_err() {
                    // Recorded once; the reason does not change between repetitions.
                    not_runnable.push(name);
                }
                row(name, res, h, &mut csv)?;
            }
            eprintln!("baselines: repetition {}/{}", rep + 1, warmup + reps);
        }
        Ok::<_, io::Error>(())
    })();
    deep.drop_node(&ctx)?;
    for n in deep_nodes.into_iter().rev() {
        n.drop_node(&ctx)?;
    }
    base.drop_node(&ctx)?;
    r
}
