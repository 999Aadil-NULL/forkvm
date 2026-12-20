"""ADR-014 client behaviour: providers, 429 backoff, throttle-excluded T_max,
token counting from usage, model ID per request, keys never shown."""

from __future__ import annotations

import time
from pathlib import Path
from typing import Any

import pytest

from agent import llm as L


class Resp:
    def __init__(
        self, status: int, body: dict[str, Any] | None = None, headers: dict[str, str] | None = None
    ):  # noqa: E501
        self.status_code = status
        self._body = body or {}
        self.headers = headers or {}
        self.text = str(self._body)

    def json(self) -> dict[str, Any]:
        return self._body


OK = {
    "model": "served-model-x",
    "choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}],
    "usage": {
        "prompt_tokens": 100,
        "completion_tokens": 5,
        "total_tokens": 125,  # e.g. reasoning tokens reported only in the total
        "prompt_tokens_details": {"cached_tokens": 80},
    },
}


def scripted(monkeypatch: pytest.MonkeyPatch, llm: L.LLM, resps: list[Resp]) -> list[dict[str, Any]]:
    sent: list[dict[str, Any]] = []

    def post(url: str, json: dict[str, Any], **kw: Any) -> Resp:
        sent.append(json)
        return resps.pop(0)

    monkeypatch.setattr(llm._http, "post", post)
    return sent


def test_429_retried_as_throttle_and_excluded_from_tmax(monkeypatch: pytest.MonkeyPatch) -> None:
    llm = L.LLM("http://fake/v1", "m", "secret-key-123", cache=False)
    scripted(monkeypatch, llm, [Resp(429, headers={"Retry-After": "0.2"}), Resp(200, OK)])
    d = L.Deadline(llm, tmax_s=0.5)
    c = llm.chat([{"role": "user", "content": "hi"}], seed=1, temperature=0.0, max_tokens=8)
    assert c.retries == 1 and c.throttle_s == pytest.approx(0.7, abs=0.01)  # retry-after + 0.5 s
    assert d.throttled() == pytest.approx(0.7, abs=0.05)
    assert d.elapsed() < 0.2 and not d.expired()  # 0.7 s of wall time, but all of it throttled


def test_usage_total_counts_all_tokens_and_model_logged(monkeypatch: pytest.MonkeyPatch) -> None:
    llm = L.LLM("http://fake/v1", "m", cache=False)
    scripted(monkeypatch, llm, [Resp(200, OK)])
    c = llm.chat([], seed=0, temperature=0.0, max_tokens=8)
    assert c.tokens == 125 and c.cached_tokens == 80 and c.served_model == "served-model-x"


def test_non_retryable_error_and_5xx_give_up(monkeypatch: pytest.MonkeyPatch) -> None:
    llm = L.LLM("http://fake/v1", "m", cache=False)
    scripted(monkeypatch, llm, [Resp(400, {"error": "bad"})])
    with pytest.raises(L.LLMError, match="HTTP 400"):
        llm.chat([], seed=0, temperature=0.0, max_tokens=8)
    monkeypatch.setattr(L, "backoff_s", lambda attempt, ra: 0.0)
    scripted(monkeypatch, llm, [Resp(500)] * 4)
    with pytest.raises(L.LLMError, match="4 attempts"):
        llm.chat([], seed=0, temperature=0.0, max_tokens=8)


def test_concurrency_cap_and_seed_and_extra_fields(monkeypatch: pytest.MonkeyPatch) -> None:
    llm = L.LLM("http://fake/v1", "m", cache=False, max_concurrency=1, send_seed=False, extra={"x": 1})
    active, peak = [0], [0]

    def post(url: str, json: dict[str, Any], **kw: Any) -> Resp:
        assert "seed" not in json and json["x"] == 1
        active[0] += 1
        peak[0] = max(peak[0], active[0])
        time.sleep(0.05)
        active[0] -= 1
        return Resp(200, OK)

    monkeypatch.setattr(llm._http, "post", post)
    import concurrent.futures as cf

    with cf.ThreadPoolExecutor(4) as pool:
        list(pool.map(lambda i: llm.chat([], seed=i, temperature=0.0, max_tokens=8), range(4)))
    assert peak[0] == 1


def test_provider_needs_pinned_model_and_key(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    cfg = tmp_path / "llm.toml"
    cfg.write_text(
        '[p]\nbase_url = "http://x/v1"\nmodel = "PIN-ME"\nkey_env = "K_TEST"\n'
        '[q]\nbase_url = "http://x/v1"\nmodel = "m1"\nkey_env = "K_TEST"\nmax_concurrency = 3\n'
    )
    with pytest.raises(L.LLMError, match="not pinned"):
        L.from_provider("p", cfg)
    monkeypatch.delenv("K_TEST", raising=False)
    with pytest.raises(L.LLMError, match="K_TEST is not set"):
        L.from_provider("q", cfg)
    monkeypatch.setenv("K_TEST", "secret-key-123")
    llm = L.from_provider("q", cfg)
    assert (llm.provider, llm.model, llm.max_concurrency) == ("q", "m1", 3)
    assert "secret-key-123" not in repr(llm)


def test_provider_and_explicit_endpoint_cannot_mix(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("FORKVM_LLM_PROVIDER", "groq")
    monkeypatch.setenv("FORKVM_LLM_BASE_URL", "http://localhost:11434/v1")
    with pytest.raises(L.LLMError, match="both set"):
        L.from_env()


def test_repo_config_has_all_providers() -> None:
    for name in ("groq", "gemini", "ollama"):
        c = L.provider_config(name)
        assert c["base_url"].startswith("http") and "key" not in {k for k in c if k != "key_env"}
