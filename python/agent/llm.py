"""OpenAI-compatible chat client with exact token accounting (SPEC §5, ADR-014).

Provider selection: ``FORKVM_LLM_PROVIDER`` names a section of
``configs/llm.toml`` (base URL, pinned model, the env var holding the key,
concurrency, completion cap). Without it, ``FORKVM_LLM_BASE_URL``,
``FORKVM_LLM_MODEL``, ``FORKVM_LLM_API_KEY`` are used directly (Ollama, mock).
Setting both is an error, so one run never mixes endpoints.

Every completion carries the endpoint's ``usage``; budget B counts
``max(total_tokens, prompt_tokens + completion_tokens)`` exactly as reported:
cached prompt tokens count in full, reasoning tokens count (ADR-014).
Ollama ignores ``n`` (L2), so one request = one sample.

HTTP 429 and 5xx are retried with backoff (``retry-after`` honoured). Time
spent waiting on a 429 is "throttled" time; ``Deadline`` excludes it from
T_max so provider rate limits do not cut runs short (ADR-014). API keys are
only read from the environment and never logged.

``LLM_CACHE=1`` turns on an on-disk response cache keyed on the sha256 of the
canonical request (model, messages, seed, temperature, max_tokens) under
``$FORKVM_DATA/cache/llm/``, for replaying runs while debugging. It is off by
default; every record written while it is on is flagged ``llm_cache: true``
and must never be used for reported RQ3 results.
"""

from __future__ import annotations

import hashlib
import json
import os
import threading
import time
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import requests

DATA = Path(os.environ.get("FORKVM_DATA", Path.home() / "forkvm-data"))
LLM_CONFIG = Path(__file__).resolve().parents[2] / "configs" / "llm.toml"
RETRY_STATUS = {429, 500, 502, 503, 504}
MAX_RETRY_WAIT_S = 1800.0  # give up after this much backoff on one request


def cache_enabled() -> bool:
    return os.environ.get("LLM_CACHE", "") == "1"


class LLMError(RuntimeError):
    pass


@dataclass(frozen=True)
class Completion:
    text: str
    prompt_tokens: int
    completion_tokens: int
    cached_tokens: int
    finish_reason: str
    wall_s: float
    #: True if this answer came from the LLM_CACHE (no request was sent).
    cache_hit: bool = False
    #: usage.total_tokens when the endpoint reports it (0 otherwise).
    total_tokens: int = 0
    #: model ID the endpoint says served this request ("" if not reported).
    served_model: str = ""
    #: seconds this request waited on 429 backoff (included in wall_s).
    throttle_s: float = 0.0
    #: number of retried attempts (429/5xx/transport) before the answer.
    retries: int = 0

    @property
    def tokens(self) -> int:
        """Tokens charged to the budget: everything the endpoint billed."""
        return max(self.total_tokens, self.prompt_tokens + self.completion_tokens)


def request_key(body: dict[str, Any]) -> str:
    canon = {k: body[k] for k in ("model", "messages", "seed", "temperature", "max_tokens")}
    if "response_format" in body:
        canon["response_format"] = body["response_format"]
    return hashlib.sha256(json.dumps(canon, sort_keys=True, ensure_ascii=False).encode()).hexdigest()


class LLM:
    def __init__(
        self,
        base_url: str | None = None,
        model: str | None = None,
        api_key: str | None = None,
        *,
        provider: str = "",
        max_concurrency: int = 8,
        max_completion: int = 1024,
        send_seed: bool = True,
        extra: dict[str, Any] | None = None,
        cache: bool | None = None,
        cache_dir: Path | None = None,
        timeout_s: float = 900.0,
    ) -> None:
        self.base_url = (base_url or os.environ.get("FORKVM_LLM_BASE_URL", "")).rstrip("/")
        self.model = model or os.environ.get("FORKVM_LLM_MODEL", "")
        self._api_key = api_key or os.environ.get("FORKVM_LLM_API_KEY", "")
        if not self.base_url or not self.model:
            raise LLMError("set FORKVM_LLM_PROVIDER (or FORKVM_LLM_BASE_URL and FORKVM_LLM_MODEL)")
        self.provider = provider or "env"
        self.max_concurrency = max(1, int(max_concurrency))
        self.max_completion = int(max_completion)
        self.send_seed = send_seed
        self.extra = dict(extra or {})
        self.cache = cache_enabled() if cache is None else cache
        self.cache_dir = cache_dir or DATA / "cache" / "llm"
        self.timeout_s = timeout_s
        self._http = requests.Session()
        self._slots = threading.BoundedSemaphore(self.max_concurrency)
        self._tl = threading.Lock()
        self._throttled = 0  # requests currently in 429 backoff
        self._throttle_since = 0.0
        self._throttle_total = 0.0
        #: x-ratelimit-* headers of the last response (limits only, never the key).
        self.rate_headers: dict[str, str] = {}

    def __repr__(self) -> str:  # never show the key
        return f"LLM(provider={self.provider!r}, model={self.model!r}, base_url={self.base_url!r})"

    # -- throttle accounting: wall time during which >= 1 request waits on a 429 --
    def _throttle(self, on: bool) -> None:
        with self._tl:
            now = time.monotonic()
            if on:
                if self._throttled == 0:
                    self._throttle_since = now
                self._throttled += 1
            else:
                self._throttled -= 1
                if self._throttled == 0:
                    self._throttle_total += now - self._throttle_since

    def throttled_s(self) -> float:
        with self._tl:
            open_s = time.monotonic() - self._throttle_since if self._throttled else 0.0
            return self._throttle_total + open_s

    def chat(
        self,
        messages: list[dict[str, str]],
        *,
        seed: int,
        temperature: float,
        max_tokens: int,
        response_format: dict[str, Any] | None = None,
    ) -> Completion:
        """One request. ``response_format`` (OpenAI ``json_schema`` form) constrains
        the reply where the endpoint supports it (Ollama ≥ 0.5; ADR-015 (10))."""
        body: dict[str, Any] = {
            "model": self.model,
            "messages": messages,
            "seed": seed,
            "temperature": temperature,
            "max_tokens": max_tokens,
        }
        if response_format is not None:
            body["response_format"] = response_format
        path = self.cache_dir / f"{request_key(body)}.json" if self.cache else None
        if path is not None and path.is_file():
            c = json.loads(path.read_text())
            return Completion(**{**c, "cache_hit": True})
        if not self.send_seed:
            del body["seed"]
        body.update(self.extra)
        t = time.monotonic()
        headers = {"Authorization": f"Bearer {self._api_key}"} if self._api_key else {}
        throttle_s, retries, waited, attempt = 0.0, 0, 0.0, 0
        with self._slots:
            while True:
                err = ""
                try:
                    url = f"{self.base_url}/chat/completions"
                    r = self._http.post(url, json=body, headers=headers, timeout=self.timeout_s)
                except requests.RequestException as e:
                    r, err = None, f"transport: {type(e).__name__}"
                rh = dict(getattr(r, "headers", None) or {})
                if r is not None:
                    rl = {k.lower(): v for k, v in rh.items() if k.lower().startswith("x-ratelimit")}
                    if rl:
                        self.rate_headers = rl
                    if r.status_code == 200:
                        break
                    if r.status_code not in RETRY_STATUS:
                        raise LLMError(f"LLM HTTP {r.status_code}: {r.text[:500]}")
                    err = f"HTTP {r.status_code}"
                if attempt >= 3 and (r is None or r.status_code != 429):
                    raise LLMError(f"LLM request failed after {attempt + 1} attempts: {err}")
                delay = backoff_s(attempt, {k.lower(): v for k, v in rh.items()}.get("retry-after"))
                if waited + delay > MAX_RETRY_WAIT_S:
                    raise LLMError(f"LLM request still failing after {waited:.0f} s of backoff: {err}")
                is_429 = r is not None and r.status_code == 429
                if is_429:
                    self._throttle(True)
                try:
                    time.sleep(delay)
                finally:
                    if is_429:
                        self._throttle(False)
                        throttle_s += delay
                waited += delay
                attempt += 1
                retries += 1
        d = r.json()
        usage = d.get("usage")
        if not usage or "prompt_tokens" not in usage or "completion_tokens" not in usage:
            raise LLMError(f"response has no usage token counts: {str(d)[:300]}")
        choice = d["choices"][0]
        comp = Completion(
            text=choice["message"].get("content") or "",
            prompt_tokens=int(usage["prompt_tokens"]),
            completion_tokens=int(usage["completion_tokens"]),
            cached_tokens=int((usage.get("prompt_tokens_details") or {}).get("cached_tokens") or 0),
            finish_reason=str(choice.get("finish_reason")),
            wall_s=time.monotonic() - t,
            total_tokens=int(usage.get("total_tokens") or 0),
            served_model=str(d.get("model") or ""),
            throttle_s=round(throttle_s, 3),
            retries=retries,
        )
        if path is not None:
            path.parent.mkdir(parents=True, exist_ok=True)
            fields = {k: v for k, v in comp.__dict__.items() if k != "cache_hit"}
            tmp = path.with_suffix(".tmp")
            tmp.write_text(json.dumps(fields))
            tmp.replace(path)
        return comp


def backoff_s(attempt: int, retry_after: str | None) -> float:
    """Seconds to wait before retry ``attempt + 1``: ``retry-after`` if the
    endpoint sent one (plus 0.5 s), else 2, 4, 8 … capped at 60 s."""
    if retry_after:
        try:
            return min(300.0, float(retry_after) + 0.5)
        except ValueError:
            pass
    return min(60.0, 2.0 * 2**attempt)


class Deadline:
    """T_max for one method run, excluding time the client spent throttled (ADR-014)."""

    def __init__(self, llm: Any, tmax_s: float) -> None:
        self.llm, self.tmax_s = llm, tmax_s
        self.t0 = time.monotonic()
        self.th0 = self._th()

    def _th(self) -> float:
        f = getattr(self.llm, "throttled_s", None)
        return float(f()) if f else 0.0

    def throttled(self) -> float:
        return self._th() - self.th0

    def elapsed(self) -> float:
        return time.monotonic() - self.t0 - self.throttled()

    def expired(self) -> bool:
        return self.elapsed() > self.tmax_s


def provider_config(name: str, path: Path = LLM_CONFIG) -> dict[str, Any]:
    cfg = tomllib.loads(path.read_text())
    if name not in cfg:
        raise LLMError(f"FORKVM_LLM_PROVIDER={name!r}: no [{name}] section in {path}")
    return dict(cfg[name])


def from_provider(name: str, path: Path = LLM_CONFIG) -> LLM:
    c = provider_config(name, path)
    if str(c.get("model", "")).startswith("PIN-ME"):
        raise LLMError(f"[{name}] model is not pinned in {path} (ADR-014)")
    key = ""
    if c.get("key_env"):
        key = os.environ.get(c["key_env"], "")
        if not key:
            raise LLMError(f"{c['key_env']} is not set: put it in .env and `source scripts/llm_env.sh`")
    return LLM(
        c["base_url"],
        c["model"],
        key,
        provider=name,
        max_concurrency=int(c.get("max_concurrency", 8)),
        max_completion=int(c.get("max_completion", 1024)),
        send_seed=bool(c.get("send_seed", True)),
        extra=dict(c.get("extra", {})),
    )


def from_env(*, tasks: list[Any] | None = None) -> LLM:
    """The configured LLM client: ``FORKVM_LLM_PROVIDER`` (configs/llm.toml) or
    ``FORKVM_LLM_*``. ``FORKVM_LLM_BASE_URL=mock://`` selects smoke mode's mock
    LLM, which needs the task set (``tasks``)."""
    if os.environ.get("FORKVM_LLM_BASE_URL", "").startswith("mock://"):
        from .mock_llm import MockLLM

        if tasks is None:
            from . import tasks as T

            tasks = [T.load(t) for t in T.all_ids()]
        return MockLLM(tasks)  # type: ignore[return-value]
    provider = os.environ.get("FORKVM_LLM_PROVIDER", "")
    if provider:
        stale = [v for v in ("FORKVM_LLM_BASE_URL", "FORKVM_LLM_MODEL") if os.environ.get(v)]
        if stale:
            raise LLMError(
                f"FORKVM_LLM_PROVIDER={provider} and {', '.join(stale)} are both set; "
                "unset the latter (open a fresh shell and `source scripts/llm_env.sh`)"
            )
        return from_provider(provider)
    return LLM()


def main() -> None:
    """``python -m agent.llm [--models]``: one tiny request to the configured
    endpoint; prints provider, model, served model, usage and rate-limit headers
    (never the key). ``--models`` lists the endpoint's model IDs instead."""
    import argparse

    ap = argparse.ArgumentParser()
    ap.add_argument("--models", action="store_true")
    a = ap.parse_args()
    llm = from_env()
    print(repr(llm))
    if a.models:
        headers = {"Authorization": f"Bearer {llm._api_key}"} if llm._api_key else {}
        r = requests.get(f"{llm.base_url}/models", headers=headers, timeout=30)
        if r.status_code != 200:
            raise SystemExit(f"GET /models: HTTP {r.status_code}: {r.text[:300]}")
        for m in sorted(r.json().get("data", []), key=lambda m: m.get("id", "")):
            info = {k: m[k] for k in ("owned_by", "context_window", "active") if k in m}
            print(m.get("id"), json.dumps(info))
        return
    msg = [{"role": "user", "content": "Reply with the single word: ok"}]
    c = llm.chat(msg, seed=0, temperature=0.0, max_tokens=64)
    print(
        json.dumps(
            {
                "served_model": c.served_model,
                "text": c.text[:80],
                "prompt_tokens": c.prompt_tokens,
                "completion_tokens": c.completion_tokens,
                "total_tokens": c.total_tokens,
                "tokens_charged": c.tokens,
                "finish_reason": c.finish_reason,
                "wall_s": round(c.wall_s, 3),
                "retries": c.retries,
                "rate_headers": llm.rate_headers,
            },
            indent=1,
        )
    )


if __name__ == "__main__":
    main()
