"""HTTP client for the ForkVM orchestrator.

One method per row of the API table in ARCHITECTURE §8. Env and node ids are
plain strings. Errors are raised as :class:`ForkVMError` subclasses carrying
the HTTP status and the orchestrator's message.
"""

from __future__ import annotations

import random
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field
from typing import Any, TypeVar

import requests

DEFAULT_URL = "http://127.0.0.1:7878"
# Matches the orchestrator's default when an exec names no timeout.
DEFAULT_EXEC_TIMEOUT_MS = 120_000
#: Size cap of one file route request (ADR-011), as in the orchestrator.
MAX_FILE_BYTES = 8 * 1024 * 1024

T = TypeVar("T")


class ForkVMError(Exception):
    """An error response from the orchestrator."""

    def __init__(self, status: int, message: str) -> None:
        super().__init__(f"HTTP {status}: {message}")
        self.status = status
        self.message = message


class NotFoundError(ForkVMError):
    """404: unknown env, node or image, or (file routes) no such guest file."""


class TooLargeError(ForkVMError):
    """413: a file route request over :data:`MAX_FILE_BYTES`."""


class ConflictError(ForkVMError):
    """409: e.g. fork or checkpoint while an exec is running on the env (D4)."""


class CapacityError(ForkVMError):
    """429: the orchestrator's ``max_live_envs`` limit is reached."""


_ERRORS: dict[int, type[ForkVMError]] = {
    404: NotFoundError,
    409: ConflictError,
    413: TooLargeError,
    429: CapacityError,
}


@dataclass(frozen=True)
class RetryPolicy:
    """Opt-in bounded retry of HTTP 429 for ``create_env``, ``spawn`` and ``fork``
    (ADR-011). Safe because the orchestrator rejects before creating anything.

    Attempt ``i`` (from 0) sleeps ``uniform(0, min(max_delay_s, base_delay_s * 2**i))``
    before the next try ("full jitter"); after ``max_attempts`` tries the last
    :class:`CapacityError` is raised.
    """

    max_attempts: int = 8
    base_delay_s: float = 0.25
    max_delay_s: float = 8.0

    def delay(self, attempt: int) -> float:
        return random.uniform(0.0, min(self.max_delay_s, self.base_delay_s * 2**attempt))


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

    def __init__(
        self, base_url: str = DEFAULT_URL, timeout: float = 120.0, retry_429: RetryPolicy | None = None
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.timeout = timeout
        #: ``None`` (default): a 429 raises :class:`CapacityError` at once.
        self.retry_429 = retry_429
        self._http = requests.Session()
        self._sleep: Callable[[float], None] = time.sleep

    def close(self) -> None:
        self._http.close()

    def __enter__(self) -> Client:
        return self

    def __exit__(self, *exc: object) -> None:
        self.close()

    def _send(self, method: str, path: str, timeout: float | None = None, **kw: Any) -> requests.Response:
        resp = self._http.request(method, self.base_url + path, timeout=timeout or self.timeout, **kw)
        if resp.status_code >= 400:
            try:
                message = str(resp.json().get("error", resp.text))
            except ValueError:
                message = resp.text
            raise _ERRORS.get(resp.status_code, ForkVMError)(resp.status_code, message)
        return resp

    def _request(
        self, method: str, path: str, body: Mapping[str, Any] | None = None, timeout: float | None = None
    ) -> Any:
        resp = self._send(method, path, timeout, json=body)
        return resp.json() if resp.content else None

    def _with_retry(self, call: Callable[[], T]) -> T:
        policy = self.retry_429
        attempt = 0
        while True:
            try:
                return call()
            except CapacityError:
                if policy is None or attempt + 1 >= policy.max_attempts:
                    raise
                self._sleep(policy.delay(attempt))
                attempt += 1

    def create_env(self, image: str = "base") -> str:
        """Start an env from the image's base node. Returns the env id."""
        return str(self._with_retry(lambda: self._request("POST", "/envs", {"image": image}))["env"])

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

    def read_file(self, env: str, path: str) -> bytes:
        """Read a whole guest file (absolute ``path``; at most :data:`MAX_FILE_BYTES`)."""
        return self._send("GET", f"/envs/{env}/files", params={"path": path}).content

    def write_file(self, env: str, path: str, data: bytes | str, mode: int = 0o644) -> None:
        """Create or truncate a guest file. ``str`` data is encoded as UTF-8."""
        raw = data.encode() if isinstance(data, str) else data
        params = {"path": path, "mode": format(mode, "o")}
        self._send(
            "PUT",
            f"/envs/{env}/files",
            params=params,
            data=raw,
            headers={"Content-Type": "application/octet-stream"},
        )

    def fork(self, env: str, n: int, *, keep_parent: bool = True) -> ForkResult:
        """Checkpoint the env into a new node and spawn ``n`` envs from it."""
        r = self._with_retry(
            lambda: self._request("POST", f"/envs/{env}/fork", {"n": n, "keep_parent": keep_parent})
        )
        return ForkResult(node=r["node"], envs=list(r["envs"]))

    def checkpoint(self, env: str) -> str:
        """Checkpoint the env into a new node. Returns the node id."""
        return str(self._request("POST", f"/envs/{env}/checkpoint")["node"])

    def spawn(self, node: str, n: int = 1) -> list[str]:
        """Spawn ``n`` envs from a node. Returns their ids."""
        return list(self._with_retry(lambda: self._request("POST", f"/nodes/{node}/spawn", {"n": n}))["envs"])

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
