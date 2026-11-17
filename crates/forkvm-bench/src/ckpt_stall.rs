//! `ckpt-stall` (M6 task 2): parent stall and checkpoint latency of one
//! Diff checkpoint, per parent backend × dirty size × variant.
//!
//! One repetition: spawn a fresh env from the fixed base node (same depth
//! and starting state every time) → the spawn returns after the agent
//! answered PostFork → dirty helper writes `dirty_mib` MiB into guest tmpfs
//! → settle 200 ms → `Env::checkpoint` → row → destroy env, drop node.
//! Per cell `--warmup` repetitions are flagged `warmup=1` (kept in the CSV,
//! never summarised), then `--reps` measured ones. Cells are interleaved
//! round-robin. No row is ever removed.

use crate::harness::{self, bench_ctx, ms, Csv, HostState, Opts};
use forkvm_pager::ExtentScanner;
use forkvm_vmm::{CheckpointOrder, Ctx, Env, MemBackend, Node, VmConfig};
use std::fs;
use std::io;
use std::time::{Duration, Instant};

const SETTLE: Duration = Duration::from_millis(200);

/// Guest dirty helper: write one byte into every page of `argv[1]` bytes of
/// fresh anonymous memory, then exit. The pages are dirty in the guest's
/// physical memory (and so in the next Diff) whether or not the process lives
/// on. tmpfs is not used because it is capped at half the guest RAM.
const DIRTY_HELPER: &str =
    "import mmap,sys\nn=int(sys.argv[1])\nm=mmap.mmap(-1,n)\nfor i in range(0,n,4096):\n    m[i]=1\nm.close()";

/// Variants compared by this subcommand; each maps to `Ctx` settings.
/// `ingest-in-pause` is the pre-ADR-004 pause window (the task-2 baseline
/// `current`), `resume-first` is ARCHITECTURE §3.2 as amended by ADR-004
/// with the SEEK scanner, `fiemap` is `resume-first` with the FIEMAP scanner
/// (M6 task 4). `--verify-scan` runs the other scanner too on every ingest.
pub const VARIANTS: &[&str] = &["ingest-in-pause", "resume-first", "fiemap"];
const DEFAULT_VARIANTS: &[&str] = &["ingest-in-pause", "resume-first"];

fn apply_variant(ctx: &mut Ctx, v: &str) -> io::Result<()> {
    let (order, scanner) = match v {
        "ingest-in-pause" => (CheckpointOrder::IngestInPause, ExtentScanner::Seek),
        "resume-first" => (CheckpointOrder::ResumeFirst, ExtentScanner::Seek),
        "fiemap" => (CheckpointOrder::ResumeFirst, ExtentScanner::Fiemap),
        other => return Err(io::Error::other(format!("unknown ckpt-stall variant {other}; known: {VARIANTS:?}"))),
    };
    ctx.checkpoint_order = order;
    ctx.scan.scanner = scanner;
    Ok(())
}

const HEADER: &[&str] = &[
    "variant",
    "parent_backend",
    "dirty_mib",
    "rep",
    "warmup",
    "wall_ms",
    "pause_ms",
    "snapshot_write_ms",
    "disk_reflink_ms",
    "scan_ms",
    "index_write_ms",
    "scan_verify_ms",
    "table_build_ms",
    "layer_ingest_ms",
    "resume_ms",
    "parent_post_fork_ms",
    "parent_stall_ms",
    "checkpoint_total_ms",
    "layer_pages",
    "extents",
    "bytes_written",
    "mem_available_kib",
    "dirty_kib",
    "writeback_kib",
    "load1",
];

#[derive(Clone)]
struct Cell {
    variant: String,
    backend: MemBackend,
    dirty_mib: u32,
}

fn dirty(env: &Env, mib: u32) -> io::Result<()> {
    if mib == 0 {
        return Ok(());
    }
    let n = (mib as u64) << 20;
    let r = env.exec(&["python3", "-c", DIRTY_HELPER, &n.to_string()], 120_000)?;
    if r.code != Some(0) {
        return Err(io::Error::other(format!("dirty helper failed: {}", String::from_utf8_lossy(&r.stderr))));
    }
    Ok(())
}

fn one(ctx: &Ctx, base: &Node, cell: &Cell) -> io::Result<(Duration, forkvm_vmm::CheckpointTimings, HostState)> {
    let host = HostState::now();
    let mut env = base.spawn(ctx, cell.backend)?;
    let r = (|| {
        dirty(&env, cell.dirty_mib)?;
        std::thread::sleep(SETTLE);
        let t = Instant::now();
        let node = env.checkpoint(ctx)?;
        let wall = t.elapsed();
        let tm = node.timings;
        node.drop_node(ctx)?;
        Ok::<_, io::Error>((wall, tm, host))
    })();
    let destroyed = env.destroy(ctx);
    let out = r?;
    destroyed?;
    Ok(out)
}

pub fn run(opts: &Opts) -> io::Result<()> {
    let mut ctx = bench_ctx(opts)?;
    let variants: Vec<String> =
        opts.variants.clone().unwrap_or_else(|| DEFAULT_VARIANTS.iter().map(|s| s.to_string()).collect());
    ctx.scan.verify = opts.verify_scan;
    for v in &variants {
        apply_variant(&mut ctx, v)?;
    }
    let dirties = opts.dirty.clone().unwrap_or_else(|| if opts.quick { vec![0, 64] } else { vec![0, 16, 64, 256] });
    let mut cells = Vec::new();
    for v in &variants {
        for backend in [MemBackend::File, MemBackend::Uffd] {
            for &d in &dirties {
                cells.push(Cell { variant: v.clone(), backend, dirty_mib: d });
            }
        }
    }
    let config = VmConfig::new(2, 512);
    let (csv_path, meta_path) = harness::out_paths(opts, "ckpt-stall");
    let meta = harness::metadata(
        &ctx,
        opts,
        serde_json::json!({
            "subcommand": "ckpt-stall",
            "variants": variants,
            "verify_scan": opts.verify_scan,
            "dirty_mib": dirties,
            "parent_backends": ["File", "Uffd"],
            "reps": opts.reps,
            "warmup": opts.warmup,
            "settle_ms": SETTLE.as_millis() as u64,
            "guest": {"vcpus": config.vcpus, "mem_mib": config.mem_mib},
            "fixed_node": "Full checkpoint of a cold-booted env, made once per run",
            "dirty_helper": DIRTY_HELPER,
        }),
    );
    fs::create_dir_all(meta_path.parent().unwrap_or(&opts.out))?;
    fs::write(&meta_path, serde_json::to_vec_pretty(&meta).map_err(io::Error::other)?)?;
    let mut csv = Csv::create(csv_path, HEADER)?;
    eprintln!(
        "ckpt-stall: {} cells x ({} warm-up + {} measured) -> {}",
        cells.len(),
        opts.warmup,
        opts.reps,
        csv.path.display()
    );

    let mut cold = Env::create(&ctx, &opts.image, &config)?;
    let base = cold.checkpoint(&ctx);
    cold.destroy(&ctx)?;
    let base = base?;

    let total = opts.warmup + opts.reps;
    let started = Instant::now();
    let result = (|| {
        for rep in 0..total {
            for cell in &cells {
                apply_variant(&mut ctx, &cell.variant)?;
                let (wall, t, h) = one(&ctx, &base, cell)?;
                csv.row(&[
                    cell.variant.clone(),
                    format!("{:?}", cell.backend),
                    cell.dirty_mib.to_string(),
                    rep.to_string(),
                    u8::from(rep < opts.warmup).to_string(),
                    ms(wall),
                    ms(t.pause),
                    ms(t.snapshot_write),
                    ms(t.disk_reflink),
                    ms(t.scan),
                    ms(t.index_write),
                    ms(t.scan_verify),
                    ms(t.table_build),
                    ms(t.layer_ingest),
                    ms(t.resume),
                    ms(t.parent_post_fork),
                    ms(t.parent_stall),
                    ms(t.checkpoint_total),
                    t.layer_pages.to_string(),
                    t.extents.to_string(),
                    t.bytes_written.to_string(),
                    h.mem_available_kib.to_string(),
                    h.dirty_kib.to_string(),
                    h.writeback_kib.to_string(),
                    format!("{:.2}", h.load1),
                ])?;
            }
            eprintln!("ckpt-stall: repetition {}/{total} done ({:.0} s)", rep + 1, started.elapsed().as_secs_f64());
        }
        Ok::<_, io::Error>(())
    })();
    base.drop_node(&ctx)?;
    result?;
    eprintln!("ckpt-stall: wrote {}", csv.path.display());
    Ok(())
}
