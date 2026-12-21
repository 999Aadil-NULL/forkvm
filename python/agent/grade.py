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
import shlex
import sys
import time
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass

from forkvm_sdk import Client, ExecResult, ForkVMError

from . import tasks as T

_COUNTS = re.compile(r"(\d+) (passed|failed|error|errors|skipped|xfailed|xpassed)\b")


@dataclass(frozen=True)
class TestRun:
    ok: bool
    passed: int
    failed: int
    output: str
    duration_s: float
    #: which guest-side cap ended or broke the run (ADR-015 (26)); "" = none
    limit: str = ""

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


class SandboxCrash(Exception):
    """A candidate killed its sandbox (ADR-015 (27)): a failed attempt, not infrastructure."""


#: Orchestrator 500s that mean the guest agent is gone or no longer answers.
_AGENT_LOST = re.compile(
    r"agent closed the connection|agent request timed out|connection re(set|fused)|broken pipe", re.I
)


def agent_lost(client: Client, env: str, e: ForkVMError) -> bool:
    """True if ``e`` means the guest agent died or hangs. Any other server error
    counts only if a trivial command in the same env fails as well."""
    if e.status != 500:
        return False
    if _AGENT_LOST.search(e.message):
        return True
    try:
        client.sh(env, "true", timeout_ms=5_000)
    except ForkVMError:
        return True
    return False


@contextmanager
def candidate_ops(client: Client, env: str) -> Iterator[None]:
    """Env operations that run (or directly follow) a candidate's code: losing
    the agent here raises :class:`SandboxCrash`; every other error passes through."""
    try:
        yield
    except ForkVMError as e:
        if agent_lost(client, env, e):
            raise SandboxCrash(e.message) from e
        raise


_OOM_MARK = "@@forkvm oom_kill="


def scoped(cmd: str) -> str:
    """``cmd`` in its own transient systemd scope with a resident-memory cap. The
    OOM killer then acts inside the scope and picks ``cmd`` (score 1000) over the
    shell around it, which reports the kill count after the test output."""
    inner = (
        "echo 0 > /proc/self/oom_score_adj; "  # the agent's -1000 is inherited
        f"(echo 1000 > /proc/self/oom_score_adj; exec {cmd}); rc=$?; "
        "n=$(sed -n 's/^oom_kill //p' /sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)/memory.events); "
        f"echo; echo '{_OOM_MARK}'$n; exit $rc"
    )
    return (
        f"systemd-run --scope --quiet --collect -p MemoryMax={T.TEST_MEM_BYTES} -p MemorySwapMax=0 "
        f"-p OOMPolicy=continue -- sh -c {shlex.quote(inner)}"
    )


def limited(cmd: str) -> str:
    """``cmd`` under the guest-side caps of ADR-015 (26): memory, CPU, file size."""
    return scoped(
        f"prlimit --cpu={T.TEST_CPU_S}:{T.TEST_CPU_S + 2} --fsize={T.TEST_FSIZE_BYTES} "
        f"sh -c {shlex.quote(cmd)}"
    )


def split_oom(out: str) -> tuple[str, int]:
    """(test output, processes the OOM killer ended in the scope)."""
    head, mark, tail = out.rpartition(_OOM_MARK)
    if not mark:
        return out, 0
    n = tail.strip()
    return head.rstrip("\n") + "\n", int(n) if n.isdigit() else 0


_FSIZE = re.compile(r"\[Errno 27\] File too large")


def limit_hit(r: ExecResult, out: str, oom_kills: int) -> str:
    """Which cap a finished test command ran into ("" = none)."""
    if r.timed_out:
        return f"wall time > {T.TEST_TIMEOUT_MS // 1000} s"
    if oom_kills:
        return f"memory > {T.TEST_MEM_BYTES >> 20} MiB"
    if r.ok:
        return ""
    if r.code in (128 + 24, 128 + 9):  # SIGXCPU at the soft CPU limit, SIGKILL at the hard one
        return f"CPU time > {T.TEST_CPU_S} s"
    if _FSIZE.search(out):
        return f"file size > {T.TEST_FSIZE_BYTES >> 20} MiB"
    return ""


def run_tests(client: Client, env: str, task: T.Task, files: list[str]) -> TestRun:
    t = time.monotonic()
    r = client.sh(env, limited(task.test_cmd(files) + " 2>&1"), timeout_ms=T.TEST_TIMEOUT_MS)
    out, oom_kills = split_oom(r.stdout)
    passed, failed = parse_counts(out)
    limit = limit_hit(r, out, oom_kills)
    if limit and failed == 0:
        failed = 1
    return TestRun(r.ok and not limit, passed, failed, out, time.monotonic() - t, limit)


def grade(client: Client, task: T.Task, node: str) -> TestRun:
    """Hidden-test result of ``node``. Resolved ⇔ ``ok``."""
    env = client.spawn(node, 1)[0]
    try:
        for path, data in task.hidden_files().items():
            client.write_file(env, path, data)
        try:
            with candidate_ops(client, env):
                return run_tests(client, env, task, task.hidden_tests)
        except SandboxCrash as e:
            return TestRun(False, 0, 1, f"candidate crashed sandbox: {e}", 0.0, "sandbox crash")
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
