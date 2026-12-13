"""RQ3 analysis (MILESTONES M9): rebuild every table and plot from raw JSONL.

    scripts/agent.sh analyze results/<platform>/rq3

Reads ``raw/*.jsonl`` ``result`` records and ``grid.json`` and writes:

- ``cells.csv`` — one row per (task, method, budget, seed) cell. If a cell
  was run more than once, the **first** finished run counts (file order =
  start time); later ones are listed as duplicates, never picked by outcome.
- ``summary.csv`` — per (method, budget): resolved rate of the selected
  patch and oracle any-pass rate, each the mean over tasks of the per-task
  mean over seeds, with a 95 % bootstrap CI that resamples tasks (SPEC §5);
  mean tokens and wall time per cell.
- ``paired.csv`` — per budget, TS against each IR-N on the (task, seed)
  pairs both have: mean difference in resolved (TS − IR) with a task-level
  bootstrap CI, wins/losses/ties and an exact two-sided sign test on the
  discordant pairs.
- ``missing.txt`` — every grid cell without a result, with the reason
  (last error in ``failures.jsonl``, ``llm_cache`` record rejected, or
  ``not run``).
- ``rq3-resolved.png`` — resolved and oracle rates vs budget, CI bars.

Records written with ``llm_cache: true`` are rejected (HANDOFF M7 plan).
"""

from __future__ import annotations

import csv
import json
import math
import sys
from collections import defaultdict
from pathlib import Path
from typing import Any

import numpy as np

BOOT = 10_000
BOOT_SEED = 0
CELL_FIELDS = [
    "task",
    "method",
    "budget",
    "seed",
    "resolved",
    "oracle_any",
    "tokens",
    "steps",
    "wall_s",
    "run_id",
    "file",
]

Key = tuple[str, str, int, int]


def method_order(m: str) -> tuple[int, int]:
    return (1, 0) if m == "TS" else (0, int(m.split("-")[1]))


def load(root: Path) -> tuple[dict[Key, dict[str, Any]], list[str], dict[Key, str]]:
    """(cells, duplicate notes, rejected cells → reason)."""
    cells: dict[Key, dict[str, Any]] = {}
    dups: list[str] = []
    rejected: dict[Key, str] = {}
    for f in sorted((root / "raw").glob("*.jsonl")):
        for line in f.read_text().splitlines():
            r = json.loads(line)
            if r.get("type") != "result":
                continue
            key: Key = (r["task"], r["method"], int(r["budget"]), int(r["seed"]))
            if r.get("llm_cache"):
                rejected[key] = f"llm_cache record rejected ({f.name})"
                continue
            if key in cells:
                dups.append(f"{key}: {f.name} ignored, first run is {cells[key]['file']}")
                continue
            cells[key] = {
                "task": key[0],
                "method": key[1],
                "budget": key[2],
                "seed": key[3],
                "resolved": int(bool(r["resolved"])),
                "oracle_any": int(bool(r["oracle_any"])),
                "tokens": int(r["tokens"]),
                "steps": int(r["steps"]),
                "wall_s": float(r["wall_s"]),
                "run_id": r["run_id"],
                "file": f.name,
            }
    return cells, dups, rejected


def task_means(rows: list[dict[str, Any]], field: str) -> dict[str, float]:
    by: dict[str, list[float]] = defaultdict(list)
    for r in rows:
        by[r["task"]].append(float(r[field]))
    return {t: sum(v) / len(v) for t, v in by.items()}


def bootstrap_ci(values: list[float], rng: np.random.Generator) -> tuple[float, float]:
    """95 % percentile CI of the mean, resampling the given (per-task) values."""
    if not values:
        return (math.nan, math.nan)
    a = np.asarray(values, dtype=float)
    idx = rng.integers(0, len(a), size=(BOOT, len(a)))
    means = a[idx].mean(axis=1)
    return (float(np.percentile(means, 2.5)), float(np.percentile(means, 97.5)))


def sign_test_p(wins: int, losses: int) -> float:
    """Exact two-sided binomial test of wins vs losses at p = 0.5 (ties dropped)."""
    n = wins + losses
    if n == 0:
        return 1.0
    k = min(wins, losses)
    tail = sum(math.comb(n, i) for i in range(k + 1)) / 2**n
    return min(1.0, 2 * tail)


def summarise(cells: dict[Key, dict[str, Any]]) -> list[dict[str, Any]]:
    rng = np.random.default_rng(BOOT_SEED)
    groups: dict[tuple[str, int], list[dict[str, Any]]] = defaultdict(list)
    for r in cells.values():
        groups[(r["method"], r["budget"])].append(r)
    out = []
    for m, b in sorted(groups, key=lambda k: (method_order(k[0]), k[1])):
        rows = groups[(m, b)]
        res, orc = task_means(rows, "resolved"), task_means(rows, "oracle_any")
        rlo, rhi = bootstrap_ci(list(res.values()), rng)
        olo, ohi = bootstrap_ci(list(orc.values()), rng)
        out.append(
            {
                "method": m,
                "budget": b,
                "tasks": len(res),
                "cells": len(rows),
                "resolved_rate": round(sum(res.values()) / len(res), 4),
                "resolved_ci_lo": round(rlo, 4),
                "resolved_ci_hi": round(rhi, 4),
                "oracle_rate": round(sum(orc.values()) / len(orc), 4),
                "oracle_ci_lo": round(olo, 4),
                "oracle_ci_hi": round(ohi, 4),
                "mean_tokens": round(sum(r["tokens"] for r in rows) / len(rows)),
                "mean_wall_s": round(sum(r["wall_s"] for r in rows) / len(rows), 1),
            }
        )
    return out


def paired(cells: dict[Key, dict[str, Any]]) -> list[dict[str, Any]]:
    rng = np.random.default_rng(BOOT_SEED + 1)
    budgets = sorted({k[2] for k in cells})
    irs = sorted({k[1] for k in cells if k[1] != "TS"}, key=method_order)
    out = []
    for b in budgets:
        for ir in irs:
            pairs = [
                (t, s, cells[(t, "TS", b, s)]["resolved"], cells[(t, ir, b, s)]["resolved"])
                for (t, m, bb, s) in cells
                if m == "TS" and bb == b and (t, ir, b, s) in cells
            ]
            if not pairs:
                continue
            per_task: dict[str, list[int]] = defaultdict(list)
            for t, _, ts, irv in pairs:
                per_task[t].append(ts - irv)
            diffs = [sum(v) / len(v) for v in per_task.values()]
            lo, hi = bootstrap_ci(diffs, rng)
            wins = sum(ts > irv for _, _, ts, irv in pairs)
            losses = sum(ts < irv for _, _, ts, irv in pairs)
            out.append(
                {
                    "budget": b,
                    "comparison": f"TS - {ir}",
                    "pairs": len(pairs),
                    "tasks": len(per_task),
                    "mean_diff": round(sum(diffs) / len(diffs), 4),
                    "ci_lo": round(lo, 4),
                    "ci_hi": round(hi, 4),
                    "ts_wins": wins,
                    "ir_wins": losses,
                    "ties": len(pairs) - wins - losses,
                    "sign_test_p": round(sign_test_p(wins, losses), 4),
                }
            )
    return out


def missing(root: Path, cells: dict[Key, dict[str, Any]], rejected: dict[Key, str]) -> list[str]:
    grid_file = root / "grid.json"
    if not grid_file.is_file():
        return []
    g = json.loads(grid_file.read_text())
    errors: dict[Key, str] = {}
    fails = root / "failures.jsonl"
    if fails.is_file():
        for line in fails.read_text().splitlines():
            r = json.loads(line)
            errors[(r["task"], r["method"], int(r["budget"]), int(r["seed"]))] = f"failed: {r['error'][:300]}"
    out = []
    for s in g["seeds"]:
        for b in g["budgets"]:
            for t in g["tasks"]:
                for m in g["methods"]:
                    k: Key = (t, m, b, s)
                    if k not in cells:
                        why = rejected.get(k) or errors.get(k) or "not run"
                        out.append(f"{t}\t{m}\tB={b}\tseed={s}\t{why}")
    return out


def write_csv(path: Path, rows: list[dict[str, Any]], fields: list[str] | None = None) -> None:
    fields = fields or (list(rows[0]) if rows else [])
    with path.open("w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=fields)
        w.writeheader()
        w.writerows(rows)


def plot(root: Path, summary: list[dict[str, Any]]) -> Path | None:
    if not summary:
        return None
    import matplotlib

    matplotlib.use("Agg")
    import matplotlib.pyplot as plt

    fig, axes = plt.subplots(1, 2, figsize=(11, 4.2), sharey=True)
    methods = sorted({r["method"] for r in summary}, key=method_order)
    for ax, (what, label) in zip(
        axes, [("resolved", "resolved (selected patch)"), ("oracle", "oracle any-pass")], strict=True
    ):
        for m in methods:
            rows = sorted((r for r in summary if r["method"] == m), key=lambda r: r["budget"])
            x = [r["budget"] for r in rows]
            y = [r[f"{what}_rate"] for r in rows]
            err = [
                [r[f"{what}_rate"] - r[f"{what}_ci_lo"] for r in rows],
                [r[f"{what}_ci_hi"] - r[f"{what}_rate"] for r in rows],
            ]
            ax.errorbar(x, y, yerr=err, marker="o", capsize=3, label=m)
        ax.set_xscale("log")
        ax.set_xlabel("token budget B per task")
        ax.set_title(label)
        ax.set_ylim(-0.05, 1.05)
        ax.grid(alpha=0.3)
    axes[0].set_ylabel("rate over tasks (95 % bootstrap CI)")
    axes[1].legend()
    fig.suptitle(f"RQ3 — {root.parent.name}")
    fig.tight_layout()
    out = root / "rq3-resolved.png"
    fig.savefig(out, dpi=130)
    plt.close(fig)
    return out


def build(root: Path) -> dict[str, Any]:
    cells, dups, rejected = load(root)
    rows = sorted(
        cells.values(), key=lambda r: (r["seed"], r["budget"], r["task"], method_order(r["method"]))
    )
    write_csv(root / "cells.csv", rows, CELL_FIELDS)
    summary = summarise(cells)
    write_csv(root / "summary.csv", summary)
    pairs = paired(cells)
    write_csv(root / "paired.csv", pairs)
    miss = missing(root, cells, rejected)
    (root / "missing.txt").write_text("".join(x + "\n" for x in miss))
    (root / "duplicates.txt").write_text("".join(x + "\n" for x in dups))
    png = plot(root, summary)
    return {"cells": len(cells), "summary": summary, "paired": pairs, "missing": miss, "plot": png}


def main(argv: list[str]) -> int:
    if len(argv) != 1:
        print("usage: python -m agent.analyze results/<platform>/rq3", file=sys.stderr)
        return 2
    root = Path(argv[0])
    r = build(root)
    print(f"{r['cells']} cells; {len(r['missing'])} missing (missing.txt); plot: {r['plot']}")
    print("| method | B | tasks | cells | resolved [95% CI] | oracle [95% CI] | tokens | wall s |")
    print("|---|---|---|---|---|---|---|---|")
    for s in r["summary"]:
        print(
            f"| {s['method']} | {s['budget']} | {s['tasks']} | {s['cells']} | "
            f"{s['resolved_rate']:.2f} [{s['resolved_ci_lo']:.2f}, {s['resolved_ci_hi']:.2f}] | "
            f"{s['oracle_rate']:.2f} [{s['oracle_ci_lo']:.2f}, {s['oracle_ci_hi']:.2f}] | "
            f"{s['mean_tokens']} | {s['mean_wall_s']} |"
        )
    for p in r["paired"]:
        print(
            f"B={p['budget']} {p['comparison']}: {p['mean_diff']:+.2f} "
            f"[{p['ci_lo']:+.2f}, {p['ci_hi']:+.2f}] "
            f"wins {p['ts_wins']}/{p['ir_wins']} ties {p['ties']} sign-test p={p['sign_test_p']}"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
