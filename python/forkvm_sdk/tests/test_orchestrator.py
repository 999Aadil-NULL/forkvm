"""M5 acceptance tests (MILESTONES.md) through the SDK."""

from __future__ import annotations

import threading
import time
from collections.abc import Callable

import pytest

from forkvm_sdk import Client, ConflictError, ExecResult, NotFoundError

from .conftest import Daemon


def sh(client: Client, env: str, script: str) -> str:
    r = client.sh(env, script, timeout_ms=60_000)
    assert r.ok, f"{script!r} in {env}: {r}"
    return r.stdout.strip()


def test_create_exec_fork_fork_isolation_destroy(client: Client) -> None:
    """Create an env, exec, fork 4, fork one child 4 again, check isolation,
    destroy everything; /stats then reports 0 live envs and 1 layer."""
    root = client.create_env("base")
    r = client.exec(root, ["sh", "-c", "echo hi; echo err >&2; exit 3"])
    assert (r.code, r.stdout, r.stderr, r.timed_out) == (3, "hi\n", "err\n", False)
    sh(client, root, "echo from-root > /root/origin; echo from-root > /dev/shm/origin")

    first = client.fork(root, 4)
    assert len(set(first.envs)) == 4
    for env in first.envs:
        assert sh(client, env, "cat /root/origin /dev/shm/origin") == "from-root\nfrom-root"

    middle = first.envs[1]
    sh(client, middle, "echo from-middle > /root/middle; echo from-middle > /dev/shm/middle")
    second = client.fork(middle, 4)
    assert len(set(second.envs)) == 4 and not set(second.envs) & set(first.envs)

    # Tree shape: base node -> first.node -> second.node.
    tree = client.tree()
    base = next(n for n in tree.nodes if n.image_base == "base")
    n1, n2 = tree.node(first.node), tree.node(second.node)
    assert n1 is not None and n2 is not None
    assert (n1.parent, n1.depth, n2.parent, n2.depth) == (base.id, 2, first.node, 3)
    assert sorted(n2.envs) == sorted([*second.envs, middle])
    assert len(tree.envs) == 9

    # Isolation: every env writes its own id to disk and to tmpfs.
    everyone = [root, *first.envs, *second.envs]
    for env in everyone:
        sh(client, env, f"echo {env} > /root/who; echo {env} > /dev/shm/who; sync")
    for env in everyone:
        assert sh(client, env, "cat /root/who /dev/shm/who") == f"{env}\n{env}", f"write leaked into {env}"
        assert sh(client, env, "cat /run/forkvm/env_id") == env
    # Inheritance: grandchildren carry the middle child's state, its siblings do not.
    for env in second.envs:
        assert (
            sh(client, env, "cat /root/middle /dev/shm/middle /root/origin")
            == "from-middle\nfrom-middle\nfrom-root"
        )
    for env in [root, first.envs[0], first.envs[2], first.envs[3]]:
        assert sh(client, env, "ls /root/middle /dev/shm/middle 2>/dev/null | wc -l") == "0"

    # Destroy everything.
    for env in everyone:
        client.destroy_env(env)
    with pytest.raises(NotFoundError):
        client.exec(root, ["true"])
    client.drop_node(first.node)
    client.drop_node(second.node)
    with pytest.raises(ConflictError):
        client.drop_node(base.id)

    stats = client.stats()
    assert (stats.live_envs, stats.layers, stats.nodes) == (0, 1, 1), stats
    assert stats.counters["forks"] == 2
    assert stats.latency_ms["checkpoint.snapshot_write"]["count"] >= 2


def test_fork_returns_409_while_exec_runs(client: Client) -> None:
    env = client.create_env("base")
    result: list[ExecResult] = []
    runner = threading.Thread(target=lambda: result.append(client.sh(env, "sleep 3; echo done")))
    runner.start()
    try:
        time.sleep(1.0)
        with pytest.raises(ConflictError) as fork_err:
            client.fork(env, 1)
        assert fork_err.value.status == 409
        with pytest.raises(ConflictError):
            client.checkpoint(env)
    finally:
        runner.join(timeout=60)
    # The exec was not disturbed, and no node or env was created by the rejected calls.
    assert result and result[0].ok and result[0].stdout == "done\n"
    tree = client.tree()
    assert [e.id for e in tree.envs] == [env]
    assert all(n.image_base is not None for n in tree.nodes)

    # Once the exec is over, the same fork succeeds.
    forked = client.fork(env, 1)
    assert sh(client, forked.envs[0], "echo ok") == "ok"
    assert client.stats().counters["snapshot_conflicts"] == 2


@pytest.mark.parametrize("hard", [True, False], ids=["sigkill", "sigterm"])
def test_restart_preserves_nodes(daemon: Daemon, hard: bool) -> None:
    with daemon.client() as c:
        env = c.create_env("base")
        sh(c, env, "echo keep-me > /root/marker; echo keep-me > /dev/shm/marker")
        shallow = c.checkpoint(env)
        sh(c, env, "echo deeper > /root/deeper")
        deep = c.fork(env, 1)
        before = {n.id: (n.parent, n.depth, n.backend, n.image_base) for n in c.tree().nodes}
        layers_before = c.stats().layers
        assert len(before) == 3 and c.stats().live_envs == 2

    daemon.stop(hard=hard)
    daemon.start()

    with daemon.client() as c:
        tree = c.tree()
        assert {n.id: (n.parent, n.depth, n.backend, n.image_base) for n in tree.nodes} == before
        stats = c.stats()
        # Envs do not survive a restart; nodes and their layers do.
        assert (stats.live_envs, len(tree.envs), stats.layers) == (0, 0, layers_before)

        # The preserved nodes are usable, with the right state at each level.
        (a,) = c.spawn(shallow)
        (b,) = c.spawn(deep.node)
        assert (
            sh(c, a, "cat /root/marker /dev/shm/marker; ls /root/deeper 2>/dev/null | wc -l")
            == "keep-me\nkeep-me\n0"
        )
        assert sh(c, b, "cat /root/marker /dev/shm/marker /root/deeper") == "keep-me\nkeep-me\ndeeper"
        # And new envs still come from the image's base node, without a new cold boot.
        fresh = c.create_env("base")
        assert sh(c, fresh, "ls /root/marker 2>/dev/null | wc -l") == "0"
        assert c.stats().counters.get("image_cold_boots", 0) == 0

        for e in (a, b, fresh):
            c.destroy_env(e)
        c.drop_node(shallow)
        c.drop_node(deep.node)
        stats = c.stats()
        assert (stats.live_envs, stats.layers, stats.nodes) == (0, 1, 1), stats


def test_flatten_policy_is_applied_by_the_orchestrator(make_daemon: Callable[..., Daemon]) -> None:
    """D5 wiring: with fanout 2, a node forked twice is flattened in the
    background and later spawns from it use the File backend."""
    daemon = make_daemon("--flatten-fanout", "2")
    with daemon.client() as c:
        env = c.create_env("base")
        sh(c, env, "echo flat-me > /dev/shm/marker")
        forked = c.fork(env, 2)
        deadline = time.monotonic() + 60
        while True:
            node = c.tree().node(forked.node)
            assert node is not None
            if node.backend == "file":
                break
            assert time.monotonic() < deadline, f"node was not flattened: {node}"
            time.sleep(0.1)
        assert node.depth == 1
        assert c.stats().counters["flatten_submitted"] >= 1
        # Children spawned before the flatten keep working (I6) ...
        for child in forked.envs:
            assert sh(c, child, "cat /dev/shm/marker") == "flat-me"
        # ... and a spawn after it sees the same state through the flat file.
        (late,) = c.spawn(forked.node)
        assert sh(c, late, "cat /dev/shm/marker") == "flat-me"

        for e in [env, late, *forked.envs]:
            c.destroy_env(e)
        c.drop_node(forked.node)
        stats = c.stats()
        assert (stats.live_envs, stats.layers, stats.nodes) == (0, 1, 1), stats
