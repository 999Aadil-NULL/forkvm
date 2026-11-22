"""RetryPolicy (ADR-011) without an orchestrator: the HTTP layer is faked."""

from __future__ import annotations

from typing import Any

import pytest

from forkvm_sdk import CapacityError, Client, ConflictError, RetryPolicy


class FakeClient(Client):
    """Answers ``_request`` from a script: an exception instance or a value."""

    def __init__(self, script: list[Any], retry_429: RetryPolicy | None) -> None:
        super().__init__("http://unused", retry_429=retry_429)
        self.script = list(script)
        self.calls: list[tuple[str, str]] = []
        self.sleeps: list[float] = []
        self._sleep = self.sleeps.append

    def _request(self, method: str, path: str, body: Any = None, timeout: float | None = None) -> Any:
        self.calls.append((method, path))
        item = self.script.pop(0)
        if isinstance(item, Exception):
            raise item
        return item


def full() -> CapacityError:
    return CapacityError(429, "max_live_envs (1) reached")


def test_no_policy_raises_at_once() -> None:
    c = FakeClient([full()], retry_429=None)
    with pytest.raises(CapacityError):
        c.create_env("base")
    assert len(c.calls) == 1 and c.sleeps == []


def test_retries_until_success_with_bounded_backoff() -> None:
    policy = RetryPolicy(max_attempts=5, base_delay_s=0.5, max_delay_s=1.0)
    c = FakeClient([full(), full(), full(), {"envs": ["e1", "e2"]}], retry_429=policy)
    assert c.spawn("n1", 2) == ["e1", "e2"]
    assert len(c.calls) == 4 and len(c.sleeps) == 3
    for attempt, d in enumerate(c.sleeps):
        assert 0.0 <= d <= min(1.0, 0.5 * 2**attempt)


def test_gives_up_after_max_attempts() -> None:
    c = FakeClient([full()] * 3, retry_429=RetryPolicy(max_attempts=3))
    with pytest.raises(CapacityError):
        c.fork("env1", 2)
    assert len(c.calls) == 3 and len(c.sleeps) == 2


def test_only_429_is_retried() -> None:
    c = FakeClient([ConflictError(409, "busy")], retry_429=RetryPolicy())
    with pytest.raises(ConflictError):
        c.fork("env1", 1)
    assert len(c.calls) == 1


def test_exec_is_not_retried() -> None:
    c = FakeClient([full()], retry_429=RetryPolicy())
    with pytest.raises(CapacityError):
        c.exec("env1", ["true"])
    assert len(c.calls) == 1
