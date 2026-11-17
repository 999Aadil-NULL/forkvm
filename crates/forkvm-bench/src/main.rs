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
mod rq1;
mod rq2;

use std::process::ExitCode;

const USAGE: &str = "usage: forkvm-bench <subcommand> [options]

subcommands:
  ckpt-stall   parent stall and checkpoint latency (M6 task 2)
  rq1-latency  fork latency vs guest memory, fan-out, dirty size (SPEC RQ1)
  rq1-memory   per-clone PSS after idle / python workload (SPEC RQ1)
  rq1-density  clones that fit a fixed RAM budget (SPEC RQ1)
  rq2-depth    fork cost and fault service vs chain depth, five schemes (SPEC RQ2)
  baselines    cold boot, naive full-copy clone, ForkVM spawns, Docker, Docker+CRIU (SPEC RQ1)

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
  --verify-scan      run both extent scanners on every ingest; fail on a difference";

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
