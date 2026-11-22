"""Fixtures for the SDK acceptance tests (MILESTONES M5).

The tests boot real microVMs, so they run only with ``FORKVM_KVM_TESTS=1``
and (on WSL2) under the kvm group::

    sg kvm -c "FORKVM_KVM_TESTS=1 .venv/bin/pytest python/forkvm_sdk/tests -q"

Each test gets its own orchestrator process on a free port. All of them serve
one data root owned by the test session, ``$FORKVM_DATA/sdk-tests`` (default
``~/forkvm-data/sdk-tests``; same filesystem as the images, which it links
to). It is wiped at session start, so every session starts with no nodes and
pays one cold boot per image; within a session the image base node is reused.
A private root keeps the tests independent of whatever an orchestrator left
in the main data dir (since M6 task 5, nodes the recovery cannot vouch for are
quarantined and stop it from reclaiming layers, ARCHITECTURE §3.5).
"""

from __future__ import annotations

import os
import shutil
import signal
import socket
import subprocess
import tempfile
import time
from collections.abc import Callable, Iterator
from pathlib import Path

import pytest
import requests

from forkvm_sdk import Client

REPO = Path(__file__).resolve().parents[3]


_VM_FIXTURES = {"make_daemon", "daemon", "client", "orch_binary", "data_root"}


def pytest_collection_modifyitems(config: pytest.Config, items: list[pytest.Item]) -> None:
    if os.environ.get("FORKVM_KVM_TESTS") == "1":
        return
    skip = pytest.mark.skip(reason="set FORKVM_KVM_TESTS=1 to run tests that boot microVMs")
    for item in items:
        # Tests that start no orchestrator (unit tests) always run.
        if _VM_FIXTURES & set(getattr(item, "fixturenames", ())):
            item.add_marker(skip)


def _free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


class Daemon:
    """One ``forkvm-orch`` process that tests can stop and restart."""

    def __init__(self, binary: Path, data: Path, extra_args: list[str]) -> None:
        self.binary = binary
        self.data = data
        self.extra_args = extra_args
        self.port = _free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        self.log = tempfile.NamedTemporaryFile(prefix="forkvm-orch-", suffix=".log", delete=False)  # noqa: SIM115
        self.proc: subprocess.Popen[bytes] | None = None

    def start(self) -> None:
        assert self.proc is None
        args = [
            str(self.binary),
            "--data",
            str(self.data),
            "--listen",
            f"127.0.0.1:{self.port}",
            *self.extra_args,
        ]
        self.proc = subprocess.Popen(args, stdout=self.log, stderr=subprocess.STDOUT)
        deadline = time.monotonic() + 30
        while True:
            if self.proc.poll() is not None:
                raise RuntimeError(f"forkvm-orch exited with {self.proc.returncode}:\n{self.log_text()}")
            try:
                requests.get(self.url + "/stats", timeout=1).raise_for_status()
                return
            except requests.RequestException:
                if time.monotonic() > deadline:
                    raise RuntimeError(f"forkvm-orch did not come up:\n{self.log_text()}") from None
                time.sleep(0.05)

    def stop(self, *, hard: bool = False) -> None:
        """Stop the daemon: SIGTERM (graceful) or SIGKILL (``hard``, leaves VMs behind)."""
        if self.proc is None:
            return
        self.proc.send_signal(signal.SIGKILL if hard else signal.SIGTERM)
        self.proc.wait(timeout=60)
        self.proc = None

    def log_text(self) -> str:
        return Path(self.log.name).read_text(errors="replace")

    def client(self) -> Client:
        return Client(self.url)


def reset(client: Client) -> None:
    """Destroy every env and drop every node except image base nodes."""
    tree = client.tree()
    for env in tree.envs:
        client.destroy_env(env.id)
    for node in tree.nodes:
        if node.image_base is None:
            client.drop_node(node.id)


@pytest.fixture(scope="session")
def orch_binary() -> Path:
    override = os.environ.get("FORKVM_ORCH_BIN")
    if override:
        return Path(override)
    subprocess.run(["cargo", "build", "-q", "-p", "forkvm-orch"], cwd=REPO, check=True)
    return REPO / "target" / "debug" / "forkvm-orch"


@pytest.fixture(scope="session")
def data_root() -> Path:
    """Fresh session data root on the main data filesystem, images linked in."""
    main = Path(os.environ.get("FORKVM_DATA", Path.home() / "forkvm-data"))
    root = main / "sdk-tests"
    if root.exists():
        shutil.rmtree(root)
    for d in ("envs", "nodes", "layers"):
        (root / d).mkdir(parents=True)
    (root / "images").symlink_to((main / "images").resolve())
    return root


@pytest.fixture
def make_daemon(orch_binary: Path, data_root: Path) -> Iterator[Callable[..., Daemon]]:
    """Factory for orchestrators; each starts from a clean tree (image base nodes only)."""
    daemons: list[Daemon] = []

    def make(*extra_args: str) -> Daemon:
        d = Daemon(orch_binary, data_root, list(extra_args))
        daemons.append(d)
        d.start()
        with d.client() as c:
            reset(c)
        return d

    yield make
    for d in daemons:
        try:
            if d.proc is not None and d.proc.poll() is None:
                with d.client() as c:
                    reset(c)
        finally:
            d.stop()
            print(f"--- forkvm-orch log ({d.url}) ---\n{d.log_text()}")
            os.unlink(d.log.name)


@pytest.fixture
def daemon(make_daemon: Callable[..., Daemon]) -> Daemon:
    return make_daemon()


@pytest.fixture
def client(daemon: Daemon) -> Iterator[Client]:
    with daemon.client() as c:
        yield c
