"""HTTP client for the ForkVM orchestrator.

One method per row of the API table in ARCHITECTURE §8. Env and node ids are
plain strings. Errors are raised as :class:`ForkVMError` subclasses carrying
the HTTP status and the orchestrator's message.
"""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from typing import Any

import requests

DEFAULT_URL = "http://127.0.0.1:7878"
# Matches the orchestrator's default when an exec names no timeout.
DEFAULT_EXEC_TIMEOUT_MS = 120_000


class ForkVMError(Exception):
    """An error response from the orchestrator."""

    def __init__(self, status: int, message: str) -> None:
        super().__init__(f"HTTP {status}: {message}")
        self.status = status
        self.message = message


class NotFoundError(ForkVMError):
    """404: unknown env, node or image."""


class ConflictError(ForkVMError):
    """409: e.g. fork or checkpoint while an exec is running on the env (D4)."""


class CapacityError(ForkVMError):
    """429: the orchestrator's ``max_live_envs`` limit is reached."""


_ERRORS: dict[int, type[ForkVMError]] = {404: NotFoundError, 409: ConflictError, 429: CapacityError}


@dataclass(frozen=True)
class ExecResult:
    code: int | None
    stdout: str
    stderr: str
    timed_out: bool
    duration_ms: int
    signal: int | None = None

    @property
    def ok(self) -> bool:
        return self.code == 0 and not self.timed_out


@dataclass(frozen=True)
class ForkResult:
    node: str
    envs: list[str]


@dataclass(frozen=True)
class NodeInfo:
    id: str
    parent: str | None
    depth: int
    backend: str
    image_base: str | None
    spawns: int
    envs: list[str]


@dataclass(frozen=True)
class EnvInfo:
    id: str
    node: str | None
    pid: int


@dataclass(frozen=True)
class Tree:
    nodes: list[NodeInfo]
    envs: list[EnvInfo]

    def node(self, node_id: str) -> NodeInfo | None:
        return next((n for n in self.nodes if n.id == node_id), None)


@dataclass(frozen=True)
class Stats:
    live_envs: int
    max_live_envs: int
    nodes: int
    layers: int
    counters: dict[str, int] = field(default_factory=dict)
    latency_ms: dict[str, dict[str, float]] = field(default_factory=dict)
    #: Committed nodes the orchestrator's startup recovery did not serve.
    quarantined_nodes: int = 0


class Client:
    """Client for one orchestrator.

    ``timeout`` is the HTTP timeout in seconds for everything except ``exec``,
    whose timeout follows the command's own ``timeout_ms``.
    """

    def __init__(self, base_url: str = DEFAULT_URL, timeout: float = 120.0) -> None:
        self.base_url = base_url.rstrip("/")
        self.timeout = timeout
        self._http = requests.Session()

    def close(self) -> None:
        self._http.close()

    def __enter__(self) -> Client:
        return self

    def __exit__(self, *exc: object) -> None:
        self.close()

    def _request(
        self, method: str, path: str, body: Mapping[str, Any] | None = None, timeout: float | None = None
    ) -> Any:
        resp = self._http.request(method, self.base_url + path, json=body, timeout=timeout or self.timeout)
        if resp.status_code >= 400:
            try:
                message = str(resp.json().get("error", resp.text))
            except ValueError:
                message = resp.text
            raise _ERRORS.get(resp.status_code, ForkVMError)(resp.status_code, message)
        return resp.json() if resp.content else None

    def create_env(self, image: str = "base") -> str:
        """Start an env from the image's base node. Returns the env id."""
        return str(self._request("POST", "/envs", {"image": image})["env"])

    def exec(
        self,
        env: str,
        argv: Sequence[str],
        *,
        cwd: str | None = None,
        env_vars: Mapping[str, str] | None = None,
        timeout_ms: int | None = None,
    ) -> ExecResult:
        """Run ``argv`` (no shell) in the env. ``timeout_ms=0`` means no timeout."""
        body: dict[str, Any] = {"argv": list(argv)}
        if cwd is not None:
            body["cwd"] = cwd
        if env_vars:
            body["env"] = dict(env_vars)
        if timeout_ms is not None:
            body["timeout_ms"] = timeout_ms
        effective = DEFAULT_EXEC_TIMEOUT_MS if timeout_ms is None else timeout_ms
        # The orchestrator serialises requests per env, so allow for queueing.
        http_timeout = None if effective == 0 else effective / 1000 + self.timeout
        r = self._request("POST", f"/envs/{env}/exec", body, timeout=http_timeout)
        return ExecResult(
            code=r["code"],
            stdout=r["stdout"],
            stderr=r["stderr"],
            timed_out=r["timed_out"],
            duration_ms=r["duration_ms"],
            signal=r.get("signal"),
        )

    def sh(self, env: str, script: str, *, timeout_ms: int | None = None) -> ExecResult:
        """Convenience: ``exec(env, ["sh", "-c", script])``."""
        return self.exec(env, ["sh", "-c", script], timeout_ms=timeout_ms)

    def fork(self, env: str, n: int, *, keep_parent: bool = True) -> ForkResult:
        """Checkpoint the env into a new node and spawn ``n`` envs from it."""
        r = self._request("POST", f"/envs/{env}/fork", {"n": n, "keep_parent": keep_parent})
        return ForkResult(node=r["node"], envs=list(r["envs"]))

    def checkpoint(self, env: str) -> str:
        """Checkpoint the env into a new node. Returns the node id."""
        return str(self._request("POST", f"/envs/{env}/checkpoint")["node"])

    def spawn(self, node: str, n: int = 1) -> list[str]:
        """Spawn ``n`` envs from a node. Returns their ids."""
        return list(self._request("POST", f"/nodes/{node}/spawn", {"n": n})["envs"])

    def destroy_env(self, env: str) -> None:
        self._request("DELETE", f"/envs/{env}")

    def drop_node(self, node: str) -> None:
        self._request("DELETE", f"/nodes/{node}")

    def tree(self) -> Tree:
        r = self._request("GET", "/tree")
        return Tree(
            nodes=[
                NodeInfo(
                    id=n["id"],
                    parent=n["parent"],
                    depth=n["depth"],
                    backend=n["backend"],
                    image_base=n["image_base"],
                    spawns=n["spawns"],
                    envs=list(n["envs"]),
                )
                for n in r["nodes"]
            ],
            envs=[EnvInfo(id=e["id"], node=e["node"], pid=e["pid"]) for e in r["envs"]],
        )

    def stats(self) -> Stats:
        r = self._request("GET", "/stats")
        return Stats(
            live_envs=r["live_envs"],
            max_live_envs=r["max_live_envs"],
            nodes=r["nodes"],
            layers=r["layers"],
            counters=dict(r["counters"]),
            latency_ms={k: dict(v) for k, v in r["latency_ms"].items()},
            quarantined_nodes=int(r.get("quarantined_nodes", 0)),
        )
