"""RQ3a pass 1 (ADR-019): ``RecordedLLM`` and the recorded-trace replay, on the
harness tests' local client (real git and pytest in temporary repos; no VM, no LLM)."""

from __future__ import annotations

import base64
from pathlib import Path
from typing import Any

import pytest

from agent import harness as H
from agent import llm as L
from agent import replay as P
from agent import rollout as R
from agent import tasks as T
from agent.tests.test_harness import (  # noqa: F401 - host_scope: autouse fixture (no systemd scope)
    GOOD,
    LocalClient,
    Rec,
    ScriptLLM,
    block,
    host_scope,
    make_base,
    toy_task,
)

SETTINGS = R.Settings(100_000, 1, 0, 60, 900.0, harness="v2")


def step(phase: str, seed: int, reply: str = "r") -> dict[str, Any]:
    return {
        "type": "step",
        "phase": phase,
        "seed": seed,
        "max_tokens": H.PHASE_CAP[phase],
        "reply": reply,
        "prompt_tokens": 10,
        "completion_tokens": 2,
        "finish_reason": "stop",
    }


def ask(llm: P.RecordedLLM, phase: str, seed: int) -> L.Completion:
    rf = None if phase == "edit" else {"type": "json_schema", "json_schema": {"name": phase}}
    return llm.chat(
        [],
        seed=seed,
        temperature=H.PHASE_TEMPERATURE[phase],
        max_tokens=H.PHASE_CAP[phase],
        response_format=rf,
    )


def test_recorded_llm_serves_the_log_in_order_and_fails_loudly() -> None:
    seen: list[int] = []
    llm = P.RecordedLLM([step("localize", 7, "a"), step("edit", 8, "b")], on_request=seen.append)
    c = ask(llm, "localize", 7)
    assert (c.text, c.tokens, c.finish_reason) == ("a", 12, "stop")
    with pytest.raises(P.ReplayMismatch, match="seed"):
        ask(llm, "edit", 9)  # wrong seed
    with pytest.raises(P.ReplayMismatch, match="phase"):
        ask(llm, "hypothesize", 8)  # wrong phase
    assert ask(llm, "edit", 8).text == "b"
    with pytest.raises(P.ReplayMismatch, match="beyond"):
        ask(llm, "edit", 9)
    assert seen == [1, 2] and llm.served == 2


@pytest.fixture
def recorded(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> tuple[P.Trace, T.Task, Path]:
    """A real harness-v2 rollout on the toy repo: one reverted edit, then a kept fix."""
    monkeypatch.setattr(H, "AST_PATH", "/tmp/forkvm_ast.py")
    base = make_repo(tmp_path / "orig")
    client, task = LocalClient(tmp_path / "orig", base), toy_task()
    replies = dict(GOOD)
    replies["edit"] = [
        block("    return a - b", "    return a * b"),  # no gain -> reverted
        block("    return a - b", "    return a + b"),  # kept
    ]
    llm = ScriptLLM(replies)
    rec = Rec()
    cand = H.run_one(llm, client, task, "task-node", SETTINGS, 0, L.Deadline(llm, 900), rec)
    assert cand.reason == "submit" and "+    return a + b" in cand.patch
    rows = rec.rows
    trace = P.Trace(
        name="toy",
        spec=P.TraceSpec("toy-add", 1, 100_000, 0, 0),
        file=Path("toy.jsonl"),
        settings=vars(SETTINGS),
        steps=[r for r in rows if r["type"] == "step"],
        attempts=[r for r in rows if r["type"] == "attempt"],
        phases=[r for r in rows if r["type"] == "phase"],
        end=next(r for r in rows if r["type"] == "rollout_end"),
    )
    return trace, task, tmp_path


def make_repo(root: Path) -> Path:
    """The harness tests' toy repo, ignoring ``__pycache__`` as the task repos do
    (``py_compile`` in the edit check writes mtime-stamped .pyc files)."""
    base = make_base(root)
    (base / "repo" / ".git" / "info" / "exclude").write_text("__pycache__/\n")
    return base


def replay(trace: P.Trace, task: T.Task, root: Path) -> tuple[dict[str, Any], P.Script]:
    script = P.Script()
    client = P.RecordingClient(LocalClient(root, make_repo(root)), script)
    return P.replay_rollout(trace, client, task, "task-node"), script


def test_replay_reproduces_the_rollout_and_its_kept_edit(recorded: tuple[P.Trace, T.Task, Path]) -> None:
    trace, task, tmp = recorded
    verdict, script = replay(trace, task, tmp / "replay")
    assert verdict["reproduced"], verdict["differences"]
    assert verdict["kept_attempts"] == [2] and verdict["served"] == len(trace.steps)
    # one op list per request; the reproduce run (tests + AST script) is in step 1
    assert len(script.steps) == len(trace.steps) == 5
    assert any(op["op"] == "exec" and "pytest" in " ".join(op["argv"]) for op in script.steps[0])
    writes = [
        base64.b64decode(script.blobs[op["blob"]]).decode()
        for ops in script.steps
        for op in ops
        if op["op"] == "write" and op["path"].endswith("toy/lib.py")
    ]
    # reverted edit, its revert, kept fix: the kept file state is exact
    assert ["a * b" in w for w in writes] == [True, False, False]
    assert "return a + b" in writes[-1] and "return a - b" not in writes[-1]
    assert script.probe and all(op["op"] == "exec" for op in script.probe)
    assert script.setup == []  # the task node came from the test, not from build_node


def test_a_cut_edit_reply_makes_the_replay_fail_loudly(recorded: tuple[P.Trace, T.Task, Path]) -> None:
    """The D2/D3 case: a logged edit reply cut at 2 000 characters no longer
    parses, so the harness sends an edit retry that is not in the log."""
    trace, task, tmp = recorded
    i = next(k for k, s in enumerate(trace.steps) if s["phase"] == "edit")
    trace.steps[i] = {**trace.steps[i], "reply": trace.steps[i]["reply"][:20]}
    assert not P.check_log(trace)["replayable"] or len(trace.steps[i]["reply"]) < 2000
    verdict, _ = replay(trace, task, tmp / "replay")
    assert not verdict["reproduced"]
    assert "ReplayMismatch" in verdict["differences"][0] and "seed" in verdict["differences"][0]


def test_check_log_flags_cut_edit_replies_that_no_longer_parse() -> None:
    cut = block("x" * 1990, "y")[:2000]
    trace = P.Trace(
        "t",
        P.TraceSpec("x", 1, 1, 0, 0),
        Path("x"),
        {},
        [step("edit", 1, cut), step("edit", 2, block("a", "b") + "z" * 2000)],
        [],
        [],
        {},
    )
    r = P.check_log(trace)
    assert r["cut_replies"] == [
        {"request": 1, "phase": "edit", "edit_parses": False},
        {"request": 2, "phase": "edit", "edit_parses": True},
    ]
    assert not r["replayable"] and "request 1" in r["why_not"][0]


def test_points_follow_adr_019() -> None:
    assert P.points_of(24) == [1, 5, 10, 20, 24]
    assert P.points_of(60) == [1, 5, 10, 20, 30, 60]
    assert P.points_of(32) == [1, 5, 10, 20, 30, 32]
    # amendment 1: D1, D3, D4, L1, L2
    assert sum(len(P.points_of(n)) for n in (24, 21, 13, 60, 32)) == 26
    assert set(P.TRACES) == {"D1", "D3", "D4", "L1", "L2"}


def test_only_the_accepted_difference_is_tolerated(recorded: tuple[P.Trace, T.Task, Path]) -> None:
    """ADR-019 amendment 1: D3 may differ from its log in exactly one stated attempt."""
    trace, task, tmp = recorded
    a0 = trace.attempts[0]
    trace.attempts[0] = {**a0, "outcome": "kept"}  # the log now disagrees with what replay will do
    verdict, _ = replay(trace, task, tmp / "r1")
    assert not verdict["reproduced"] and len(verdict["differences"]) == 1
    diff = verdict["differences"][0]
    trace.spec = P.TraceSpec("toy-add", 1, 100_000, 0, 0, accepted=(diff,))
    verdict, _ = replay(trace, task, tmp / "r2")
    assert verdict["reproduced"] and verdict["accepted_differences"] == [diff]
    trace.spec = P.TraceSpec("toy-add", 1, 100_000, 0, 0, accepted=(diff + " ",))
    verdict, _ = replay(trace, task, tmp / "r3")
    assert not verdict["reproduced"]
