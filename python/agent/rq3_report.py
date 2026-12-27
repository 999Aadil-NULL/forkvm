"""RQ3 integrity checks, descriptive tables and the exploratory measures of
``results/<platform>/RQ3_ANALYSIS_PLAN.md`` (E1–E4). The pre-registered
statistics stay in ``agent.analyze``; this module never recomputes them.

    scripts/agent.sh rq3_report results/<platform>/rq3 [--tasks tasks]

Reads ``raw/*.jsonl`` (first finished run per cell, as ``analyze``) and writes
into the same directory: ``integrity.txt``, ``per_task.csv``, ``costs.csv``,
``explore_tasks.csv``, ``explore_selection.csv``, ``explore_localization.csv``,
``explore_failure.csv``, ``explore_cells.csv``. Prints a short summary.
"""

from __future__ import annotations

import csv
import json
import re
import sys
from collections import Counter, defaultdict
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

Key = tuple[str, str, int, int]  # task, method, budget, seed
TOL = 0  # tokens: the budget guard admits no overshoot (ADR-012 (1))


def method_order(m: str) -> tuple[int, int]:
    return (1, 0) if m == "TS" else (0, int(m.split("-")[1]))


@dataclass
class Run:
    """All records of one cell's first finished run."""

    file: str
    config: dict[str, Any]
    result: dict[str, Any]
    records: list[dict[str, Any]] = field(default_factory=list)

    @property
    def key(self) -> Key:
        r = self.result
        return (r["task"], r["method"], int(r["budget"]), int(r["seed"]))

    def of(self, t: str) -> list[dict[str, Any]]:
        return [r for r in self.records if r["type"] == t]


def load_runs(raw: Path) -> tuple[dict[Key, Run], list[str], list[str]]:
    """(cells, files without a result record, duplicate files)."""
    runs: dict[Key, Run] = {}
    unfinished: list[str] = []
    dups: list[str] = []
    for f in sorted(raw.glob("*.jsonl")):
        recs = [json.loads(line) for line in f.read_text().splitlines() if line.strip()]
        res = [r for r in recs if r["type"] == "result"]
        if not res:
            unfinished.append(f.name)
            continue
        cfg = next((r for r in recs if r["type"] == "config"), {})
        run = Run(f.name, cfg, res[-1], recs)
        if run.key in runs:
            dups.append(f.name)
            continue
        runs[run.key] = run
    return runs, unfinished, dups


def step_tokens(r: dict[str, Any]) -> int:
    """Tokens one request charged (llm.Completion.tokens)."""
    return max(int(r.get("total_tokens") or 0), int(r["prompt_tokens"]) + int(r["completion_tokens"]))


def integrity(
    runs: dict[Key, Run], grid: dict[str, Any], unfinished: list[str], dups: list[str]
) -> list[str]:
    """Lines of integrity.txt; exceptions start with 'EXCEPTION'."""
    want = {
        (t, m, b, s)
        for t in grid["tasks"]
        for m in grid["methods"]
        for b in grid["budgets"]
        for s in grid["seeds"]
    }
    out = [f"grid cells: {len(want)}; cells with a result: {len(runs)}"]
    miss, extra = sorted(want - set(runs)), sorted(set(runs) - want)
    out += [f"EXCEPTION missing cell {k}" for k in miss] + [f"EXCEPTION cell not in grid {k}" for k in extra]
    out.append(f"raw files without a result record (not cells): {len(unfinished)} {unfinished}")
    out += [f"EXCEPTION duplicate run {d}" for d in dups]
    over = mism = per_rollout_over = cache = steps_over = 0
    trunc = n_steps = 0
    models, providers, harnesses = Counter(), Counter(), Counter()
    for k, run in sorted(runs.items()):
        r, b = run.result, k[2]
        steps = run.of("step")
        n_steps += len(steps)
        trunc += sum(bool(s.get("truncated")) for s in steps)
        total = sum(step_tokens(s) for s in steps)
        if total != int(r["tokens"]):
            mism += 1
            out.append(f"EXCEPTION token mismatch {k}: steps {total} != result {r['tokens']}")
        if int(r["tokens"]) > b + TOL:
            over += 1
            out.append(f"EXCEPTION over budget {k}: {r['tokens']} > {b}")
        n = 1 if k[1] == "TS" else int(k[1].split("-")[1])
        if n > 1:
            for e in run.of("rollout_end"):
                if int(e["tokens"]) > b // n:
                    per_rollout_over += 1
                    out.append(
                        f"EXCEPTION rollout {e['rollout']} of {k} spent {e['tokens']} > B/N = {b // n}"
                    )
        cap = int(grid.get("steps", 60))
        for e in run.of("rollout_end"):
            if int(e["steps"]) > cap:
                steps_over += 1
                out.append(f"EXCEPTION rollout {e['rollout']} of {k}: {e['steps']} steps > S_max {cap}")
        if k[1] == "TS" and int(r.get("max_depth", 0)) > cap:
            steps_over += 1
            out.append(f"EXCEPTION {k}: depth {r['max_depth']} > S_max {cap}")
        if r.get("llm_cache") or run.config.get("llm_cache"):
            cache += 1
            out.append(f"EXCEPTION llm_cache record {k}")
        models[r.get("model")] += 1
        providers[r.get("provider")] += 1
        harnesses[r.get("harness")] += 1
    out.append(f"requests: {n_steps}; token totals reconcile in {len(runs) - mism}/{len(runs)} cells")
    out.append(
        f"cells over budget: {over}; IR rollouts over B/N: {per_rollout_over}; over S_max: {steps_over}"
    )
    out.append(f"llm_cache cells: {cache}; truncated replies (rejected, still charged): {trunc}")
    out.append(f"model {dict(models)}; provider {dict(providers)}; harness {dict(harnesses)}")
    for name, c in (("model", models), ("provider", providers), ("harness", harnesses)):
        if len(c) != 1:
            out.append(f"EXCEPTION more than one {name}: {dict(c)}")
    return out


def per_task(runs: dict[Key, Run]) -> list[dict[str, Any]]:
    """One row per (task, budget): resolved k/3 per method."""
    tasks = sorted({k[0] for k in runs})
    budgets = sorted({k[2] for k in runs})
    methods = sorted({k[1] for k in runs}, key=method_order)
    rows = []
    for b in budgets:
        for t in tasks:
            row: dict[str, Any] = {"budget": b, "task": t}
            for m in methods:
                cs = [r for k, r in runs.items() if k[0] == t and k[1] == m and k[2] == b]
                row[m] = f"{sum(bool(c.result['resolved']) for c in cs)}/{len(cs)}"
            rows.append(row)
    return rows


def costs(runs: dict[Key, Run]) -> list[dict[str, Any]]:
    groups: dict[tuple[str, int], list[Run]] = defaultdict(list)
    for k, r in runs.items():
        groups[(k[1], k[2])].append(r)
    out = []
    for m, b in sorted(groups, key=lambda x: (method_order(x[0]), x[1])):
        g = groups[(m, b)]
        tok = sorted(int(r.result["tokens"]) for r in g)
        reasons = Counter(x for r in g for x in r.result["reasons"])
        out.append(
            {
                "method": m,
                "budget": b,
                "cells": len(g),
                "mean_tokens": round(sum(tok) / len(tok)),
                "median_tokens": tok[len(tok) // 2],
                "max_tokens": tok[-1],
                "mean_budget_used": round(sum(tok) / len(tok) / b, 3),
                "mean_wall_s": round(sum(float(r.result["wall_s"]) for r in g) / len(g), 1),
                "limit_hits": sum(int(r.result.get("limit_hits", 0)) for r in g),
                "cells_with_limit_hit": sum(int(r.result.get("limit_hits", 0)) > 0 for r in g),
                "crashes": sum(int(r.result.get("crashes", 0)) for r in g),
                "trajectory_stop_reasons": " ".join(f"{k}:{v}" for k, v in sorted(reasons.items())),
            }
        )
    return out


def ir4_check(runs: dict[Key, Run], lo: float = 2.0, hi: float = 7.0) -> list[dict[str, Any]]:
    """Mean over seeds of IR-4's resolved count out of 10 tasks, per budget (ADR-016 am. 1 bounds)."""
    out = []
    for b in sorted({k[2] for k in runs}):
        per_seed = defaultdict(int)
        for k, r in runs.items():
            if k[1] == "IR-4" and k[2] == b:
                per_seed[k[3]] += bool(r.result["resolved"])
        if not per_seed:
            continue
        mean = sum(per_seed.values()) / len(per_seed)
        out.append(
            {
                "budget": b,
                "per_seed": dict(sorted(per_seed.items())),
                "mean_of_10": round(mean, 2),
                "inside_2_7": lo <= mean <= hi,
            }
        )
    return out


# ---- exploratory (RQ3_ANALYSIS_PLAN.md E1–E4) ----


def explore_tasks(runs: dict[Key, Run]) -> list[dict[str, Any]]:
    """E1: per (task, budget) and per task over all budgets."""
    out = []
    tasks = sorted({k[0] for k in runs})
    for b in [*sorted({k[2] for k in runs}), "all"]:
        for t in tasks:
            cs = [r for k, r in runs.items() if k[0] == t and (b == "all" or k[2] == b)]
            k_ = sum(bool(c.result["resolved"]) for c in cs)
            cls = "always" if k_ == len(cs) else "never" if k_ == 0 else "separating"
            out.append({"budget": b, "task": t, "resolved": k_, "cells": len(cs), "class": cls})
    return out


_HUNK = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@")


def bug_lines(patch: str) -> dict[str, set[int]]:
    """New-side (buggy file) line numbers the bug patch adds, per file; a pure
    deletion marks the line after it."""
    out: dict[str, set[int]] = defaultdict(set)
    path, n = "", 0
    for line in patch.splitlines():
        if line.startswith("+++ "):
            path = line[4:].strip()
            path = path[2:] if path.startswith("b/") else path
            continue
        m = _HUNK.match(line)
        if m:
            n = int(m.group(1))
            continue
        if not path or line.startswith(("--- ", "diff ", "index ")):
            continue
        if line.startswith("+"):
            out[path].add(n)
            n += 1
        elif line.startswith("-"):
            out[path].add(n)
        elif line.startswith(" ") or line == "":
            n += 1
    return dict(out)


_CAND = re.compile(r"^(?P<path>.+):(?P<a>\d+)-(?P<b>\d+) (?P<name>.+)$")


def is_buggy(cand: str, lines: dict[str, set[int]]) -> bool:
    m = _CAND.match(cand)
    if not m:
        return False
    a, b = int(m["a"]), int(m["b"])
    return any(a <= n <= b for n in lines.get(m["path"], ()))


def localizations(run: Run) -> list[tuple[Any, list[str]]]:
    """(rollout or None for TS, ranked ids) for every localize phase record."""
    return [
        (r.get("rollout"), list(r.get("ranked") or []))
        for r in run.of("phase")
        if r.get("phase") == "localize"
    ]


def cell_explore(run: Run, lines: dict[str, set[int]]) -> dict[str, Any]:
    """Per-cell exploratory fields (E2–E4)."""
    r = run.result
    k = run.key
    locs = localizations(run)
    hits = [any(is_buggy(c, lines) for c in ranked) for _, ranked in locs]
    resolved, oracle = bool(r["resolved"]), bool(r["oracle_any"])
    if k[1] == "TS":
        kept = bool(run.of("child"))
        visible_pass = float(r.get("selected_value") or 0.0) >= 1.0
        sel_hit = bool(hits) and hits[0]
    else:
        sel = r.get("selected_rollout")
        ends = [e for e in run.of("rollout_end") if e["rollout"] == sel]
        kept = any(a["outcome"] == "kept" for a in run.of("attempt") if a.get("rollout") == sel)
        visible_pass = bool(ends) and int(ends[0]["visible_failed"]) == 0
        sel_locs = [h for (ro, _), h in zip(locs, hits, strict=True) if ro == sel]
        sel_hit = bool(sel_locs) and sel_locs[0]
    phase = ""
    if not resolved:
        if hits and not any(hits):
            phase = "a_localization_missed"
        elif not kept:
            phase = "b_no_edit_kept"
        elif visible_pass:
            phase = "c_visible_pass_hidden_fail"
        else:
            phase = "d_partial_progress"
    return {
        "task": k[0],
        "method": k[1],
        "budget": k[2],
        "seed": k[3],
        "resolved": int(resolved),
        "oracle_any": int(oracle),
        "selection_loss": int(oracle and not resolved),
        "localizations": len(hits),
        "localization_hits": sum(hits),
        "all_missed": int(bool(hits) and not any(hits)),
        "selected_localization_hit": int(sel_hit),
        "failure_phase": phase,
        "reasons": " ".join(r["reasons"]),
    }


def group(rows: list[dict[str, Any]], fn: Any) -> list[dict[str, Any]]:
    g: dict[tuple[str, int], list[dict[str, Any]]] = defaultdict(list)
    for x in rows:
        g[(x["method"], x["budget"])].append(x)
    return [fn(m, b, g[(m, b)]) for m, b in sorted(g, key=lambda x: (method_order(x[0]), x[1]))]


def selection_table(cells: list[dict[str, Any]]) -> list[dict[str, Any]]:
    def f(m: str, b: int, xs: list[dict[str, Any]]) -> dict[str, Any]:
        return {
            "method": m,
            "budget": b,
            "cells": len(xs),
            "oracle_any": sum(x["oracle_any"] for x in xs),
            "resolved": sum(x["resolved"] for x in xs),
            "selection_loss": sum(x["selection_loss"] for x in xs),
        }

    return group(cells, f)


def localization_table(cells: list[dict[str, Any]]) -> list[dict[str, Any]]:
    def f(m: str, b: int, xs: list[dict[str, Any]]) -> dict[str, Any]:
        n = sum(x["localizations"] for x in xs)
        h = sum(x["localization_hits"] for x in xs)
        miss_cells = [x for x in xs if x["all_missed"]]
        sel_miss = [x for x in xs if not x["selected_localization_hit"]]
        return {
            "method": m,
            "budget": b,
            "localizations": n,
            "miss_rate": round(1 - h / n, 3) if n else "",
            "cells_all_missed": len(miss_cells),
            "resolved_when_all_missed": sum(x["resolved"] for x in miss_cells),
            "cells_selected_missed": len(sel_miss),
            "resolved_when_selected_missed": sum(x["resolved"] for x in sel_miss),
        }

    return group(cells, f)


def failure_table(cells: list[dict[str, Any]]) -> list[dict[str, Any]]:
    cats = ["a_localization_missed", "b_no_edit_kept", "c_visible_pass_hidden_fail", "d_partial_progress"]

    def f(m: str, b: int, xs: list[dict[str, Any]]) -> dict[str, Any]:
        un = [x for x in xs if not x["resolved"]]
        c = Counter(x["failure_phase"] for x in un)
        reasons = Counter(why for x in un for why in set(x["reasons"].split()))
        return {
            "method": m,
            "budget": b,
            "unresolved": len(un),
            **{k: c.get(k, 0) for k in cats},
            "unresolved_cells_by_stop_reason": " ".join(f"{k}:{v}" for k, v in sorted(reasons.items())),
        }

    return group(cells, f)


def write_csv(path: Path, rows: list[dict[str, Any]]) -> None:
    with path.open("w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=list(rows[0]) if rows else [])
        w.writeheader()
        w.writerows(rows)


def build(root: Path, tasks_dir: Path) -> dict[str, Any]:
    runs, unfinished, dups = load_runs(root / "raw")
    grid = json.loads((root / "grid.json").read_text())
    integ = integrity(runs, grid, unfinished, dups)
    (root / "integrity.txt").write_text("".join(x + "\n" for x in integ))
    pt = per_task(runs)
    write_csv(root / "per_task.csv", pt)
    co = costs(runs)
    write_csv(root / "costs.csv", co)
    lines = {t: bug_lines((tasks_dir / t / "bug.patch").read_text()) for t in sorted({k[0] for k in runs})}
    cells = [cell_explore(r, lines[k[0]]) for k, r in sorted(runs.items())]
    write_csv(root / "explore_cells.csv", cells)
    et = explore_tasks(runs)
    write_csv(root / "explore_tasks.csv", et)
    sel, loc, fail = selection_table(cells), localization_table(cells), failure_table(cells)
    write_csv(root / "explore_selection.csv", sel)
    write_csv(root / "explore_localization.csv", loc)
    write_csv(root / "explore_failure.csv", fail)
    return {
        "integrity": integ,
        "per_task": pt,
        "costs": co,
        "ir4": ir4_check(runs),
        "tasks": et,
        "selection": sel,
        "localization": loc,
        "failure": fail,
    }


def main(argv: list[str]) -> int:
    if not argv:
        print("usage: python -m agent.rq3_report results/<platform>/rq3 [--tasks tasks]", file=sys.stderr)
        return 2
    root = Path(argv[0])
    tasks_dir = Path(argv[argv.index("--tasks") + 1]) if "--tasks" in argv else Path("tasks")
    r = build(root, tasks_dir)
    print("\n".join(r["integrity"]))
    for x in r["ir4"]:
        print(
            f"IR-4 B={x['budget']}: per seed {x['per_seed']}, "
            f"mean {x['mean_of_10']}/10, inside 2-7: {x['inside_2_7']}"
        )
    return 1 if any(x.startswith("EXCEPTION") for x in r["integrity"]) else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
