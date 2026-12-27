//! `forkvm-bench`: the benchmark harness (ARCHITECTURE §10, ADR-008).
//!
//! Runs in process on `forkvm-vmm`, on its own data root (default
//! `$FORKVM_DATA/bench`, whose `images` is a symlink to the main images),
//! never through the HTTP API. Every subcommand writes raw rows, one per
//! repetition, to `results/<host-label>/<name>-<UTC time>.csv` plus a
//! `.meta.json` next to it; summaries come from `scripts/plot.py`.
//!
//! ```bash
//! sg kvm -c "cargo run -p forkvm-bench --release -- ckpt-stall --quick --host-label wsl2-nested"
//! ```

mod baselines;
mod ckpt_stall;
mod harness;
mod http_orch;
mod rq1;
mod rq2;
mod rq3a;

use std::process::ExitCode;

const USAGE: &str = "usage: forkvm-bench <subcommand> [options]

subcommands:
  ckpt-stall   parent stall and checkpoint latency (M6 task 2)
  rq1-latency  fork latency vs guest memory, fan-out, dirty size (SPEC RQ1)
  rq1-memory   per-clone PSS after idle / python workload (SPEC RQ1)
  rq1-density  clones that fit a fixed RAM budget (SPEC RQ1)
  rq2-depth    fork cost and fault service vs chain depth, five schemes (SPEC RQ2)
  baselines    cold boot, naive full-copy clone, ForkVM spawns, Docker, Docker+CRIU (SPEC RQ1)
  rq3a         branch replayed RQ3 trajectories 4 ways with five mechanisms (ADR-019; not in `all`)
  all          every subcommand above, in that order (with --quick: the M6 acceptance run)

common options:
  --host-label L     label for results/<L>/ (required)
  --data DIR         bench data root (default $FORKVM_DATA/bench)
  --image NAME       image (default base)
  --out DIR          results root (default results)
  --reps N           measured repetitions per cell (default 100)
  --warmup N         discarded warm-up repetitions per cell (default 3)
  --quick            5 measured repetitions, reduced sweep
  --variants a,b     variants to interleave (subcommand specific)
  --dirty 0,16,...   dirty sizes in MiB (ckpt-stall)
  --verify-scan      run both extent scanners on every ingest; fail on a difference

rq3a options:
  --traces D1,L1     traces (pass-1 scripts from `scripts/agent.sh replay export`; required)
  --points 1,5       branch points (default: all of each trace's)
  --scripts DIR      script directory (default $FORKVM_DATA/rq3a/traces)
  --variants a2,a3,a,b,c   mechanisms (default all five)
  --reps N / --reps-a2 N / --reps-a N   measured repetitions: b, c, a3 / a2 / a (default 30 / 10 / 3)
  --run N            index of this full run (ADR-019: two runs of b, c, a3)
  --plant            one extra repetition per mechanism with planted faults (must be detected)
  --name STEM        output file stem (default rq3a)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().cloned() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let opts = match harness::Opts::parse(&args[1..]) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("forkvm-bench: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let r = match cmd.as_str() {
        "ckpt-stall" => ckpt_stall::run(&opts),
        "rq1-latency" => rq1::latency(&opts),
        "rq1-memory" => rq1::memory(&opts),
        "rq1-density" => rq1::density(&opts),
        "rq2-depth" => rq2::run(&opts),
        "baselines" => baselines::run(&opts),
        "rq3a" => rq3a::run(&opts),
        "all" => all(&opts),
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        other => {
            eprintln!("forkvm-bench: unknown subcommand {other}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("forkvm-bench: {e}");
            ExitCode::FAILURE
        }
    }
}

/// One subcommand's entry point.
type Step = fn(&harness::Opts) -> std::io::Result<()>;

/// Every subcommand in order; stops at the first failure.
fn all(opts: &harness::Opts) -> std::io::Result<()> {
    let steps: [(&str, Step); 6] = [
        ("ckpt-stall", ckpt_stall::run),
        ("rq1-latency", rq1::latency),
        ("rq1-memory", rq1::memory),
        ("rq1-density", rq1::density),
        ("rq2-depth", rq2::run),
        ("baselines", baselines::run),
    ];
    let t0 = std::time::Instant::now();
    for (name, f) in steps {
        let t = std::time::Instant::now();
        eprintln!("all: {name} ...");
        f(opts).map_err(|e| std::io::Error::new(e.kind(), format!("{name}: {e}")))?;
        eprintln!("all: {name} done in {:.0} s", t.elapsed().as_secs_f64());
    }
    eprintln!("all: done in {:.0} s", t0.elapsed().as_secs_f64());
    Ok(())
}
