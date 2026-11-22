"""Agent tools (MILESTONES M7): ``bash``, ``read_file``, ``write_file``,
``run_visible_tests``, ``submit``. File tools use the orchestrator's file
routes (ADR-011), never exec.

Actions are XML-style tags in the model's reply; the first one counts:

    <bash>command</bash>
    <read_file path="PATH" start="1" end="200"/>
    <write_file path="PATH">whole new content</write_file>
    <write_file path="PATH"><old>exact old text</old><new>new text</new></write_file>
    <run_visible_tests/>
    <submit/>

The second ``write_file`` form replaces one exact, unique occurrence of
``old`` (M7 choice: a 7B model cannot rewrite 5 000-line files whole).
Relative paths are relative to the task's repo directory.
"""

from __future__ import annotations

import html
import re
import shlex
from dataclasses import dataclass, field

from forkvm_sdk import Client, ForkVMError, NotFoundError

from . import grade as G
from . import tasks as T

BASH_TIMEOUT_MS = 120_000
OBS_MAX_CHARS = 6000
READ_MAX_LINES = 400
READ_DEFAULT_LINES = 200
SHRINK_GUARD_LINES = 100  # whole-file writes may not halve a file longer than this

TOOL_NAMES = ("bash", "read_file", "write_file", "run_visible_tests", "submit")
_TAG = re.compile(r"<(bash|read_file|write_file|run_visible_tests|submit)\b([^>]*?)(/?)>", re.S)
_ATTR = re.compile(r'(\w+)\s*=\s*"([^"]*)"|(\w+)\s*=\s*\'([^\']*)\'')


@dataclass(frozen=True)
class Action:
    name: str
    attrs: dict[str, str] = field(default_factory=dict)
    body: str = ""

    def summary(self, limit: int = 2000) -> str:
        s = f"{self.name} {self.attrs}" + (f"\n{self.body}" if self.body else "")
        return s if len(s) <= limit else s[:limit] + "…"


def parse_action(text: str) -> Action | None:
    m = _TAG.search(text)
    if m is None:
        return None
    name, raw_attrs, selfclose = m.group(1), m.group(2), m.group(3)
    attrs = {(a or c): html.unescape(b if a else d) for a, b, c, d in _ATTR.findall(raw_attrs)}
    body = ""
    if not selfclose:
        end = text.find(f"</{name}>", m.end())
        if end >= 0:
            body = text[m.end() : end]
        elif name in ("bash", "write_file"):
            body = text[m.end() :]  # unterminated: take the rest
    if name in ("bash",):
        body = body.strip("\n")
    if name == "read_file" and "path" not in attrs and body.strip():
        attrs["path"] = body.strip()
    if name == "write_file" and body.startswith("\n"):
        body = body[1:]
    return Action(name, attrs, body)


def truncate(s: str, limit: int = OBS_MAX_CHARS) -> str:
    if len(s) <= limit:
        return s
    head = limit // 3
    return s[:head] + f"\n…[{len(s) - limit} characters omitted]…\n" + s[-(limit - head) :]


_NUM = re.compile(r"^ *\d+  ", re.M)


def _numbered(s: str) -> bool:
    lines = [ln for ln in s.splitlines() if ln.strip()]
    return bool(lines) and all(_NUM.match(ln) for ln in lines)


def _unnumber(s: str) -> str:
    return _NUM.sub("", s)


def run_visible(client: Client, env: str, task: T.Task) -> G.TestRun:
    """Visible tests, always from their original content: test files the agent
    edited are restored to ``task-start`` first (the signal must not be gamed)."""
    files = " ".join(shlex.quote(f) for f in task.visible_tests)
    client.sh(
        env, f"cd {shlex.quote(task.workdir)} && git checkout -q task-start -- {files}", timeout_ms=60_000
    )
    return G.run_tests(client, env, task, task.visible_tests)


@dataclass
class Outcome:
    observation: str
    error: bool = False  # the action failed to execute (value penalty, §9)
    submitted: bool = False
    exec_s: float = 0.0


class Tools:
    def __init__(self, client: Client, env: str, task: T.Task) -> None:
        self.client, self.env, self.task = client, env, task

    def _path(self, p: str) -> str:
        p = p.strip()
        return p if p.startswith("/") else f"{self.task.workdir}/{p}"

    def run(self, a: Action) -> Outcome:
        try:
            return getattr(self, "_" + a.name)(a)
        except ForkVMError as e:
            return Outcome(f"error: {e.message}", error=True)

    def _bash(self, a: Action) -> Outcome:
        if not a.body.strip():
            return Outcome("error: empty command", error=True)
        script = f"export HOME=/root PYTHONDONTWRITEBYTECODE=1; cd {shlex.quote(self.task.workdir)}; {a.body}"
        r = self.client.exec(self.env, ["bash", "-c", script], timeout_ms=BASH_TIMEOUT_MS)
        out = r.stdout + (("\n" if r.stdout and r.stderr else "") + r.stderr if r.stderr else "")
        head = (
            f"[timed out after {BASH_TIMEOUT_MS // 1000} s]\n" if r.timed_out else f"[exit code {r.code}]\n"
        )
        return Outcome(head + truncate(out), error=r.timed_out or r.code != 0)

    def _read_file(self, a: Action) -> Outcome:
        if not a.attrs.get("path"):
            return Outcome('error: read_file needs path="..."', error=True)
        path = self._path(a.attrs["path"])
        lines = self.client.read_file(self.env, path).decode(errors="replace").splitlines()
        try:
            start = max(1, int(a.attrs.get("start", "1")))
            end = int(a.attrs.get("end", str(start + READ_DEFAULT_LINES - 1)))
        except ValueError:
            return Outcome("error: start/end must be integers", error=True)
        end = min(len(lines), end, start + READ_MAX_LINES - 1)
        body = "\n".join(f"{i:5d}  {lines[i - 1]}" for i in range(start, end + 1))
        return Outcome(truncate(f"{path}: lines {start}-{end} of {len(lines)}\n{body}"))

    def _write_file(self, a: Action) -> Outcome:
        if not a.attrs.get("path"):
            return Outcome('error: write_file needs path="..."', error=True)
        path = self._path(a.attrs["path"])
        old_m = re.search(r"<old>\n?(.*?)</old>", a.body, re.S)
        new_m = re.search(r"<new>\n?(.*?)</new>", a.body, re.S)
        if old_m is None and new_m is None:
            try:
                before = self.client.read_file(self.env, path).decode(errors="replace").count("\n")
            except NotFoundError:
                before = 0
            after = a.body.count("\n")
            if before > SHRINK_GUARD_LINES and after < before // 2:
                return Outcome(
                    f"error: refusing to overwrite {path} ({before} lines) with {after} lines; "
                    "to change part of a file use <write_file path=...><old>…</old><new>…</new></write_file>",
                    error=True,
                )
            self.client.write_file(self.env, path, a.body)
            return Outcome(f"wrote {path} ({len(a.body)} characters)")
        if old_m is None or new_m is None:
            return Outcome("error: the replace form needs both <old>…</old> and <new>…</new>", error=True)
        old, new = old_m.group(1), new_m.group(1)
        text = self.client.read_file(self.env, path).decode()
        n = text.count(old) if old else 0
        if n == 0 and _numbered(old):
            # The model copied read_file's line-number prefixes; drop them.
            old, new = _unnumber(old), _unnumber(new) if _numbered(new) else new
            n = text.count(old) if old else 0
        if n != 1:
            hint = (
                "not found (it must match the file exactly, including indentation)"
                if n == 0
                else f"found {n} times (include more surrounding lines so it is unique)"
            )
            return Outcome(f"error: <old> text {hint}; nothing written", error=True)
        self.client.write_file(self.env, path, text.replace(old, new, 1))
        line = text[: text.index(old)].count("\n") + 1
        return Outcome(f"replaced 1 occurrence in {path} at line {line}")

    def _run_visible_tests(self, a: Action) -> Outcome:
        r = run_visible(self.client, self.env, self.task)
        tail = "\n".join(r.output.strip().splitlines()[-60:])
        return Outcome(
            f"visible tests: {r.passed} passed, {r.failed} failed\n{truncate(tail)}", exec_s=r.duration_s
        )

    def _submit(self, a: Action) -> Outcome:
        return Outcome("submitted", submitted=True)
