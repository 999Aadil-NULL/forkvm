"""Calibration rounds (HANDOFF "M7 plan", calibration procedure).

Run a round (IR-1 then IR-4 over every task at the calibration budget):

    python -m agent.calib run --round round3 [--n 1 --n 4] [--budget 100000] [--task ID ...]

Writes ``results/rq3/calibration/<round>-ir<N>/*.jsonl`` (one file per task,
the same records as ``agent.rollout``). Resumable: a task whose directory
already holds a ``result`` record is skipped. A task that fails (LLM HTTP
error, spawn error) is logged to ``failures.jsonl`` in that directory and the
round moves on; rerunning the command retries it.

Summarise rounds:

    python -m agent.calib results/rq3/calibration/<round>-ir1 [<round>-ir4 …]

Prints one markdown row per task from the ``result`` records: resolved
(selected candidate, hidden tests), oracle any-pass, tokens, steps, wall
time, stop reasons. Rejects records written with LLM_CACHE on.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import time
import traceback
from pathlib import Path
from typing import Any

from . import tasks as T

CALIB_DIR = T.REPO_ROOT / "results" / "rq3" / "calibration"
B_CAL = 100_000
S_MAX = 60  # ADR-014 (was 30 under ADR-012/013)
T_MAX_S = 900.0


def results(d: Path) -> dict[str, dict[str, Any]]:
    out: dict[str, dict[str, Any]] = {}
    for f in sorted(d.glob("*.jsonl")):
        if f.name == "failures.jsonl":
            continue
        for line in f.read_text().splitlines():
            r = json.loads(line)
            if r.get("llm_cache"):
                raise SystemExit(f"{f}: written with LLM_CACHE=1; not usable for calibration")
            if r.get("type") == "result":
                out[r["task"]] = r  # last run per task wins
    return out


def summary(argv: list[str]) -> int:
    dirs = [Path(a) for a in argv]
    runs = [(d.name, results(d)) for d in dirs]
    head = "| task | tier |" + "".join(
        f" {n}: resolved | oracle | tokens | steps | wall s | stop |" for n, _ in runs
    )
    print(head)
    print("|" + "---|" * (2 + 6 * len(runs)))
    totals = [[0, 0] for _ in runs]
    for tid in T.all_ids():
        tier = T.load(tid).meta["difficulty"]
        row = f"| {tid} | {tier} |"
        for i, (_, rs) in enumerate(runs):
            r = rs.get(tid)
            if r is None:
                row += " – | – | – | – | – | missing |"
                continue
            totals[i][0] += bool(r["resolved"])
            totals[i][1] += 1
            stops = ",".join(sorted(set(r["reasons"])))
            # ADR-015 (26)/(27): recovered sandbox crashes and capped test runs (absent before v2.2)
            for k, label in (("crashes", "crash"), ("limit_hits", "limit")):
                if r.get(k):
                    stops += f"; {r[k]} {label}"
            row += (
                f" {'✅' if r['resolved'] else '✗'} | {'✅' if r['oracle_any'] else '✗'} | {r['tokens']} |"
                f" {r['steps']} | {r['wall_s']} | {stops} |"
            )
        print(row)
    for (n, _), (ok, tot) in zip(runs, totals, strict=True):
        print(f"\n{n}: resolved {ok}/{tot}")
    return 0


def run_round(argv: list[str]) -> int:
    from forkvm_sdk import Client, RetryPolicy

    from . import diskguard, memguard
    from . import llm as L
    from . import rollout as R

    ap = argparse.ArgumentParser(prog="python -m agent.calib run")
    ap.add_argument("--round", required=True, help="round name, e.g. round3")
    ap.add_argument("--n", type=int, action="append", help="IR-N widths, in order (default 1 then 4)")
    ap.add_argument("--budget", type=int, default=B_CAL)
    ap.add_argument("--steps", type=int, default=S_MAX)
    ap.add_argument("--harness", choices=["v1", "v2"], default="v2", help="ADR-015: v2 for all new runs")
    ap.add_argument("--tmax-s", type=float, default=T_MAX_S)
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--task", action="append", help="task id (repeatable); default all")
    ap.add_argument("--root", type=Path, default=CALIB_DIR)
    ap.add_argument("--url", default=os.environ.get("FORKVM_URL", "http://127.0.0.1:7878"))
    a = ap.parse_args(argv)
    llm = L.from_env()
    if llm.cache:
        ap.error("LLM_CACHE=1: calibration rounds must use live requests (use agent.rollout to replay)")
    ids = a.task or T.all_ids()
    llm.chat([{"role": "user", "content": "ok"}], seed=0, temperature=0.0, max_tokens=1)  # warm-up
    failed = 0
    retry = RetryPolicy(max_attempts=30, base_delay_s=0.5, max_delay_s=5.0)
    memory_ok = memguard.for_provider(getattr(llm, "provider", ""))
    log = memguard.Logger(a.root / f"{a.round}-memory.csv")
    with log, Client(a.url, timeout=600, retry_429=retry) as client:
        for n in a.n or [1, 4]:
            out = a.root / f"{a.round}-ir{n}"
            done = results(out) if out.is_dir() else {}
            s = R.Settings(a.budget, n, a.seed, a.steps, a.tmax_s, harness=a.harness)
            for tid in ids:
                if tid in done:
                    print(f"IR-{n} {tid}: done already", flush=True)
                    continue
                low = diskguard.low_space() or memory_ok()
                if low:
                    print(f"IR-{n} {tid}: STOPPED, {low}; rerun the same command later", flush=True)
                    return 3
                t0 = time.monotonic()
                try:
                    r = R.run_method(llm, client, T.load(tid), s, out)
                except Exception as e:  # one task's failure must not end the round
                    failed += 1
                    log_failure(out, tid, n, e, time.monotonic() - t0)
                    print(f"IR-{n} {tid}: FAILED {type(e).__name__}: {str(e)[:200]}", flush=True)
                    continue
                print(
                    f"IR-{n} {tid}: resolved={r['resolved']} oracle_any={r['oracle_any']} "
                    f"tokens={r['tokens']} steps={r['steps']} wall_s={r['wall_s']}",
                    flush=True,
                )
    print(f"round {a.round}: {failed} task run(s) failed; rerun the same command to retry them", flush=True)
    return 1 if failed else 0


def log_failure(out: Path, tid: str, n: int, e: BaseException, wall_s: float) -> None:
    out.mkdir(parents=True, exist_ok=True)
    rec = {
        "task": tid,
        "n": n,
        "error": f"{type(e).__name__}: {e}"[:2000],
        "traceback": traceback.format_exc()[-3000:],
        "wall_s": round(wall_s, 1),
    }
    with (out / "failures.jsonl").open("a") as f:
        f.write(json.dumps(rec) + "\n")


def main(argv: list[str]) -> int:
    if argv and argv[0] == "run":
        return run_round(argv[1:])
    return summary(argv)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
