"""Smoke mode's mock LLM: deterministic canned replies with fake ``usage``.

Selected by ``FORKVM_LLM_BASE_URL=mock://`` (``llm.from_env``). It never
contacts an endpoint. The task is recognised from the issue text in the
first user message. Per trajectory, the first request's seed decides:

- *good* seed (``sha256(seed)`` even): apply the canned fix — the task's
  ``meta["mock_fix"]`` action if it has one (toy tasks), otherwise
  ``bug.patch`` reversed with ``git apply -R`` through the bash tool — then
  ``<run_visible_tests/>``, then ``<submit/>``;
- *bad* seed: ``<bash>git status --short</bash>``, then ``<submit/>``.

``usage`` is ⌈prompt chars / 4⌉ prompt tokens and ⌈reply chars / 4⌉
completion tokens (capped at ``max_tokens``), so budgets behave like a real
run with short replies. Counts are kept in ``total`` and ``calls``.
"""

from __future__ import annotations

import hashlib
import math
import threading
from typing import Any

from .llm import Completion

EOF_MARK = "FORKVM_MOCK_EOF"


def good_seed(seed: int) -> bool:
    return int(hashlib.sha256(str(seed).encode()).hexdigest(), 16) % 2 == 0


def canned_fix(task: Any) -> str:
    fix = task.meta.get("mock_fix")
    if fix:
        return str(fix)
    patch = task.bug_patch if task.bug_patch.endswith("\n") else task.bug_patch + "\n"
    return (
        f"<bash>cat > /tmp/mock_fix.patch <<'{EOF_MARK}'\n{patch}{EOF_MARK}\n"
        "git apply -R /tmp/mock_fix.patch && git status --short</bash>"
    )


class MockLLM:
    model = "mock"
    cache = False

    def __init__(self, tasks: list[Any]) -> None:
        self.tasks = list(tasks)
        self.total = 0
        self.calls = 0
        self._lock = threading.Lock()

    def _task(self, messages: list[dict[str, str]]) -> Any | None:
        if len(messages) < 2:
            return None
        first_user = messages[1]["content"]
        return next((t for t in self.tasks if t.issue.strip() and t.issue.strip() in first_user), None)

    def reply(self, messages: list[dict[str, str]], seed: int) -> str:
        task = self._task(messages)
        if task is None:
            return "ok"
        mine = [m["content"] for m in messages if m["role"] == "assistant"]
        if not mine:
            return canned_fix(task) if good_seed(seed) else "<bash>git status --short</bash>"
        if mine[-1] == canned_fix(task):
            return "Applied the fix; checking it. <run_visible_tests/>"
        return "Done. <submit/>"

    def chat(
        self, messages: list[dict[str, str]], *, seed: int, temperature: float, max_tokens: int
    ) -> Completion:
        text = self.reply(messages, seed)
        prompt = math.ceil(sum(len(m["content"]) for m in messages) / 4)
        completion = min(max_tokens, math.ceil(len(text) / 4))
        with self._lock:
            self.calls += 1
            self.total += prompt + completion
        return Completion(text, prompt, completion, 0, "stop", 0.0)
