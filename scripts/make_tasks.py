"""Build the Tier A task files (MILESTONES M7) from the pinned repo clones.

For each task in ``TASKS`` this

1. copies ``$FORKVM_DATA/cache/repos/<repo>`` (must be at ``commit``),
2. applies the bug edits (exact, unique string replacements),
3. runs the module's original test files on the buggy copy and removes every
   failing test function from the guest copy (they become hidden tests),
4. writes ``tasks/<id>/bug.patch`` (= ``git diff`` of the copy; reversing it
   restores the clean repo) and ``task.json``, ``visible_tests.txt``,
   ``hidden_tests.txt``,
5. checks on the host: hidden tests fail on the buggy state and pass on the
   reference state; visible tests pass on the reference state and fail on the
   buggy state exactly when the task has a visible reproducer.

``issue.md``, ``visible/test_issue.py`` and ``hidden/test_hidden.py`` are
hand-written. Usage: ``python scripts/make_tasks.py [task_id ...]``.
"""

from __future__ import annotations

import ast
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass, field
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
TASKS_DIR = REPO / "tasks"
DATA = Path(os.environ.get("FORKVM_DATA", Path.home() / "forkvm-data"))
CACHE = DATA / "cache" / "repos"
PY = sys.executable


@dataclass(frozen=True)
class Repo:
    name: str
    url: str
    tag: str
    commit: str
    licence: str
    pythonpath: str  # relative to the repo root
    tests_dir: str


REPOS = {
    r.name: r
    for r in [
        Repo("more-itertools", "https://github.com/more-itertools/more-itertools", "v10.5.0",
             "4998a257373f36e91edef7324572ed8df10f39d1", "MIT", ".", "tests"),
        Repo("toolz", "https://github.com/pytoolz/toolz", "1.0.0",
             "07f30a9c75e07a4b7095d0ec93ba4e963504f259", "BSD-3-Clause", ".", "toolz/tests"),
        Repo("tomli", "https://github.com/hukkin/tomli", "2.0.2",
             "3ec6775b118f2ae030d5b12c90939c7f65668e7e", "MIT", "src", "tests"),
        Repo("sortedcontainers", "https://github.com/grantjenks/python-sortedcontainers", "v2.4.0",
             "a1f52d6713dd2c2713a881d4f4d86ed68ff71cab", "Apache-2.0", ".", "tests"),
        Repo("cachetools", "https://github.com/tkem/cachetools", "v5.5.0",
             "6c78a8ff67b21834c3873cc918d87b2c5cb22e5c", "MIT", "src", "tests"),
    ]
}  # fmt: skip


ROUND2: list[dict[str, str]] = [
    {
        "date": "2026-11-22",
        "change": "round 2: issue names the file and function (**Where:** line)",
        "reason": "round 1: IR-1 0/10, IR-4 0/10; the model guessed non-existent paths and looped",
    }
]


ROUND3_REASON = "round 2: IR-1 1/10, IR-4 1/9 + tl-tz-offset failed-infra (OOM), rerun unresolved"
ROUND3_REPRO: dict[str, str] = {
    "date": "2026-12-17",
    "change": "round 3: visible bug-reproducing test (visible/test_issue.py)",
    "reason": ROUND3_REASON,
}
ROUND3_SINGLE_SITE: dict[str, str] = {
    "date": "2026-12-17",
    "change": "round 3: single edit site (only TTLCache.__contains__ is wrong; __getitem__ correct)",
    "reason": ROUND3_REASON,
}


@dataclass(frozen=True)
class Task:
    id: str
    repo: str
    difficulty: str  # E | M | H
    edits: list[tuple[str, str, str]]  # (file, old, new)
    test_files: list[str]  # the module's original test files (become hidden)
    notes: str = ""
    calibration: list[dict[str, str]] = field(default_factory=lambda: list(ROUND2))


TASKS: list[Task] = [
    Task(
        "mi-chunked-strict", "more-itertools", "E",
        [("more_itertools/more.py",
          """            for chunk in iterator:
                if len(chunk) != n:
                    raise ValueError('iterable is not divisible by n.')
                yield chunk
""",
          """            for chunk in iterator:
                yield chunk
                if len(chunk) != n:
                    raise ValueError('iterable is not divisible by n.')
""")],
        ["tests/test_more.py"],
    ),
    Task(
        "mi-windowed-step", "more-itertools", "M",
        [("more_itertools/more.py",
          "    padding = (fillvalue,) * (n - 1 if step >= n else step - 1)\n",
          "    padding = (fillvalue,) * (n - 2 if step >= n else step - 2)\n")],
        ["tests/test_more.py"],
    ),
    Task(
        "tz-partition-all", "toolz", "E",
        [("toolz/itertoolz.py",
          "            yield prev[:len(seq) % n]\n",
          "            yield prev[:len(seq) % n - 1]\n")],
        ["toolz/tests/test_itertoolz.py"],
    ),
    Task(
        "tz-merge-with", "toolz", "M",
        [("toolz/dicttoolz.py",
          """    result = factory()
    for k, v in values.items():
        result[k] = func(v.__self__)
""",
          """    result = factory()
    for k, v in values.items():
        vals = v.__self__
        result[k] = func(vals) if len(vals) > 1 else vals[0]
""")],
        ["toolz/tests/test_dicttoolz.py"],
    ),
    Task(
        "tl-unicode-escape", "tomli", "M",
        [("src/tomli/_parser.py",
          """        raise suffixed_err(src, pos, "Invalid hex value")
    pos += hex_len
""",
          """        raise suffixed_err(src, pos, "Invalid hex value")
    pos += 4
""")],
        ["tests/test_misc.py", "tests/test_data.py"],
    ),
    Task(
        "tl-tz-offset", "tomli", "M",
        [("src/tomli/_re.py",
          """            hours=sign * int(hour_str),
            minutes=sign * int(minute_str),
""",
          """            hours=sign * int(hour_str),
            minutes=int(minute_str),
""")],
        ["tests/test_misc.py", "tests/test_data.py"],
    ),
    Task(
        "sc-bisect-key", "sortedcontainers", "H",
        [("sortedcontainers/sortedlist.py",
          """        if not _maxes:
            return 0

        pos = bisect_right(_maxes, key)

        if pos == len(_maxes):
            return self._len

        idx = bisect_right(self._keys[pos], key)
""",
          """        if not _maxes:
            return 0

        pos = bisect_left(_maxes, key)

        if pos == len(_maxes):
            return self._len

        idx = bisect_right(self._keys[pos], key)
""")],
        ["tests/test_coverage_sortedkeylist_modulo.py", "tests/test_coverage_sortedkeylist_negate.py",
         "tests/test_stress_sortedkeylist.py"],
        calibration=[*ROUND2, ROUND3_REPRO],
    ),
    Task(
        "sc-delitem-slice", "sortedcontainers", "H",
        [("sortedcontainers/sortedlist.py",
          """            indices = range(start, stop, step)

            # Delete items from greatest index to least so
            # that the indices remain valid throughout iteration.

            if step > 0:
                indices = reversed(indices)
""",
          """            indices = range(start, stop, step)

            if step < 0:
                indices = reversed(indices)
""")],
        ["tests/test_coverage_sortedlist.py", "tests/test_stress_sortedlist.py",
         "tests/test_coverage_sortedkeylist_modulo.py", "tests/test_stress_sortedkeylist.py"],
        calibration=[*ROUND2, ROUND3_REPRO],
    ),
    Task(
        "ct-ttl-expire", "cachetools", "M",
        [("src/cachetools/__init__.py",
          """        except KeyError:
            return False
        else:
            return self.timer() < link.expires

    def __getitem__(self, key, cache_getitem=Cache.__getitem__):
        try:
            link = self.__getlink(key)
        except KeyError:
            expired = False
        else:
            expired = not (self.timer() < link.expires)
""",
          """        except KeyError:
            return False
        else:
            return self.timer() <= link.expires

    def __getitem__(self, key, cache_getitem=Cache.__getitem__):
        try:
            link = self.__getlink(key)
        except KeyError:
            expired = False
        else:
            expired = not (self.timer() < link.expires)
""")],
        ["tests/test_ttl.py"],
        calibration=[*ROUND2, ROUND3_SINGLE_SITE],
    ),
    Task(
        "ct-lru-get", "cachetools", "H",
        [("src/cachetools/__init__.py",
          """    def __setitem__(self, key, value, cache_setitem=Cache.__setitem__):
        cache_setitem(self, key, value)
        self.__update(key)

    def __delitem__(self, key, cache_delitem=Cache.__delitem__):
        cache_delitem(self, key)
        del self.__order[key]

    def popitem(self):
        \"\"\"Remove and return the `(key, value)` pair least recently used.\"\"\"
""",
          """    def __setitem__(self, key, value, cache_setitem=Cache.__setitem__):
        cache_setitem(self, key, value)
        self.__update(key)

    def __delitem__(self, key, cache_delitem=Cache.__delitem__):
        cache_delitem(self, key)
        del self.__order[key]

    def get(self, key, default=None, cache_getitem=Cache.__getitem__):
        if key in self:
            return cache_getitem(self, key)
        return default

    def popitem(self):
        \"\"\"Remove and return the `(key, value)` pair least recently used.\"\"\"
""")],
        ["tests/test_lru.py"],
        calibration=[*ROUND2, ROUND3_REPRO],
    ),
]  # fmt: skip

VISIBLE_NAME = "test_issue.py"
HIDDEN_NAME = "test_hidden.py"
_FAIL = re.compile(r"^(?:FAILED|ERROR|SUBFAIL) (\S+?\.py::\S+?)(?:\[.*\])?(?: - .*)?$")


def run(cmd: list[str], cwd: Path, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True, check=False)


def pytest(root: Path, repo: Repo, files: list[str]) -> tuple[int, set[str], str]:
    env = dict(os.environ, PYTHONPATH=str(root / repo.pythonpath), PYTHONDONTWRITEBYTECODE="1")
    cmd = [PY, "-m", "pytest", "-q", "-rfE", "-p", "no:cacheprovider", "-o", "addopts=", *files]
    r = run(cmd, root, env)
    failed = {m.group(1) for line in r.stdout.splitlines() if (m := _FAIL.match(line.strip()))}
    return r.returncode, failed, r.stdout[-3000:]


def _start(node: ast.AST) -> int:
    decorators = getattr(node, "decorator_list", [])
    return int((decorators[0] if decorators else node).lineno)


def strip_tests(path: Path, node_ids: set[str]) -> list[str]:
    """Remove the test functions named by pytest node ids (``Class::test`` or ``test``)."""
    src = path.read_text()
    tree = ast.parse(src)
    spans: list[tuple[int, int]] = []
    removed: list[str] = []
    wanted = {tuple(n.split("::")[1:]) for n in node_ids}
    for top in tree.body:
        if isinstance(top, ast.FunctionDef | ast.AsyncFunctionDef) and (top.name,) in wanted:
            spans.append((_start(top), top.end_lineno or 0))
            removed.append(top.name)
        elif isinstance(top, ast.ClassDef):
            members = [
                m
                for m in top.body
                if isinstance(m, ast.FunctionDef | ast.AsyncFunctionDef) and (top.name, m.name) in wanted
            ]
            if not members:
                continue
            if len(members) == len(top.body):
                spans.append((_start(top), top.end_lineno or 0))
            else:
                for m in members:
                    spans.append((_start(m), m.end_lineno or 0))
            removed += [f"{top.name}::{m.name}" for m in members]
    lines = src.splitlines(keepends=True)
    for a, b in sorted(spans, reverse=True):
        del lines[a - 1 : b]
    path.write_text("".join(lines))
    return removed


def build(task: Task, work: Path) -> dict[str, object]:
    repo = REPOS[task.repo]
    clean = CACHE / repo.name
    head = run(["git", "rev-parse", "HEAD"], clean).stdout.strip()
    if head != repo.commit:
        raise SystemExit(f"{clean} is at {head}, expected {repo.commit} ({repo.tag})")
    tdir = TASKS_DIR / task.id
    buggy = work / task.id
    shutil.copytree(clean, buggy, symlinks=True)
    for file, old, new in task.edits:
        p = buggy / file
        text = p.read_text()
        if text.count(old) != 1:
            raise SystemExit(f"{task.id}: edit anchor found {text.count(old)}x in {file}")
        p.write_text(text.replace(old, new))
    rc, failed, out = pytest(buggy, repo, task.test_files)
    removed: list[str] = []
    for f in task.test_files:
        ids = {n for n in failed if n.split("::")[0] == f}
        if ids:
            removed += [f"{f}::{n}" for n in strip_tests(buggy / f, ids)]
    patch = run(["git", "diff"], buggy).stdout
    (tdir / "bug.patch").write_text(patch)

    has_visible = (tdir / "visible" / VISIBLE_NAME).is_file()
    visible = [*task.test_files, *([f"{repo.tests_dir}/{VISIBLE_NAME}"] if has_visible else [])]
    hidden = [*task.test_files, f"{repo.tests_dir}/{HIDDEN_NAME}"]

    # Host checks. "reference" = buggy copy with bug.patch reversed.
    if has_visible:
        shutil.copy(tdir / "visible" / VISIBLE_NAME, buggy / repo.tests_dir / VISIBLE_NAME)
    vis_buggy = pytest(buggy, repo, visible)[0]
    for f in task.test_files:
        shutil.copy(clean / f, buggy / f)
    shutil.copy(tdir / "hidden" / HIDDEN_NAME, buggy / repo.tests_dir / HIDDEN_NAME)
    hid_buggy = pytest(buggy, repo, hidden)[0]
    ref = work / f"{task.id}-ref"
    shutil.copytree(clean, ref, symlinks=True)
    shutil.copy(tdir / "hidden" / HIDDEN_NAME, ref / repo.tests_dir / HIDDEN_NAME)
    hid_ref, hid_ref_failed, hid_ref_out = pytest(ref, repo, hidden)
    if has_visible:
        shutil.copy(tdir / "visible" / VISIBLE_NAME, ref / repo.tests_dir / VISIBLE_NAME)
    vis_ref = pytest(ref, repo, visible)[0]
    checks = {
        "hidden_fails_on_buggy": hid_buggy != 0,
        "hidden_passes_on_reference": hid_ref == 0,
        "visible_passes_on_reference": vis_ref == 0,
        "visible_fails_on_buggy_iff_reproducer": (vis_buggy != 0) == has_visible,
    }
    if not all(checks.values()):
        print(f"--- {task.id}: hidden on reference:\n{hid_ref_out}\n{sorted(hid_ref_failed)}")
    meta = {
        "id": task.id,
        "tier": "A",
        "repo": repo.name,
        "url": repo.url,
        "tag": repo.tag,
        "commit": repo.commit,
        "licence": repo.licence,
        "workdir": f"/work/{repo.name}",
        "pythonpath": repo.pythonpath,
        "tests_dir": repo.tests_dir,
        "difficulty": task.difficulty,
        "edit_sites": len(task.edits),
        "bug_files": sorted({f for f, _, _ in task.edits}),
        "visible_reproducer": has_visible,
        "removed_tests": sorted(removed),
        "calibration": task.calibration,
    }
    (tdir / "task.json").write_text(json.dumps(meta, indent=2) + "\n")
    (tdir / "visible_tests.txt").write_text("\n".join(visible) + "\n")
    (tdir / "hidden_tests.txt").write_text("\n".join(hidden) + "\n")
    return {"id": task.id, "removed": len(removed), "buggy_rc": rc, **checks}


def main(argv: list[str]) -> int:
    wanted = set(argv)
    bad = 0
    with tempfile.TemporaryDirectory(prefix="forkvm-tasks-") as tmp:
        for task in TASKS:
            if wanted and task.id not in wanted:
                continue
            r = build(task, Path(tmp))
            ok = all(v for k, v in r.items() if isinstance(v, bool))
            bad += not ok
            print(("ok  " if ok else "BAD ") + json.dumps(r))
    return 1 if bad else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
