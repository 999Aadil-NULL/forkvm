"""Agent-layer unit tests (no VM, no LLM endpoint)."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import pytest
from forkvm_sdk import ExecResult

from agent import llm as L
from agent import rollout as R
from agent import tasks as T
from agent.tools import parse_action


def test_parse_actions() -> None:
    a = parse_action("I will look.\n<bash>\ngrep -n foo x.py\n</bash>\n")
    assert a is not None and (a.name, a.body) == ("bash", "grep -n foo x.py")
    a = parse_action('<read_file path="src/a.py" start="10" end="20"/>')
    assert a is not None and a.attrs == {"path": "src/a.py", "start": "10", "end": "20"}
    a = parse_action("<read_file>src/a.py</read_file>")
    assert a is not None and a.attrs["path"] == "src/a.py"
    a = parse_action('<write_file path="a.py"><old>    x = 1\n</old><new>    x = 2\n</new></write_file>')
    assert a is not None and a.name == "write_file" and "<old>" in a.body
    a = parse_action('<write_file path="n.py">\nprint("<hi>")\n</write_file>')
    assert a is not None and a.body == 'print("<hi>")\n'
    assert parse_action("ok <run_visible_tests/> then <submit/>").name == "run_visible_tests"  # type: ignore[union-attr]
    assert parse_action("<submit/>").name == "submit"  # type: ignore[union-attr]
    assert parse_action("no tags here, ```bash ls```") is None
    a = parse_action("<bash>echo unterminated")
    assert a is not None and a.body == "echo unterminated"


def test_replace_tolerates_copied_line_numbers() -> None:
    from agent.tools import Tools

    client = FakeClient()
    client.files["/work/r/a.py"] = b"def f():\n    x = 1\n    return x\n"
    tools = Tools(client, "e", fake_task())  # type: ignore[arg-type]
    a = parse_action(
        '<write_file path="a.py"><old>    2      x = 1</old><new>    2      x = 2</new></write_file>'
    )
    assert a is not None
    out = tools.run(a)
    assert not out.error, out.observation
    assert client.files["/work/r/a.py"] == b"def f():\n    x = 2\n    return x\n"
    a = parse_action('<write_file path="a.py"><old>    y = 1</old><new>z</new></write_file>')
    assert a is not None and tools.run(a).error


def test_value_and_selection_rule() -> None:
    assert R.value_of(3, 1, False) == 0.75
    assert R.value_of(3, 1, True) == pytest.approx(0.65)
    assert R.value_of(0, 0, False) == 0.0

    def c(i: int, v: float, steps: int) -> R.Candidate:
        return R.Candidate(i, f"n{i}", v, steps, 0, True, "submit", "")

    assert R.select([c(0, 0.5, 3), c(1, 0.9, 9), c(2, 0.9, 4)]).rollout == 2
    assert R.select([c(0, 0.9, 4), c(1, 0.9, 4)]).rollout == 0


def test_cache_off_by_default_and_keyed_on_request(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    monkeypatch.delenv("LLM_CACHE", raising=False)
    monkeypatch.setenv("FORKVM_LLM_BASE_URL", "http://fake/v1")
    monkeypatch.setenv("FORKVM_LLM_MODEL", "m")
    assert L.LLM().cache is False
    monkeypatch.setenv("LLM_CACHE", "1")
    llm = L.LLM(cache_dir=tmp_path)
    assert llm.cache is True
    calls: list[dict[str, Any]] = []

    class Resp:
        status_code = 200

        def __init__(self, body: dict[str, Any]) -> None:
            self.body = body

        def json(self) -> dict[str, Any]:
            return {
                "choices": [{"message": {"content": f"seed {self.body['seed']}"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12},
            }

    def post(url: str, json: dict[str, Any], **kw: Any) -> Resp:
        calls.append(json)
        return Resp(json)

    monkeypatch.setattr(llm._http, "post", post)
    msgs = [{"role": "user", "content": "hi"}]
    a = llm.chat(msgs, seed=1, temperature=0.7, max_tokens=5)
    b = llm.chat(msgs, seed=1, temperature=0.7, max_tokens=5)
    c = llm.chat(msgs, seed=2, temperature=0.7, max_tokens=5)
    assert len(calls) == 2 and (a.cache_hit, b.cache_hit, c.cache_hit) == (False, True, False)
    assert a.text == b.text == "seed 1" and c.text == "seed 2" and b.tokens == 12


def test_missing_usage_is_an_error(monkeypatch: pytest.MonkeyPatch) -> None:
    llm = L.LLM("http://fake/v1", "m", cache=False)

    class Resp:
        status_code = 200

        def json(self) -> dict[str, Any]:
            return {"choices": [{"message": {"content": "x"}}]}

    monkeypatch.setattr(llm._http, "post", lambda *a, **k: Resp())
    with pytest.raises(L.LLMError, match="usage"):
        llm.chat([], seed=0, temperature=0.0, max_tokens=1)


class FakeLLM:
    """Scripted replies; usage grows like a real transcript."""

    model = "fake"
    cache = False

    def __init__(self, replies: list[str]) -> None:
        self.replies = replies
        self.total = 0
        self.calls = 0

    def chat(
        self, messages: list[dict[str, str]], *, seed: int, temperature: float, max_tokens: int
    ) -> L.Completion:
        text = self.replies[min(self.calls, len(self.replies) - 1)]
        self.calls += 1
        p = sum(len(m["content"]) for m in messages) // 3
        comp = min(max_tokens, 50)
        self.total += p + comp
        return L.Completion(text, p, comp, 0, "stop", 0.0)


class FakeClient:
    def __init__(self) -> None:
        self.files: dict[str, bytes] = {"/work/r/a.py": b"x = 1\n"}
        self.live: set[str] = set()
        self.n = 0

    def spawn(self, node: str, n: int = 1) -> list[str]:
        self.n += 1
        self.live.add(f"e{self.n}")
        return [f"e{self.n}"]

    def exec(self, env: str, argv: list[str], **kw: Any) -> ExecResult:
        return ExecResult(0, "ok\n", "", False, 1)

    def sh(self, env: str, script: str, **kw: Any) -> ExecResult:
        out = "1 passed in 0.1s\n" if "pytest" in script else "diff --git a/a.py b/a.py\n"
        return ExecResult(0, out, "", False, 1)

    def read_file(self, env: str, path: str) -> bytes:
        return self.files[path]

    def write_file(self, env: str, path: str, data: bytes | str, mode: int = 0o644) -> None:
        self.files[path] = data.encode() if isinstance(data, str) else data

    def checkpoint(self, env: str) -> str:
        return f"node-{env}"

    def destroy_env(self, env: str) -> None:
        self.live.discard(env)


def fake_task() -> T.Task:
    meta = {
        "workdir": "/work/r",
        "tests_dir": "tests",
        "pythonpath": ".",
        "repo": "r",
        "visible_reproducer": True,
    }
    return T.Task(
        "t", meta, "Bug: x should be 2.", "", ["tests/test_issue.py"], ["tests/test_hidden.py"], Path(".")
    )


def records(path: Path) -> list[dict[str, Any]]:
    return [json.loads(x) for x in path.read_text().splitlines()]


def test_rollout_token_accounting_is_exact_and_submit_ends(tmp_path: Path) -> None:
    llm = FakeLLM(
        [
            '<read_file path="a.py"/>',
            '<write_file path="a.py"><old>x = 1</old><new>x = 2</new></write_file>',
            "<run_visible_tests/>",
            "done <submit/>",
        ]
    )
    client = FakeClient()
    rec = R.Recorder(tmp_path / "r.jsonl", {"run_id": "x"})
    s = R.Settings(budget=100_000, n=1, seed=0)
    cand = R.run_one(llm, client, fake_task(), "node", s, 0, deadline=L.Deadline(llm, 1e18), rec=rec)  # type: ignore[arg-type]
    rs = records(tmp_path / "r.jsonl")
    steps = [r for r in rs if r["type"] == "step"]
    assert cand.submitted and cand.reason == "submit" and cand.steps == 4
    assert client.files["/work/r/a.py"] == b"x = 2\n"
    assert sum(r["prompt_tokens"] + r["completion_tokens"] for r in steps) == llm.total == cand.tokens
    assert steps[-1]["tokens_spent"] == llm.total
    assert client.live == set()  # env destroyed
    assert cand.value == 1.0 and cand.node == "node-e1"


def test_rollout_stops_before_exceeding_budget(tmp_path: Path) -> None:
    llm = FakeLLM(["<bash>ls</bash>"])
    rec = R.Recorder(tmp_path / "r.jsonl", {})
    s = R.Settings(budget=3000, n=1, seed=0, steps=1000)
    cand = R.run_one(llm, FakeClient(), fake_task(), "node", s, 0, deadline=L.Deadline(llm, 1e18), rec=rec)  # type: ignore[arg-type]
    assert cand.reason == "budget" and cand.tokens == llm.total <= 3000 and cand.steps > 1


def test_rollout_step_cap_and_bad_action(tmp_path: Path) -> None:
    llm = FakeLLM(["I am not sure."])
    rec = R.Recorder(tmp_path / "r.jsonl", {})
    s = R.Settings(budget=10**9, n=1, seed=0, steps=3)
    cand = R.run_one(llm, FakeClient(), fake_task(), "node", s, 0, deadline=L.Deadline(llm, 1e18), rec=rec)  # type: ignore[arg-type]
    steps = [r for r in records(tmp_path / "r.jsonl") if r["type"] == "step"]
    assert cand.reason == "steps" and cand.steps == 3 and all(r["error"] for r in steps)
    assert cand.last_error and cand.value == pytest.approx(0.9)


def test_calib_results_skip_failures_and_reject_cache(tmp_path: Path) -> None:
    from agent import calib as C

    d = tmp_path / "r-ir1"
    d.mkdir()
    (d / "failures.jsonl").write_text(json.dumps({"task": "a", "error": "x"}) + "\n")
    (d / "ir1-a.jsonl").write_text(
        json.dumps({"type": "config", "task": "a"})
        + "\n"
        + json.dumps({"type": "result", "task": "a"})
        + "\n"
    )
    assert set(C.results(d)) == {"a"}
    (d / "ir1-b.jsonl").write_text(json.dumps({"type": "result", "task": "b", "llm_cache": True}) + "\n")
    with pytest.raises(SystemExit, match="LLM_CACHE"):
        C.results(d)
