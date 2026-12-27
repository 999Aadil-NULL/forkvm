"""Tree search TS (ARCHITECTURE §9 as fixed by ADR-012; MILESTONES M8).

A search node is a ForkVM node + transcript + stats {V, N, depth}. Each
expansion picks the frontier node with the highest priority, sends
``widen(s) − proposed(s)`` chat requests with distinct seeds, drops duplicate
actions, runs each new action in an env spawned from the node, values the
result on the visible tests, checkpoints it as a child and destroys the env.
Children reached by SUBMIT or with value 1.0 are candidates. The frontier is
capped at F nodes; the rest are dropped (layer GC). Budget B counts every
request's reported ``usage``, duplicates included. Prompts, tools, value and
selection rule are IR's (``agent.rollout``).

    python -m agent.tree_search --task ID [--task ID …] --budget 100000 --seed 0 \
        [--out results/rq3/ts] [--steps 30] [--tmax-s 900]

Writes one JSONL file per (task, budget, seed) with the same record types as
IR (``config``, ``step`` per request, ``result``) plus ``child`` records.
"""

from __future__ import annotations

import argparse
import concurrent.futures as cf
import json
import math
import os
import sys
import threading
import time
from collections import Counter
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any

from forkvm_sdk import Client, RetryPolicy

from . import grade as G
from . import llm as L
from . import rollout as R
from . import tasks as T
from .tools import Action, Outcome, Tools, parse_action, run_visible


@dataclass(frozen=True)
class Params:
    """§9 defaults. ``parallel`` bounds concurrent child envs (≤ max_live_envs)."""

    c: float = 0.5
    lam: float = 0.02
    k0: int = 3
    k_max: int = 6
    alpha: float = 0.5
    frontier_cap: int = 32
    parallel: int = 4
    # ADR-018 (harness v2 only): keep fully widened nodes in the frontier and stop at the
    # first candidate; False = harness v2.2 behaviour (retire a node after k_max proposals).
    persist: bool = False


@dataclass(eq=False)
class SNode:
    sid: int
    parent: SNode | None
    depth: int
    messages: list[dict[str, str]]
    recent: list[str]  # keys of the last three actions on this trajectory (IR's repeat rule)
    node: str | None = None  # ForkVM node; None while the node lives only as a hot env
    env: str | None = None  # live env (hot path, ADR-012 (5))
    value: float = 0.0  # §9 value of this state
    V: float = 0.0  # best value in the subtree (backup)
    N: int = 0  # expansions of this node or a descendant
    proposed: int = 0  # requests sent from this node (widening counts these)
    tried: set[str] = field(default_factory=set)
    submitted: bool = False
    candidate: bool = False
    last_error: bool = False
    visible: tuple[int, int] = (0, 0)
    tokens: int = 0  # tokens of the request that produced this node
    patch: str = ""
    dropped: bool = False


def widen(n_s: int, p: Params) -> int:
    """Number of proposals a node with N_s visits should have received (§9)."""
    return min(p.k_max, math.ceil(p.k0 * (1 + n_s) ** p.alpha))


def priority(s: SNode, p: Params) -> float:
    n_parent = s.parent.N if s.parent is not None else s.N
    return s.V + p.c * math.sqrt(math.log(1 + n_parent) / (1 + s.N)) - p.lam * s.depth


def best(nodes: list[SNode]) -> SNode:
    """Shared selection rule: highest value, then fewest steps (depth), then oldest."""
    return min(nodes, key=lambda n: (-n.value, n.depth, n.sid))


class Search:
    def __init__(
        self,
        llm: L.LLM,
        client: Client,
        task: T.Task,
        root_node: str,
        s: R.Settings,
        p: Params,
        rec: R.Recorder,
        deadline: L.Deadline,
    ) -> None:
        self.llm, self.client, self.task, self.s, self.p, self.rec = llm, client, task, s, p, rec
        self.deadline = deadline
        self.spent = 0
        self.requests = 0
        self.ratio = 1.0 / R.CHARS_PER_TOKEN  # tokens per prompt character, re-measured each request
        self.nodes: list[SNode] = []
        self.hot: SNode | None = None
        self.stop = "frontier"
        self.n = Counter[str]()
        self._lock = threading.Lock()
        messages = [
            {"role": "system", "content": R.SYSTEM_PROMPT},
            {"role": "user", "content": R.USER_PROMPT.format(workdir=task.workdir, issue=task.issue.strip())},
        ]
        self.root = self._new(None, 0, messages, [])
        self.root.node = root_node

    def _new(
        self, parent: SNode | None, depth: int, messages: list[dict[str, str]], recent: list[str]
    ) -> SNode:
        with self._lock:
            n = SNode(len(self.nodes), parent, depth, messages, recent)
            self.nodes.append(n)
            return n

    # -- main loop --------------------------------------------------------
    def run(self) -> None:
        frontier = [self.root]
        while frontier:
            if self.deadline.expired():
                self.stop = "tmax"
                break
            s = max(frontier, key=lambda n: (priority(n, self.p), -n.sid))
            if s.depth >= self.s.steps or self._est(s) + R.MIN_COMPLETION > R.CONTEXT_TOKENS:
                frontier.remove(s)  # cannot be expanded: step cap (ADR-012 (4)) or context full
                self._retire(s)
                continue
            self._park_hot(keep=s)
            k = min(max(1, widen(s.N, self.p) - s.proposed), self.p.k_max - s.proposed)
            fresh, out_of_budget = self._propose(s, k)
            children = self._expand(s, fresh)
            frontier += [c for c in children if not c.submitted]  # submit ends a trajectory (ADR-012 (7))
            self._backup(s, max((c.value for c in children), default=None))
            self.n["expansions"] += 1
            if s.proposed >= self.p.k_max:
                frontier.remove(s)
                self._retire(s)
            frontier = self._prune(frontier)
            if out_of_budget:
                self.stop = "budget"
                break
        self._park_hot(keep=None)
        self.frontier_left = len(frontier)

    def _est(self, s: SNode) -> float:
        return sum(len(m["content"]) for m in s.messages) * self.ratio * 1.05 + 16

    def _propose(self, s: SNode, k: int) -> tuple[list[tuple[L.Completion, Action | None, str]], bool]:
        """k requests with distinct seeds (ADR-012 (1)); returns the new, distinct
        actions and whether the budget guard stopped it."""
        fresh: list[tuple[L.Completion, Action | None, str]] = []
        chars = sum(len(m["content"]) for m in s.messages)
        for _ in range(k):
            if self.deadline.expired():
                break
            est = self._est(s)
            remaining = self.s.budget - self.spent
            if est + R.MIN_COMPLETION > remaining:
                return fresh, True
            max_tokens = int(min(R.max_completion(self.llm), remaining - est, R.CONTEXT_TOKENS - est))
            seed = self.s.seed * 1_000_000 + self.requests
            t0 = time.monotonic()
            c = self.llm.chat(s.messages, seed=seed, temperature=self.s.temperature, max_tokens=max_tokens)
            self.requests += 1
            self.spent += c.tokens
            s.proposed += 1
            self.ratio = c.prompt_tokens / max(1, chars)
            a = parse_action(c.text)
            key = a.summary(10**9) if a else c.text
            dup = key in s.tried
            s.tried.add(key)
            self.n["duplicates"] += dup
            self.rec.write(
                {
                    "type": "step",
                    "node": s.sid,
                    "depth": s.depth,
                    "seed": seed,
                    "prompt_tokens": c.prompt_tokens,
                    "completion_tokens": c.completion_tokens,
                    "cached_tokens": c.cached_tokens,
                    "total_tokens": c.total_tokens,
                    "model": c.served_model,
                    "throttle_s": c.throttle_s,
                    "retries": c.retries,
                    "tokens_spent": self.spent,
                    "est_prompt_tokens": round(est),
                    "max_tokens": max_tokens,
                    "finish_reason": c.finish_reason,
                    "llm_s": round(c.wall_s, 3),
                    "wall_s": round(time.monotonic() - t0, 3),
                    "cache_hit": c.cache_hit,
                    "action": a.name if a else None,
                    "action_text": a.summary(1500) if a else c.text[:1500],
                    "duplicate": dup,
                }
            )
            if not dup:
                fresh.append((c, a, key))
        return fresh, False

    def _expand(self, s: SNode, fresh: list[tuple[L.Completion, Action | None, str]]) -> list[SNode]:
        if not fresh:
            return []
        hot = len(fresh) == 1
        if s.env is not None:  # s is the hot node: make its state spawnable first (lazy checkpoint)
            if s.node is None:
                s.node = self.client.checkpoint(s.env)
            if hot:
                envs, s.env = [s.env], None  # the action runs in the same env: no spawn
                self.n["hot_steps"] += 1
            else:
                self.client.destroy_env(s.env)
                s.env = None
                envs = self.client.spawn(str(s.node), len(fresh))
            self.hot = None
        else:
            envs = self.client.spawn(str(s.node), len(fresh))
        workers = max(1, min(self.p.parallel, len(fresh)))
        with cf.ThreadPoolExecutor(max_workers=workers) as pool:
            futs = [
                pool.submit(self._child, s, c, a, key, e, hot)
                for (c, a, key), e in zip(fresh, envs, strict=True)
            ]
            children = [f.result() for f in futs]
        if hot:
            self.hot = children[0]
        return children

    def _child(self, s: SNode, c: L.Completion, a: Action | None, key: str, env: str, hot: bool) -> SNode:
        try:
            t0 = time.monotonic()
            if key in s.recent:
                out = Outcome(
                    "error: you already did exactly this a moment ago and its result is above; "
                    "it was not run again. Do something different.",
                    error=True,
                )
            elif a is None:
                out = Outcome(
                    "error: no action found. End your reply with exactly one action tag, e.g. "
                    "<bash>ls</bash> or <submit/>.",
                    error=True,
                )
            else:
                out = Tools(self.client, env, self.task).run(a)
            vis = run_visible(self.client, env, self.task)
            msgs = [
                *s.messages,
                {"role": "assistant", "content": c.text},
                {"role": "user", "content": out.observation},
            ]
            R.collapse_old_observations(msgs)
            child = self._new(s, s.depth + 1, msgs, [*s.recent, key][-3:])
            child.value = child.V = R.value_of(vis.passed, vis.failed, out.error)
            child.submitted, child.last_error = out.submitted, out.error
            child.visible, child.tokens = (vis.passed, vis.failed), c.tokens
            child.candidate = out.submitted or child.value >= 1.0
            if child.candidate:
                child.patch = self._diff(env)
            if hot:
                child.env = env  # stays live; checkpointed lazily (ADR-012 (5))
            else:
                child.node = self.client.checkpoint(env)
                self.client.destroy_env(env)
        except BaseException:
            self._destroy_quietly(env)
            raise
        self.rec.write(
            {
                "type": "child",
                "node": child.sid,
                "parent": s.sid,
                "depth": child.depth,
                "value": child.value,
                "visible_passed": vis.passed,
                "visible_failed": vis.failed,
                "error": out.error,
                "submitted": out.submitted,
                "candidate": child.candidate,
                "hot": hot,
                "exec_s": round(time.monotonic() - t0, 3),
                "observation": out.observation[:1500],
            }
        )
        return child

    def _diff(self, env: str) -> str:
        cmd = f"cd {self.task.workdir} && git add -A && git diff --cached task-start"
        return self.client.sh(env, cmd, timeout_ms=60_000).stdout

    def _backup(self, s: SNode, v: float | None) -> None:
        n: SNode | None = s
        while n is not None:
            n.N += 1
            if v is not None and v > n.V:
                n.V = v
            n = n.parent

    def _park_hot(self, keep: SNode | None) -> None:
        """Checkpoint and release the hot env unless it belongs to ``keep``."""
        h = self.hot
        if h is None or h is keep or h.env is None:
            return
        if h.node is None:
            h.node = self.client.checkpoint(h.env)
        self.client.destroy_env(h.env)
        h.env, self.hot = None, None

    def _retire(self, s: SNode) -> None:
        """Release a node that left the frontier, unless it is the root or a candidate."""
        if s is self.root or s.candidate:
            return
        if s.env is not None:
            self._destroy_quietly(s.env)
            s.env = None
            if self.hot is s:
                self.hot = None
        if s.node is not None and not s.dropped:
            self.client.drop_node(s.node)
            s.dropped = True

    def _prune(self, frontier: list[SNode]) -> list[SNode]:
        if len(frontier) <= self.p.frontier_cap:
            return frontier
        ranked = sorted(frontier, key=lambda n: (-priority(n, self.p), n.sid))
        for n in ranked[self.p.frontier_cap :]:
            self._retire(n)
            self.n["pruned"] += 1
        return ranked[: self.p.frontier_cap]

    def _destroy_quietly(self, env: str) -> None:
        try:
            self.client.destroy_env(env)
        except Exception:  # noqa: BLE001 - cleanup must not mask the original error
            pass

    # -- output -----------------------------------------------------------
    def choose(self) -> SNode:
        cands = [n for n in self.nodes if n.candidate]
        held = [n for n in self.nodes if n is not self.root and n.node is not None and not n.dropped]
        pool = cands or held
        chosen = best(pool) if pool else self.root
        if chosen is not self.root and not chosen.patch and chosen.node is not None:
            env = self.client.spawn(chosen.node, 1)[0]
            try:
                chosen.patch = self._diff(env)
            finally:
                self.client.destroy_env(env)
        return chosen

    def release_all(self) -> None:
        """Drop every node except the root and destroy any live env (ADR-012 (6))."""
        for n in self.nodes:
            if n.env is not None:
                self._destroy_quietly(n.env)
                n.env = None
            if n is not self.root and n.node is not None and not n.dropped:
                try:
                    self.client.drop_node(n.node)
                except Exception:  # noqa: BLE001
                    pass
                n.dropped = True
        self.hot = None


def run_method(
    llm: L.LLM,
    client: Client,
    task: T.Task,
    s: R.Settings,
    out_dir: Path,
    *,
    p: Params | None = None,
    node: str | None = None,
    grade_fn: R.GradeFn = G.grade,
) -> dict[str, Any]:
    """Run TS on one task with total budget ``s.budget`` (``s.n`` is ignored)."""
    p = p or Params()
    if p.persist and getattr(s, "harness", "v1") != "v2":
        raise ValueError("Params.persist (ADR-018) is implemented for harness v2 only")
    if getattr(s, "harness", "v1") == "v2":
        from . import harness as H

        return H.run_method_ts(llm, client, task, s, out_dir, p=p, node=node, grade_fn=grade_fn)
    root = node or T.task_node(client, task)
    run_id = f"ts-{task.id}-B{s.budget}-s{s.seed}-{R.now_utc()}"
    ident = {
        "run_id": run_id,
        "task": task.id,
        "method": "TS",
        "budget": s.budget,
        "seed": s.seed,
        "model": llm.model,
        "provider": getattr(llm, "provider", "env"),
        "llm_cache": llm.cache,
    }
    rec = R.Recorder(out_dir / f"{run_id}.jsonl", ident)
    rec.write(
        {
            "type": "config",
            "settings": asdict(s),
            "params": asdict(p),
            "task_node": root,
            "commit": R._git_head(),
        }
    )
    t0 = time.monotonic()
    search = Search(llm, client, task, root, s, p, rec, L.Deadline(llm, s.tmax_s))
    try:
        search.run()
        search_wall = time.monotonic() - t0
        chosen = search.choose()
        to_grade = {n.sid: n for n in search.nodes if n.candidate}
        to_grade[chosen.sid] = chosen
        graded = {sid: grade_fn(client, task, str(n.node)).ok for sid, n in to_grade.items()}
    finally:
        search.release_all()
    kids = [n for n in search.nodes if n is not search.root]
    for n in (x for x in search.nodes if x.candidate):
        rec.write(
            {
                "type": "candidate",
                "node": n.sid,
                "depth": n.depth,
                "value": n.value,
                "submitted": n.submitted,
                "resolved": graded.get(n.sid),
                "patch": n.patch[:20000],
            }
        )
    result = {
        "type": "result",
        "selected_node": chosen.sid,
        "selected_depth": chosen.depth,
        "resolved": graded[chosen.sid],
        "oracle_any": any(graded.values()),
        "resolved_by_candidate": graded,
        "tokens": search.spent,
        "requests": search.requests,
        "steps": len(kids),
        "submitted": sum(n.submitted for n in kids),
        "candidates": sum(n.candidate for n in kids),
        "max_depth": max((n.depth for n in kids), default=0),
        "search_wall_s": round(search_wall, 1),
        "throttle_s": round(search.deadline.throttled(), 1),
        "wall_s": round(time.monotonic() - t0, 1),
        "selected_value": chosen.value,
        "selected_patch": chosen.patch[:20000],
        "reasons": [search.stop],
        "frontier_left": search.frontier_left,
        **{k: search.n[k] for k in ("expansions", "duplicates", "hot_steps", "pruned")},
    }
    rec.write(result)
    return {**ident, **result}


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(prog="python -m agent.tree_search")
    ap.add_argument("--task", action="append", required=True, help="task id (repeatable) or 'all'")
    ap.add_argument("--budget", type=int, required=True)
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--steps", type=int, default=60, help="S_max: maximum trajectory depth (ADR-014: 60)")
    ap.add_argument("--harness", choices=["v1", "v2"], default="v2", help="ADR-015: v2 for all new runs")
    ap.add_argument("--tmax-s", type=float, default=900.0)
    ap.add_argument("--temperature", type=float, default=0.7)
    ap.add_argument("--parallel", type=int, default=Params.parallel)
    ap.add_argument("--persist", action="store_true", help="ADR-018: expand until solved or a cap (v2 only)")
    ap.add_argument("--out", type=Path, default=None)
    ap.add_argument("--url", default=os.environ.get("FORKVM_URL", "http://127.0.0.1:7878"))
    a = ap.parse_args(argv)
    ids = T.all_ids() if a.task == ["all"] else a.task
    llm = L.from_env(tasks=[T.load(t) for t in ids])
    out = a.out or R.REPO_ROOT / ("results/rq3/replay" if llm.cache else "results/rq3/ts")
    if llm.cache and "rq3/ts" in str(out.resolve()):
        ap.error("LLM_CACHE=1 runs must not write into results/rq3/ts (reported RQ3 results)")
    s = R.Settings(a.budget, 1, a.seed, a.steps, a.tmax_s, a.temperature, a.harness)
    llm.chat(
        [{"role": "user", "content": "ok"}], seed=0, temperature=0.0, max_tokens=1
    )  # warm-up, unrecorded
    retry = RetryPolicy(max_attempts=30, base_delay_s=0.5, max_delay_s=5.0)
    with Client(a.url, timeout=600, retry_429=retry) as client:
        for tid in ids:
            r = run_method(llm, client, T.load(tid), s, out, p=Params(parallel=a.parallel, persist=a.persist))
            keys = ("run_id", "resolved", "oracle_any", "tokens", "steps", "wall_s", "reasons")
            keys += ("expansions", "max_depth", "children", "candidates") if a.harness == "v2" else ()
            print(json.dumps({k: r[k] for k in keys}), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
