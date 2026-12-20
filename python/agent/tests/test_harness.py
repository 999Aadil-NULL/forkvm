"""Harness v2 (ADR-015): phases, edit checks, budget/step/truncation rules, and
end-to-end IR and TS runs against a local client that executes real git and
pytest in temporary repos (no VM, no LLM)."""

from __future__ import annotations

import itertools
import json
import re
import shutil
import subprocess
import threading
from pathlib import Path
from typing import Any

import pytest
from forkvm_sdk import ExecResult

from agent import harness as H
from agent import llm as L
from agent import rollout as R
from agent import tasks as T
from agent import tree_search as TS

WORK = "/work/toy"

LIB = '''"""Toy library."""


def helper(x):
    return x


def add(a, b):
    """Add two numbers.

    Longer description.
    More text.
    """
    return a - b


class Box:
    def size(self):
        return 1

    put = helper
'''

TEST_ISSUE = """from toy.lib import add


def test_add():
    assert add(2, 3) == 5


def test_add_zero():
    assert add(4, 0) == 4
"""

ISSUE = "# `add` subtracts\n\n`add(2, 3)` returns -1.\n\n**Where:** the bug is in `add` in `toy/lib.py`.\n"


class LocalClient:
    """Envs and nodes are directories; guest paths under WORK and /tmp are mapped."""

    def __init__(self, root: Path, base: Path) -> None:
        self.root = root
        self.nodes: dict[str, Path] = {"task-node": base}
        self.envs: dict[str, Path] = {}
        self._ids = itertools.count(1)
        self._lock = threading.Lock()

    def _map(self, env: str, s: str) -> str:
        d = self.envs[env]
        table = {WORK: str(d / "repo"), "/tmp/": str(d / "tmp") + "/"}
        return re.sub("|".join(map(re.escape, table)), lambda m: table[m.group(0)], s)

    def spawn(self, node: str, n: int = 1) -> list[str]:
        ids = []
        for _ in range(n):
            with self._lock:
                e = f"env{next(self._ids)}"
            d = self.root / e
            shutil.copytree(self.nodes[node], d, symlinks=True)
            self.envs[e] = d
            ids.append(e)
        return ids

    def checkpoint(self, env: str) -> str:
        with self._lock:
            nid = f"node{next(self._ids)}"
        d = self.root / nid
        shutil.copytree(self.envs[env], d, symlinks=True)
        self.nodes[nid] = d
        return nid

    def destroy_env(self, env: str) -> None:
        shutil.rmtree(self.envs.pop(env))

    def drop_node(self, node: str) -> None:
        shutil.rmtree(self.nodes.pop(node))

    def read_file(self, env: str, path: str) -> bytes:
        return Path(self._map(env, path)).read_bytes()

    def write_file(self, env: str, path: str, data: bytes | str, mode: int = 0o644) -> None:
        p = Path(self._map(env, path))
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(data.encode() if isinstance(data, str) else data)

    def sh(self, env: str, script: str, *, timeout_ms: int | None = None) -> ExecResult:
        r = subprocess.run(
            ["bash", "-c", self._map(env, script)], capture_output=True, text=True, timeout=120
        )
        return ExecResult(r.returncode, r.stdout, r.stderr, False, 0)


def make_base(tmp: Path) -> Path:
    base = tmp / "base"
    repo = base / "repo"
    (repo / "toy").mkdir(parents=True)
    (repo / "tests").mkdir()
    (base / "tmp").mkdir()
    (repo / "toy" / "__init__.py").write_text("")
    (repo / "toy" / "lib.py").write_text(LIB)
    (repo / "tests" / "test_issue.py").write_text(TEST_ISSUE)
    g = ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"]
    subprocess.run([*g[:3], "init", "-q"], check=True)
    subprocess.run([*g, "add", "-A"], check=True)
    subprocess.run([*g, "commit", "-qm", "task-start"], check=True)
    subprocess.run([*g[:3], "tag", "task-start"], check=True)
    return base


def toy_task() -> T.Task:
    meta = {
        "workdir": WORK,
        "tests_dir": "tests",
        "pythonpath": ".",
        "repo": "toy",
        "visible_reproducer": True,
    }
    return T.Task("toy-add", meta, ISSUE, "", ["tests/test_issue.py"], ["tests/test_issue.py"], Path("."))


class ScriptLLM:
    """Replies by phase (recognised from the prompt), with fake ``usage``."""

    model = "script"
    cache = False
    provider = "test"

    def __init__(self, replies: dict[str, list[str]], prompt_tokens: int = 300) -> None:
        self.replies = {k: list(v) for k, v in replies.items()}
        self.prompt_tokens = prompt_tokens
        self.calls: list[dict[str, Any]] = []
        self._lock = threading.Lock()

    def chat(
        self,
        messages: list[dict[str, str]],
        *,
        seed: int,
        temperature: float,
        max_tokens: int,
        response_format: dict[str, Any] | None = None,
    ) -> L.Completion:
        user = messages[-1]["content"]
        phase = (
            "localize"
            if "Candidate functions" in user
            else "hypothesize"
            if "State ONE new hypothesis" in user
            else "edit"
        )
        with self._lock:
            q = self.replies[phase]
            text = q.pop(0) if len(q) > 1 else q[0]
            self.calls.append(
                {
                    "phase": phase,
                    "temperature": temperature,
                    "max_tokens": max_tokens,
                    "schema": response_format,
                    "seed": seed,
                    "user": user,
                }
            )
        finish = "length" if text == "<TRUNC>" else "stop"
        return L.Completion(text, self.prompt_tokens, 20, 0, finish, 0.0)


def block(search: str, replace: str) -> str:
    return f"<<<<<<< SEARCH\n{search}\n=======\n{replace}\n>>>>>>> REPLACE\n"


GOOD = {
    "localize": ['{"candidates": ["c1"]}'],
    "hypothesize": ['{"function": "c1", "hypothesis": "add returns a-b because it subtracts"}'],
    "edit": [block("    return a - b", "    return a + b")],
}


class Rec:
    def __init__(self) -> None:
        self.rows: list[dict[str, Any]] = []

    def write(self, r: dict[str, Any]) -> None:
        self.rows.append(r)


@pytest.fixture
def setup(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> tuple[LocalClient, T.Task]:
    monkeypatch.setattr(H, "AST_PATH", "/tmp/forkvm_ast.py")
    return LocalClient(tmp_path, make_base(tmp_path)), toy_task()


# -- pure functions ---------------------------------------------------------------
def fn(**kw: Any) -> H.Fn:
    d = {
        "id": "c1",
        "file": "toy/lib.py",
        "qualname": "add",
        "name": "add",
        "cls": "",
        "start": 8,
        "end": 15,
        "sig": "def add(a, b):",
        "doc": "",
        "docrange": None,
    }
    return H.Fn(**{**d, **kw})


def test_check_edit_errors_are_specific() -> None:
    lines = LIB.splitlines()
    f = fn()
    assert H.check_edit(lines, f, H.Edit("    return a - b", "    return a + b")) == ""
    assert "not found" in H.check_edit(lines, f, H.Edit("    return a * b", "x"))
    assert "outside add" in H.check_edit(lines, f, H.Edit("    return x", "    return 0"))
    assert "whitespace" in H.check_edit(lines, f, H.Edit("      return a - b", "      return a + b"))
    assert "identical" in H.check_edit(lines, f, H.Edit("    return a - b", "    return a - b"))


def test_parse_edit_strips_copied_line_numbers() -> None:
    e = H.parse_edit("```\n" + block("   15      return a - b", "   15      return a + b") + "```")
    assert e is not None and e.search == "    return a - b" and e.replace == "    return a + b"
    assert H.parse_edit("no block here") is None


def test_gutter_stripped_and_marker_rejected() -> None:
    # the dev E defect: SEARCH copied the numbered view including an omission marker
    e = H.parse_edit(
        block("  586  def add(a, b):\n       … docstring lines 9-12 omitted …\n  604      return a - b", "x")
    )
    assert e is not None and "omission marker" in H.check_edit(LIB.splitlines(), fn(), e)
    e = H.parse_edit(block("   15      return a - b", "   15      return a + b"))
    assert e is not None and (e.search, e.replace) == ("    return a - b", "    return a + b")
    e = H.parse_edit(block("   15      return a - b", "    return a + b"))  # REPLACE without gutter kept
    assert e is not None and e.replace == "    return a + b"
    e = H.parse_edit(block("    x = 1\n   15      return a - b", "y"))  # not every line: no stripping
    assert e is not None and e.search.endswith("   15      return a - b")


def test_keep_rule_is_shared() -> None:
    assert H.gained(37, 2, 38, 1) and H.gained(37, 2, 37, 1)
    assert not H.gained(37, 2, 37, 2) and not H.gained(37, 2, 36, 0)


def test_rank_candidates_mentions_aliases_and_ids() -> None:
    fns = [
        fn(name="helper", qualname="helper", start=4, end=5, used_as=["Box.put"]),
        fn(),
        fn(name="size", qualname="Box.size", cls="Box", start=18, end=19),
    ]
    ranked = H.rank_candidates(fns, ISSUE + " See `Box`.", "")
    assert [f.qualname for f in ranked][0] == "add" and ranked[0].id == "c1"
    assert {"helper", "Box.size"} <= {f.qualname for f in ranked}  # alias of a mentioned class counts


def test_asker_budget_steps_truncation_and_phase_settings() -> None:
    llm = ScriptLLM({"localize": ["<TRUNC>"], "hypothesize": ["{}"], "edit": ["x"]})
    rec = Rec()
    a = H.Asker(llm, rec, budget=100_000, s_max=2, deadline=L.Deadline(llm, 900))
    c, trunc = a.ask("localize", "Candidate functions", seed=1, depth=0, schema={"type": "object"})
    assert trunc and rec.rows[-1]["truncated"] is True
    assert llm.calls[-1]["temperature"] == 0.3 and llm.calls[-1]["max_tokens"] == H.PHASE_CAP["localize"]
    assert llm.calls[-1]["schema"]["type"] == "json_schema"
    with pytest.raises(H.Stop, match="steps"):
        a.ask("edit", "x", seed=2, depth=2)
    small = H.Asker(llm, rec, budget=500, s_max=60, deadline=L.Deadline(llm, 900))
    with pytest.raises(H.Stop, match="budget"):
        small.ask("edit", "y" * 3000, seed=3, depth=0)  # est. prompt + 1500 cap > 500


# -- end to end ---------------------------------------------------------------------
def test_ir_v2_resolves_and_reverts_no_gain_edits(setup: tuple[LocalClient, T.Task], tmp_path: Path) -> None:
    client, task = setup
    replies = dict(GOOD)
    replies["edit"] = [
        block("    return a - b", "    return a * b"),  # compiles, no gain -> reverted
        block("    return a ++ b +", "x"),  # not found -> retry
        block("    return a - b", "    return a + b"),
    ]
    llm = ScriptLLM(replies)
    s = R.Settings(100_000, 1, 0, 60, 900.0, harness="v2")
    rec = Rec()
    cand = H.run_one(llm, client, task, "task-node", s, 0, L.Deadline(llm, 900), rec)
    assert cand.submitted and cand.reason == "submit" and cand.value == 1.0
    assert "+    return a + b" in cand.patch
    outcomes = [r["outcome"] for r in rec.rows if r["type"] == "attempt"]
    assert outcomes == ["reverted", "kept"]
    phases = [r["phase"] for r in rec.rows if r["type"] == "step"]
    assert phases == ["localize", "hypothesize", "edit", "hypothesize", "edit", "edit"]
    assert cand.tokens == sum(
        r["prompt_tokens"] + r["completion_tokens"] for r in rec.rows if r["type"] == "step"
    )
    edit_prompts = [c["user"] for c in llm.calls if c["phase"] == "edit"]
    assert "rejected" in edit_prompts[2] and "Previous attempts" in edit_prompts[1]
    assert "#1 add:" in edit_prompts[1] and "reverted" in edit_prompts[1]  # one-line history, not transcript
    # amendment 2 (23): edit view = exact source (full docstring, no gutter);
    # hypothesize keeps the compact numbered view
    assert "    Longer description.\n" in edit_prompts[0] and "docstring lines" not in edit_prompts[0]
    assert "    return a - b" in edit_prompts[0] and "   14      return" not in edit_prompts[0]
    hyp_prompt = next(c["user"] for c in llm.calls if c["phase"] == "hypothesize")
    assert "docstring lines" in hyp_prompt and "   14      return a - b" in hyp_prompt
    assert client.envs == {}


def test_ir_v2_stops_on_step_cap(setup: tuple[LocalClient, T.Task]) -> None:
    client, task = setup
    llm = ScriptLLM({**GOOD, "edit": [block("    return nope", "x")]})
    rec = Rec()
    cand = H.run_one(
        llm,
        client,
        task,
        "task-node",
        R.Settings(100_000, 1, 0, 9, 900.0, harness="v2"),
        0,
        L.Deadline(llm, 900),
        rec,
    )
    assert cand.reason == "steps" and cand.steps == 9 and not cand.submitted and cand.value < 1.0


def test_ts_v2_resolves_and_cleans_up(setup: tuple[LocalClient, T.Task], tmp_path: Path) -> None:
    client, task = setup
    replies = dict(GOOD)
    replies["hypothesize"] = [
        '{"function": "c1", "hypothesis": "add multiplies"}',
        '{"function": "c1", "hypothesis": "add returns a-b because it subtracts"}',
        '{"function": "c1", "hypothesis": "add returns a-b because it subtracts"}',  # duplicate
    ]
    replies["edit"] = [
        block("    return a - b", "    return a * b"),
        block("    return a - b", "    return a + b"),
    ]
    llm = ScriptLLM(replies)
    s = R.Settings(20_000, 1, 0, 60, 900.0, harness="v2")
    graded: list[str] = []

    def grade_fn(c: Any, t: T.Task, node: str) -> Any:
        graded.append(node)
        ok = "a + b" in (c.nodes[node] / "repo" / "toy" / "lib.py").read_text()
        return type("Run", (), {"ok": ok})()

    out = tmp_path / "out"
    r = TS.run_method(
        llm, client, task, s, out, p=TS.Params(k0=3, k_max=3, parallel=2), node="task-node", grade_fn=grade_fn
    )
    assert r["resolved"] and r["harness"] == "v2" and r["candidates"] >= 1 and r["duplicates"] >= 1
    # amendment 2 (25): the no-gain edit (a * b) makes no child, like IR's revert
    assert r["no_gain"] >= 1 and r["children"] == r["candidates"]
    rows = [json.loads(x) for x in next(out.glob("*.jsonl")).read_text().splitlines()]
    assert [x["phase"] for x in rows if x["type"] == "step"][0] == "localize"  # once, at the root
    assert r["tokens"] == sum(
        x["prompt_tokens"] + x["completion_tokens"] for x in rows if x["type"] == "step"
    )
    assert client.envs == {} and set(client.nodes) == {"task-node"}
