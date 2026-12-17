"""MILESTONES M8 acceptance on real microVMs: tree search with the scripted toy
LLM on a toy repo built from the ``base`` image finds the fix, and afterwards
``/stats`` shows only the base layers that existed before the run.

    sg kvm -c "FORKVM_KVM_TESTS=1 .venv/bin/pytest python/forkvm_sdk/tests/test_tree_search_vm.py -q"
"""

from __future__ import annotations

import sys
from pathlib import Path

import pytest

from forkvm_sdk import Client

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))  # python/, for `agent`

from agent import grade as G  # noqa: E402
from agent import rollout as R  # noqa: E402
from agent import tasks as T  # noqa: E402
from agent import tree_search as TS  # noqa: E402
from agent.tests.test_tree_search import ToyLLM, toy_task  # noqa: E402

GIT = "git -c user.name=t -c user.email=t@localhost -c commit.gpgsign=false"


def toy_root(client: Client) -> str:
    env = client.create_env("base")
    try:
        # PUT /files does not create parent directories (ADR-011: ENOENT -> 404).
        T.must(client.sh(env, "mkdir -p /work/r", timeout_ms=10_000), "mkdir /work/r")
        client.write_file(env, "/work/r/a.py", "x = 1\n")
        script = (
            f"export HOME=/root && cd /work/r && git init -q && {GIT} add -A && "
            f"{GIT} commit -qm start && git tag task-start"
        )
        T.must(client.sh(env, script, timeout_ms=60_000), "toy repo")
        return client.checkpoint(env)
    finally:
        client.destroy_env(env)


def vm_grade(client: Client, task: T.Task, node: str) -> G.TestRun:
    env = client.spawn(node, 1)[0]
    try:
        ok = client.read_file(env, "/work/r/a.py") == b"x = 2\n"
        return G.TestRun(ok, int(ok), int(not ok), "", 0.0)
    finally:
        client.destroy_env(env)


def test_tree_search_on_microvms_leaves_only_base_layers(
    client: Client, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The image's base node is made on first use (D3, ADR-011); make it before measuring,
    # as --prewarm would, so `before` already counts it.
    client.destroy_env(client.create_env("base"))
    before = client.stats()
    root = toy_root(client)
    task = toy_task()
    # Toy "visible tests" (the toy repo has no pytest suite): pass iff a.py holds the fix.
    check = "grep -q '^x = 2$' /work/r/a.py && echo '1 passed' || echo '1 failed'"
    monkeypatch.setattr(T.Task, "test_cmd", lambda self, files: check)
    s = R.Settings(budget=20_000, n=1, seed=0, steps=6)
    r = TS.run_method(ToyLLM(), client, task, s, tmp_path, node=root, grade_fn=vm_grade)  # type: ignore[arg-type]
    assert r["resolved"] is True
    client.drop_node(root)
    after = client.stats()
    assert after.live_envs == 0
    assert (after.nodes, after.layers) == (before.nodes, before.layers)
