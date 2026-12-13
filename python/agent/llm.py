"""OpenAI-compatible chat client with exact token accounting (SPEC §5).

Settings come from ``FORKVM_LLM_BASE_URL``, ``FORKVM_LLM_MODEL``,
``FORKVM_LLM_API_KEY``. Every completion carries the endpoint's ``usage``;
budget B counts ``prompt_tokens + completion_tokens`` exactly as reported
(HANDOFF L1, L3). Ollama ignores ``n`` (L2), so one request = one sample.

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
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import requests

DATA = Path(os.environ.get("FORKVM_DATA", Path.home() / "forkvm-data"))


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

    @property
    def tokens(self) -> int:
        return self.prompt_tokens + self.completion_tokens


def request_key(body: dict[str, Any]) -> str:
    canon = {k: body[k] for k in ("model", "messages", "seed", "temperature", "max_tokens")}
    return hashlib.sha256(json.dumps(canon, sort_keys=True, ensure_ascii=False).encode()).hexdigest()


class LLM:
    def __init__(
        self,
        base_url: str | None = None,
        model: str | None = None,
        api_key: str | None = None,
        *,
        cache: bool | None = None,
        cache_dir: Path | None = None,
        timeout_s: float = 900.0,
    ) -> None:
        self.base_url = (base_url or os.environ.get("FORKVM_LLM_BASE_URL", "")).rstrip("/")
        self.model = model or os.environ.get("FORKVM_LLM_MODEL", "")
        self.api_key = api_key or os.environ.get("FORKVM_LLM_API_KEY", "")
        if not self.base_url or not self.model:
            raise LLMError("set FORKVM_LLM_BASE_URL and FORKVM_LLM_MODEL")
        self.cache = cache_enabled() if cache is None else cache
        self.cache_dir = cache_dir or DATA / "cache" / "llm"
        self.timeout_s = timeout_s
        self._http = requests.Session()

    def chat(
        self, messages: list[dict[str, str]], *, seed: int, temperature: float, max_tokens: int
    ) -> Completion:
        body: dict[str, Any] = {
            "model": self.model,
            "messages": messages,
            "seed": seed,
            "temperature": temperature,
            "max_tokens": max_tokens,
        }
        path = self.cache_dir / f"{request_key(body)}.json" if self.cache else None
        if path is not None and path.is_file():
            c = json.loads(path.read_text())
            return Completion(**{**c, "cache_hit": True})
        t = time.monotonic()
        headers = {"Authorization": f"Bearer {self.api_key}"} if self.api_key else {}
        last: Exception | None = None
        for attempt in range(3):  # transport errors only; a bad answer is not retried
            try:
                r = self._http.post(
                    f"{self.base_url}/chat/completions", json=body, headers=headers, timeout=self.timeout_s
                )
                break
            except requests.RequestException as e:
                last = e
                time.sleep(2 * (attempt + 1))
        else:
            raise LLMError(f"LLM request failed: {last}")
        if r.status_code != 200:
            raise LLMError(f"LLM HTTP {r.status_code}: {r.text[:500]}")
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
        )
        if path is not None:
            path.parent.mkdir(parents=True, exist_ok=True)
            fields = {k: v for k, v in comp.__dict__.items() if k != "cache_hit"}
            tmp = path.with_suffix(".tmp")
            tmp.write_text(json.dumps(fields))
            tmp.replace(path)
        return comp


def from_env(*, tasks: list[Any] | None = None) -> LLM:
    """The configured LLM client (``FORKVM_LLM_*``). ``FORKVM_LLM_BASE_URL=mock://``
    selects smoke mode's mock LLM, which needs the task set (``tasks``)."""
    if os.environ.get("FORKVM_LLM_BASE_URL", "").startswith("mock://"):
        from .mock_llm import MockLLM

        if tasks is None:
            from . import tasks as T

            tasks = [T.load(t) for t in T.all_ids()]
        return MockLLM(tasks)  # type: ignore[return-value]
    return LLM()
