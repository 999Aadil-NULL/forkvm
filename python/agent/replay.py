"""RQ3a pass 1 (ADR-019): replay a recorded RQ3 trajectory with no LLM, record
its environment actions as a flat script, and check the replay against the log.

    python -m agent.replay export D1 [D2 ...] [--out DIR]   # needs a running orchestrator
    python -m agent.replay check  D1 [D2 ...]               # log-only checks, no VM

The agent's replies come from the RQ3 log through :class:`RecordedLLM`, which
refuses any request that does not match the next recorded one (phase, seed,
token cap, temperature). The harness-v2.2 code (``harness.run_one``) runs
unchanged against a :class:`RecordingClient`, so it issues the same
environment actions as in RQ3; those are written, per step, to a JSON script
that ``forkvm-bench rq3a`` (pass 2) executes and branches.

Step k is the state after the k-th LLM request and the environment actions
that followed it; the actions before the first request (the reproduce run)
belong to step 1. The task-node build (``tasks.build_node``) is recorded as
the script's ``setup``; a final visible-test run after the trajectory is its
``probe`` (the next-step check at a trace's last step).

Scripts hold whole file contents and are written outside the repo (default
``$FORKVM_DATA/rq3a/traces``); a small summary JSON per trace goes to
``results/<host>/rq3a-traces/``.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import sys
from collections.abc import Callable
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any

from forkvm_sdk import Client, ExecResult, ForkVMError

from . import harness as H
from . import llm as L
from . import rollout as R
from . import tasks as T
from . import tools

REPO = Path(__file__).resolve().parents[2]
RAW = REPO / "results" / "wsl2-nested" / "rq3" / "raw"
SCRIPTS = T.DATA / "rq3a" / "traces"
SUMMARIES = REPO / "results" / "wsl2-nested" / "rq3a-traces"
FORMAT = "forkvm-rq3a-script/1"
#: Branch points (ADR-019): these steps when the trace reaches them, plus its last step.
POINTS = (1, 5, 10, 20, 30)
#: The orchestrator's default exec timeout (forkvm_sdk.client.DEFAULT_EXEC_TIMEOUT_MS).
DEFAULT_TIMEOUT_MS = 120_000


@dataclass(frozen=True)
class TraceSpec:
    """One RQ3 rollout, as frozen in ADR-019 (accepted trace set, amendment 1)."""

    task: str
    n: int
    budget: int
    seed: int
    rollout: int
    #: Differences from the log that ADR-019 accepts for this trace (exact text of :func:`compare`).
    accepted: tuple[str, ...] = ()

    @property
    def pattern(self) -> str:
        return f"ir{self.n}-{self.task}-B{self.budget}-s{self.seed}-*.jsonl"


TRACES: dict[str, TraceSpec] = {
    "D1": TraceSpec("tl-unicode-escape", 8, 200_000, 0, 4),
    # D2 (sc-delitem-slice IR-4 100k s2 r3) dropped by amendment 1: a cut edit reply makes the harness
    # send a retry the log lacks.
    "D3": TraceSpec(
        "sc-delitem-slice",
        8,
        200_000,
        2,
        3,
        accepted=(
            "attempt 4: replay (4, 'rejected', None, None, 'SortedList.__delitem__'), "
            "log (4, 'reverted', 127, 4, 'SortedList.__delitem__')",
        ),
    ),
    "D4": TraceSpec("tl-unicode-escape", 8, 100_000, 0, 4),
    "L1": TraceSpec("mi-windowed-step", 1, 200_000, 1, 0),
    "L2": TraceSpec("tz-merge-with", 4, 200_000, 0, 2),
}


class ReplayMismatch(Exception):
    """The harness asked for something the log does not contain."""


@dataclass
class Trace:
    name: str
    spec: TraceSpec
    file: Path
    settings: dict[str, Any]
    steps: list[dict[str, Any]]
    attempts: list[dict[str, Any]]
    phases: list[dict[str, Any]]
    end: dict[str, Any]


def load_trace(name: str, raw: Path = RAW) -> Trace:
    spec = TRACES[name]
    files = sorted(raw.glob(spec.pattern))
    if len(files) != 1:
        raise FileNotFoundError(f"{name}: {len(files)} logs match {spec.pattern} in {raw}, expected one")
    recs = [json.loads(ln) for ln in files[0].read_text().splitlines() if ln.strip()]
    cfg = next(r for r in recs if r.get("type") == "config")
    mine = [r for r in recs if r.get("rollout") == spec.rollout]
    ends = [r for r in mine if r.get("type") == "rollout_end"]
    if len(ends) != 1:
        raise ValueError(f"{name}: rollout {spec.rollout} has {len(ends)} rollout_end records")
    return Trace(
        name=name,
        spec=spec,
        file=files[0],
        settings=cfg["settings"],
        steps=[r for r in mine if r.get("type") == "step"],
        attempts=[r for r in mine if r.get("type") == "attempt"],
        phases=[r for r in mine if r.get("type") == "phase"],
        end=ends[0],
    )


def points_of(n_steps: int) -> list[int]:
    return sorted({p for p in POINTS if p < n_steps} | {n_steps})


def _phase_of(response_format: dict[str, Any] | None) -> str:
    if response_format is None:
        return "edit"
    return str(response_format["json_schema"]["name"])


class RecordedLLM:
    """Serves the replies of one recorded trajectory, in order, and fails
    loudly on any request that does not match the next recorded one."""

    model = "recorded"
    provider = "recorded"
    cache = False

    def __init__(self, steps: list[dict[str, Any]], on_request: Callable[[int], None] | None = None) -> None:
        self.steps = steps
        self.served = 0
        self.on_request = on_request

    def throttled_s(self) -> float:
        return 0.0

    def chat(
        self,
        messages: list[dict[str, str]],
        *,
        seed: int,
        temperature: float,
        max_tokens: int,
        response_format: dict[str, Any] | None = None,
    ) -> L.Completion:
        i = self.served
        phase = _phase_of(response_format)
        if i >= len(self.steps):
            n = len(self.steps)
            raise ReplayMismatch(f"request {i + 1} ({phase}, seed {seed}) is beyond the {n} logged")
        r = self.steps[i]
        want = (r["phase"], r["seed"], r["max_tokens"], H.PHASE_TEMPERATURE[r["phase"]])
        got = (phase, seed, max_tokens, temperature)
        if got != want:
            raise ReplayMismatch(
                f"request {i + 1}: (phase, seed, max_tokens, temperature) = {got}, log has {want}"
            )
        if self.on_request is not None:
            self.on_request(i + 1)  # before serving: the state of step i is complete
        self.served += 1
        return L.Completion(
            text=r["reply"],
            prompt_tokens=int(r["prompt_tokens"]),
            completion_tokens=int(r["completion_tokens"]),
            cached_tokens=int(r.get("cached_tokens") or 0),
            finish_reason=str(r["finish_reason"]),
            wall_s=0.0,
            total_tokens=int(r.get("total_tokens") or 0),
            served_model=str(r.get("model") or ""),
        )


class Script:
    """The flat action script of one trace (pass 2's input)."""

    def __init__(self) -> None:
        self.blobs: dict[str, str] = {}
        self.setup: list[dict[str, Any]] = []
        self.steps: list[list[dict[str, Any]]] = []
        self.probe: list[dict[str, Any]] = []

    def blob(self, data: bytes) -> str:
        h = hashlib.sha256(data).hexdigest()
        self.blobs.setdefault(h, base64.b64encode(data).decode())
        return h


class RecordingClient:
    """Wraps a client (``forkvm_sdk.Client`` or a test stand-in) and records
    every exec and file operation, by section: ``setup`` (task-node build),
    ``steps`` (the trajectory; ``step`` is set by the replay), ``probe``.
    Lifecycle calls pass through and are listed, not recorded as actions; a
    second env in the trajectory (a crash respawn) cannot be replayed as one
    linear script and is refused."""

    def __init__(self, inner: Any, script: Script) -> None:
        self.inner = inner
        self.script = script
        self.section = "setup"
        self.step = 1
        self.envs: dict[str, str] = {}  # env id -> section it was created in
        self.lifecycle: list[tuple[str, str]] = []
        self.on_destroy: Callable[[str], None] | None = None

    def __getattr__(self, name: str) -> Any:
        return getattr(self.inner, name)

    def _ops(self) -> list[dict[str, Any]]:
        if self.section == "setup":
            return self.script.setup
        if self.section == "probe":
            return self.script.probe
        while len(self.script.steps) < self.step:
            self.script.steps.append([])
        return self.script.steps[self.step - 1]

    def _record(self, env: str, op: dict[str, Any]) -> None:
        if self.envs.get(env) != self.section and not (self.section == "probe" and env in self.envs):
            raise ReplayMismatch(f"{op['op']} on env {env}, which does not belong to section {self.section}")
        self._ops().append(op)

    def create_env(self, image: str = "base") -> str:
        e = self.inner.create_env(image)
        self.envs[e] = self.section
        self.lifecycle.append(("create_env", self.section))
        return e

    def spawn(self, node: str, n: int = 1) -> list[str]:
        if self.section == "steps" and (n != 1 or "steps" in self.envs.values()):
            raise ReplayMismatch(f"the trajectory spawned a second env ({n} more): not one linear script")
        ids = self.inner.spawn(node, n)
        for e in ids:
            self.envs[e] = self.section
        self.lifecycle.append((f"spawn x{n}", self.section))
        return ids

    def checkpoint(self, env: str) -> str:
        self.lifecycle.append(("checkpoint", self.section))
        return self.inner.checkpoint(env)

    def destroy_env(self, env: str) -> None:
        if self.on_destroy is not None and self.envs.get(env) == "steps":
            self.on_destroy(env)
        self.lifecycle.append(("destroy_env", self.section))
        self.inner.destroy_env(env)

    def exec(
        self,
        env: str,
        argv: Any,
        *,
        cwd: str | None = None,
        env_vars: Any = None,
        timeout_ms: int | None = None,
    ) -> ExecResult:
        r = self.inner.exec(env, argv, cwd=cwd, env_vars=env_vars, timeout_ms=timeout_ms)
        self._exec_op(env, list(argv), cwd, dict(env_vars or {}), timeout_ms, r)
        return r

    def sh(self, env: str, script: str, *, timeout_ms: int | None = None) -> ExecResult:
        """Recorded as the ``exec(["sh", "-c", script])`` it stands for."""
        r = self.inner.sh(env, script, timeout_ms=timeout_ms)
        self._exec_op(env, ["sh", "-c", script], None, {}, timeout_ms, r)
        return r

    def _exec_op(
        self,
        env: str,
        argv: list[str],
        cwd: str | None,
        env_vars: dict[str, str],
        timeout_ms: int | None,
        r: Any,
    ) -> None:
        self._record(
            env,
            {
                "op": "exec",
                "argv": argv,
                "cwd": cwd,
                "env": env_vars,
                "timeout_ms": DEFAULT_TIMEOUT_MS if timeout_ms is None else timeout_ms,
                "code": r.code,
                "timed_out": r.timed_out,
            },
        )

    def read_file(self, env: str, path: str) -> bytes:
        try:
            data = self.inner.read_file(env, path)
        except (ForkVMError, OSError):
            self._record(env, {"op": "read", "path": path, "ok": False, "len": 0})
            raise
        self._record(env, {"op": "read", "path": path, "ok": True, "len": len(data)})
        return data

    def write_file(self, env: str, path: str, data: bytes | str, mode: int = 0o644) -> None:
        raw = data.encode() if isinstance(data, str) else data
        self.inner.write_file(env, path, raw, mode)
        self._record(env, {"op": "write", "path": path, "mode": mode, "blob": self.script.blob(raw)})


class ListRecorder:
    """Stand-in for ``rollout.Recorder``: keeps the harness's records in memory."""

    def __init__(self) -> None:
        self.records: list[dict[str, Any]] = []

    def write(self, rec: dict[str, Any]) -> None:
        self.records.append(rec)


def compare(trace: Trace, records: list[dict[str, Any]]) -> dict[str, Any]:
    """Recorded outcomes of the replay vs the log: requests (phase, seed, depth),
    attempts (outcome, visible counts) and the rollout end (reason, visible
    counts, steps, tokens, final patch). Every difference is listed."""
    diffs: list[str] = []
    steps = [r for r in records if r.get("type") == "step"]
    if len(steps) != len(trace.steps):
        diffs.append(f"requests: replay {len(steps)}, log {len(trace.steps)}")
    for i, (a, b) in enumerate(zip(steps, trace.steps, strict=False), 1):
        ka = (a["phase"], a["seed"], a["depth"], a.get("attempt"))
        kb = (b["phase"], b["seed"], b["depth"], b.get("attempt"))
        if ka != kb:
            diffs.append(f"request {i}: replay {ka}, log {kb}")
    att = [r for r in records if r.get("type") == "attempt"]
    key = ("attempt", "outcome", "passed", "failed", "function")
    if len(att) != len(trace.attempts):
        diffs.append(f"attempts: replay {len(att)}, log {len(trace.attempts)}")
    for a, b in zip(att, trace.attempts, strict=False):
        ka, kb = tuple(a.get(k) for k in key), tuple(b.get(k) for k in key)
        if ka != kb:
            diffs.append(f"attempt {b.get('attempt')}: replay {ka}, log {kb}")
    ends = [r for r in records if r.get("type") == "rollout_end"]
    if len(ends) != 1:
        diffs.append(f"rollout_end records: {len(ends)}")
    else:
        for k in ("reason", "visible_passed", "visible_failed", "steps", "tokens", "submitted", "patch"):
            if ends[0].get(k) != trace.end.get(k):
                va, vb = ends[0].get(k), trace.end.get(k)
                if k == "patch":
                    va, vb = f"{len(va or '')} chars", f"{len(vb or '')} chars"
                diffs.append(f"rollout_end.{k}: replay {va!r}, log {vb!r}")
    kept = [a.get("attempt") for a in trace.attempts if a.get("outcome") == "kept"]
    return {"reproduced": not diffs, "differences": diffs, "kept_attempts": kept}


def check_log(trace: Trace) -> dict[str, Any]:
    """Log-only facts that decide whether a trace can replay (no VM): replies
    cut at the log's 2 000-character limit, and whether a cut edit reply still
    parses (if not, the harness would issue an edit retry the log lacks)."""
    cut = []
    for i, r in enumerate(trace.steps, 1):
        if len(r["reply"]) >= 2000:
            parses = H.parse_edit(r["reply"]) is not None if r["phase"] == "edit" else None
            cut.append({"request": i, "phase": r["phase"], "edit_parses": parses})
    blocking = [c for c in cut if c["phase"] == "edit" and not c["edit_parses"]]
    return {
        "requests": len(trace.steps),
        "cut_replies": cut,
        "replayable": not blocking,
        "why_not": [
            f"request {c['request']}: the logged edit reply is cut and no longer parses, so the harness "
            "would send an edit retry that the log does not contain"
            for c in blocking
        ],
    }


def replay_rollout(trace: Trace, client: RecordingClient, task: T.Task, node: str) -> dict[str, Any]:
    """Replay the trajectory from ``node`` through ``client`` (its ``steps`` and
    ``probe`` sections) and compare it with the log (:func:`compare`)."""
    s = R.Settings(**trace.settings)
    if s.harness != "v2":
        raise ValueError(f"{trace.name}: harness {s.harness!r}; pass 1 replays harness v2 only")
    n_steps = len(trace.steps)

    def at_request(k: int) -> None:
        client.step = k  # actions from here on belong to step k

    def before_destroy(env: str) -> None:
        client.section = "probe"
        tools.run_visible(client, env, task)
        client.section = "steps"

    llm = RecordedLLM(trace.steps, on_request=at_request)
    rec = ListRecorder()
    client.section, client.step, client.on_destroy = "steps", 1, before_destroy
    try:
        deadline = L.Deadline(llm, 10**9)  # T_max did not end any of these trajectories
        H.run_one(llm, client, task, node, s, trace.spec.rollout, deadline, rec)
    except ReplayMismatch as e:
        return {"reproduced": False, "differences": [f"ReplayMismatch: {e}"], "served": llm.served}
    finally:
        client.on_destroy = None
    verdict = compare(trace, rec.records)
    accepted = [d for d in verdict["differences"] if d in trace.spec.accepted]
    verdict["accepted_differences"] = accepted
    verdict["differences"] = [d for d in verdict["differences"] if d not in trace.spec.accepted]
    verdict["reproduced"] = not verdict["differences"]
    verdict["served"] = llm.served
    if llm.served != n_steps:
        verdict["reproduced"] = False
        verdict["differences"].append(f"served {llm.served} of {n_steps} recorded replies")
    if len(client.script.steps) != n_steps:
        verdict["reproduced"] = False
        verdict["differences"].append(f"script has {len(client.script.steps)} steps, log {n_steps}")
    return verdict


def export(name: str, base_url: str, out: Path = SCRIPTS, raw: Path = RAW) -> dict[str, Any]:
    """Pass 1 on a real env: build the task node, replay the trajectory, record
    the script; returns the summary (also written next to the script)."""
    trace = load_trace(name, raw)
    task = T.load(trace.spec.task)
    script = Script()
    client = RecordingClient(Client(base_url), script)
    node = ""
    try:
        node = T.build_node(client, task)
        verdict = replay_rollout(trace, client, task, node)
    finally:
        if node:
            client.drop_node(node)
        client.inner.close()
    n_steps = len(trace.steps)
    summary = {
        "format": FORMAT,
        "trace": name,
        "spec": asdict(trace.spec),
        "log": str(trace.file.relative_to(REPO)),
        "task": task.id,
        "workdir": task.workdir,
        "image": T.IMAGE,
        "steps": n_steps,
        "points": points_of(n_steps),
        "ops": {"setup": len(script.setup), "steps": sum(map(len, script.steps)), "probe": len(script.probe)},
        "ops_per_step": [len(x) for x in script.steps],
        "blob_bytes": sum(len(b) * 3 // 4 for b in script.blobs.values()),
        "lifecycle": client.lifecycle,
        "log_check": check_log(trace),
        "verification": verdict,
    }
    out.mkdir(parents=True, exist_ok=True)
    full = {
        **summary,
        "setup": script.setup,
        "steps_ops": script.steps,
        "probe": script.probe,
        "blobs": script.blobs,
    }
    (out / f"{name}.json").write_text(json.dumps(full))
    return summary


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(prog="agent.replay")
    sub = ap.add_subparsers(dest="cmd", required=True)
    for c in ("export", "check"):
        p = sub.add_parser(c)
        p.add_argument("traces", nargs="+", choices=sorted(TRACES))
        p.add_argument("--raw", type=Path, default=RAW)
    sub.choices["export"].add_argument("--out", type=Path, default=SCRIPTS)
    sub.choices["export"].add_argument("--summaries", type=Path, default=SUMMARIES)
    sub.choices["export"].add_argument("--url", default="http://127.0.0.1:7878")
    a = ap.parse_args(argv)
    bad = 0
    for name in a.traces:
        if a.cmd == "check":
            r = check_log(load_trace(name, a.raw))
            print(name, json.dumps(r))
            bad += not r["replayable"]
            continue
        s = export(name, a.url, a.out, a.raw)
        a.summaries.mkdir(parents=True, exist_ok=True)
        (a.summaries / f"{name}.json").write_text(json.dumps(s, indent=2) + "\n")
        v = s["verification"]
        print(f"{name}: reproduced={v['reproduced']} steps={s['steps']} ops={s['ops']} points={s['points']}")
        for d in v["differences"]:
            print(f"  {d}")
        bad += not v["reproduced"]
    return 1 if bad else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
