"""Harness v2 (ARCHITECTURE ADR-015): a plain-Python phase machine.

    reproduce (no LLM) -> localize -> hypothesize -> edit -> verify -> (loop) -> submit

Every request sees a compact *state card* (task, current failure summary,
function source with line numbers, hypothesis, one line per earlier attempt),
never the transcript. Structured phases use JSON-schema constrained output.
All requests go through ``llm.LLM`` (budget from ``usage``, ADR-014 (3)).

IR-N uses :func:`run_one` (one linear trajectory per rollout, same selection
rule as v1); tree search uses :class:`SearchV2` (branch points: hypothesize
and edit; ADR-015 (15)). Both share the phases below.
"""

from __future__ import annotations

import json
import re
import shlex
import threading
import time
from dataclasses import asdict, dataclass, field
from typing import Any

from forkvm_sdk import Client

from . import grade as G
from . import llm as L
from . import tasks as T
from .tools import run_visible

# -- protocol constants (ADR-015) -------------------------------------------
PHASE_TEMPERATURE = {"localize": 0.3, "hypothesize": 0.8, "edit": 0.2}  # (11)
PHASE_CAP = {"localize": 200, "hypothesize": 200, "edit": 1500}  # (13) completion tokens
MAX_CANDIDATES = 12  # (4)
HISTORY_LINES = 8  # (9)
FAIL_SUMMARY_LINES = 30  # (7)
EDIT_RETRIES = 1  # (6)
SOURCE_MAX_LINES = 120  # longest function body shown (rest elided with a marker)
CHARS_PER_TOKEN = 3.0
AST_PATH = "/tmp/forkvm_ast.py"

_AST_SCRIPT = r"""
import ast, json, sys
out = []
for path in sys.argv[1:]:
    try:
        src = open(path, encoding="utf-8").read()
        tree = ast.parse(src)
    except Exception:
        continue
    lines = src.splitlines()
    top = {n.name for n in tree.body if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef))}

    def emit(n, qual, cls):
        start = min([d.lineno for d in n.decorator_list] + [n.lineno])
        doc = ast.get_docstring(n) or ""
        dr = None
        b0 = n.body[0] if n.body else None
        if isinstance(b0, ast.Expr) and isinstance(getattr(b0, "value", None), ast.Constant) \
                and isinstance(b0.value.value, str):
            dr = [b0.lineno, b0.end_lineno]
        out.append({"file": path, "qualname": qual, "name": n.name, "cls": cls, "start": start,
                    "end": n.end_lineno, "sig": lines[n.lineno - 1].strip()[:160],
                    "doc": (doc.strip().splitlines() or [""])[0][:120], "docrange": dr})

    for n in tree.body:
        if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef)):
            emit(n, n.name, "")
        elif isinstance(n, ast.ClassDef):
            for m in n.body:
                if isinstance(m, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    emit(m, n.name + "." + m.name, n.name)
                elif isinstance(m, ast.Assign) and isinstance(m.value, ast.Name) and m.value.id in top:
                    for t in m.targets:
                        if isinstance(t, ast.Name):
                            out.append({"alias_of": m.value.id, "file": path, "cls": n.name,
                                        "qualname": n.name + "." + t.id})
print(json.dumps(out))
"""

SYSTEM = (
    "You are a careful Python debugger working on one bug in a library. "
    "Follow the requested output format exactly."
)


# -- data ----------------------------------------------------------------------
@dataclass
class Fn:
    id: str
    file: str
    qualname: str
    name: str
    cls: str
    start: int
    end: int
    sig: str
    doc: str
    docrange: list[int] | None
    score: float = 0.0
    used_as: list[str] = field(default_factory=list)

    def label(self) -> str:
        alias = f" (used as {', '.join(self.used_as)})" if self.used_as else ""
        return f"{self.file}:{self.start}-{self.end} {self.qualname}{alias}"


@dataclass
class Card:
    """The state card (ADR-015 (9)). ``sources`` holds the current numbered
    source of each ranked function, refreshed after every kept edit."""

    issue: str
    failure: str
    ranked: list[Fn]
    sources: dict[str, str] = field(default_factory=dict)
    history: list[str] = field(default_factory=list)
    passed: int = 0
    failed: int = 0
    #: current lines of each file holding a ranked function (edit checks without an env)
    files: dict[str, list[str]] = field(default_factory=dict)
    #: exact current source of each ranked function, verbatim (edit view, amendment 2 (23))
    exact: dict[str, str] = field(default_factory=dict)

    def copy(self) -> Card:
        return Card(
            self.issue,
            self.failure,
            list(self.ranked),
            dict(self.sources),
            list(self.history),
            self.passed,
            self.failed,
            dict(self.files),
            dict(self.exact),
        )

    def history_text(self) -> str:
        h = self.history[-HISTORY_LINES:]
        return "\n".join(h) if h else "(none yet)"


@dataclass
class Edit:
    search: str
    replace: str


class Stop(Exception):
    """The trajectory or search must stop (``reason``: budget, steps, tmax, context)."""

    def __init__(self, reason: str) -> None:
        super().__init__(reason)
        self.reason = reason


# -- request accounting ----------------------------------------------------------
class Asker:
    """All LLM requests of one trajectory (IR) or one search (TS): budget guard,
    step cap, T_max, per-phase temperature/cap/schema, truncation logging."""

    def __init__(
        self, llm: Any, rec: Any, budget: int, s_max: int, deadline: L.Deadline, **ident: Any
    ) -> None:
        self.llm, self.rec, self.budget, self.s_max, self.deadline = llm, rec, budget, s_max, deadline
        self.ident = ident
        self.spent = 0
        self.requests = 0
        self.ratio = 1.0 / CHARS_PER_TOKEN
        self.prompt_tokens: list[int] = []
        self._lock = threading.Lock()

    def ask(
        self,
        phase: str,
        user: str,
        *,
        seed: int,
        depth: int,
        schema: dict[str, Any] | None = None,
        extra: dict[str, Any] | None = None,
    ) -> tuple[L.Completion, bool]:
        """One request; returns (completion, truncated). Raises Stop."""
        if self.deadline.expired():
            raise Stop("tmax")
        if depth >= self.s_max:
            raise Stop("steps")
        messages = [{"role": "system", "content": SYSTEM}, {"role": "user", "content": user}]
        chars = len(SYSTEM) + len(user)
        cap = PHASE_CAP[phase]
        with self._lock:
            est = chars * self.ratio * 1.05 + 16
            if est + cap > self.budget - self.spent:
                raise Stop("budget")
            self.spent += int(est + cap)  # reserve; corrected below
        rf = None
        if schema is not None:
            rf = {"type": "json_schema", "json_schema": {"name": phase, "strict": True, "schema": schema}}
        t0 = time.monotonic()
        try:
            c = self.llm.chat(
                messages, seed=seed, temperature=PHASE_TEMPERATURE[phase], max_tokens=cap, response_format=rf
            )
        finally:
            with self._lock:
                self.spent -= int(est + cap)
        truncated = c.finish_reason == "length"
        with self._lock:
            self.spent += c.tokens
            self.requests += 1
            self.ratio = c.prompt_tokens / max(1, chars)
            self.prompt_tokens.append(c.prompt_tokens)
            spent = self.spent
        self.rec.write(
            {
                "type": "step",
                **self.ident,
                **(extra or {}),
                "phase": phase,
                "depth": depth + 1,
                "seed": seed,
                "prompt_tokens": c.prompt_tokens,
                "completion_tokens": c.completion_tokens,
                "cached_tokens": c.cached_tokens,
                "total_tokens": c.total_tokens,
                "tokens_spent": spent,
                "model": c.served_model,
                "throttle_s": c.throttle_s,
                "retries": c.retries,
                "max_tokens": cap,
                "finish_reason": c.finish_reason,
                "truncated": truncated,
                "llm_s": round(c.wall_s, 3),
                "wall_s": round(time.monotonic() - t0, 3),
                "reply": c.text[:2000],
            }
        )
        return c, truncated


# -- guest tools (deterministic) ---------------------------------------------------
def _sh(client: Client, env: str, task: T.Task, cmd: str, timeout_ms: int = 60_000) -> Any:
    return client.sh(env, f"cd {shlex.quote(task.workdir)} && {cmd}", timeout_ms=timeout_ms)


def list_functions(client: Client, env: str, task: T.Task) -> list[Fn]:
    """Every module-level function and method in the repo's non-test sources (AST, in the guest)."""
    client.write_file(env, AST_PATH, _AST_SCRIPT)
    files = _sh(client, env, task, "git ls-files '*.py'").stdout.split()
    src = [f for f in files if not _is_test_or_aux(f)]
    if not src:
        return []
    r = _sh(client, env, task, f"python3 {AST_PATH} " + " ".join(map(shlex.quote, src)), 120_000)
    items = json.loads(r.stdout or "[]")
    fns: list[Fn] = []
    aliases: list[dict[str, Any]] = []
    for it in items:
        if "alias_of" in it:
            aliases.append(it)
            continue
        fns.append(Fn(id="", **it))
    by_file_name = {(f.file, f.name): f for f in fns if not f.cls}
    for a in aliases:
        target = by_file_name.get((a["file"], a["alias_of"]))
        if target is not None:
            target.used_as.append(a["qualname"])
    return fns


def _is_test_or_aux(path: str) -> bool:
    parts = path.lower().split("/")
    name = parts[-1]
    return (
        any(p in ("tests", "test", "testing", "docs", "doc", "benchmarks", "examples") for p in parts[:-1])
        or name.startswith("test_")
        or name.endswith("_test.py")
        or name in ("conftest.py", "setup.py")
        or name.startswith("benchmark")
    )


_IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
_FRAME = re.compile(r"^([\w./-]+\.py):(\d+)", re.M)


def rank_candidates(fns: list[Fn], issue: str, failure_output: str) -> list[Fn]:
    """Deterministic candidate list (ADR-015 (4)): names the issue mentions,
    functions on the failing traceback, methods of mentioned classes (and the
    module functions they alias), functions in mentioned files, lexical overlap."""
    ticks = re.findall(r"`([^`\n]+)`", issue)
    mentioned = {m for t in ticks for m in _IDENT.findall(t)}
    files = set(re.findall(r"[\w/.-]+\.py", issue))
    words = {w.lower() for w in re.findall(r"[A-Za-z]{3,}", issue)}
    frames: set[tuple[str, int]] = {(f, int(n)) for f, n in _FRAME.findall(failure_output)}

    def on_trace(fn: Fn) -> bool:
        return (
            any(fn.file.endswith(f) or f.endswith(fn.file) for f, n in frames if fn.start <= n <= fn.end)
            if frames
            else False
        )

    def overlap(fn: Fn) -> int:
        parts = [p for p in re.split(r"_|(?<=[a-z])(?=[A-Z])", fn.name) if len(p) >= 3]
        hits = sum(1 for p in parts if any(w.startswith(p.lower()) or p.lower().startswith(w) for w in words))
        return min(3, hits)

    for fn in fns:
        s = 0.0
        if fn.name in mentioned or fn.qualname in mentioned:
            s += 10
        if fn.cls and fn.cls in mentioned:
            s += 3
        if any(a.split(".")[0] in mentioned for a in fn.used_as):
            s += 3
        if on_trace(fn):
            s += 6
        if any(fn.file.endswith(f) or f.endswith(fn.file) for f in files):
            s += 2
        s += overlap(fn)
        fn.score = s
    ranked = sorted((f for f in fns if f.score > 0), key=lambda f: (-f.score, f.file, f.start))
    out = ranked[:MAX_CANDIDATES]
    for i, f in enumerate(out, 1):
        f.id = f"c{i}"
    return out


def numbered_source(client: Client, env: str, task: T.Task, fn: Fn) -> tuple[str, Fn, str]:
    """Current source of ``fn`` re-located by qualname (line numbers shift after
    edits): (numbered view with long docstrings elided, for hypothesize;
    the relocated Fn; the exact verbatim source, for edit — amendment 2 (23))."""
    fresh = _relocate(client, env, task, fn)
    text = client.read_file(env, f"{task.workdir}/{fresh.file}").decode(errors="replace").splitlines()
    out: list[str] = []
    dr = fresh.docrange
    for i in range(fresh.start, fresh.end + 1):
        if dr and dr[1] - dr[0] >= 3 and dr[0] < i <= dr[1]:
            if i == dr[0] + 1:
                out.append(f"{'':5}  … docstring lines {dr[0] + 1}-{dr[1]} omitted …")
            continue
        out.append(f"{i:5d}  {text[i - 1]}")
    if len(out) > SOURCE_MAX_LINES:
        out = out[:SOURCE_MAX_LINES] + [f"{'':5}  … {len(out) - SOURCE_MAX_LINES} more lines …"]
    return "\n".join(out), fresh, "\n".join(text[fresh.start - 1 : fresh.end])


def _relocate(client: Client, env: str, task: T.Task, fn: Fn) -> Fn:
    r = _sh(client, env, task, f"python3 {AST_PATH} {shlex.quote(fn.file)}")
    for it in json.loads(r.stdout or "[]"):
        if "alias_of" not in it and it["qualname"] == fn.qualname:
            new = Fn(id=fn.id, **it)
            new.score, new.used_as = fn.score, fn.used_as
            return new
    return fn


_BLOCK = re.compile(r"<<<<<<< ?SEARCH[^\n]*\n(.*?)\n?=======[^\n]*\n(.*?)\n?>>>>>>> ?REPLACE", re.S)


#: our own line-number gutter (``f"{i:5d}  "``), amendment 2 (24)
GUTTER = re.compile(r"^ {0,4}\d{1,5}  ")
#: omission markers of the numbered view (18); never valid in SEARCH
MARKER = re.compile(r"…\s*(docstring lines \d+-\d+ omitted|\d+ more lines)\s*…")


def _gutter_all(text: str) -> bool:
    lines = [ln for ln in text.splitlines() if ln.strip()]
    return bool(lines) and all(GUTTER.match(ln) for ln in lines)


def _strip_gutter(text: str) -> str:
    return "\n".join(GUTTER.sub("", ln, count=1) for ln in text.split("\n"))


def parse_edit(text: str) -> Edit | None:
    """The first SEARCH/REPLACE block, with boundary normalization (24): a gutter
    on every non-blank SEARCH line is stripped (and from REPLACE if it has one)."""
    m = _BLOCK.search(text)
    if m is None:
        return None
    search, replace = m.group(1), m.group(2)
    if not MARKER.search(search) and _gutter_all(search):
        search = _strip_gutter(search)
        replace = _strip_gutter(replace) if _gutter_all(replace) else replace
    return Edit(search, replace)


def check_edit(source_lines: list[str], fn: Fn, e: Edit) -> str:
    """'' if ``e.search`` occurs exactly once inside ``fn``'s line range, else a specific error."""
    if not e.search.strip():
        return "the SEARCH part is empty"
    if MARKER.search(e.search):
        return "SEARCH contains an omission marker; copy the exact source lines"
    if e.search == e.replace:
        return "SEARCH and REPLACE are identical (no change)"
    body = "\n".join(source_lines[fn.start - 1 : fn.end])
    n = body.count(e.search)
    if n == 1:
        return ""
    if n > 1:
        return f"the SEARCH text occurs {n} times in {fn.qualname}; include more lines so it is unique"
    whole = "\n".join(source_lines)
    if whole.count(e.search) >= 1:
        return (
            f"the SEARCH text is outside {fn.qualname} (lines {fn.start}-{fn.end}); only edit that function"
        )
    squash = re.sub(r"[ \t]+", " ", body)
    if re.sub(r"[ \t]+", " ", e.search) in squash:
        return "the SEARCH text matches only if whitespace is ignored; copy the indentation exactly"
    first = e.search.strip().splitlines()[0].strip()
    hint = f" (its first line `{first[:80]}` is not in the function either)" if first not in body else ""
    return f"the SEARCH text was not found in {fn.qualname}{hint}; copy lines exactly, without line numbers"


def apply_edit(client: Client, env: str, task: T.Task, fn: Fn, e: Edit) -> tuple[str, str]:
    """Apply in the guest. Returns (error, previous file content); on error the file is unchanged."""
    path = f"{task.workdir}/{fn.file}"
    before = client.read_file(env, path).decode()
    lines = before.splitlines()
    err = check_edit(lines, fn, e)
    if err:
        return err, before
    body = "\n".join(lines[fn.start - 1 : fn.end])
    new_body = body.replace(e.search, e.replace, 1)
    after = "\n".join([*lines[: fn.start - 1], *new_body.split("\n"), *lines[fn.end :]])
    if before.endswith("\n"):
        after += "\n"
    client.write_file(env, path, after)
    r = _sh(client, env, task, f"python3 -m py_compile {shlex.quote(fn.file)} 2>&1")
    if not r.ok:
        client.write_file(env, path, before)
        msg = (r.stdout or r.stderr).strip().splitlines()
        return "the edited file does not compile: " + " | ".join(msg[-3:])[:400], before
    return "", before


def summarize(run: G.TestRun) -> str:
    """Concise failure summary (ADR-015 (7))."""
    lines = run.output.splitlines()
    head = [f"visible tests: {run.passed} passed, {run.failed} failed"]
    if run.limit:
        head.append(f"resource limit exceeded ({run.limit})")
    failed = [ln[:200] for ln in lines if ln.startswith(("FAILED ", "ERROR "))]
    detail = [ln[:200] for ln in lines if ln.startswith("E  ")]
    frames = [ln[:200] for ln in lines if _FRAME.match(ln)]
    body = failed[:10] + detail[:14] + frames[:6]
    return "\n".join(head + body[: FAIL_SUMMARY_LINES - 1])


# -- prompts -------------------------------------------------------------------------
def _issue(card: Card) -> str:
    return card.issue.strip()[:3000]


def localize_prompt(card: Card, cands: list[Fn]) -> str:
    rows = "\n".join(f"{f.id}: {f.label()}\n      {f.sig}" + (f"  # {f.doc}" if f.doc else "") for f in cands)
    return (
        f"## Issue\n{_issue(card)}\n\n## Failing tests\n{card.failure}\n\n## Candidate functions\n{rows}\n\n"
        "Which of these functions most likely contains the bug? Return 1 to 3 candidate ids, "
        'most likely first, as JSON: {"candidates": ["c1", ...]}'
    )


def hypothesize_prompt(card: Card) -> str:
    srcs = "\n\n".join(f"### {f.id}: {f.label()}\n{card.sources.get(f.id, '')}" for f in card.ranked)
    return (
        f"## Issue\n{_issue(card)}\n\n## Failing tests (current code)\n{card.failure}\n\n"
        f"## Suspect functions (current source, with line numbers)\n{srcs}\n\n"
        f"## Previous attempts\n{card.history_text()}\n\n"
        "State ONE new hypothesis about the cause of the failure, different from previous attempts. "
        "Pick the function that must change and write 1-2 sentences of the form "
        '"X returns/does Y because Z". Reply as JSON: {"function": "<id>", "hypothesis": "..."}'
    )


def edit_prompt(card: Card, fn: Fn, hypothesis: str, error: str = "") -> str:
    retry = f"\n\nYour previous block was rejected: {error}\nWrite a corrected block." if error else ""
    return (
        f"## Issue\n{_issue(card)}\n\n## Failing tests (current code)\n{card.failure}\n\n"
        f"## Hypothesis\n{hypothesis}\n\n"
        f"## Function to change: {fn.qualname} in {fn.file}, lines {fn.start}-{fn.end} (exact source)\n"
        f"{card.exact.get(fn.id, '')}\n\n"
        f"## Previous attempts\n{card.history_text()}\n\n"
        f"Fix the bug in {fn.qualname} according to the hypothesis with ONE search/replace block:\n"
        "<<<<<<< SEARCH\n(lines copied exactly from the function above)\n=======\n"
        "(the replacement lines)\n>>>>>>> REPLACE\n"
        "Rules: copy SEARCH lines exactly, with their indentation; keep SEARCH short (the lines you change "
        "plus one line of context) and unique; change only this function; write nothing after the block."
        + retry
    )


LOCALIZE_SCHEMA = lambda ids: {  # noqa: E731
    "type": "object",
    "properties": {
        "candidates": {
            "type": "array",
            "items": {"type": "string", "enum": ids},
            "minItems": 1,
            "maxItems": 3,
        }
    },
    "required": ["candidates"],
    "additionalProperties": False,
}
HYPOTHESIS_SCHEMA = lambda ids: {  # noqa: E731
    "type": "object",
    "properties": {"function": {"type": "string", "enum": ids}, "hypothesis": {"type": "string"}},
    "required": ["function", "hypothesis"],
    "additionalProperties": False,
}


# -- phases shared by IR and TS ----------------------------------------------------------
def reproduce_and_candidates(client: Client, env: str, task: T.Task) -> tuple[G.TestRun, list[Fn]]:
    vis = run_visible(client, env, task)
    fns = list_functions(client, env, task)
    return vis, rank_candidates(fns, task.issue, vis.output)


def localize(asker: Asker, card: Card, cands: list[Fn], *, seed: int, depth: int) -> list[Fn]:
    if not cands:
        return []
    ids = [f.id for f in cands]
    c, trunc = asker.ask(
        "localize", localize_prompt(card, cands), seed=seed, depth=depth, schema=LOCALIZE_SCHEMA(ids)
    )
    chosen: list[str] = []
    if not trunc:
        try:
            chosen = [i for i in json.loads(c.text).get("candidates", []) if i in ids]
        except (ValueError, AttributeError):
            chosen = []
    chosen = list(dict.fromkeys(chosen))[:3] or ids[:3]
    by = {f.id: f for f in cands}
    return [by[i] for i in chosen]


def hypothesize(
    asker: Asker, card: Card, *, seed: int, depth: int, extra: dict[str, Any] | None = None
) -> tuple[Fn, str] | None:
    ids = [f.id for f in card.ranked]
    c, trunc = asker.ask(
        "hypothesize",
        hypothesize_prompt(card),
        seed=seed,
        depth=depth,
        schema=HYPOTHESIS_SCHEMA(ids),
        extra=extra,
    )
    if trunc:
        return None
    try:
        d = json.loads(c.text)
        fn = next(f for f in card.ranked if f.id == d["function"])
        hyp = " ".join(str(d["hypothesis"]).split())[:400]
    except (ValueError, KeyError, StopIteration, TypeError):
        return None
    return (fn, hyp) if hyp else None


def propose_edit(
    asker: Asker,
    card: Card,
    fn: Fn,
    hyp: str,
    source_lines: list[str],
    *,
    seed: int,
    depth: int,
    extra: dict[str, Any] | None = None,
) -> tuple[Edit | None, str, int]:
    """Edit request with one retry on a specific, locally checkable error.
    Returns (edit or None, last error, requests used)."""
    err, used = "", 0
    for attempt in range(1 + EDIT_RETRIES):
        c, trunc = asker.ask(
            "edit", edit_prompt(card, fn, hyp, err), seed=seed + attempt, depth=depth + used, extra=extra
        )
        used += 1
        if trunc:
            err = "the reply was cut off at the length limit; keep the block short"
            continue
        e = parse_edit(c.text)
        if e is None:
            err = "no <<<<<<< SEARCH / ======= / >>>>>>> REPLACE block found"
            continue
        err = check_edit(source_lines, fn, e)
        if not err:
            return e, "", used
    return None, err, used


def refresh_sources(client: Client, env: str, task: T.Task, card: Card) -> None:
    client.write_file(env, AST_PATH, _AST_SCRIPT)  # envs spawned from the task node lack it
    fresh: list[Fn] = []
    for f in card.ranked:
        text, nf, exact = numbered_source(client, env, task, f)
        card.sources[f.id] = text
        card.exact[f.id] = exact
        fresh.append(nf)
    card.ranked = fresh
    for f in fresh:
        card.files[f.file] = file_lines(client, env, task, f)


def file_lines(client: Client, env: str, task: T.Task, fn: Fn) -> list[str]:
    return client.read_file(env, f"{task.workdir}/{fn.file}").decode(errors="replace").splitlines()


def accepts(card: Card, new: G.TestRun) -> bool:
    """Keep rule of both arms: the run stayed within its caps (26) and gained (25)."""
    return not new.limit and gained(card.passed, card.failed, new.passed, new.failed)


CRASHED = "candidate crashed sandbox"


def refusal(new: G.TestRun) -> tuple[str, str]:
    """(history phrase, reason) for an applied edit that is not kept."""
    if new.limit:
        return f"resource limit exceeded ({new.limit})", new.limit
    return f"no gain ({new.passed} passed, {new.failed} failed)", first_failure(summarize(new))


def gained(passed: int, failed: int, new_passed: int, new_failed: int) -> bool:
    """The keep rule of both arms (amendment 2 (25)): more visible tests pass, or
    fewer fail with no fewer passing."""
    return new_passed > passed or (new_failed < failed and new_passed >= passed)


def _short(s: str, n: int = 140) -> str:
    s = " ".join(s.split())
    return s if len(s) <= n else s[: n - 1] + "…"


def first_failure(summary: str) -> str:
    for ln in summary.splitlines()[1:]:
        if ln.startswith("E  "):
            return _short(ln[1:].strip(), 90)
    return ""


# -- IR: one trajectory ----------------------------------------------------------------------------
def run_one(
    llm: Any, client: Client, task: T.Task, node: str, s: Any, rollout: int, deadline: L.Deadline, rec: Any
) -> Any:
    """One IR rollout under harness v2; returns ``rollout.Candidate``."""
    from . import rollout as R

    env = client.spawn(node, 1)[0]
    asker = Asker(llm, rec, s.rollout_budget, s.steps, deadline, rollout=rollout)
    seed0 = (s.seed * 100 + rollout) * 1000
    reason, submitted, depth = "steps", False, 0
    good = node  # last good node: the task node, then a checkpoint per kept edit (27)
    crashes = limits = 0
    try:
        vis, cands = reproduce_and_candidates(client, env, task)
        card = Card(task.issue, summarize(vis), [], passed=vis.passed, failed=vis.failed)
        rec.write(
            {
                "type": "phase",
                "rollout": rollout,
                "phase": "reproduce",
                "passed": vis.passed,
                "failed": vis.failed,
                "candidates": [f.label() for f in cands],
            }
        )
        try:
            card.ranked = localize(asker, card, cands, seed=seed0, depth=depth)
            depth = asker.requests
            if not card.ranked:
                raise Stop("no_candidates")
            refresh_sources(client, env, task, card)
            rec.write(
                {
                    "type": "phase",
                    "rollout": rollout,
                    "phase": "localize",
                    "ranked": [f.label() for f in card.ranked],
                }
            )
            attempt = 0
            while card.failed > 0:
                attempt += 1
                h = hypothesize(
                    asker, card, seed=seed0 + 10 * attempt, depth=depth, extra={"attempt": attempt}
                )
                depth = asker.requests
                if h is None:
                    card.history.append(f"#{attempt} (no usable hypothesis)")
                    continue
                fn, hyp = h
                lines = file_lines(client, env, task, fn)
                e, err, _ = propose_edit(
                    asker,
                    card,
                    fn,
                    hyp,
                    lines,
                    seed=seed0 + 10 * attempt + 1,
                    depth=depth,
                    extra={"attempt": attempt},
                )
                depth = asker.requests
                line = f"#{attempt} {fn.qualname}: {_short(hyp)} ->"
                if e is None:
                    card.history.append(f"{line} edit rejected: {_short(err, 100)}")
                    _attempt(rec, rollout, attempt, fn, hyp, "rejected", err)
                    continue
                kept = False
                new: G.TestRun | None = None
                try:
                    with G.candidate_ops(client, env):
                        aerr, before = apply_edit(client, env, task, fn, e)
                        if not aerr:
                            new = run_visible(client, env, task)
                            if accepts(card, new):
                                refreshed = card.copy()
                                refreshed.passed, refreshed.failed = new.passed, new.failed
                                refreshed.failure = summarize(new)
                                refresh_sources(client, env, task, refreshed)
                                if refreshed.failed > 0:  # last good node for (27)
                                    prev, good = good, client.checkpoint(env)
                                    if prev != node:
                                        client.drop_node(prev)
                                kept = True
                            else:
                                client.write_file(env, f"{task.workdir}/{fn.file}", before)
                except G.SandboxCrash as crash:
                    crashes += 1
                    _destroy_quietly(client, env)
                    env = ""
                    env = client.spawn(good, 1)[0]
                    card.history.append(f"{line} {CRASHED}, reverted")
                    _attempt(rec, rollout, attempt, fn, hyp, "crashed", str(crash))
                    continue
                if new is None:
                    card.history.append(f"{line} edit rejected: {_short(aerr, 100)}")
                    _attempt(rec, rollout, attempt, fn, hyp, "rejected", aerr)
                    continue
                if kept:
                    card = refreshed
                    card.history.append(f"{line} kept: visible {new.passed} passed, {new.failed} failed")
                    _attempt(rec, rollout, attempt, fn, hyp, "kept", "", new)
                else:
                    limits += bool(new.limit)
                    phrase, why = refusal(new)
                    tail = f": {why}" if why and not new.limit else ""
                    card.history.append(f"{line} {phrase}, reverted{tail}")
                    _attempt(rec, rollout, attempt, fn, hyp, "limit" if new.limit else "reverted", why, new)
            submitted, reason = True, "submit"
        except Stop as st:
            reason = st.reason
        final = run_visible(client, env, task)
        diff = _sh(client, env, task, "git add -A && git diff --cached task-start").stdout
        cand_node = client.checkpoint(env)
        cand = R.Candidate(
            rollout=rollout,
            node=cand_node,
            value=R.value_of(final.passed, final.failed, False),
            steps=asker.requests,
            tokens=asker.spent,
            submitted=submitted,
            reason=reason,
            patch=diff,
            visible_passed=final.passed,
            visible_failed=final.failed,
            last_error=False,
            extra={
                "harness": "v2",
                "mean_prompt_tokens": _mean(asker.prompt_tokens),
                "crashes": crashes,
                "limit_hits": limits,
            },
        )
    finally:
        try:
            if env:
                client.destroy_env(env)
        finally:
            if good != node:
                client.drop_node(good)
    rec.write(
        {"type": "rollout_end", **{k: v for k, v in asdict(cand).items() if k != "extra"}, **cand.extra}
    )
    return cand


def _destroy_quietly(client: Client, env: str) -> None:
    try:
        client.destroy_env(env)
    except Exception:  # noqa: BLE001 - cleanup must not mask the original error
        pass


def _attempt(
    rec: Any,
    rollout: int,
    attempt: int,
    fn: Fn,
    hyp: str,
    outcome: str,
    note: str,
    run: G.TestRun | None = None,
) -> None:
    rec.write(
        {
            "type": "attempt",
            "rollout": rollout,
            "attempt": attempt,
            "function": fn.qualname,
            "hypothesis": hyp,
            "outcome": outcome,
            "note": note[:500],
            **({"passed": run.passed, "failed": run.failed} if run else {}),
        }
    )


def _mean(xs: list[int]) -> float:
    return round(sum(xs) / len(xs), 1) if xs else 0.0


# -- TS: tree search over (hypothesis, edit) branches (ADR-015 (15)) -------------------------------
@dataclass(eq=False)
class TNode:
    sid: int
    parent: TNode | None
    depth: int  # LLM requests on the path from the task node (S_max applies)
    card: Card
    node: str | None = None
    value: float = 0.0
    V: float = 0.0
    N: int = 0
    proposed: int = 0
    tried: set[str] = field(default_factory=set)
    candidate: bool = False
    submitted: bool = False
    visible: tuple[int, int] = (0, 0)
    patch: str = ""
    dropped: bool = False
    used: int = 0  # requests charged while proposing from this node (failed attempts included)
    path_requests: int = 0  # ADR-018 sensitivity: requests on the path incl. failed attempts at ancestors


class SearchV2:
    """ADR-012 search loop (widening, priority, frontier cap, selection) with
    v2 children: each child is one (hypothesis, edit) pair applied in an env
    spawned from its parent and valued on the visible tests."""

    def __init__(
        self,
        llm: Any,
        client: Client,
        task: T.Task,
        root_node: str,
        s: Any,
        p: Any,
        rec: Any,
        deadline: L.Deadline,
    ) -> None:
        self.llm, self.client, self.task, self.s, self.p, self.rec = llm, client, task, s, p, rec
        self.deadline = deadline
        self.asker = Asker(llm, rec, s.budget, s.steps, deadline)
        self.root_node = root_node
        self.nodes: list[TNode] = []
        self.stop = "frontier"
        self.n: dict[str, int] = {
            "expansions": 0,
            "duplicates": 0,
            "rejected": 0,
            "no_gain": 0,
            "pruned": 0,
            "crashes": 0,
            "limit_hits": 0,
            "hot_steps": 0,
        }
        self.frontier_left = 0
        self._lock = threading.Lock()
        self._seed = s.seed * 1_000_000
        self._path_at: dict[int, int] = {}  # id(edit) -> path requests when it was proposed

    @property
    def spent(self) -> int:
        return self.asker.spent

    @property
    def requests(self) -> int:
        return self.asker.requests

    def _next_seed(self) -> int:
        with self._lock:
            self._seed += 1
            return self._seed

    def _new(self, parent: TNode | None, depth: int, card: Card) -> TNode:
        with self._lock:
            n = TNode(len(self.nodes), parent, depth, card)
            self.nodes.append(n)
            return n

    def setup(self) -> TNode:
        """Reproduce and localize once, at the root (charged to the run)."""
        env = self.client.spawn(self.root_node, 1)[0]
        try:
            vis, cands = reproduce_and_candidates(self.client, env, self.task)
            card = Card(self.task.issue, summarize(vis), [], passed=vis.passed, failed=vis.failed)
            self.rec.write(
                {
                    "type": "phase",
                    "phase": "reproduce",
                    "passed": vis.passed,
                    "failed": vis.failed,
                    "candidates": [f.label() for f in cands],
                }
            )
            card.ranked = localize(self.asker, card, cands, seed=self._next_seed(), depth=0)
            if card.ranked:
                refresh_sources(self.client, env, self.task, card)
            self.rec.write({"type": "phase", "phase": "localize", "ranked": [f.label() for f in card.ranked]})
        finally:
            self.client.destroy_env(env)
        root = self._new(None, self.asker.requests, card)
        root.path_requests = self.asker.requests
        root.node = self.root_node
        root.value = root.V = _value(vis.passed, vis.failed)
        root.visible = (vis.passed, vis.failed)
        root.candidate = vis.failed == 0
        return root

    def run(self) -> None:
        from .tree_search import priority, widen

        try:
            self.root = self.setup()
        except Stop as st:
            self.stop = st.reason
            self.root = self._new(None, 0, Card(self.task.issue, "", []))
            self.root.node = self.root_node
            return
        if not self.root.card.ranked:
            self.stop = "no_candidates"
            return
        frontier = [] if self.root.candidate else [self.root]
        while frontier:
            s = max(frontier, key=lambda n: (priority(n, self.p), -n.sid))  # type: ignore[arg-type]
            if s.depth + 2 > self.s.steps:  # a child needs >= 2 requests (hypothesize + edit)
                frontier.remove(s)
                self._retire(s)
                continue
            k = max(1, widen(s.N, self.p) - s.proposed)
            if not self.p.persist:
                k = min(k, self.p.k_max - s.proposed)
            props, stopped = self._propose(s, k)
            children = self._expand(s, props)
            frontier += [c for c in children if not c.candidate]
            self._backup(s, max((c.value for c in children), default=None))
            self.n["expansions"] += 1
            if self.p.persist:
                # ADR-018: a fully widened node stays (one proposal per later expansion);
                # the search ends at the first candidate, like an IR trajectory at a full pass.
                if any(c.candidate for c in children):
                    self.stop = "solved"
                    break
            elif s.proposed >= self.p.k_max:  # ADR-012 (2): retire a fully widened node
                frontier.remove(s)
                self._retire(s)
            frontier = self._prune(frontier)
            if stopped:
                break
        self.frontier_left = len(frontier)

    def _propose(self, s: TNode, k: int) -> tuple[list[tuple[Fn, str, Edit, int]], bool]:
        out: list[tuple[Fn, str, Edit, int]] = []
        start = self.asker.requests
        used0 = s.used
        for _ in range(k):
            s.proposed += 1
            try:
                h = hypothesize(
                    self.asker, s.card, seed=self._next_seed(), depth=s.depth, extra={"node": s.sid}
                )
                if h is None:
                    s.card.history.append("(no usable hypothesis)")
                    continue
                fn, hyp = h
                hkey = f"h|{fn.id}|{hyp.lower()}"
                if hkey in s.tried:
                    self.n["duplicates"] += 1
                    continue
                s.tried.add(hkey)
                lines = s.card.files.get(fn.file, [])
                e, err, used = propose_edit(
                    self.asker,
                    s.card,
                    fn,
                    hyp,
                    lines,
                    seed=self._next_seed(),
                    depth=s.depth + 1,
                    extra={"node": s.sid},
                )
            except Stop as st:
                s.used = used0 + self.asker.requests - start
                self.stop = st.reason
                return out, True
            s.used = used0 + self.asker.requests - start  # every request from s so far, failed ones too
            line = f"{fn.qualname}: {_short(hyp)} ->"
            if e is None:
                self.n["rejected"] += 1
                s.card.history.append(f"{line} edit rejected: {_short(err, 100)}")
                continue
            ekey = f"e|{fn.file}|{e.search}|{e.replace}"
            if ekey in s.tried:
                self.n["duplicates"] += 1
                continue
            s.tried.add(ekey)
            out.append((fn, hyp, e, 1 + used))
            self._path_at[id(e)] = s.path_requests + s.used
        s.used = used0 + self.asker.requests - start
        return out, False

    def _expand(self, s: TNode, props: list[tuple[Fn, str, Edit, int]]) -> list[TNode]:
        import concurrent.futures as cf

        if not props:
            return []
        envs = self.client.spawn(str(s.node), len(props))
        workers = max(1, min(self.p.parallel, len(props)))
        with cf.ThreadPoolExecutor(max_workers=workers) as pool:
            futs = [pool.submit(self._child, s, pr, env) for pr, env in zip(props, envs, strict=True)]
            kids = [f.result() for f in futs]
        return [c for c in kids if c is not None]

    def _child(self, s: TNode, pr: tuple[Fn, str, Edit, int], env: str) -> TNode | None:
        """The child state, or None if the edit is not kept. A crash prunes only this branch (28)."""
        fn, hyp, e, _ = pr
        try:
            with G.candidate_ops(self.client, env):
                return self._child_ops(s, pr, env)
        except G.SandboxCrash as crash:
            with self._lock:
                self.n["crashes"] += 1
                s.card.history.append(f"{fn.qualname}: {_short(hyp)} -> {CRASHED}, discarded")
            self.rec.write(
                {
                    "type": "discarded",
                    "parent": s.sid,
                    "function": fn.qualname,
                    "hypothesis": hyp,
                    "outcome": "crashed",
                    "note": str(crash)[:500],
                }
            )
            return None
        finally:
            self._destroy_quietly(env)

    def _child_ops(self, s: TNode, pr: tuple[Fn, str, Edit, int], env: str) -> TNode | None:
        fn, hyp, e, reqs = pr
        line = f"{fn.qualname}: {_short(hyp)} ->"
        aerr, _ = apply_edit(self.client, env, self.task, fn, e)
        if aerr:
            with self._lock:
                self.n["rejected"] += 1
                s.card.history.append(f"{line} edit rejected: {_short(aerr, 100)}")
            return None
        vis = run_visible(self.client, env, self.task)
        if not accepts(s.card, vis):  # amendments 2 (25) and 3 (26)
            phrase, why = refusal(vis)
            with self._lock:
                self.n["limit_hits" if vis.limit else "no_gain"] += 1
                tail = f": {why}" if why and not vis.limit else ""
                s.card.history.append(f"{line} {phrase}, discarded{tail}")
            self.rec.write(
                {
                    "type": "discarded",
                    "parent": s.sid,
                    "function": fn.qualname,
                    "hypothesis": hyp,
                    "outcome": "limit" if vis.limit else "no_gain",
                    "note": why[:500],
                    "visible_passed": vis.passed,
                    "visible_failed": vis.failed,
                }
            )
            return None
        card = s.card.copy()
        card.history.append(f"{line} kept: visible {vis.passed} passed, {vis.failed} failed")
        card.passed, card.failed, card.failure = vis.passed, vis.failed, summarize(vis)
        refresh_sources(self.client, env, self.task, card)
        patch = self._diff(env) if vis.failed == 0 else ""
        node = self.client.checkpoint(env)
        child = self._new(s, s.depth + reqs, card)  # only once nothing can crash any more
        child.node, child.patch = node, patch
        child.path_requests = self._path_at.get(id(e), 0)
        child.value = child.V = _value(vis.passed, vis.failed)
        child.visible = (vis.passed, vis.failed)
        child.candidate = child.submitted = vis.failed == 0
        self.rec.write(
            {
                "type": "child",
                "node": child.sid,
                "parent": s.sid,
                "depth": child.depth,
                "value": child.value,
                "visible_passed": vis.passed,
                "visible_failed": vis.failed,
                "candidate": child.candidate,
                "path_requests": child.path_requests,
                "function": fn.qualname,
                "hypothesis": hyp,
            }
        )
        return child

    def _diff(self, env: str) -> str:
        return _sh(self.client, env, self.task, "git add -A && git diff --cached task-start").stdout

    def _backup(self, s: TNode, v: float | None) -> None:
        n: TNode | None = s
        while n is not None:
            n.N += 1
            if v is not None and v > n.V:
                n.V = v
            n = n.parent

    def _retire(self, s: TNode) -> None:
        if s is self.root or s.candidate or s.node is None or s.dropped:
            return
        self.client.drop_node(s.node)
        s.dropped = True

    def _prune(self, frontier: list[TNode]) -> list[TNode]:
        from .tree_search import priority

        if len(frontier) <= self.p.frontier_cap:
            return frontier
        ranked = sorted(frontier, key=lambda n: (-priority(n, self.p), n.sid))  # type: ignore[arg-type]
        for n in ranked[self.p.frontier_cap :]:
            self._retire(n)
            self.n["pruned"] += 1
        return ranked[: self.p.frontier_cap]

    def _destroy_quietly(self, env: str) -> None:
        _destroy_quietly(self.client, env)

    def choose(self) -> TNode:
        from .tree_search import best

        cands = [n for n in self.nodes if n.candidate and n is not self.root]
        held = [n for n in self.nodes if n is not self.root and n.node is not None and not n.dropped]
        pool = cands or held
        chosen = best(pool) if pool else self.root  # type: ignore[arg-type]
        if chosen is not self.root and not chosen.patch and chosen.node is not None:
            env = self.client.spawn(chosen.node, 1)[0]
            try:
                chosen.patch = self._diff(env)
            finally:
                self.client.destroy_env(env)
        return chosen  # type: ignore[return-value]

    def release_all(self) -> None:
        for n in self.nodes:
            if n is not self.root and n.node is not None and not n.dropped:
                try:
                    self.client.drop_node(n.node)
                except Exception:  # noqa: BLE001
                    pass
                n.dropped = True


def _value(passed: int, failed: int) -> float:
    total = passed + failed
    return passed / total if total else 0.0


def run_method_ts(
    llm: Any, client: Client, task: T.Task, s: Any, out_dir: Any, *, p: Any, node: str | None, grade_fn: Any
) -> dict[str, Any]:
    """TS under harness v2; same record types and result fields as ``tree_search.run_method``."""
    from . import rollout as R

    root = node or T.task_node(client, task)
    run_id = f"ts-{task.id}-B{s.budget}-s{s.seed}-{R.now_utc()}"
    ident = {
        "run_id": run_id,
        "task": task.id,
        "method": "TS",
        "budget": s.budget,
        "seed": s.seed,
        "model": llm.model,
        "provider": getattr(llm, "provider", "env"),
        "harness": "v2",
        "llm_cache": llm.cache,
    }
    rec = R.Recorder(out_dir / f"{run_id}.jsonl", ident)
    rec.write(
        {
            "type": "config",
            "settings": asdict(s),
            "params": asdict(p),
            "task_node": root,
            "commit": R._git_head(),
        }
    )
    t0 = time.monotonic()
    search = SearchV2(llm, client, task, root, s, p, rec, L.Deadline(llm, s.tmax_s))
    try:
        search.run()
        search_wall = time.monotonic() - t0
        chosen = search.choose()
        to_grade = {n.sid: n for n in search.nodes if n.candidate and n is not search.root}
        to_grade[chosen.sid] = chosen
        graded = {sid: grade_fn(client, task, str(n.node)).ok for sid, n in to_grade.items()}
    finally:
        search.release_all()
    kids = [n for n in search.nodes if n is not search.root]
    for n in (x for x in kids if x.candidate):
        rec.write(
            {
                "type": "candidate",
                "node": n.sid,
                "depth": n.depth,
                "value": n.value,
                "submitted": n.submitted,
                "path_requests": n.path_requests,
                "resolved": graded.get(n.sid),
                "patch": n.patch[:20000],
            }
        )
    result = {
        "type": "result",
        "selected_node": chosen.sid,
        "selected_depth": chosen.depth,
        "selected_path_requests": chosen.path_requests,
        "resolved": graded[chosen.sid],
        "oracle_any": any(graded.values()),
        "resolved_by_candidate": graded,
        "tokens": search.spent,
        "requests": search.requests,
        "steps": search.requests,
        "children": len(kids),
        "submitted": sum(n.submitted for n in kids),
        "candidates": sum(n.candidate for n in kids),
        "max_depth": max((n.depth for n in kids), default=0),
        "search_wall_s": round(search_wall, 1),
        "throttle_s": round(search.deadline.throttled(), 1),
        "wall_s": round(time.monotonic() - t0, 1),
        "selected_value": chosen.value,
        "selected_patch": chosen.patch[:20000],
        "reasons": [search.stop],
        "frontier_left": search.frontier_left,
        "mean_prompt_tokens": _mean(search.asker.prompt_tokens),
        **search.n,
    }
    rec.write(result)
    return {**ident, **result}
