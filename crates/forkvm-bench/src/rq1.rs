//! RQ1 (SPEC §2, §4): fork latency, per-clone memory, clone density.
//!
//! Schemes (ADR-008, pinned per repetition):
//! - `diff-uffd`: the default fork: Diff checkpoint, children served through
//!   the layer chain (Uffd) — "ForkVM deep fork" in SPEC's RQ1 baselines;
//! - `full-file`: `SnapshotMode::AlwaysFull`, children File-backed from the
//!   node's flat file (shared page cache) — "ForkVM depth-1 fork (File)".
//!
//! Every repetition starts from a fresh parent spawned (File) from the fixed
//! Full base node of its guest size (one cold boot per size and run). Cells
//! that cannot fit this host are written as `status=capped` rows (never
//! dropped), and the cap rule is in the metadata.

use crate::harness::{self, bench_ctx, ms, Csv, HostState, Opts};
use forkvm_vmm::{Ctx, Env, MemBackend, Node, SnapshotMode, SpawnTimings, VmConfig};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::time::{Duration, Instant};

const SCHEMES: &[&str] = &["diff-uffd", "full-file"];
/// Assumed resident cost of one clone for the cap rule (MiB): RSS of idle
/// clones was 62–74 MiB (HANDOFF X6) plus headroom for Uffd private copies.
const EST_CLONE_MIB: u64 = 128;
/// Fraction of `MemAvailable` (at start) the clones of one cell may use.
const BUDGET_FRACTION: f64 = 0.6;
/// The "workload" of rq1-memory: interpreter + stdlib imports + compute.
/// SPEC's "run test suite" workload needs the M7 task images; until then
/// this stands in for it and is labelled `python` in the CSV.
const WORKLOAD: &str = "python3 -c 'import json, email, http.client, sqlite3, decimal, unittest; print(sum(len(json.dumps(list(range(i)))) for i in range(400)))'";

fn apply_scheme(ctx: &mut Ctx, scheme: &str) -> io::Result<()> {
    ctx.snapshot_mode = match scheme {
        "diff-uffd" => SnapshotMode::Auto,
        "full-file" => SnapshotMode::AlwaysFull,
        other => return Err(io::Error::other(format!("unknown scheme {other}; known: {SCHEMES:?}"))),
    };
    Ok(())
}

fn schemes(opts: &Opts) -> Vec<String> {
    opts.variants.clone().unwrap_or_else(|| SCHEMES.iter().map(|s| s.to_string()).collect())
}

/// Base node per guest size (MiB).
fn bases(ctx: &Ctx, opts: &Opts, mems: &[u32]) -> io::Result<BTreeMap<u32, Node>> {
    let mut out = BTreeMap::new();
    for &m in mems {
        eprintln!("rq1: cold boot of a {m} MiB base node");
        out.insert(m, harness::base_node(ctx, &opts.image, &VmConfig::new(2, m))?);
    }
    Ok(out)
}

fn drop_bases(ctx: &Ctx, bases: BTreeMap<u32, Node>) -> io::Result<()> {
    for (_, n) in bases {
        n.drop_node(ctx)?;
    }
    Ok(())
}

fn start(opts: &Opts, name: &str, header: &[&str], params: serde_json::Value) -> io::Result<(Ctx, Csv, u64)> {
    let ctx = bench_ctx(opts)?;
    let budget_kib = (harness::mem_available_kib() as f64 * BUDGET_FRACTION) as u64;
    let (csv_path, meta_path) = harness::out_paths(opts, name);
    let mut params = params;
    params["cap_rule"] = serde_json::json!(format!(
        "a cell is capped (status=capped, no measurement) when (clones + 1) x {EST_CLONE_MIB} MiB exceeds {BUDGET_FRACTION} x MemAvailable at start = {} MiB",
        budget_kib / 1024
    ));
    params["reps"] = opts.reps.into();
    params["warmup"] = opts.warmup.into();
    let meta = harness::metadata(&ctx, opts, params);
    fs::create_dir_all(meta_path.parent().unwrap_or(&opts.out))?;
    fs::write(&meta_path, serde_json::to_vec_pretty(&meta).map_err(io::Error::other)?)?;
    let csv = Csv::create(csv_path, header)?;
    eprintln!("{name}: writing {}", csv.path.display());
    Ok((ctx, csv, budget_kib))
}

fn fits(clones: u64, budget_kib: u64) -> bool {
    (clones + 1) * EST_CLONE_MIB * 1024 <= budget_kib
}

// ---- rq1-latency --------------------------------------------------------------

const LAT_HEADER: &[&str] = &[
    "scheme",
    "mem_mib",
    "fanout",
    "dirty_mib",
    "rep",
    "warmup",
    "status",
    "fork_ms",
    "pause_ms",
    "snapshot_write_ms",
    "disk_reflink_ms",
    "layer_ingest_ms",
    "resume_ms",
    "parent_stall_ms",
    "checkpoint_total_ms",
    "spawn_process_start_max_ms",
    "spawn_snapshot_load_max_ms",
    "spawn_first_reply_max_ms",
    "spawn_total_mean_ms",
    "spawn_total_max_ms",
    "layer_pages",
    "bytes_written",
    "mem_available_kib",
    "dirty_kib",
    "writeback_kib",
    "load1",
    "via",
    "error",
];

/// Columns between `status` and the host-state columns.
const LAT_METRICS: usize = 15;
/// Stop the run after this many failed cells in a row (something is broken
/// for good, e.g. the orchestrator died); single failures are recorded as
/// `status=error` rows and the run continues.
const MAX_CONSECUTIVE_ERRORS: u32 = 10;

/// `--max-live-envs` for the bench's orchestrator: the largest http fan-out
/// that passes the cap rule, plus the parent env, and never below the
/// orchestrator's default (16).
fn orch_live_limit(fanouts: &[usize], budget_kib: u64) -> usize {
    let max_n = fanouts.iter().copied().filter(|&n| fits(n as u64, budget_kib)).max().unwrap_or(1);
    (max_n + 1).max(16)
}

/// The `via=http` series (ARCHITECTURE §10): the same fork through a real
/// orchestrator (`POST /envs/{id}/fork`, default policy = Diff + Uffd) for
/// one guest size. Its breakdown columns stay empty (the API does not
/// return them); `fork_ms` is the request's round trip.
const HTTP_MEM_MIB: u32 = 512;

fn http_fork_once(o: &crate::http_orch::OrchProc, image: &str, n: usize, dirty_mib: u32) -> io::Result<Duration> {
    let env = o.request("POST", "/envs", Some(&serde_json::json!({"image": image})))?["env"]
        .as_str()
        .ok_or_else(|| io::Error::other("POST /envs: no env id"))?
        .to_string();
    let r = http_fork_env(o, &env, n, dirty_mib);
    if r.is_err() {
        // The parent survives a refused fork; do not leak it into later cells.
        let _ = o.request("DELETE", &format!("/envs/{env}"), None);
    }
    r
}

fn http_fork_env(o: &crate::http_orch::OrchProc, env: &str, n: usize, dirty_mib: u32) -> io::Result<Duration> {
    if dirty_mib > 0 {
        let argv = serde_json::json!(["python3", "-c", harness::DIRTY_HELPER, ((dirty_mib as u64) << 20).to_string()]);
        let r = o.request("POST", &format!("/envs/{env}/exec"), Some(&serde_json::json!({"argv": argv})))?;
        if r["code"].as_i64() != Some(0) {
            return Err(io::Error::other(format!("dirty helper over HTTP failed: {r}")));
        }
    }
    std::thread::sleep(Duration::from_millis(200));
    let t = Instant::now();
    let r =
        o.request("POST", &format!("/envs/{env}/fork"), Some(&serde_json::json!({"n": n, "keep_parent": false})))?;
    let took = t.elapsed();
    for c in r["envs"].as_array().into_iter().flatten() {
        if let Some(id) = c.as_str() {
            o.request("DELETE", &format!("/envs/{id}"), None)?;
        }
    }
    if let Some(node) = r["node"].as_str() {
        o.request("DELETE", &format!("/nodes/{node}"), None)?;
    }
    Ok(took)
}

fn spawn_total(t: &SpawnTimings) -> Duration {
    t.process_start + t.snapshot_load + t.first_reply
}

/// One fork: fresh parent, dirty, settle, `Env::fork(n)` (returns when all
/// n children answered PostFork, SPEC §4 "fork latency"), clean up.
fn fork_once(ctx: &Ctx, base: &Node, n: usize, dirty_mib: u32) -> io::Result<(Duration, Node, Vec<SpawnTimings>)> {
    let mut parent = base.spawn(ctx, MemBackend::File)?;
    let r = (|| {
        harness::dirty(&parent, dirty_mib)?;
        std::thread::sleep(Duration::from_millis(200));
        let t = Instant::now();
        let (node, kids) = parent.fork(ctx, n)?;
        let took = t.elapsed();
        let timings: Vec<SpawnTimings> = kids.iter().map(|k| k.timings).collect();
        for k in kids {
            k.destroy(ctx)?;
        }
        Ok::<_, io::Error>((took, node, timings))
    })();
    let destroyed = parent.destroy(ctx);
    let (took, node, timings) = r?;
    destroyed?;
    Ok((took, node, timings))
}

pub fn latency(opts: &Opts) -> io::Result<()> {
    let mems: Vec<u32> = if opts.quick { vec![512] } else { vec![256, 512, 1024, 2048] };
    let fanouts: Vec<usize> = if opts.quick { vec![1, 4] } else { vec![1, 4, 8, 16, 32, 64] };
    // The quick http series includes a fan-out above the orchestrator's
    // default live-env limit (16), so a too-low --max-live-envs shows up in
    // the acceptance run.
    let http_fanouts: Vec<usize> = if opts.quick { vec![1, 4, 20] } else { fanouts.clone() };
    let dirties = opts.dirty.clone().unwrap_or_else(|| if opts.quick { vec![0] } else { vec![0, 64] });
    let mut schemes = schemes(opts);
    if opts.variants.is_none() {
        schemes.push("http".into());
    }
    let mut opts_reps = opts.reps;
    if !opts.reps_given && !opts.quick {
        opts_reps = 30;
    }
    let params = serde_json::json!({"subcommand": "rq1-latency", "schemes": schemes, "mem_mib": mems,
        "fanout": fanouts, "http_fanout": http_fanouts, "dirty_mib": dirties, "measured_reps": opts_reps, "dirty_helper": harness::DIRTY_HELPER,
        "metric": "Env::fork call -> all children answered PostFork (SPEC §4 fork latency)",
        "via_http": format!("scheme http = POST /envs/{{id}}/fork round trip on a forkvm-orch process (own data root, --sync-interval-s 0, default policy), guest {HTTP_MEM_MIB} MiB only")});
    let (mut ctx, mut csv, budget_kib) = start(opts, "rq1-latency", LAT_HEADER, params)?;
    let bases = bases(&ctx, opts, &mems)?;
    harness::arm_test_injection(&ctx);
    let http = if schemes.iter().any(|s| s == "http") {
        let images = ctx.data.join("images").canonicalize()?;
        let limit = orch_live_limit(&http_fanouts, budget_kib);
        eprintln!("rq1-latency: forkvm-orch for the http series with --max-live-envs {limit}");
        Some(crate::http_orch::OrchProc::start(&ctx.data, &images, HTTP_MEM_MIB, limit)?)
    } else {
        None
    };
    let mut cells = vec![];
    for s in &schemes {
        for &m in &mems {
            if s == "http" && m != HTTP_MEM_MIB {
                continue;
            }
            for &n in if s == "http" { &http_fanouts } else { &fanouts } {
                for &d in &dirties {
                    cells.push((s.clone(), m, n, d));
                }
            }
        }
    }
    let total = opts.warmup + opts_reps;
    let t0 = Instant::now();
    let mut errors_in_a_row = 0u32;
    let r = (|| {
        for rep in 0..total {
            for (s, m, n, d) in &cells {
                let base_row = vec![s.clone(), m.to_string(), n.to_string(), d.to_string(), rep.to_string()];
                let warm = u8::from(rep < opts.warmup).to_string();
                if !fits(*n as u64, budget_kib) {
                    if rep == 0 {
                        let mut row = base_row.clone();
                        row.extend([warm, "capped".into()]);
                        row.resize(LAT_HEADER.len(), String::new());
                        csv.row(&row)?;
                    }
                    continue;
                }
                let h = HostState::now();
                let measured: io::Result<Vec<String>> = if s == "http" {
                    match http.as_ref() {
                        Some(o) => http_fork_once(o, &opts.image, *n, *d).map(|took| vec![ms(took)]),
                        None => Err(io::Error::other("no orchestrator")),
                    }
                } else {
                    apply_scheme(&mut ctx, s).and_then(|()| {
                        let (took, node, ts) = fork_once(&ctx, &bases[m], *n, *d)?;
                        let t = node.timings;
                        node.drop_node(&ctx)?;
                        let maxd = |f: &dyn Fn(&SpawnTimings) -> Duration| ts.iter().map(f).max().unwrap_or_default();
                        let mean_total = ts.iter().map(spawn_total).sum::<Duration>() / ts.len().max(1) as u32;
                        Ok(vec![
                            ms(took),
                            ms(t.pause),
                            ms(t.snapshot_write),
                            ms(t.disk_reflink),
                            ms(t.layer_ingest),
                            ms(t.resume),
                            ms(t.parent_stall),
                            ms(t.checkpoint_total),
                            ms(maxd(&|x| x.process_start)),
                            ms(maxd(&|x| x.snapshot_load)),
                            ms(maxd(&|x| x.first_reply)),
                            ms(mean_total),
                            ms(maxd(&spawn_total)),
                            t.layer_pages.to_string(),
                            t.bytes_written.to_string(),
                        ])
                    })
                };
                let (status, mut metrics, error) = match measured {
                    Ok(m) => {
                        errors_in_a_row = 0;
                        ("ok", m, String::new())
                    }
                    Err(e) => {
                        errors_in_a_row += 1;
                        eprintln!("rq1-latency: cell {s}/{m} MiB/n={n}/dirty {d} rep {rep} failed: {e}");
                        if errors_in_a_row >= MAX_CONSECUTIVE_ERRORS {
                            return Err(io::Error::other(format!(
                                "{MAX_CONSECUTIVE_ERRORS} cells failed in a row; last: {e}"
                            )));
                        }
                        ("error", vec![], e.to_string().replace([',', '\n', '"'], " ").chars().take(300).collect())
                    }
                };
                metrics.resize(LAT_METRICS, String::new());
                let mut row = base_row;
                row.extend([warm, status.to_string()]);
                row.extend(metrics);
                row.extend([
                    h.mem_available_kib.to_string(),
                    h.dirty_kib.to_string(),
                    h.writeback_kib.to_string(),
                    format!("{:.2}", h.load1),
                    if s == "http" { "http".into() } else { "inproc".into() },
                    error,
                ]);
                debug_assert_eq!(row.len(), LAT_HEADER.len());
                csv.row(&row)?;
            }
            eprintln!("rq1-latency: repetition {}/{total} ({:.0} s)", rep + 1, t0.elapsed().as_secs_f64());
        }
        Ok::<_, io::Error>(())
    })();
    ctx.snapshot_mode = SnapshotMode::Auto;
    if let Some(o) = http {
        o.stop()?;
    }
    drop_bases(&ctx, bases)?;
    r
}

// ---- rq1-memory ---------------------------------------------------------------

const MEM_HEADER: &[&str] = &[
    "scheme",
    "mem_mib",
    "workload",
    "clones",
    "rep",
    "warmup",
    "status",
    "child",
    "pss_kib",
    "rss_kib",
    "private_dirty_kib",
    "shared_clean_kib",
    "bench_rss_kib",
    "bench_rss_per_clone_kib",
];

fn self_rss_kib() -> u64 {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
        })
        .unwrap_or(0)
}

pub fn memory(opts: &Opts) -> io::Result<()> {
    let mem: u32 = 512;
    let clones: usize = if opts.quick { 4 } else { 8 };
    let workloads = ["idle", "python"];
    let schemes = schemes(opts);
    let reps = if !opts.reps_given && !opts.quick { 30 } else { opts.reps };
    let params = serde_json::json!({"subcommand": "rq1-memory", "schemes": schemes, "mem_mib": mem,
        "clones": clones, "workloads": {"idle": "1 s after the fork", "python": WORKLOAD}, "measured_reps": reps,
        "pss": "Pss of each Firecracker process from /proc/<pid>/smaps_rollup after the workload + 1 s",
        "bench_rss": "VmRSS of the bench process (holds the pager sessions and layer mmaps; SPEC §4 'pager RSS'), divided by clones"});
    let (mut ctx, mut csv, budget_kib) = start(opts, "rq1-memory", MEM_HEADER, params)?;
    let bases = bases(&ctx, opts, &[mem])?;
    let total = opts.warmup + reps;
    let r = (|| {
        for rep in 0..total {
            for s in &schemes {
                for w in workloads {
                    let row0 = vec![s.clone(), mem.to_string(), w.to_string(), clones.to_string(), rep.to_string()];
                    let warm = u8::from(rep < opts.warmup).to_string();
                    if !fits(clones as u64, budget_kib) {
                        if rep == 0 {
                            let mut row = row0.clone();
                            row.extend([warm, "capped".into()]);
                            row.resize(MEM_HEADER.len(), String::new());
                            csv.row(&row)?;
                        }
                        continue;
                    }
                    apply_scheme(&mut ctx, s)?;
                    let mut parent = bases[&mem].spawn(&ctx, MemBackend::File)?;
                    let forked = parent.fork(&ctx, clones);
                    parent.destroy(&ctx)?;
                    let (node, kids) = forked?;
                    let measured = (|| {
                        if w == "python" {
                            for k in &kids {
                                harness::sh(k, WORKLOAD, 120_000)?;
                            }
                        }
                        std::thread::sleep(Duration::from_secs(1));
                        let bench_rss = self_rss_kib();
                        for (i, k) in kids.iter().enumerate() {
                            let mut row = row0.clone();
                            row.extend([
                                warm.clone(),
                                "ok".into(),
                                i.to_string(),
                                harness::smaps_kib(k.pid, "Pss:").to_string(),
                                harness::smaps_kib(k.pid, "Rss:").to_string(),
                                harness::smaps_kib(k.pid, "Private_Dirty:").to_string(),
                                harness::smaps_kib(k.pid, "Shared_Clean:").to_string(),
                                bench_rss.to_string(),
                                (bench_rss / clones as u64).to_string(),
                            ]);
                            csv.row(&row)?;
                        }
                        Ok::<_, io::Error>(())
                    })();
                    for k in kids {
                        k.destroy(&ctx)?;
                    }
                    node.drop_node(&ctx)?;
                    measured?;
                }
            }
            eprintln!("rq1-memory: repetition {}/{total}", rep + 1);
        }
        Ok::<_, io::Error>(())
    })();
    ctx.snapshot_mode = SnapshotMode::Auto;
    drop_bases(&ctx, bases)?;
    r
}

// ---- rq1-density --------------------------------------------------------------

const DENSITY_HEADER: &[&str] = &[
    "scheme",
    "mem_mib",
    "budget_mib",
    "rep",
    "warmup",
    "clones",
    "total_pss_kib",
    "bench_rss_kib",
    "stop_reason",
    "mem_available_end_kib",
];

/// Spawn idle clones of one node, one at a time, until their summed PSS
/// (+ the bench process's RSS growth, which holds the Uffd pager) exceeds
/// the budget, or `MAX_CLONES`, or the host's free memory falls below the
/// reserve. Reports how many fit.
const MAX_CLONES: usize = 64;
const RESERVE_KIB: u64 = 1 << 20;

pub fn density(opts: &Opts) -> io::Result<()> {
    let mem: u32 = 512;
    let budget_mib: u64 = if opts.quick { 512 } else { 2048 };
    let schemes = schemes(opts);
    let reps = if !opts.reps_given && !opts.quick { 5 } else { opts.reps.min(if opts.quick { 2 } else { opts.reps }) };
    let params = serde_json::json!({"subcommand": "rq1-density", "schemes": schemes, "mem_mib": mem,
        "budget_mib": budget_mib, "max_clones": MAX_CLONES, "reserve_kib": RESERVE_KIB, "measured_reps": reps,
        "rule": "spawn idle clones (500 ms settle each) until sum(PSS) + bench RSS growth > budget, MAX_CLONES, or MemAvailable < reserve"});
    let (mut ctx, mut csv, _) = start(opts, "rq1-density", DENSITY_HEADER, params)?;
    let bases = bases(&ctx, opts, &[mem])?;
    let warmup = opts.warmup.min(1);
    let r = (|| {
        for rep in 0..warmup + reps {
            for s in &schemes {
                apply_scheme(&mut ctx, s)?;
                let mut parent = bases[&mem].spawn(&ctx, MemBackend::File)?;
                let node = parent.checkpoint(&ctx);
                parent.destroy(&ctx)?;
                let node = node?;
                let backend = node.default_backend();
                let rss0 = self_rss_kib();
                let mut kids: Vec<Env> = vec![];
                let reason = loop {
                    if kids.len() >= MAX_CLONES {
                        break "max_clones";
                    }
                    if harness::mem_available_kib() < RESERVE_KIB {
                        break "host_reserve";
                    }
                    match node.spawn(&ctx, backend) {
                        Ok(k) => kids.push(k),
                        Err(e) => {
                            eprintln!("rq1-density: spawn failed: {e}");
                            break "spawn_failed";
                        }
                    }
                    std::thread::sleep(Duration::from_millis(500));
                    let p: u64 = kids.iter().map(|k| harness::smaps_kib(k.pid, "Pss:")).sum();
                    let b = self_rss_kib().saturating_sub(rss0);
                    if p + b > budget_mib * 1024 {
                        // The last clone does not fit.
                        if let Some(k) = kids.pop() {
                            k.destroy(&ctx)?;
                        }
                        break "budget";
                    }
                };
                let pss: u64 = kids.iter().map(|k| harness::smaps_kib(k.pid, "Pss:")).sum();
                let bench = self_rss_kib().saturating_sub(rss0);
                let free_end = harness::mem_available_kib();
                let n = kids.len();
                for k in kids {
                    k.destroy(&ctx)?;
                }
                node.drop_node(&ctx)?;
                csv.row(&[
                    s.clone(),
                    mem.to_string(),
                    budget_mib.to_string(),
                    rep.to_string(),
                    u8::from(rep < warmup).to_string(),
                    n.to_string(),
                    pss.to_string(),
                    bench.to_string(),
                    reason.to_string(),
                    free_end.to_string(),
                ])?;
                eprintln!("rq1-density: {s} rep {rep}: {n} clones ({reason})");
            }
        }
        Ok::<_, io::Error>(())
    })();
    ctx.snapshot_mode = SnapshotMode::Auto;
    drop_bases(&ctx, bases)?;
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The overnight run of 2026-11-17 failed with HTTP 429 because the
    /// bench's orchestrator kept its default limit of 16 live envs while the
    /// http series forked 16 children (+ the parent).
    #[test]
    fn orchestrator_live_limit_covers_parent_and_largest_uncapped_fanout() {
        let big = 1 << 40;
        assert_eq!(orch_live_limit(&[1, 4, 20], big), 21);
        assert_eq!(orch_live_limit(&[1, 4, 8, 16, 32, 64], big), 65);
        assert_eq!(orch_live_limit(&[1, 4], big), 16, "never below the orchestrator default");
        // Capped fan-outs are never requested, so they do not raise the limit:
        // with room for 17 clones + parent, 16 is the largest uncapped one.
        let budget = 18 * EST_CLONE_MIB * 1024;
        assert!(fits(16, budget) && !fits(32, budget));
        assert_eq!(orch_live_limit(&[1, 4, 8, 16, 32, 64], budget), 17);
    }
}
