"""Unit tests for agent.rq3_followup (no VM, no LLM)."""

from __future__ import annotations

import random

from agent import analyze as A
from agent import rq3_followup as F
from agent import rq3_report as Q


def run(children: list[tuple[int, int]], spr: int, resolved: bool) -> Q.Run:
    recs = [{"type": "child", "node": n, "parent": p} for n, p in children]
    res = {
        "type": "result",
        "task": "t",
        "method": "TS",
        "budget": 100_000,
        "seed": 0,
        "resolved": resolved,
        "reasons": ["solved"],
        "tokens": 50_000,
        "requests": 70,
        "max_depth": 5,
        "selected_path_requests": spr,
        "wall_s": 1.0,
    }
    return Q.Run("f", {}, res, [*recs, res])


def test_tree_levels_and_sensitivity_a() -> None:
    r = run([(1, 0), (2, 0), (3, 1), (4, 3)], spr=61, resolved=True)
    assert F.tree_levels(r) == {1: 1, 2: 1, 3: 2, 4: 3}
    c = F.persist_cell(r)
    assert c["max_tree_level"] == 3 and c["resolved"] == 1 and c["resolved_A"] == 0 and c["A_exact"] == 0
    c = F.persist_cell(run([(1, 0)], spr=60, resolved=True))
    assert c["resolved_A"] == 1 and c["A_exact"] == 1 and c["budget_used"] == 0.5
    assert F.persist_cell(run([], spr=0, resolved=False))["resolved_A"] == 0


def test_paired_family_reproduces_analyze_paired() -> None:
    rnd = random.Random(1)
    res = {}
    cells = {}
    for t in ("a", "b", "c", "d"):
        for m in ("IR-1", "IR-4", "IR-8", "TS"):
            for b in (50_000, 100_000):
                for s in (0, 1, 2):
                    v = rnd.random() < 0.5
                    res[(t, m, b, s)] = int(v)
                    cells[(t, m, b, s)] = {"resolved": int(v)}
    ours = F.paired_family(res, "TS", "x")
    ref = A.paired(cells)
    assert [(p["budget"], p["comparison"], p["mean_diff"], p["ci_lo"], p["ci_hi"]) for p in ours] == [
        (p["budget"], p["comparison"], p["mean_diff"], p["ci_lo"], p["ci_hi"]) for p in ref
    ]
