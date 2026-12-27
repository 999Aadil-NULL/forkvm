"""Harness v2 (ADR-015): phases, edit checks, budget/step/truncation rules, and
end-to-end IR and TS runs against a local client that executes real git and
pytest in temporary repos (no VM, no LLM)."""

from __future__ import annotations

import itertools
import json
import os
import re
import shutil
import subprocess
import threading
from pathlib import Path
from typing import Any

import pytest
from forkvm_sdk import ExecResult, ForkVMError

from agent import grade as G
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


@pytest.fixture(autouse=True)
def host_scope(request: pytest.FixtureRequest, monkeypatch: pytest.MonkeyPatch) -> None:
    """No systemd scope on the host: a SIGKILLed test stands for an OOM kill
    (the real cgroup cap is covered by the microVM tests below)."""
    if "kvm" not in request.node.name:
        mark = f"rc=$?; echo; echo '{G._OOM_MARK}'$([ $rc = 137 ] && echo 1 || echo 0); exit $rc"
        monkeypatch.setattr(G, "scoped", lambda cmd: f"({cmd}); {mark}")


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


# -- amendment 3: resource caps and crash recovery ------------------------------------
TWO_BUGS = """from toy.lib import add, helper


def test_add():
    assert add(2, 3) == 5


def test_helper():
    assert helper(1) == 2
"""
HOST_OOM = "    import os\n    os.kill(os.getpid(), 9)"
CRASH = "agent closed the connection before a terminal reply"


class CrashClient(LocalClient):
    """An env whose lib.py contains ``CRASH_ME`` dies when pytest runs in it."""

    message = CRASH

    def __init__(self, root: Path, base: Path) -> None:
        super().__init__(root, base)
        self.dead: set[str] = set()
        self.crashes = 0
        self.spawned_from: list[str] = []

    def spawn(self, node: str, n: int = 1) -> list[str]:
        self.spawned_from += [node] * n
        return super().spawn(node, n)

    def sh(self, env: str, script: str, *, timeout_ms: int | None = None) -> ExecResult:
        lib = (self.envs[env] / "repo" / "toy" / "lib.py").read_text()
        if env in self.dead or ("pytest" in script and "CRASH_ME" in lib):
            self.dead.add(env)
            self.crashes += 1
            raise ForkVMError(500, self.message)
        return super().sh(env, script, timeout_ms=timeout_ms)

    def destroy_env(self, env: str) -> None:
        super().destroy_env(env)
        if env in self.dead:
            raise ForkVMError(500, "firecracker already gone")


def two_bug_base(tmp: Path) -> Path:
    base = make_base(tmp)
    (base / "repo" / "tests" / "test_issue.py").write_text(TWO_BUGS)
    g = ["git", "-C", str(base / "repo"), "-c", "user.name=t", "-c", "user.email=t@t"]
    subprocess.run([*g, "commit", "-qam", "two bugs"], check=True)
    subprocess.run([*g, "tag", "-f", "task-start"], check=True, capture_output=True)
    return base


def two_bug_replies(bad: str) -> dict[str, list[str]]:
    """Fix ``helper`` (kept), then a bad ``add`` edit, then the good one."""
    return {
        "localize": ['{"candidates": ["c1", "c2"]}'],
        "hypothesize": [
            '{"function": "c1", "hypothesis": "helper returns x"}',
            '{"function": "c2", "hypothesis": "add loops"}',
            '{"function": "c2", "hypothesis": "add subtracts"}',
        ],
        "edit": [
            block("    return x", "    return x + 1"),
            block("    return a - b", bad),
            block("    return a - b", "    return a + b"),
        ],
    }


def two_bug_task() -> T.Task:
    t = toy_task()
    issue = "# `add` subtracts, `helper` returns its input\n\n`add(2, 3)` is -1; `add` in `toy/lib.py`.\n"
    return T.Task(t.id, t.meta, issue, "", t.visible_tests, t.hidden_tests, t.dir)


def ir(client: Any, llm: Any, task: T.Task, rec: Rec) -> Any:
    s = R.Settings(100_000, 1, 0, 60, 900.0, harness="v2")
    return H.run_one(llm, client, task, "task-node", s, 0, L.Deadline(llm, 900), rec)


def outcomes(rec: Rec) -> list[str]:
    return [r["outcome"] for r in rec.rows if r["type"] == "attempt"]


@pytest.fixture
def ast_tmp(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(H, "AST_PATH", "/tmp/forkvm_ast.py")


def test_ir_crash_is_a_failed_attempt_and_respawns_last_good_node(tmp_path: Path, ast_tmp: None) -> None:
    client = CrashClient(tmp_path, two_bug_base(tmp_path))
    llm = ScriptLLM(two_bug_replies("    return a * b  # CRASH_ME"))
    rec = Rec()
    cand = ir(client, llm, two_bug_task(), rec)
    assert outcomes(rec) == ["kept", "crashed", "kept"]
    assert cand.submitted and cand.value == 1.0 and cand.extra["crashes"] == 1 == client.crashes
    # respawned from the checkpoint of the kept helper edit, not from the task node
    assert client.spawned_from[0] == "task-node" and client.spawned_from[1] != "task-node"
    assert "+    return x + 1" in cand.patch and "+    return a + b" in cand.patch
    assert cand.tokens == sum(
        r["prompt_tokens"] + r["completion_tokens"] for r in rec.rows if r["type"] == "step"
    )
    last = [c["user"] for c in llm.calls if c["phase"] == "hypothesize"][-1]
    assert "candidate crashed sandbox" in last
    assert client.envs == {} and set(client.nodes) == {"task-node", cand.node}


def test_ts_crash_prunes_the_branch_and_search_continues(tmp_path: Path, ast_tmp: None) -> None:
    client = CrashClient(tmp_path, make_base(tmp_path))
    replies = {
        **GOOD,
        "hypothesize": [f'{{"function": "c1", "hypothesis": "h{i}"}}' for i in range(3)],
        "edit": [
            block("    return a - b", "    return a * b  # CRASH_ME"),
            block("    return a - b", "    return a + b"),
        ],
    }
    llm = ScriptLLM(replies)
    s = R.Settings(20_000, 1, 0, 60, 900.0, harness="v2")
    p = TS.Params(k0=1, k_max=3, parallel=2)

    def grade_fn(c: Any, t: T.Task, node: str) -> Any:
        return G.TestRun(True, 1, 0, "", 0.0)

    r = TS.run_method(llm, client, toy_task(), s, tmp_path / "out", p=p, node="task-node", grade_fn=grade_fn)
    assert r["crashes"] == 1 and r["resolved"] and r["candidates"] >= 1
    rows = [json.loads(x) for x in next((tmp_path / "out").glob("*.jsonl")).read_text().splitlines()]
    assert [x["outcome"] for x in rows if x["type"] == "discarded"] == ["crashed"]
    assert r["tokens"] == sum(
        x["prompt_tokens"] + x["completion_tokens"] for x in rows if x["type"] == "step"
    )
    assert client.envs == {} and set(client.nodes) == {"task-node"}


@pytest.mark.parametrize(
    ("bad", "reason"),
    [(HOST_OOM, "memory >"), ("    while True:\n        pass", "CPU time >")],
)
def test_capped_run_is_a_specific_failed_verify(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, ast_tmp: None, bad: str, reason: str
) -> None:
    monkeypatch.setattr(T, "TEST_CPU_S", 3)
    client = LocalClient(tmp_path, two_bug_base(tmp_path))
    llm = ScriptLLM(two_bug_replies(bad))
    rec = Rec()
    cand = ir(client, llm, two_bug_task(), rec)
    assert outcomes(rec) == ["kept", "limit", "kept"] and cand.value == 1.0
    assert cand.extra["limit_hits"] == 1 and cand.extra["crashes"] == 0
    last = [c["user"] for c in llm.calls if c["phase"] == "hypothesize"][-1]
    assert f"resource limit exceeded ({reason}" in last


def test_capped_run_never_counts_as_a_gain() -> None:
    card = H.Card("", "", [], passed=1, failed=2)
    assert H.accepts(card, G.TestRun(False, 2, 1, "", 0.0))
    assert not H.accepts(card, G.TestRun(False, 2, 1, "", 0.0, "memory > 1 MiB"))


def test_other_server_errors_stay_infrastructure_failures(tmp_path: Path) -> None:
    client = LocalClient(tmp_path, make_base(tmp_path))
    env = client.spawn("task-node")[0]
    for err in (ForkVMError(500, "disk full"), ForkVMError(429, CRASH)):  # env still answers / not a 500
        with pytest.raises(ForkVMError) as ei, G.candidate_ops(client, env):  # type: ignore[arg-type]
            raise err
        assert ei.value is err
    with pytest.raises(G.SandboxCrash), G.candidate_ops(client, env):  # type: ignore[arg-type]
        raise ForkVMError(500, CRASH)


def test_grading_a_candidate_that_kills_its_sandbox_is_unresolved(tmp_path: Path) -> None:
    client = CrashClient(tmp_path, make_base(tmp_path))
    lib = client.nodes["task-node"] / "repo" / "toy" / "lib.py"
    lib.write_text(LIB + "# CRASH_ME\n")

    class NoHidden(T.Task):
        def hidden_files(self) -> dict[str, bytes]:
            return {}

    t = toy_task()
    task = NoHidden(t.id, t.meta, t.issue, "", t.visible_tests, t.hidden_tests, t.dir)
    monkey_destroy = LocalClient.destroy_env
    client.destroy_env = lambda env: monkey_destroy(client, env)  # type: ignore[method-assign]
    run = G.grade(client, task, "task-node")  # type: ignore[arg-type]
    assert not run.ok and "candidate crashed sandbox" in run.output


# -- on real microVMs (FORKVM_KVM_TESTS=1, orchestrator running) ---------------------------
@pytest.mark.skipif(os.environ.get("FORKVM_KVM_TESTS") != "1", reason="FORKVM_KVM_TESTS != 1")
@pytest.mark.parametrize(
    ("bad", "outcome"),
    [
        ("    filler = map(window.append, chain(iterable, repeat(fillvalue)))", "limit"),
        ("    __import__('os').system('pkill -9 forkvm-agent')", "crashed"),
        ("    __import__('os').system('echo c > /proc/sysrq-trigger')", "crashed"),
    ],
    ids=["infinite-generator", "agent-killed", "vm-panic"],
)
def test_kvm_bad_edit_on_windowed_step_is_a_failed_attempt(bad: str, outcome: str) -> None:
    """The round-5 failure (an edit that makes ``windowed`` infinite) ends inside
    the guest's caps; edits that kill the agent or the whole VM cost one attempt."""
    from forkvm_sdk import Client

    task = T.load("mi-windowed-step")
    old = "    filler = map(window.append, chain(iterable, padding))"
    pad = "    padding = (fillvalue,) * (n - {0} if step >= n else step - {0})"
    llm = ScriptLLM(
        {
            "localize": ['{"candidates": ["c1"]}'],
            "hypothesize": [f'{{"function": "c1", "hypothesis": "h{i}"}}' for i in range(3)],
            "edit": [
                block(old, bad),
                block(pad.format(2), pad.format(1)),
            ],
        }
    )
    s = R.Settings(100_000, 1, 0, 60, 900.0, harness="v2")
    rec = Rec()
    with Client(os.environ.get("FORKVM_URL", "http://127.0.0.1:7878"), timeout=600) as client:
        node = T.task_node(client, task)
        cand = H.run_one(llm, client, task, node, s, 0, L.Deadline(llm, 900), rec)
        try:
            assert outcomes(rec) == [outcome, "kept"], rec.rows
            notes = [r["note"] for r in rec.rows if r["type"] == "attempt"]
            assert outcome != "limit" or notes[0].startswith("memory >"), notes
            print("first attempt:", notes[0])
            assert cand.value == 1.0 and G.grade(client, task, str(cand.node)).ok
        finally:
            client.drop_node(str(cand.node))


RESERVE = """    if not hasattr(windowed, "_reserved"):
        import mmap
        import time
        from concurrent.futures import ThreadPoolExecutor

        flags = mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS
        pool = ThreadPoolExecutor(32)
        list(pool.map(time.sleep, [0.05] * 64))
        windowed._reserved = [mmap.mmap(-1, 300 << 20, flags=flags) for _ in range(4)] + [pool]
        with open("/proc/self/status") as f:
            size = next(int(x.split()[1]) for x in f if x.startswith("VmSize"))
        assert size > 1_400_000, size
"""


@pytest.mark.skipif(os.environ.get("FORKVM_KVM_TESTS") != "1", reason="FORKVM_KVM_TESTS != 1")
def test_kvm_large_virtual_reservation_is_not_a_limit_hit() -> None:
    """A correct fix that reserves > 1.4 GiB of address space (32 thread stacks,
    4 x 300 MiB mappings) but touches little of it is kept and resolved."""
    from forkvm_sdk import Client

    task = T.load("mi-windowed-step")
    pad = "    padding = (fillvalue,) * (n - {0} if step >= n else step - {0})"
    llm = ScriptLLM(
        {
            "localize": ['{"candidates": ["c1"]}'],
            "hypothesize": ['{"function": "c1", "hypothesis": "padding is one short"}'],
            "edit": [block(pad.format(2), RESERVE + pad.format(1))],
        }
    )
    s = R.Settings(20_000, 1, 0, 60, 900.0, harness="v2")
    rec = Rec()
    with Client(os.environ.get("FORKVM_URL", "http://127.0.0.1:7878"), timeout=600) as client:
        cand = H.run_one(llm, client, task, T.task_node(client, task), s, 0, L.Deadline(llm, 900), rec)
        try:
            assert outcomes(rec) == ["kept"] and cand.extra["limit_hits"] == 0, rec.rows
            run = G.grade(client, task, str(cand.node))
            assert run.ok and not run.limit, run.output[-2000:]
        finally:
            client.drop_node(str(cand.node))


# -- ADR-018: persistent tree search (Params.persist) --------------------------------
def _no_gain_then_fix(n_bad: int) -> dict[str, list[str]]:
    """n_bad distinct edits that leave test_add failing, then the fix."""
    return {
        "localize": GOOD["localize"],
        "hypothesize": [
            f'{{"function": "c1", "hypothesis": "add is wrong, guess {i}"}}' for i in range(n_bad + 1)
        ],
        "edit": [block("    return a - b", f"    return a - b + 0 * {i}") for i in range(n_bad)]
        + [block("    return a - b", "    return a + b")],
    }


def _grade_sum(c: Any, t: T.Task, node: str) -> Any:
    return type("Run", (), {"ok": "a + b" in (c.nodes[node] / "repo" / "toy" / "lib.py").read_text()})()


def _ts(client: Any, task: T.Task, llm: Any, out: Path, budget: int, **p: Any) -> dict[str, Any]:
    s = R.Settings(budget, 1, 0, 60, 900.0, harness="v2")
    return TS.run_method(llm, client, task, s, out, p=TS.Params(**p), node="task-node", grade_fn=_grade_sum)


def _rows(out: Path) -> list[dict[str, Any]]:
    return [json.loads(x) for x in next(out.glob("*.jsonl")).read_text().splitlines()]


def test_ts_v22_retires_root_after_k_max_proposals(setup: tuple[LocalClient, T.Task], tmp_path: Path) -> None:
    """The RQ3 mechanism: one failing test, no gaining edit among the first 6 → frontier empty."""
    client, task = setup
    assert TS.Params().persist is False
    r = _ts(client, task, ScriptLLM(_no_gain_then_fix(7)), tmp_path / "o", 200_000)
    assert r["reasons"] == ["frontier"] and r["expansions"] == 3 and r["no_gain"] == 6 and not r["resolved"]
    assert client.envs == {} and set(client.nodes) == {"task-node"}


def test_ts_persist_keeps_expanding_until_solved(setup: tuple[LocalClient, T.Task], tmp_path: Path) -> None:
    client, task = setup
    out = tmp_path / "o"
    r = _ts(client, task, ScriptLLM(_no_gain_then_fix(7)), out, 200_000, persist=True)
    assert r["resolved"] and r["reasons"] == ["solved"] and r["no_gain"] == 7 and r["candidates"] == 1
    assert r["expansions"] > 3  # 3 + 2 + 1, then one proposal per expansion
    # ADR-018 sensitivity field: localize + 8 (hypothesize, edit) pairs at the root, failed ones included
    assert r["selected_path_requests"] == 1 + 8 * 2 and r["selected_depth"] == 1 + 2
    rows = _rows(out)
    assert r["tokens"] == sum(
        x["prompt_tokens"] + x["completion_tokens"] for x in rows if x["type"] == "step"
    )
    assert client.envs == {} and set(client.nodes) == {"task-node"}


def test_ts_persist_stops_on_budget_without_overspending(
    setup: tuple[LocalClient, T.Task], tmp_path: Path
) -> None:
    client, task = setup
    out = tmp_path / "o"
    replies = _no_gain_then_fix(0)
    replies["hypothesize"] = [f'{{"function": "c1", "hypothesis": "guess {i}"}}' for i in range(400)]
    replies["edit"] = [block("    return a - b", f"    return a - b + 0 * {i}") for i in range(400)]
    r = _ts(client, task, ScriptLLM(replies), out, 12_000, persist=True)
    assert r["reasons"] == ["budget"] and not r["resolved"] and r["tokens"] <= 12_000
    assert r["tokens"] > 12_000 - 2_000  # spent up to the last request that fit (edit cap 1 500 + prompt)
    rows = _rows(out)
    assert r["tokens"] == sum(
        x["prompt_tokens"] + x["completion_tokens"] for x in rows if x["type"] == "step"
    )
    assert client.envs == {} and set(client.nodes) == {"task-node"}


TWO_FAILING = """from toy.lib import add, helper


def test_add():
    assert add(2, 3) == 5


def test_helper():
    assert helper(1) == 2
"""


def test_ts_persist_reaches_depth_two_on_partial_progress(tmp_path: Path, ast_tmp: None) -> None:
    base = make_base(tmp_path)
    (base / "repo" / "tests" / "test_issue.py").write_text(TWO_FAILING)
    g = ["git", "-C", str(base / "repo"), "-c", "user.name=t", "-c", "user.email=t@t"]
    subprocess.run([*g, "commit", "-qam", "two failing"], check=True)
    subprocess.run([*g, "tag", "-f", "task-start"], check=True, capture_output=True)
    client = LocalClient(tmp_path, base)
    replies = {
        "localize": ['{"candidates": ["c1", "c2"]}'],
        "hypothesize": [
            '{"function": "c1", "hypothesis": "helper returns x"}',
            '{"function": "c2", "hypothesis": "add is off by zero"}',
            '{"function": "c2", "hypothesis": "add subtracts"}',
        ],
        "edit": [
            block("    return x", "    return x + 1"),
            block("    return a - b", "    return a - b + 0"),
            block("    return a - b", "    return a + b"),
        ],
    }
    out = tmp_path / "o"
    r = _ts(client, two_bug_task(), ScriptLLM(replies), out, 200_000, persist=True)
    kids = [x for x in _rows(out) if x["type"] == "child"]
    partial = [k for k in kids if not k["candidate"]]
    # root children that fixed one of the two failing tests stay in the frontier ...
    assert partial and all(k["parent"] == 0 and k["visible_failed"] == 1 for k in partial)
    # ... and the candidate is a grandchild of the root (tree depth 2)
    final = [k for k in kids if k["candidate"]]
    assert final and final[0]["parent"] in {k["node"] for k in partial}
    assert r["max_depth"] > max(k["depth"] for k in partial)
    parent = next(k for k in partial if k["node"] == final[0]["parent"])
    assert final[0]["path_requests"] > parent["path_requests"] >= parent["depth"]
    assert r["resolved"] and r["reasons"] == ["solved"]
    assert client.envs == {} and set(client.nodes) == {"task-node"}


def test_ts_persist_is_v2_only(setup: tuple[LocalClient, T.Task], tmp_path: Path) -> None:
    client, task = setup
    s = R.Settings(10_000, 1, 0, 60, 900.0)  # harness v1
    with pytest.raises(ValueError, match="harness v2 only"):
        TS.run_method(
            ScriptLLM(GOOD),
            client,
            task,
            s,
            tmp_path,
            p=TS.Params(persist=True),
            node="task-node",
            grade_fn=_grade_sum,
        )


@pytest.mark.parametrize("persist", [False, True])
@pytest.mark.parametrize("budget", [50_000, 100_000, 200_000])
def test_ts_unsolved_search_stop_reason(
    setup: tuple[LocalClient, T.Task], tmp_path: Path, budget: int, persist: bool
) -> None:
    """Edits that never improve the visible tests, at the RQ3 budgets: v2.2 stops on an empty
    frontier after 6 proposals; ADR-018 runs to the budget (≈ 1 100 prompt tokens per request,
    near RQ3's TS mean)."""
    client, task = setup
    replies = _no_gain_then_fix(0)
    replies["hypothesize"] = [f'{{"function": "c1", "hypothesis": "guess {i}"}}' for i in range(2000)]
    replies["edit"] = [block("    return a - b", f"    return a - b + 0 * {i}") for i in range(2000)]
    out = tmp_path / "o"
    r = _ts(client, task, ScriptLLM(replies, prompt_tokens=1100), out, budget, persist=persist)
    keys = ("budget", "reasons", "tokens", "requests", "expansions", "max_depth", "children", "no_gain")
    print("UNSOLVED " + json.dumps({"persist": persist, **{k: r[k] for k in keys}}))
    assert not r["resolved"] and r["children"] == 0
    if persist:
        assert r["reasons"] == ["budget"] and budget - 2_000 < r["tokens"] <= budget
    else:
        assert r["reasons"] == ["frontier"] and r["expansions"] == 3 and r["no_gain"] == 6
    assert client.envs == {} and set(client.nodes) == {"task-node"}
