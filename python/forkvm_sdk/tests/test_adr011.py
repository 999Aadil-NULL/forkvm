"""ADR-011 through the SDK, against real microVMs: file routes, --prewarm,
opt-in retry of HTTP 429."""

from __future__ import annotations

import hashlib
import os
import shutil
import threading
import time
from collections.abc import Callable
from pathlib import Path

import pytest

from forkvm_sdk import (
    MAX_FILE_BYTES,
    CapacityError,
    Client,
    ForkVMError,
    NotFoundError,
    RetryPolicy,
    TooLargeError,
)

from .conftest import Daemon


def test_file_routes_round_trip_and_errors(client: Client) -> None:
    env = client.create_env("base")
    data = os.urandom(3 * 1024 * 1024 + 17)  # > MAX_CHUNK, not valid UTF-8
    client.write_file(env, "/root/blob.bin", data)
    assert client.read_file(env, "/root/blob.bin") == data
    r = client.sh(env, "sha256sum /root/blob.bin | cut -d' ' -f1; stat -c %a /root/blob.bin")
    assert r.stdout.split() == [hashlib.sha256(data).hexdigest(), "644"]

    # Text with characters that shell quoting gets wrong; mode is applied.
    text = "line1 'quoted' \"dq\" $HOME `tick` \\ back\n\ttab é ✓\n"
    client.write_file(env, "/root/script.sh", text, mode=0o755)
    assert client.read_file(env, "/root/script.sh").decode() == text
    assert client.sh(env, "stat -c %a /root/script.sh").stdout.strip() == "755"
    client.write_file(env, "/root/empty", b"")
    assert client.read_file(env, "/root/empty") == b""

    with pytest.raises(NotFoundError):
        client.read_file(env, "/root/does-not-exist")
    with pytest.raises(ForkVMError) as e:
        client.read_file(env, "/root")
    assert e.value.status == 400
    with pytest.raises(ForkVMError) as e:
        client.read_file(env, "root/blob.bin")
    assert e.value.status == 400
    with pytest.raises(TooLargeError):
        client.write_file(env, "/root/big", b"x" * (MAX_FILE_BYTES + 1))
    client.sh(env, f"head -c {MAX_FILE_BYTES + 1} /dev/zero > /root/big")
    with pytest.raises(TooLargeError):
        client.read_file(env, "/root/big")

    # File ops wait for a running exec on the same env (D4), they do not 409.
    started = threading.Event()

    def slow() -> None:
        started.set()
        client_b = Client(client.base_url)
        client_b.sh(env, "sleep 1.5; echo done > /root/slow")

    t = threading.Thread(target=slow)
    t.start()
    started.wait()
    time.sleep(0.3)
    t0 = time.monotonic()
    assert client.read_file(env, "/root/slow") == b"done\n"
    assert time.monotonic() - t0 > 0.5
    t.join()
    client.destroy_env(env)


def test_prewarm_creates_base_node_before_listening(orch_binary: Path) -> None:
    main = Path(os.environ.get("FORKVM_DATA", Path.home() / "forkvm-data"))
    root = main / "sdk-tests-prewarm"
    if root.exists():
        shutil.rmtree(root)
    for d in ("envs", "nodes", "layers"):
        (root / d).mkdir(parents=True)
    (root / "images").symlink_to((main / "images").resolve())
    d = Daemon(orch_binary, root, ["--prewarm", "base"])
    try:
        d.start()  # returns once /stats answers, i.e. after the prewarm
        with d.client() as c:
            tree = c.tree()
            assert [n.image_base for n in tree.nodes] == ["base"] and tree.envs == []
            assert c.stats().counters.get("image_cold_boots") == 1
            env = c.create_env("base")
            assert c.stats().counters.get("image_cold_boots") == 1  # no second cold boot
            c.destroy_env(env)
        d.stop()
        # Restart: the recovered base node is reused, nothing is cold-booted.
        d.start()
        with d.client() as c:
            assert c.stats().counters.get("image_cold_boots") is None
            assert [n.image_base for n in c.tree().nodes] == ["base"]
        d.stop()
        # An unknown image aborts startup.
        bad = Daemon(orch_binary, root, ["--prewarm", "no-such-image"])
        with pytest.raises(RuntimeError, match="prewarm"):
            bad.start()
    finally:
        d.stop()
        print(d.log_text())
        shutil.rmtree(root, ignore_errors=True)


def test_retry_429_waits_for_a_free_slot(make_daemon: Callable[..., Daemon]) -> None:
    d = make_daemon("--max-live-envs", "1")
    with d.client() as plain:
        first = plain.create_env("base")
        with pytest.raises(CapacityError):
            plain.create_env("base")
        threading.Timer(1.5, plain.destroy_env, args=(first,)).start()
        with Client(d.url, retry_429=RetryPolicy(max_attempts=20, base_delay_s=0.1, max_delay_s=0.5)) as c:
            t0 = time.monotonic()
            second = c.create_env("base")
            assert time.monotonic() - t0 >= 1.0
            c.destroy_env(second)
