"""M8 acceptance (MILESTONES): tree search with a deterministic fake LLM on a
toy task where only one of three first actions can succeed. No VM, no
endpoint: ``FakeOrchestrator`` stands in for the orchestrator."""

from __future__ import annotations

import json
import math
from pathlib import Path
from typing import Any

import pytest

from agent import grade as G
from agent import llm as L
from agent import rollout as R
from agent import tasks as T
from agent import tree_search as TS
from agent.fake_env import FakeOrchestrator

A_PY = "/work/r/a.py"
FIRST = {
    0: '<write_file path="a.py"><old>x = 1</old><new>x = 3</new></write_file>',  # wrong
    1: '<write_file path="a.py"><old>x = 1</old><new>x = 2</new></write_file>',  # the fix
    2: "<bash>ls</bash>",  # harmless, no progress
}


class ToyLLM:
    """First action chosen by ``seed % 3``; afterwards: run the tests, submit once they pass."""

    model = "toy"
    cache = False

    def __init__(self) -> None:
        self.total = 0
        self.calls = 0

    def chat(
        self, messages: list[dict[str, str]], *, seed: int, temperature: float, max_tokens: int
    ) -> L.Completion:
        self.calls += 1
        if not any(m["role"] == "assistant" for m in messages):
            text = FIRST[seed % 3]
        elif "1 passed" in messages[-1]["content"]:
            text = "done <submit/>"
        else:
            text = "<run_visible_tests/>"
        p = sum(len(m["content"]) for m in messages) // 3
        c = min(max_tokens, 20)
        self.total += p + c
        return L.Completion(text, p, c, 0, "stop", 0.0)


def toy_task() -> T.Task:
    meta = {
        "workdir": "/work/r",
        "tests_dir": "tests",
        "pythonpath": ".",
        "repo": "r",
        "visible_reproducer": True,
    }
    return T.Task(
        "toy", meta, "Bug: x should be 2.", "", ["tests/test_issue.py"], ["tests/test_hidden.py"], Path(".")
    )


def fixed(files: dict[str, bytes]) -> bool:
    return files.get(A_PY) == b"x = 2\n"


def fake() -> FakeOrchestrator:
    return FakeOrchestrator({A_PY: b"x = 1\n"}, fixed, max_live_envs=8)


def fake_grade(client: FakeOrchestrator, task: T.Task, node: str) -> G.TestRun:
    ok = fixed(client.nodes[node])
    return G.TestRun(ok, int(ok), int(not ok), "", 0.0)


def records(d: Path) -> list[dict[str, Any]]:
    (f,) = d.glob("*.jsonl")
    return [json.loads(x) for x in f.read_text().splitlines()]


def test_widen_and_priority_follow_section_9() -> None:
    p = TS.Params()
    assert [TS.widen(n, p) for n in range(4)] == [3, 5, 6, 6]
    root = TS.SNode(0, None, 0, [], [])
    root.N = 3
    child = TS.SNode(1, root, 2, [], [])
    child.V, child.N = 0.5, 1
    want = 0.5 + 0.5 * math.sqrt(math.log(4) / 2) - 0.02 * 2
    assert TS.priority(child, p) == pytest.approx(want)


def test_ts_finds_fix_ir1_wrong_seed_does_not(tmp_path: Path) -> None:
    """MILESTONES M8 acceptance, all three parts."""
    s = R.Settings(budget=20_000, n=1, seed=0, steps=8)
    # IR-1, seed 0: first request seed 0 → the wrong edit, never recovers.
    ir_llm, ir_env = ToyLLM(), fake()
    ir = R.run_method(ir_llm, ir_env, toy_task(), s, tmp_path / "ir", node="task-node", grade_fn=fake_grade)  # type: ignore[arg-type]
    assert ir["resolved"] is False and ir["oracle_any"] is False
    # TS, same budget and seed: the first expansion's three seeds cover all three actions.
    llm, env = ToyLLM(), fake()
    r = TS.run_method(llm, env, toy_task(), s, tmp_path / "ts", node="task-node", grade_fn=fake_grade)  # type: ignore[arg-type]
    assert r["resolved"] is True and r["tokens"] <= s.budget
    # Token accounting matches the fake LLM's counter exactly.
    rs = records(tmp_path / "ts")
    steps = [x for x in rs if x["type"] == "step"]
    assert len(steps) == llm.calls == r["requests"]
    assert sum(x["prompt_tokens"] + x["completion_tokens"] for x in steps) == llm.total == r["tokens"]
    assert steps[-1]["tokens_spent"] == llm.total
    # Only the task's base node is left, and no env.
    assert set(env.nodes) == {"task-node"} and env.envs == {}
    assert env.stats().nodes == 1 and env.stats().live_envs == 0
    assert "x = 2" in r["selected_patch"]


def test_ts_never_exceeds_budget_and_cleans_up(tmp_path: Path) -> None:
    class Stubborn(ToyLLM):  # never fixes anything
        def chat(self, messages: list[dict[str, str]], **kw: Any) -> L.Completion:
            c = super().chat(messages, **kw)
            return L.Completion(
                f"<bash>echo {kw['seed']}</bash>", c.prompt_tokens, c.completion_tokens, 0, "stop", 0
            )

    llm, env = Stubborn(), fake()
    s = R.Settings(budget=6_000, n=1, seed=3, steps=30)
    r = TS.run_method(llm, env, toy_task(), s, tmp_path, node="task-node", grade_fn=fake_grade)  # type: ignore[arg-type]
    assert r["reasons"] == ["budget"] and r["tokens"] == llm.total <= s.budget
    assert r["resolved"] is False and r["candidates"] == 0  # no candidate: best held node is graded
    assert set(env.nodes) == {"task-node"} and env.envs == {}


def test_duplicates_are_charged_and_hot_path_skips_spawn(tmp_path: Path) -> None:
    class Same(ToyLLM):  # every seed proposes the same first action: one distinct child per expansion
        def chat(self, messages: list[dict[str, str]], **kw: Any) -> L.Completion:
            return super().chat(messages, **{**kw, "seed": 1})

    llm, env = Same(), fake()
    s = R.Settings(budget=50_000, n=1, seed=0, steps=8)
    r = TS.run_method(llm, env, toy_task(), s, tmp_path, node="task-node", grade_fn=fake_grade)  # type: ignore[arg-type]
    rs = records(tmp_path)
    steps = [x for x in rs if x["type"] == "step"]
    assert r["resolved"] is True
    assert r["duplicates"] == sum(x["duplicate"] for x in steps) >= 2  # root: 3 requests, 1 distinct
    assert sum(x["prompt_tokens"] + x["completion_tokens"] for x in steps) == llm.total == r["tokens"]
    children = [x for x in rs if x["type"] == "child"]
    assert all(c["hot"] for c in children)
    # Root expansion spawned one env; the hot child's expansion ran in that env (no second spawn).
    assert r["hot_steps"] >= 1 and env.counters["spawn"] < len(children) + 1
    assert set(env.nodes) == {"task-node"} and env.envs == {}


def test_frontier_is_capped_and_pruned_nodes_dropped(tmp_path: Path) -> None:
    class Varied(ToyLLM):
        def chat(self, messages: list[dict[str, str]], **kw: Any) -> L.Completion:
            c = super().chat(messages, **kw)
            return L.Completion(
                f"<bash>echo {kw['seed']}</bash>", c.prompt_tokens, c.completion_tokens, 0, "stop", 0
            )

    llm, env = Varied(), fake()
    s = R.Settings(budget=60_000, n=1, seed=0, steps=30)
    p = TS.Params(frontier_cap=4)
    r = TS.run_method(llm, env, toy_task(), s, tmp_path, p=p, node="task-node", grade_fn=fake_grade)  # type: ignore[arg-type]
    assert r["pruned"] > 0 and r["frontier_left"] <= 4
    assert env.peak_live <= p.k_max  # one expansion's children at a time
    assert set(env.nodes) == {"task-node"} and env.envs == {}
