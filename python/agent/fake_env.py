"""In-memory stand-in for ``forkvm_sdk.Client`` (no VM, no orchestrator).

Used by the M8 tests and by smoke mode's ``--backend fake``. An env or a node
is a dict of guest files; ``spawn`` copies a node, ``checkpoint`` copies an
env. ``sh`` understands only what the agent sends to it: the visible/hidden
test command (result decided by ``check(files)``), ``git diff --cached
task-start`` and ``git checkout -q task-start -- <files>``. Any other command
succeeds with empty output. It enforces ``max_live_envs`` like the
orchestrator (HTTP 429 → ``CapacityError``) and counts every operation.
"""

from __future__ import annotations

import difflib
import itertools
import threading
from collections import Counter
from collections.abc import Callable

from forkvm_sdk import CapacityError, ExecResult, NotFoundError, Stats

Files = dict[str, bytes]


class FakeOrchestrator:
    def __init__(
        self,
        root_files: Files,
        check: Callable[[Files], bool],
        *,
        max_live_envs: int = 16,
        root: str = "task-node",
    ) -> None:
        self.check = check
        self.max_live_envs = max_live_envs
        self.root = root
        self.nodes: dict[str, Files] = {root: dict(root_files)}
        self.envs: dict[str, Files] = {}
        self.counters: Counter[str] = Counter()
        self.peak_live = 0
        self._ids = itertools.count(1)
        self._lock = threading.Lock()

    # -- lifecycle -------------------------------------------------------
    def spawn(self, node: str, n: int = 1) -> list[str]:
        with self._lock:
            if node not in self.nodes:
                raise NotFoundError(404, f"no node {node}")
            if len(self.envs) + n > self.max_live_envs:
                raise CapacityError(429, "max_live_envs reached")
            ids = [f"env{next(self._ids)}" for _ in range(n)]
            for e in ids:
                self.envs[e] = dict(self.nodes[node])
            self.counters["spawn"] += n
            self.peak_live = max(self.peak_live, len(self.envs))
            return ids

    def checkpoint(self, env: str) -> str:
        with self._lock:
            nid = f"node{next(self._ids)}"
            self.nodes[nid] = dict(self._env(env))
            self.counters["checkpoint"] += 1
            return nid

    def destroy_env(self, env: str) -> None:
        with self._lock:
            self._env(env)
            del self.envs[env]
            self.counters["destroy"] += 1

    def drop_node(self, node: str) -> None:
        with self._lock:
            if node not in self.nodes:
                raise NotFoundError(404, f"no node {node}")
            del self.nodes[node]
            self.counters["drop"] += 1

    def stats(self) -> Stats:
        with self._lock:
            return Stats(
                len(self.envs), self.max_live_envs, len(self.nodes), len(self.nodes), dict(self.counters)
            )

    # -- guest I/O --------------------------------------------------------
    def _env(self, env: str) -> Files:
        if env not in self.envs:
            raise NotFoundError(404, f"no env {env}")
        return self.envs[env]

    def read_file(self, env: str, path: str) -> bytes:
        files = self._env(env)
        if path not in files:
            raise NotFoundError(404, f"no such file: {path}")
        return files[path]

    def write_file(self, env: str, path: str, data: bytes | str, mode: int = 0o644) -> None:
        self._env(env)[path] = data.encode() if isinstance(data, str) else data

    def exec(self, env: str, argv: list[str], *, timeout_ms: int | None = None, **kw: object) -> ExecResult:
        self._env(env)
        self.counters["exec"] += 1
        return ExecResult(0, "", "", False, 1)

    def sh(self, env: str, script: str, *, timeout_ms: int | None = None) -> ExecResult:
        files = self._env(env)
        self.counters["exec"] += 1
        if "pytest" in script:
            ok = self.check(files)
            return ExecResult(0 if ok else 1, f"1 {'passed' if ok else 'failed'} in 0.01s\n", "", False, 1)
        if "git diff" in script:
            return ExecResult(0, self.diff(files), "", False, 1)
        return ExecResult(0, "", "", False, 1)

    def diff(self, files: Files) -> str:
        base = self.nodes.get(self.root, {})
        out: list[str] = []
        for path in sorted(set(base) | set(files)):
            a, b = base.get(path, b""), files.get(path, b"")
            if a != b:
                out += difflib.unified_diff(
                    a.decode(errors="replace").splitlines(True),
                    b.decode(errors="replace").splitlines(True),
                    f"a{path}",
                    f"b{path}",
                )
        return "".join(out)

    def close(self) -> None:
        pass
