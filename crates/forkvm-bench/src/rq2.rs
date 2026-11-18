//! `rq2-depth` (SPEC §2 RQ2, §4): fork cost and fault service versus chain
//! depth, for the five schemes, pinned per chain (ADR-008):
//!
//! | scheme | checkpoint | child memory |
//! |---|---|---|
//! | `s-full` | Full at every level (`SnapshotMode::AlwaysFull`) | File |
//! | `s-rebase` | Diff, then `snapshot-editor edit-memory rebase` onto a full copy of the parent's flat file | File (rebased file) |
//! | `s-walk` | Diff | Uffd, `Resolver::Walk` |
//! | `s-table` | Diff | Uffd, `Resolver::Table` |
//! | `s-table-pf` | Diff | Uffd, Table, prefetching a trace recorded by a donor spawn of the same node (ADR-006) |
//!
//! One chain: a parent spawned (File) from the fixed Full base node; at each
//! level d = 1..=D it dirties 16 MiB, is forked into one child (checkpoint +
//! scheme-specific spawn), the child runs a first exec, and becomes the
//! parent of level d + 1. Chains of all schemes are interleaved round-robin.
//! After the timed part of each level, the new layer's pages that are
//! byte-identical to what the parent chain resolves are counted (ADR-005).

use crate::harness::{self, bench_ctx, ms, Csv, HostState, Opts};
use forkvm_vmm::{CheckpointTimings, Ctx, Env, MemBackend, Node, Resolver, SnapshotMode, SpawnOptions, VmConfig};
use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

const SCHEMES: &[&str] = &["s-full", "s-rebase", "s-walk", "s-table", "s-table-pf"];
const DIRTY_PER_LEVEL_MIB: u32 = 16;
/// The child's first exec (SPEC §4 time-to-first-exec after fork).
const FIRST_EXEC: &str = "python3 -c 'import json, email; print(len(json.dumps(list(range(1000)))))'";

const HEADER: &[&str] = &[
    "scheme",
    "rep",
    "warmup",
    "depth",
    "fork_ms",
    "checkpoint_total_ms",
    "parent_stall_ms",
    "rebase_ms",
    "spawn_ms",
    "first_exec_ms",
    "bytes_written",
    "layer_pages",
    "identical_pages",
    "faults",
    "pages_installed",
    "prefetched_pages",
    "fault_mean_us",
    "fault_p50_le_us",
    "fault_p99_le_us",
    "mem_available_kib",
    "dirty_kib",
    "writeback_kib",
    "load1",
    "status",
    "error",
];

/// Metric columns between `depth` and `status`.
const METRICS: usize = 19;
/// Abort the run after this many failed levels in a row; single failures
/// become `status=error` rows and only end their own chain.
const MAX_CONSECUTIVE_ERRORS: u32 = 10;

fn allocated(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).map(|m| m.blocks() * 512).unwrap_or(0)
}

/// S-rebase: full copy of the parent's flat file (no reflink: the scheme's
/// cost is that copy), then merge the new diff into it with the official
/// tool. The result becomes the node's flat file (in its node dir, so
/// `drop_node` removes it).
fn rebase(ctx: &Ctx, parent_flat: &Path, node: &mut Node) -> io::Result<u64> {
    let out = node.dir(ctx).join("rebased.mem");
    let st = Command::new("cp").arg("--reflink=never").arg(parent_flat).arg(&out).status()?;
    if !st.success() {
        return Err(io::Error::other(format!("cp {} failed", parent_flat.display())));
    }
    let diff = ctx.layer_mem_path(&node.top_layer);
    let o = Command::new("snapshot-editor")
        .args(["edit-memory", "rebase", "--memory-path"])
        .arg(&out)
        .arg("--diff-path")
        .arg(&diff)
        .output()?;
    if !o.status.success() {
        return Err(io::Error::other(format!("snapshot-editor rebase: {}", String::from_utf8_lossy(&o.stderr))));
    }
    let bytes = allocated(&out);
    node.flat_mem = Some(out);
    Ok(bytes)
}

/// Pages of `node`'s (diff) top layer whose content equals what the chain
/// below it resolves (ADR-005). 0 for a Full layer.
fn identical_pages(ctx: &Ctx, node: &Node) -> io::Result<u64> {
    let store = ctx.store.lock().map_err(|_| io::Error::other("store poisoned"))?;
    let Some(layer) = store.get(&node.top_layer) else { return Ok(0) };
    let Some(parent) = layer.parent() else { return Ok(0) };
    let chain = store.chain(&parent)?;
    drop(store);
    let table = chain.owner_table();
    Ok(layer.present_iter().filter(|&p| layer.page(p) == chain.layers()[table.owner(p) as usize].page(p)).count()
        as u64)
}

struct Level {
    child: Env,
    node: Node,
    row: Vec<String>,
}

fn level(ctx: &mut Ctx, scheme: &str, parent: &mut Env, parent_flat: Option<&Path>) -> io::Result<Level> {
    harness::dirty(parent, DIRTY_PER_LEVEL_MIB)?;
    std::thread::sleep(Duration::from_millis(200));
    let h = HostState::now();
    ctx.snapshot_mode = if scheme == "s-full" { SnapshotMode::AlwaysFull } else { SnapshotMode::Auto };
    let t_fork = Instant::now();
    let node = parent.checkpoint(ctx);
    ctx.snapshot_mode = SnapshotMode::Auto;
    let mut node = node?;
    match level_rest(ctx, scheme, &mut node, parent_flat, t_fork, h) {
        Ok((child, row)) => Ok(Level { child, node, row }),
        Err(e) => {
            // Do not leak this level's node (or its rebased file).
            let _ = node.drop_node(ctx);
            Err(e)
        }
    }
}

/// Everything of a level after its checkpoint. On error, whatever it
/// spawned is destroyed; the caller drops the node.
fn level_rest(
    ctx: &Ctx,
    scheme: &str,
    node: &mut Node,
    parent_flat: Option<&Path>,
    t_fork: Instant,
    h: HostState,
) -> io::Result<(Env, Vec<String>)> {
    let tm: CheckpointTimings = node.timings;
    let mut extra_bytes = 0;
    let mut rebase_t = Duration::ZERO;
    if scheme == "s-rebase" {
        let t = Instant::now();
        let flat = parent_flat.ok_or_else(|| io::Error::other("s-rebase needs the parent's flat file"))?;
        extra_bytes = rebase(ctx, flat, node)?;
        rebase_t = t.elapsed();
    }
    let fork_until_spawn = t_fork.elapsed();
    let (backend, opts) = match scheme {
        "s-full" | "s-rebase" => (MemBackend::File, SpawnOptions::default()),
        "s-walk" => (MemBackend::Uffd, SpawnOptions { resolver: Some(Resolver::Walk), ..Default::default() }),
        "s-table" => {
            (MemBackend::Uffd, SpawnOptions { resolver: Some(Resolver::Table), prefetch: false, ..Default::default() })
        }
        "s-table-pf" => {
            // Donor (not timed): records the first-touch order of the same
            // first exec, stored on the node for the measured spawn.
            let donor =
                node.spawn_with(ctx, MemBackend::Uffd, &SpawnOptions { record_trace: true, ..Default::default() })?;
            let r = harness::sh(&donor, FIRST_EXEC, 120_000);
            let trace = donor.take_fault_trace();
            donor.destroy(ctx)?;
            r?;
            if let Some(t) = trace {
                node.set_fault_trace(ctx, t)?;
            }
            (MemBackend::Uffd, SpawnOptions { resolver: Some(Resolver::Table), prefetch: true, ..Default::default() })
        }
        other => return Err(io::Error::other(format!("unknown scheme {other}; known: {SCHEMES:?}"))),
    };
    let t = Instant::now();
    let child = node.spawn_with(ctx, backend, &opts)?;
    let spawn_t = t.elapsed();
    let fork_t = fork_until_spawn + spawn_t;
    let t = Instant::now();
    let measured = harness::sh(&child, FIRST_EXEC, 120_000).and_then(|_| {
        let first_exec = t.elapsed();
        Ok((first_exec, identical_pages(ctx, node)?))
    });
    let (first_exec, identical) = match measured {
        Ok(v) => v,
        Err(e) => {
            let _ = child.destroy(ctx);
            return Err(e);
        }
    };
    let st = child.session.as_ref().map(|s| s.stats()).unwrap_or_default();
    let q = |x: f64| st.fault_quantile_us(x).map(|v| v.to_string()).unwrap_or_default();
    let mean_us =
        if st.faults > 0 { format!("{:.1}", st.fault_ns as f64 / st.faults as f64 / 1000.0) } else { String::new() };
    let row = vec![
        ms(fork_t),
        ms(tm.checkpoint_total),
        ms(tm.parent_stall),
        ms(rebase_t),
        ms(spawn_t),
        ms(first_exec),
        (tm.bytes_written + extra_bytes).to_string(),
        tm.layer_pages.to_string(),
        identical.to_string(),
        st.faults.to_string(),
        st.pages_installed.to_string(),
        st.prefetched_pages.to_string(),
        mean_us,
        q(0.5),
        q(0.99),
        h.mem_available_kib.to_string(),
        h.dirty_kib.to_string(),
        h.writeback_kib.to_string(),
        format!("{:.2}", h.load1),
    ];
    Ok((child, row))
}

/// Write a `status=error` row for (scheme, rep, depth) and count it; fails
/// once `MAX_CONSECUTIVE_ERRORS` levels in a row have failed.
fn record_error(
    csv: &mut Csv,
    s: &str,
    rep: usize,
    warm: &str,
    d: u16,
    e: &io::Error,
    errs: &mut u32,
) -> io::Result<()> {
    eprintln!("rq2-depth: {s} rep {rep} depth {d} failed: {e}");
    let mut row = vec![s.to_string(), rep.to_string(), warm.to_string(), d.to_string()];
    row.resize(4 + METRICS, String::new());
    row.extend(["error".into(), e.to_string().replace([',', '\n', '"'], " ").chars().take(300).collect()]);
    csv.row(&row)?;
    *errs += 1;
    if *errs >= MAX_CONSECUTIVE_ERRORS {
        return Err(io::Error::other(format!("{MAX_CONSECUTIVE_ERRORS} levels failed in a row; last: {e}")));
    }
    Ok(())
}

/// State of one scheme's chain between levels.
struct ChainState {
    env: Env,
    /// Node the env was spawned from (kept until the next level is spawned).
    node: Option<Node>,
}

pub fn run(opts: &Opts) -> io::Result<()> {
    let depth: u16 = if opts.quick { 4 } else { 32 };
    let reps = if !opts.reps_given && !opts.quick { 30 } else { opts.reps.min(if opts.quick { 2 } else { opts.reps }) };
    let warmup = if opts.quick { 1 } else { opts.warmup };
    let schemes: Vec<String> = opts.variants.clone().unwrap_or_else(|| SCHEMES.iter().map(|s| s.to_string()).collect());
    let mut ctx = bench_ctx(opts)?;
    let config = VmConfig::new(2, 512);
    let (csv_path, meta_path) = harness::out_paths(opts, "rq2-depth");
    let meta = harness::metadata(
        &ctx,
        opts,
        serde_json::json!({"subcommand": "rq2-depth", "schemes": schemes, "depth": depth,
            "measured_chains": reps, "warmup_chains": warmup, "guest": {"vcpus": 2, "mem_mib": 512},
            "dirty_per_level_mib": DIRTY_PER_LEVEL_MIB, "first_exec": FIRST_EXEC,
            "fork_ms": "checkpoint (+ rebase for s-rebase) + spawn of one child; the s-table-pf donor spawn is setup, not timed",
            "fault quantiles": "log2-bucket upper bounds in µs (pager Stats::fault_hist), child session only, after the first exec",
            "identical_pages": "present pages of the new layer byte-identical to the parent chain's resolution (ADR-005), counted after timing"}),
    );
    fs::create_dir_all(meta_path.parent().unwrap_or(&opts.out))?;
    fs::write(&meta_path, serde_json::to_vec_pretty(&meta).map_err(io::Error::other)?)?;
    let mut csv = Csv::create(csv_path, HEADER)?;
    eprintln!(
        "rq2-depth: {} scheme(s) x {} chain(s) x depth {depth} -> {}",
        schemes.len(),
        warmup + reps,
        csv.path.display()
    );
    let base = harness::base_node(&ctx, &opts.image, &config)?;
    harness::arm_test_injection(&ctx);
    let t0 = Instant::now();
    let mut errors_in_a_row = 0u32;
    let r = (|| {
        for rep in 0..warmup + reps {
            let warm = u8::from(rep < warmup).to_string();
            let error_row = |s: &str, d: u16, e: &io::Error, csv: &mut Csv, errs: &mut u32| {
                record_error(csv, s, rep, &warm, d, e, errs)
            };
            // One chain per scheme, levels interleaved across schemes. A chain
            // that fails is recorded and dropped for the rest of this rep.
            let mut chains: Vec<Option<ChainState>> = Vec::new();
            for s in &schemes {
                match base.spawn(&ctx, MemBackend::File) {
                    Ok(env) => chains.push(Some(ChainState { env, node: None })),
                    Err(e) => {
                        error_row(s, 0, &e, &mut csv, &mut errors_in_a_row)?;
                        chains.push(None);
                    }
                }
            }
            for d in 1..=depth {
                for (i, s) in schemes.iter().enumerate() {
                    let Some(st) = chains[i].as_mut() else { continue };
                    let parent_flat = match &st.node {
                        Some(n) => n.flat_mem.clone(),
                        None => base.flat_mem.clone(),
                    };
                    match level(&mut ctx, s, &mut st.env, parent_flat.as_deref()) {
                        Ok(lv) => {
                            errors_in_a_row = 0;
                            let mut row = vec![s.clone(), rep.to_string(), warm.clone(), d.to_string()];
                            row.extend(lv.row);
                            row.extend(["ok".into(), String::new()]);
                            csv.row(&row)?;
                            // The child continues the chain; the old parent and
                            // its spawn node go (layers stay while needed).
                            let old_env = std::mem::replace(&mut st.env, lv.child);
                            let old_node = st.node.replace(lv.node);
                            let cleanup = old_env.destroy(&ctx).and_then(|()| match old_node {
                                Some(n) => n.drop_node(&ctx),
                                None => Ok(()),
                            });
                            if let Err(e) = cleanup {
                                // The level itself was measured; record the
                                // teardown failure, keep the chain going.
                                error_row(
                                    s,
                                    d,
                                    &io::Error::new(e.kind(), format!("teardown after level: {e}")),
                                    &mut csv,
                                    &mut errors_in_a_row,
                                )?;
                            }
                        }
                        Err(e) => {
                            error_row(s, d, &e, &mut csv, &mut errors_in_a_row)?;
                            if let Some(st) = chains[i].take() {
                                let _ = st.env.destroy(&ctx);
                                if let Some(n) = st.node {
                                    let _ = n.drop_node(&ctx);
                                }
                            }
                        }
                    }
                }
            }
            for st in chains.into_iter().flatten() {
                let _ = st.env.destroy(&ctx);
                if let Some(n) = st.node {
                    let _ = n.drop_node(&ctx);
                }
            }
            eprintln!("rq2-depth: chain {}/{} done ({:.0} s)", rep + 1, warmup + reps, t0.elapsed().as_secs_f64());
        }
        Ok::<_, io::Error>(())
    })();
    ctx.snapshot_mode = SnapshotMode::Auto;
    base.drop_node(&ctx)?;
    r
}
