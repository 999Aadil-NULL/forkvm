"""Frozen analysis of the ADR-018 post-hoc follow-up: tree search with ``ts.persist``
(90 cells) against the original RQ3 IR-N cells. Written and committed before
any follow-up cell ran (ADR-018 "Frozen plan").

    scripts/agent.sh rq3_followup results/wsl2-nested/rq3 results/wsl2-nested-ts-persist/rq3

Writes into the follow-up directory: ``followup_summary.csv`` (resolved rate per
method and budget, task bootstrap CI), ``followup_paired.csv`` (TS − IR-N for the
original TS and for TS-persist, and for TS-persist under sensitivity A),
``followup_cells.csv`` (per TS-persist cell: stop reason, budget used, requests,
depth, tree level, time limit, sensitivity A), ``followup_costs.csv`` (requests
per cell and time-limited cells per method), ``followup_checks.txt``. Prints the
tables as Markdown.

Statistics are ``agent.analyze``'s: per-task mean over seeds, 95 % percentile
bootstrap resampling tasks (10 000 resamples), each comparison family drawing
from ``default_rng(analyze.BOOT_SEED + 1)`` in the order budget → IR-1, IR-4,
IR-8, as ``analyze.paired`` does (so the original TS rows reproduce
``paired.csv``).
"""

from __future__ import annotations

import csv
import json
import statistics
import sys
from collections import defaultdict
from pathlib import Path
from typing import Any

import numpy as np

from . import analyze as A
from . import rq3_report as Q

S_MAX = 60
IRS = ("IR-1", "IR-4", "IR-8")
Key = tuple[str, str, int, int]


def tree_levels(run: Q.Run) -> dict[int, int]:
    """Tree level of every child node (root = 0)."""
    parent = {int(c["node"]): int(c["parent"]) for c in run.of("child")}
    out: dict[int, int] = {}

    def level(n: int) -> int:
        if n == 0 or n not in parent:
            return 0
        if n not in out:
            out[n] = level(parent[n]) + 1
        return out[n]

    for n in parent:
        level(n)
    return out


def persist_cell(run: Q.Run) -> dict[str, Any]:
    r, k = run.result, run.key
    levels = tree_levels(run)
    max_level = max(levels.values(), default=0)
    resolved = bool(r["resolved"])
    spr = int(r.get("selected_path_requests") or 0)
    # Sensitivity A: the selected candidate must have been found before its path's requests,
    # failed attempts at every ancestor included, passed S_max. Exact if the search never went
    # past one tree level (the same run's prefix); otherwise approximate (an A-run would have
    # retired over-cap nodes and searched elsewhere).
    resolved_a = resolved and 0 < spr <= S_MAX
    return {
        "task": k[0],
        "budget": k[2],
        "seed": k[3],
        "resolved": int(resolved),
        "stop": " ".join(r["reasons"]),
        "tokens": int(r["tokens"]),
        "budget_used": round(int(r["tokens"]) / k[2], 3),
        "requests": int(r["requests"]),
        "max_depth_requests": int(r.get("max_depth", 0)),
        "max_tree_level": max_level,
        "selected_path_requests": spr,
        "time_limited": int("tmax" in r["reasons"]),
        "resolved_A": int(resolved_a),
        "A_exact": int(max_level <= 1),
        "wall_s": float(r["wall_s"]),
    }


def resolved_map(runs: dict[Key, Q.Run], method: str, rename: str | None = None) -> dict[Key, int]:
    return {
        (k[0], rename or k[1], k[2], k[3]): int(bool(r.result["resolved"]))
        for k, r in runs.items()
        if k[1] == method
    }


def paired_family(res: dict[Key, int], ts: str, label: str) -> list[dict[str, Any]]:
    """``analyze.paired`` for one TS variant against IR-1/4/8, same RNG stream."""
    rng = np.random.default_rng(A.BOOT_SEED + 1)
    out = []
    for b in sorted({k[2] for k in res}):
        for ir in IRS:
            pairs = [
                (t, s, res[(t, ts, bb, s)], res[(t, ir, bb, s)])
                for (t, m, bb, s) in res
                if m == ts and bb == b and (t, ir, bb, s) in res
            ]
            if not pairs:
                continue
            per_task: dict[str, list[int]] = defaultdict(list)
            for t, _, a, c in pairs:
                per_task[t].append(a - c)
            diffs = [sum(v) / len(v) for v in per_task.values()]
            lo, hi = A.bootstrap_ci(diffs, rng)
            wins = sum(a > c for *_, a, c in pairs)
            losses = sum(a < c for *_, a, c in pairs)
            out.append(
                {
                    "variant": label,
                    "budget": b,
                    "comparison": f"{ts} - {ir}",
                    "pairs": len(pairs),
                    "mean_diff": round(sum(diffs) / len(diffs), 4),
                    "ci_lo": round(lo, 4),
                    "ci_hi": round(hi, 4),
                    "ts_wins": wins,
                    "ir_wins": losses,
                    "ties": len(pairs) - wins - losses,
                    "sign_test_p": round(A.sign_test_p(wins, losses), 4),
                    "status": "",
                }
            )
    return out


def summary(res: dict[Key, int]) -> list[dict[str, Any]]:
    rng = np.random.default_rng(A.BOOT_SEED)
    by: dict[tuple[str, int], list[dict[str, Any]]] = defaultdict(list)
    for (t, m, b, _s), v in res.items():
        by[(m, b)].append({"task": t, "resolved": v})
    out = []
    order = {"IR-1": 0, "IR-4": 1, "IR-8": 2, "TS": 3, "TS-persist": 4, "TS-persist-A": 5}
    for m, b in sorted(by, key=lambda x: (order.get(x[0], 9), x[1])):
        tm = A.task_means(by[(m, b)], "resolved")
        lo, hi = A.bootstrap_ci(list(tm.values()), rng)
        out.append(
            {
                "method": m,
                "budget": b,
                "cells": len(by[(m, b)]),
                "resolved": sum(x["resolved"] for x in by[(m, b)]),
                "rate": round(sum(tm.values()) / len(tm), 4),
                "ci_lo": round(lo, 4),
                "ci_hi": round(hi, 4),
            }
        )
    return out


def costs(orig: dict[Key, Q.Run], fol: dict[Key, Q.Run]) -> list[dict[str, Any]]:
    groups: dict[tuple[str, int], list[Q.Run]] = defaultdict(list)
    for k, r in orig.items():
        groups[(k[1], k[2])].append(r)
    for k, r in fol.items():
        groups[("TS-persist", k[2])].append(r)
    out = []
    order = {"IR-1": 0, "IR-4": 1, "IR-8": 2, "TS": 3, "TS-persist": 4}
    for m, b in sorted(groups, key=lambda x: (order[x[0]], x[1])):
        g = groups[(m, b)]
        req = sorted(len(r.of("step")) for r in g)
        out.append(
            {
                "method": m,
                "budget": b,
                "cells": len(g),
                "mean_requests": round(sum(req) / len(req), 1),
                "median_requests": statistics.median(req),
                "max_requests": req[-1],
                "mean_budget_used": round(sum(int(r.result["tokens"]) for r in g) / len(g) / b, 3),
                "time_limited_cells": sum("tmax" in r.result["reasons"] for r in g),
                "cap_stopped_cells": sum("steps" in r.result["reasons"] for r in g),
            }
        )
    return out


def checks(orig: dict[Key, Q.Run], fol: dict[Key, Q.Run], fol_grid: dict[str, Any]) -> list[str]:
    out = []
    want = {
        (t, "TS", b, s) for t in fol_grid["tasks"] for b in fol_grid["budgets"] for s in fol_grid["seeds"]
    }
    out.append(f"follow-up cells: {len(fol)} of {len(want)}; missing {sorted(want - set(fol))}")
    bad = [k for k, r in fol.items() if not (r.config.get("params") or {}).get("persist")]
    out.append(f"follow-up cells without params.persist = true: {len(bad)} {bad}")
    over = [k for k, r in fol.items() if int(r.result["tokens"]) > k[2]]
    out.append(f"follow-up cells over budget: {len(over)} {over}")
    for b in sorted({k[2] for k in orig}):
        n = sum(1 for k, r in orig.items() if k[1] == "IR-1" and k[2] == b and "steps" in r.result["reasons"])
        out.append(f"IR-1 cells stopped by the request cap (S_max) at B={b}: {n}")
    return out


def write_csv(path: Path, rows: list[dict[str, Any]]) -> None:
    with path.open("w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=list(rows[0]) if rows else [])
        w.writeheader()
        w.writerows(rows)


def build(orig_root: Path, fol_root: Path) -> dict[str, Any]:
    orig, _, _ = Q.load_runs(orig_root / "raw")
    fol, _, _ = Q.load_runs(fol_root / "raw")
    grid = json.loads((fol_root / "grid.json").read_text())
    chk = checks(orig, fol, grid)
    cap_hit = {
        b
        for b in {k[2] for k in orig}
        if any(k[1] == "IR-1" and k[2] == b and "steps" in r.result["reasons"] for k, r in orig.items())
    }
    cells = [persist_cell(r) for _, r in sorted(fol.items())]
    res: dict[Key, int] = {}
    for m in (*IRS, "TS"):
        res.update(resolved_map(orig, m))
    res.update(resolved_map(fol, "TS", "TS-persist"))
    res_a = {(c["task"], "TS-persist-A", c["budget"], c["seed"]): c["resolved_A"] for c in cells}
    both = {**res, **res_a}
    pairs = (
        paired_family(res, "TS", "original (pre-registered)")
        + paired_family(res, "TS-persist", "persist (post-hoc)")
        + paired_family(both, "TS-persist-A", "persist, sensitivity A (post-hoc)")
    )
    for p in pairs:
        ir = p["comparison"].split(" - ")[1]
        if ir == "IR-1" and p["budget"] in cap_hit and p["variant"].startswith("persist ("):
            p["status"] = "confounded in favour of TS (IR-1 stopped by S_max at this budget)"
        elif ir == "IR-1" and p["variant"].startswith("persist ("):
            p["status"] = "IR-1 never stopped by S_max at this budget"
        elif ir != "IR-1" and not p["variant"].startswith("original"):
            p["status"] = "main comparison"
    summ = summary(both)
    cost = costs(orig, fol)
    write_csv(fol_root / "followup_cells.csv", cells)
    write_csv(fol_root / "followup_paired.csv", pairs)
    write_csv(fol_root / "followup_summary.csv", summ)
    write_csv(fol_root / "followup_costs.csv", cost)
    (fol_root / "followup_checks.txt").write_text("".join(x + "\n" for x in chk))
    return {"checks": chk, "cells": cells, "paired": pairs, "summary": summ, "costs": cost}


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print("usage: python -m agent.rq3_followup <original rq3 dir> <follow-up rq3 dir>", file=sys.stderr)
        return 2
    r = build(Path(argv[0]), Path(argv[1]))
    print("\n".join(r["checks"]))
    print("\n| variant | B | comparison | diff [95% CI] | TS/IR/tie | status |\n|---|---|---|---|---|---|")
    for p in r["paired"]:
        print(
            f"| {p['variant']} | {p['budget']} | {p['comparison']} | {p['mean_diff']:+.2f} "
            f"[{p['ci_lo']:+.2f}, {p['ci_hi']:+.2f}] | "
            f"{p['ts_wins']}/{p['ir_wins']}/{p['ties']} | {p['status']} |"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
