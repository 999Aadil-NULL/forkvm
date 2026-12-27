"""Unit tests for agent.rq3_report (no VM, no LLM)."""

from __future__ import annotations

import json
from pathlib import Path

from agent import rq3_report as q

PATCH = """diff --git a/src/m.py b/src/m.py
--- a/src/m.py
+++ b/src/m.py
@@ -10,4 +10,5 @@ def f():
     a = 1
-    b = 2
+    b = 3
+    c = 4
     return a
@@ -40,3 +41,2 @@ def g():
     x = 1
-    y = 2
     return x
"""


def test_bug_lines_new_side() -> None:
    # +b=3 at new line 11, +c=4 at 12; the deletion in g marks new line 42
    assert q.bug_lines(PATCH) == {"src/m.py": {11, 12, 42}}


def test_is_buggy_overlap() -> None:
    lines = {"src/m.py": {11}}
    assert q.is_buggy("src/m.py:9-13 f", lines)
    assert not q.is_buggy("src/m.py:14-20 h", lines)
    assert not q.is_buggy("src/other.py:9-13 f", lines)
    assert not q.is_buggy("garbage", lines)


def rec(t: str, **kw: object) -> dict[str, object]:
    base = {"task": "t1", "method": kw.pop("method", "IR-2"), "budget": 1000, "seed": 0, "type": t}
    return {**base, **kw}


def write_run(raw: Path, name: str, recs: list[dict[str, object]]) -> None:
    raw.mkdir(parents=True, exist_ok=True)
    (raw / name).write_text("".join(json.dumps(r) + "\n" for r in recs))


def ir_run(
    tokens: tuple[int, int], resolved: bool, ranked: str = "src/m.py:9-13 f"
) -> list[dict[str, object]]:
    return [
        rec("config", llm_cache=False),
        rec("phase", phase="localize", ranked=[ranked], rollout=0),
        rec("step", prompt_tokens=tokens[0] - 10, completion_tokens=10, total_tokens=tokens[0], rollout=0),
        rec("attempt", outcome="kept", rollout=0),
        rec("rollout_end", rollout=0, tokens=tokens[0], steps=1, visible_failed=0),
        rec("phase", phase="localize", ranked=[ranked], rollout=1),
        rec("step", prompt_tokens=tokens[1] - 5, completion_tokens=5, total_tokens=0, rollout=1),
        rec("rollout_end", rollout=1, tokens=tokens[1], steps=1, visible_failed=2),
        rec(
            "result",
            resolved=resolved,
            oracle_any=True,
            tokens=sum(tokens),
            selected_rollout=1,
            reasons=["submit", "budget"],
            wall_s=1.0,
            model="m",
            provider="p",
            harness="v2",
            llm_cache=False,
        ),
    ]


def test_integrity_and_explore(tmp_path: Path) -> None:
    raw = tmp_path / "raw"
    write_run(raw, "a.jsonl", ir_run((300, 200), resolved=False))
    write_run(raw, "b.jsonl", ir_run((300, 200), resolved=True))  # same cell later: a duplicate
    write_run(raw, "c.jsonl", [rec("config")])  # unfinished
    runs, unfinished, dups = q.load_runs(raw)
    assert list(runs) == [("t1", "IR-2", 1000, 0)] and unfinished == ["c.jsonl"] and dups == ["b.jsonl"]
    grid = {"tasks": ["t1"], "methods": ["IR-2"], "budgets": [1000], "seeds": [0, 1], "steps": 60}
    lines = q.integrity(runs, grid, unfinished, dups)
    assert "EXCEPTION missing cell ('t1', 'IR-2', 1000, 1)" in lines
    assert "EXCEPTION duplicate run b.jsonl" in lines
    assert not any("mismatch" in x or "over" in x and x.startswith("EXCEPTION") for x in lines)
    cell = q.cell_explore(runs[("t1", "IR-2", 1000, 0)], {"src/m.py": {11}})
    # selected rollout 1 kept nothing; oracle passed but selected did not
    assert cell["selection_loss"] == 1 and cell["failure_phase"] == "b_no_edit_kept"
    assert cell["localizations"] == 2 and cell["localization_hits"] == 2


def test_integrity_flags_over_budget_and_mismatch(tmp_path: Path) -> None:
    raw = tmp_path / "raw"
    recs = ir_run((700, 400), resolved=True)
    recs[-1]["tokens"] = 1101  # steps say 1100
    write_run(raw, "a.jsonl", recs)
    runs, u, d = q.load_runs(raw)
    grid = {"tasks": ["t1"], "methods": ["IR-2"], "budgets": [1000], "seeds": [0], "steps": 60}
    lines = q.integrity(runs, grid, u, d)
    assert any(x.startswith("EXCEPTION token mismatch") for x in lines)
    assert any(x.startswith("EXCEPTION over budget") for x in lines)
    assert any("spent 700 > B/N = 500" in x for x in lines)


def test_failure_phase_localization_missed(tmp_path: Path) -> None:
    raw = tmp_path / "raw"
    write_run(raw, "a.jsonl", ir_run((300, 200), resolved=False, ranked="src/m.py:30-35 h"))
    runs, _, _ = q.load_runs(raw)
    cell = q.cell_explore(next(iter(runs.values())), {"src/m.py": {11}})
    assert cell["all_missed"] == 1 and cell["failure_phase"] == "a_localization_missed"


def test_ts_visible_pass_hidden_fail(tmp_path: Path) -> None:
    raw = tmp_path / "raw"
    write_run(
        raw,
        "t.jsonl",
        [
            rec("phase", method="TS", phase="localize", ranked=["src/m.py:9-13 f"]),
            rec("child", method="TS", node=1),
            rec(
                "result",
                method="TS",
                resolved=False,
                oracle_any=False,
                tokens=0,
                selected_value=1.0,
                reasons=["frontier"],
                wall_s=1.0,
                max_depth=3,
            ),
        ],
    )
    runs, _, _ = q.load_runs(raw)
    cell = q.cell_explore(next(iter(runs.values())), {"src/m.py": {11}})
    assert cell["failure_phase"] == "c_visible_pass_hidden_fail" and cell["selection_loss"] == 0
    assert q.ir4_check(runs) == []  # no IR-4 cells → no rows
