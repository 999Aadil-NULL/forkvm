"""Independent rollouts IR-N (SPEC §5, MILESTONES M7).

One rollout = a linear ReAct loop in one env spawned from the task node.
IR-N runs N rollouts (budget B/N each, distinct seeds) in parallel, then
applies the selection rule shared with tree search (ARCHITECTURE §9): the
candidate with the highest visible-test value, then fewest steps. Only the
selected candidate's node decides "resolved" (hidden tests, fresh spawn);
the oracle any-pass number grades every candidate.

    python -m agent.rollout --task ID [--task ID …] --n 1 --budget 100000 --seed 0 \
        [--out results/rq3/ir] [--steps 30] [--tmax-s 900]

Writes one JSONL file per (task, method, budget, seed): ``step`` records
with per-request ``prompt_tokens``/``completion_tokens``, ``rollout_end``
records, and one ``result`` record.
"""

from __future__ import annotations

import argparse
import concurrent.futures as cf
import datetime as dt
import json
import os
import sys
import threading
import time
from collections.abc import Callable
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any

from forkvm_sdk import Client, RetryPolicy

from . import grade as G
from . import llm as L
from . import tasks as T
from .tools import Outcome, Tools, parse_action, run_visible

REPO_ROOT = Path(__file__).resolve().parents[2]
CONTEXT_TOKENS = 32_768  # llama-server -c (HANDOFF L4)
MAX_COMPLETION = 1024
MIN_COMPLETION = 256
CHARS_PER_TOKEN = 3.0  # conservative estimate for code; only used to stop before overspending

SYSTEM_PROMPT = """You are an autonomous software engineer fixing a bug in a Python repository inside a
Linux sandbox. There is no internet access.

Each reply must contain a short thought followed by exactly ONE action, written as one of these tags:

<bash>shell command</bash>
    Run a shell command in the repository directory (bash; output is truncated).
<read_file path="PATH" start="1" end="200"/>
    Show lines start..end of a file, with line numbers (at most 400 lines).
<write_file path="PATH"><old>exact existing text</old><new>replacement text</new></write_file>
    Replace one exact occurrence of the old text (copy it exactly, including indentation).
<write_file path="PATH">entire new file content</write_file>
    Overwrite a whole file (only for small or new files).
<run_visible_tests/>
    Run the repository's visible test files and show the summary.
<submit/>
    Finish. Your current changes to the repository are your answer.

Rules: one action per reply, nothing after the action tag. Paths may be relative to the
repository root. Fix the library code, do not edit the tests to make them pass.

A good workflow:
1. <run_visible_tests/> to see what fails.
2. Find the code with grep, e.g. <bash>grep -rn "def function_name" --include=*.py .</bash>
3. Read only the lines around it with read_file start/end (about 60 lines).
4. Fix it with the write_file <old>/<new> form.
5. <run_visible_tests/> again; when the fix works, <submit/>.
Every reply costs budget, so do not re-read files you have already seen."""

USER_PROMPT = """Repository: {workdir} (Python, run from source; PYTHONPATH is set by the test runner).

Issue to fix:

{issue}

Start by locating the relevant code."""


def now_utc() -> str:
    return dt.datetime.now(dt.UTC).strftime("%Y%m%dT%H%M%SZ")


@dataclass
class Settings:
    budget: int
    n: int
    seed: int
    steps: int = 30
    tmax_s: float = 900.0
    temperature: float = 0.7
    #: "v1" = M7 ReAct loop (rounds 1-4); "v2" = ADR-015 phase machine (agent.harness).
    harness: str = "v1"

    @property
    def rollout_budget(self) -> int:
        return self.budget // self.n


@dataclass
class Candidate:
    rollout: int
    node: str | None
    value: float
    steps: int
    tokens: int
    submitted: bool
    reason: str
    patch: str
    visible_passed: int = 0
    visible_failed: int = 0
    last_error: bool = False
    extra: dict[str, Any] = field(default_factory=dict)


class Recorder:
    """Thread-safe JSONL writer; every record carries the run's identity."""

    def __init__(self, path: Path, ident: dict[str, Any]) -> None:
        self.path, self.ident = path, ident
        self._lock = threading.Lock()
        path.parent.mkdir(parents=True, exist_ok=True)

    def write(self, rec: dict[str, Any]) -> None:
        line = json.dumps({**self.ident, **rec}, ensure_ascii=False)
        with self._lock, self.path.open("a") as f:
            f.write(line + "\n")


KEEP_FULL_OBSERVATIONS = 3
COLLAPSED_CHARS = 300


def collapse_old_observations(messages: list[dict[str, str]]) -> None:
    """Keep the last KEEP_FULL_OBSERVATIONS tool outputs in full and cut older
    ones to their first COLLAPSED_CHARS characters (messages[0:2] are the
    system prompt and the issue). Bounds per-step prompt cost."""
    obs = [i for i in range(2, len(messages)) if messages[i]["role"] == "user"]
    for i in obs[:-KEEP_FULL_OBSERVATIONS]:
        text = messages[i]["content"]
        if len(text) > COLLAPSED_CHARS and not text.endswith("[older output collapsed]"):
            messages[i] = {"role": "user", "content": text[:COLLAPSED_CHARS] + "\n…[older output collapsed]"}


def value_of(passed: int, failed: int, last_error: bool) -> float:
    """§9 value: fraction of visible tests passing, −0.1 if the last command failed."""
    total = passed + failed
    return (passed / total if total else 0.0) - (0.1 if last_error else 0.0)


def max_completion(llm: Any) -> int:
    """Per-request completion cap: the provider's ``max_completion`` (ADR-014)."""
    return int(getattr(llm, "max_completion", MAX_COMPLETION))


def select(cands: list[Candidate]) -> Candidate:
    """Shared selection rule (§9): highest visible-test value, then fewest steps
    (then lowest rollout index, for determinism)."""
    return sorted(cands, key=lambda c: (-c.value, c.steps, c.rollout))[0]


def run_one(
    llm: L.LLM,
    client: Client,
    task: T.Task,
    node: str,
    s: Settings,
    rollout: int,
    deadline: L.Deadline,
    rec: Recorder,
) -> Candidate:
    seed = s.seed * 100 + rollout
    env = client.spawn(node, 1)[0]
    tools = Tools(client, env, task)
    messages = [
        {"role": "system", "content": SYSTEM_PROMPT},
        {"role": "user", "content": USER_PROMPT.format(workdir=task.workdir, issue=task.issue.strip())},
    ]
    budget = s.rollout_budget
    spent, steps, reason, last_error, submitted = 0, 0, "steps", False, False
    est_next = sum(len(m["content"]) for m in messages) / CHARS_PER_TOKEN
    recent: list[str] = []  # texts of the last three actions
    try:
        while steps < s.steps:
            if deadline.expired():
                reason = "tmax"
                break
            remaining = budget - spent
            if est_next + MIN_COMPLETION > remaining:
                reason = "budget"
                break
            if est_next + MIN_COMPLETION > CONTEXT_TOKENS:
                reason = "context"
                break
            max_tokens = int(min(max_completion(llm), remaining - est_next, CONTEXT_TOKENS - est_next))
            t0 = time.monotonic()
            sent_chars = sum(len(m["content"]) for m in messages)
            c = llm.chat(messages, seed=seed * 1000 + steps, temperature=s.temperature, max_tokens=max_tokens)
            spent += c.tokens
            steps += 1
            action = parse_action(c.text)
            t1 = time.monotonic()
            key = action.summary(10**9) if action else c.text
            repeat = key in recent
            if repeat:
                out = Outcome(
                    "error: you already did exactly this a moment ago and its result is above; "
                    "it was not run again. Do something different.",
                    error=True,
                )
            elif action is None:
                out = Outcome(
                    "error: no action found. End your reply with exactly one action tag, e.g. "
                    "<bash>ls</bash> or <submit/>.",
                    error=True,
                )
            else:
                out = tools.run(action)
            exec_s = time.monotonic() - t1
            last_error = out.error
            recent = [*recent, key][-3:]
            rec.write(
                {
                    "type": "step",
                    "rollout": rollout,
                    "step": steps,
                    "prompt_tokens": c.prompt_tokens,
                    "completion_tokens": c.completion_tokens,
                    "cached_tokens": c.cached_tokens,
                    "total_tokens": c.total_tokens,
                    "tokens_spent": spent,
                    "model": c.served_model,
                    "throttle_s": c.throttle_s,
                    "retries": c.retries,
                    "est_prompt_tokens": round(est_next),
                    "max_tokens": max_tokens,
                    "finish_reason": c.finish_reason,
                    "llm_s": round(c.wall_s, 3),
                    "exec_s": round(exec_s, 3),
                    "wall_s": round(time.monotonic() - t0, 3),
                    "cache_hit": c.cache_hit,
                    "action": action.name if action else None,
                    "action_text": action.summary(1500) if action else c.text[:1500],
                    "error": out.error,
                    "observation": out.observation[:1500],
                    "obs_chars": len(out.observation),
                }
            )
            if out.submitted:
                submitted, reason = True, "submit"
                break
            messages.append({"role": "assistant", "content": c.text})
            messages.append({"role": "user", "content": out.observation})
            collapse_old_observations(messages)
            # Next prompt ≈ its characters × the tokens/char ratio just measured (+5 %).
            ratio = c.prompt_tokens / max(1, sent_chars)
            est_next = sum(len(m["content"]) for m in messages) * ratio * 1.05 + 16
        # Candidate: the env's final state (submitted or not), valued on visible tests.
        vis = run_visible(client, env, task)
        diff = client.sh(
            env, f"cd {task.workdir} && git add -A && git diff --cached task-start", timeout_ms=60_000
        )
        cand_node = client.checkpoint(env)
        cand = Candidate(
            rollout=rollout,
            node=cand_node,
            value=value_of(vis.passed, vis.failed, last_error),
            steps=steps,
            tokens=spent,
            submitted=submitted,
            reason=reason,
            patch=diff.stdout,
            visible_passed=vis.passed,
            visible_failed=vis.failed,
            last_error=last_error,
        )
    finally:
        client.destroy_env(env)
    rec.write({"type": "rollout_end", **{k: v for k, v in asdict(cand).items() if k != "extra"}})
    return cand


GradeFn = Callable[[Client, T.Task, str], G.TestRun]


def run_method(
    llm: L.LLM,
    client: Client,
    task: T.Task,
    s: Settings,
    out_dir: Path,
    *,
    node: str | None = None,
    grade_fn: GradeFn = G.grade,
) -> dict[str, Any]:
    """Run IR-N on one task. ``node`` overrides the task node and ``grade_fn``
    the hidden-test grader (both for the fake backend in tests and smoke mode)."""
    node = node or T.task_node(client, task)
    run_id = f"ir{s.n}-{task.id}-B{s.budget}-s{s.seed}-{now_utc()}"
    ident = {
        "run_id": run_id,
        "task": task.id,
        "method": f"IR-{s.n}",
        "budget": s.budget,
        "seed": s.seed,
        "model": llm.model,
        "provider": getattr(llm, "provider", "env"),
        "harness": s.harness,
        "llm_cache": llm.cache,
    }
    rec = Recorder(out_dir / f"{run_id}.jsonl", ident)
    rec.write({"type": "config", "settings": asdict(s), "task_node": node, "commit": _git_head()})
    t0 = time.monotonic()
    deadline = L.Deadline(llm, s.tmax_s)
    if s.harness == "v2":
        from . import harness as H

        one: Callable[..., Candidate] = H.run_one
    elif s.harness == "v1":
        one = run_one
    else:
        raise ValueError(f"unknown harness {s.harness!r}")
    with cf.ThreadPoolExecutor(max_workers=s.n) as pool:
        futs = [pool.submit(one, llm, client, task, node, s, i, deadline, rec) for i in range(s.n)]
        cands = [f.result() for f in futs]
    rollout_wall = time.monotonic() - t0
    chosen = select(cands)
    graded: dict[int, bool] = {}
    try:
        for c in cands:
            if c.node is not None:
                graded[c.rollout] = grade_fn(client, task, c.node).ok
    finally:
        for c in cands:
            if c.node is not None:
                client.drop_node(c.node)
    result = {
        "type": "result",
        "selected_rollout": chosen.rollout,
        "resolved": graded.get(chosen.rollout, False),
        "oracle_any": any(graded.values()),
        "resolved_by_rollout": graded,
        "tokens": sum(c.tokens for c in cands),
        "steps": sum(c.steps for c in cands),
        "submitted": sum(c.submitted for c in cands),
        "rollout_wall_s": round(rollout_wall, 1),
        "throttle_s": round(deadline.throttled(), 1),
        "wall_s": round(time.monotonic() - t0, 1),
        "selected_value": chosen.value,
        "reasons": [c.reason for c in cands],
        "crashes": sum(c.extra.get("crashes", 0) for c in cands),
        "limit_hits": sum(c.extra.get("limit_hits", 0) for c in cands),
    }
    rec.write(result)
    return {**ident, **result}


def _git_head() -> str:
    try:
        return (REPO_ROOT / ".git" / "HEAD").read_text().strip()
    except OSError:
        return "?"


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(prog="python -m agent.rollout")
    ap.add_argument("--task", action="append", required=True, help="task id (repeatable) or 'all'")
    ap.add_argument("--n", type=int, default=1)
    ap.add_argument("--budget", type=int, required=True)
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--steps", type=int, default=60, help="S_max (ADR-014: 60)")
    ap.add_argument("--tmax-s", type=float, default=900.0)
    ap.add_argument("--temperature", type=float, default=0.7, help="v1 only; v2 uses per-phase temperatures")
    ap.add_argument("--harness", choices=["v1", "v2"], default="v2", help="ADR-015: v2 for all new runs")
    ap.add_argument("--out", type=Path, default=None)
    ap.add_argument("--url", default=os.environ.get("FORKVM_URL", "http://127.0.0.1:7878"))
    a = ap.parse_args(argv)
    ids = T.all_ids() if a.task == ["all"] else a.task
    llm = L.from_env(tasks=[T.load(t) for t in ids])
    out = a.out or REPO_ROOT / ("results/rq3/replay" if llm.cache else "results/rq3/ir")
    if llm.cache and "rq3/ir" in str(out.resolve()):
        ap.error("LLM_CACHE=1 runs must not write into results/rq3/ir (reported RQ3 results)")
    s = Settings(a.budget, a.n, a.seed, a.steps, a.tmax_s, a.temperature, a.harness)
    # Untimed, unrecorded warm-up so that model loading (≈ 70 s cold) is not
    # charged to the first task's wall time. Its tokens belong to no task.
    llm.chat([{"role": "user", "content": "ok"}], seed=0, temperature=0.0, max_tokens=1)
    retry = RetryPolicy(max_attempts=30, base_delay_s=0.5, max_delay_s=5.0)
    with Client(a.url, timeout=600, retry_429=retry) as client:
        for tid in ids:
            r = run_method(llm, client, T.load(tid), s, out)
            print(
                json.dumps(
                    {
                        k: r[k]
                        for k in ("run_id", "resolved", "oracle_any", "tokens", "steps", "wall_s", "reasons")
                    }
                ),
                flush=True,
            )
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
