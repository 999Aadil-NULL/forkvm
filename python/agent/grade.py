"""Grading (MILESTONES M7): hidden tests run in a fresh spawn of a node.

    python -m agent.grade --selfcheck [task_id ...]

``--selfcheck`` checks, per task, on real microVMs: the buggy task node fails
the hidden tests; the reference state (task node + ``git apply -R bug.patch``)
passes them; the visible tests pass on the reference state and fail on the
buggy state exactly when the task has a visible reproducer.
"""

from __future__ import annotations

import argparse
import os
import re
import sys
import time
from dataclasses import dataclass

from forkvm_sdk import Client

from . import tasks as T

_COUNTS = re.compile(r"(\d+) (passed|failed|error|errors|skipped|xfailed|xpassed)\b")


@dataclass(frozen=True)
class TestRun:
    ok: bool
    passed: int
    failed: int
    output: str
    duration_s: float

    @property
    def fraction(self) -> float:
        total = self.passed + self.failed
        return self.passed / total if total else 0.0


def parse_counts(out: str) -> tuple[int, int]:
    """(passed, failed+errors) from pytest's last summary line."""
    lines = [ln for ln in out.strip().splitlines() if _COUNTS.search(ln)]
    if not lines:
        return 0, 0
    counts = {k: int(n) for n, k in _COUNTS.findall(lines[-1])}
    return counts.get("passed", 0), counts.get("failed", 0) + counts.get("error", 0) + counts.get("errors", 0)


def run_tests(client: Client, env: str, task: T.Task, files: list[str]) -> TestRun:
    t = time.monotonic()
    r = client.sh(env, task.test_cmd(files) + " 2>&1", timeout_ms=T.TEST_TIMEOUT_MS)
    passed, failed = parse_counts(r.stdout)
    if r.timed_out and failed == 0:
        failed = 1
    return TestRun(r.ok, passed, failed, r.stdout, time.monotonic() - t)


def grade(client: Client, task: T.Task, node: str) -> TestRun:
    """Hidden-test result of ``node``. Resolved ⇔ ``ok``."""
    env = client.spawn(node, 1)[0]
    try:
        for path, data in task.hidden_files().items():
            client.write_file(env, path, data)
        return run_tests(client, env, task, task.hidden_tests)
    finally:
        client.destroy_env(env)


def reference_node(client: Client, task: T.Task, node: str) -> str:
    env = client.spawn(node, 1)[0]
    try:
        client.write_file(env, "/tmp/bug.patch", task.bug_patch)
        T.must(client.sh(env, f"cd {task.workdir} && git apply -R /tmp/bug.patch"), "reverse bug.patch")
        return client.checkpoint(env)
    finally:
        client.destroy_env(env)


def visible(client: Client, task: T.Task, node: str) -> TestRun:
    env = client.spawn(node, 1)[0]
    try:
        return run_tests(client, env, task, task.visible_tests)
    finally:
        client.destroy_env(env)


def selfcheck(client: Client, ids: list[str]) -> bool:
    all_ok = True
    for tid in ids:
        task = T.load(tid)
        node = T.task_node(client, task)
        ref = reference_node(client, task, node)
        try:
            hb, hr = grade(client, task, node), grade(client, task, ref)
            vb, vr = visible(client, task, node), visible(client, task, ref)
        finally:
            client.drop_node(ref)
        checks = {
            "hidden_fails_buggy": not hb.ok,
            "hidden_passes_ref": hr.ok,
            "visible_passes_ref": vr.ok,
            "visible_fails_buggy_iff_reproducer": (not vb.ok) == bool(task.meta["visible_reproducer"]),
        }
        ok = all(checks.values())
        all_ok &= ok
        print(
            f"{'PASS' if ok else 'FAIL'} {tid:20} hidden buggy {hb.passed}/{hb.passed + hb.failed} "
            f"ref {hr.passed}/{hr.passed + hr.failed}; visible buggy {vb.passed}/{vb.passed + vb.failed} "
            f"ref {vr.passed}/{vr.passed + vr.failed}"
            + ("" if ok else f"  {[k for k, v in checks.items() if not v]}\n{hr.output[-2000:]}"),
            flush=True,
        )
    return all_ok


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(prog="python -m agent.grade")
    ap.add_argument("--selfcheck", action="store_true")
    ap.add_argument("ids", nargs="*")
    ap.add_argument("--dev", action="store_true", help="the harness dev set (ADR-015 (17))")
    ap.add_argument("--url", default=os.environ.get("FORKVM_URL", "http://127.0.0.1:7878"))
    a = ap.parse_args(argv)
    if not a.selfcheck:
        ap.error("only --selfcheck is a command; grade() is used by agent.rollout")
    with Client(a.url, timeout=600) as c:
        return 0 if selfcheck(c, a.ids or (T.dev_ids() if a.dev else T.all_ids())) else 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
