"""RQ3 runner (SPEC §5, MILESTONES M9): IR-N vs tree search over a grid.

    scripts/agent.sh rq3 --config configs/rq3.toml [--max-cells N] [--dry-run]

The grid comes from a TOML file (``configs/rq3.toml``): platform, tasks,
methods (``IR-<N>`` or ``TS``), budgets, seeds, S_max, T_max, temperature.
Cells are run in the order seed → budget → task → method, so a partial run
already holds complete method comparisons for the first seeds.

Outputs under ``results/<platform>/rq3/``: ``raw/*.jsonl`` (one file per
cell, records as written by ``agent.rollout`` / ``agent.tree_search``),
``grid.json`` (the resolved grid), ``failures.jsonl`` (cells that raised,
with the error), then ``cells.csv`` / ``summary.csv`` / ``paired.csv`` /
``missing.txt`` / plot via ``agent.analyze``. Resumable: a cell whose
``result`` record exists in ``raw/`` is skipped. ``LLM_CACHE=1`` is refused.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import time
import tomllib
import traceback
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import asdict, dataclass, field, replace
from pathlib import Path
from typing import Any

from . import diskguard, memguard
from . import grade as G
from . import llm as L
from . import rollout as R
from . import tasks as T
from . import tree_search as TS

REPO_ROOT = R.REPO_ROOT


@dataclass(frozen=True)
class Grid:
    platform: str
    tasks: list[str]
    methods: list[str]
    budgets: list[int]
    seeds: list[int]
    steps: int = 30
    tmax_s: float = 900.0
    temperature: float = 0.7
    ts: dict[str, Any] = field(default_factory=dict)  # tree_search.Params overrides
    backend: str = "orchestrator"  # or "fake" (smoke mode, toy tasks, no VM)
    harness: str = "v1"  # ADR-015: set harness = "v2" in the config for every new grid


@dataclass(frozen=True, order=True)
class Cell:
    seed: int
    budget: int
    task: str
    method: str

    @property
    def key(self) -> tuple[str, str, int, int]:
        return (self.task, self.method, self.budget, self.seed)


def parse_method(m: str) -> int | None:
    """``IR-4`` → 4, ``TS`` → None; anything else is an error."""
    if m == "TS":
        return None
    if m.startswith("IR-") and m[3:].isdigit() and int(m[3:]) >= 1:
        return int(m[3:])
    raise ValueError(f"unknown method {m!r} (use IR-<N> or TS)")


def load_grid(path: Path, task_ids: Callable[[], list[str]] = T.all_ids) -> Grid:
    d = tomllib.loads(path.read_text())
    tasks = d.get("tasks", "all")
    g = Grid(
        platform=str(d["platform"]),
        tasks=task_ids() if tasks == "all" else [str(t) for t in tasks],
        methods=[str(m) for m in d["methods"]],
        budgets=[int(b) for b in d["budgets"]],
        seeds=[int(s) for s in d["seeds"]],
        steps=int(d.get("steps", 30)),
        tmax_s=float(d.get("tmax_s", 900.0)),
        temperature=float(d.get("temperature", 0.7)),
        ts=dict(d.get("ts", {})),
        backend=str(d.get("backend", "orchestrator")),
        harness=str(d.get("harness", "v1")),
    )
    if g.harness not in ("v1", "v2"):
        raise ValueError(f"unknown harness {g.harness!r} (v1 or v2)")
    for m in g.methods:
        parse_method(m)
    TS.Params(**g.ts)  # unknown keys fail here, before anything runs
    return g


def cells(g: Grid) -> list[Cell]:
    return [Cell(s, b, t, m) for s in g.seeds for b in g.budgets for t in g.tasks for m in g.methods]


def out_root(g: Grid, results: Path | None = None) -> Path:
    return (results or REPO_ROOT / "results") / g.platform / "rq3"


def finished(raw: Path) -> dict[tuple[str, str, int, int], Path]:
    """Cells with a ``result`` record (first file per cell wins; see analyze)."""
    done: dict[tuple[str, str, int, int], Path] = {}
    for f in sorted(raw.glob("*.jsonl")):
        for line in f.read_text().splitlines():
            r = json.loads(line)
            if r.get("type") == "result" and not r.get("llm_cache"):
                done.setdefault((r["task"], r["method"], int(r["budget"]), int(r["seed"])), f)
    return done


@dataclass
class Backend:
    """What a cell needs besides the LLM: a client, the task, its root node, a grader."""

    client: Callable[[], Any]  # context manager factory yielding a Client
    task: Callable[[str], T.Task]
    node: Callable[[Any, T.Task], str | None] = lambda client, task: None  # None → tasks.task_node
    grade_fn: R.GradeFn = G.grade
    space_check: Callable[[], str | None] = lambda: None  # message → do not start the next cell


def orchestrator_backend(url: str) -> Backend:
    from forkvm_sdk import Client, RetryPolicy

    @contextmanager
    def client() -> Iterator[Client]:
        retry = RetryPolicy(max_attempts=30, base_delay_s=0.5, max_delay_s=5.0)
        with Client(url, timeout=600, retry_429=retry) as c:
            yield c

    return Backend(client=client, task=T.load, space_check=diskguard.low_space)


def run_cell(llm: L.LLM, backend: Backend, g: Grid, cell: Cell, raw: Path) -> dict[str, Any]:
    n = parse_method(cell.method)
    task = backend.task(cell.task)
    s = R.Settings(cell.budget, n or 1, cell.seed, g.steps, g.tmax_s, g.temperature, g.harness)
    with backend.client() as client:
        node = backend.node(client, task)
        if n is None:
            return TS.run_method(
                llm, client, task, s, raw, p=TS.Params(**g.ts), node=node, grade_fn=backend.grade_fn
            )
        return R.run_method(llm, client, task, s, raw, node=node, grade_fn=backend.grade_fn)


def run_grid(
    llm: L.LLM,
    backend: Backend,
    g: Grid,
    root: Path,
    *,
    max_cells: int | None = None,
    log: Callable[[str], None] = lambda m: print(m, flush=True),
) -> tuple[int, int, str | None]:
    """Run every unfinished cell. Returns (cells run ok, cells failed, why the
    grid stopped early or None). Before each cell ``backend.space_check`` runs;
    if it reports low disk space the grid stops (resume later)."""
    if llm.cache:
        raise SystemExit("LLM_CACHE=1: RQ3 cells must use live requests (SPEC §5)")
    raw = root / "raw"
    raw.mkdir(parents=True, exist_ok=True)
    (root / "grid.json").write_text(json.dumps(asdict(g), indent=1) + "\n")
    todo_all = cells(g)
    done = finished(raw)
    todo = [c for c in todo_all if c.key not in done]
    log(f"grid {g.platform}: {len(todo_all)} cells, {len(todo_all) - len(todo)} done, {len(todo)} to run")
    ok = bad = 0
    t_start = time.monotonic()
    for i, c in enumerate(todo[:max_cells] if max_cells else todo, 1):
        low = backend.space_check()
        if low:
            log(f"[{i}/{len(todo)}] STOPPED before {c.task} {c.method} B={c.budget} s={c.seed}: {low}")
            return ok, bad, low
        t0 = time.monotonic()
        try:
            r = run_cell(llm, backend, g, c, raw)
        except Exception as e:  # a failing cell is recorded and the grid moves on
            bad += 1
            with (root / "failures.jsonl").open("a") as f:
                rec = {
                    **asdict(c),
                    "error": f"{type(e).__name__}: {e}"[:2000],
                    "traceback": traceback.format_exc()[-3000:],
                    "wall_s": round(time.monotonic() - t0, 1),
                    "at": R.now_utc(),
                }
                f.write(json.dumps(rec) + "\n")
            log(
                f"[{i}/{len(todo)}] {c.task} {c.method} B={c.budget} s={c.seed}: "
                f"FAILED {type(e).__name__}: {e}"
            )
            continue
        ok += 1
        per_cell = (time.monotonic() - t_start) / i
        log(
            f"[{i}/{len(todo)}] {c.task} {c.method} B={c.budget} s={c.seed}: resolved={r['resolved']} "
            f"oracle_any={r['oracle_any']} tokens={r['tokens']} wall={r['wall_s']}s "
            f"(eta {per_cell * (len(todo) - i) / 3600:.1f} h)"
        )
    return ok, bad, None


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(prog="python -m agent.rq3")
    ap.add_argument("--config", type=Path, required=True)
    ap.add_argument("--results", type=Path, default=None, help="results root (default <repo>/results)")
    ap.add_argument("--max-cells", type=int, default=None, help="run at most this many unfinished cells")
    ap.add_argument("--dry-run", action="store_true", help="print the cells still to run and exit")
    ap.add_argument("--no-analyze", action="store_true")
    ap.add_argument("--url", default=os.environ.get("FORKVM_URL", "http://127.0.0.1:7878"))
    a = ap.parse_args(argv)
    from . import analyze

    if tomllib.loads(a.config.read_text()).get("backend") == "fake":
        from . import fake_env

        g = load_grid(a.config, fake_env.toy_ids)
        backend = fake_env.toy_backend()
    else:
        g = load_grid(a.config)
        backend = orchestrator_backend(a.url)
    root = out_root(g, a.results)
    if a.dry_run:
        done = finished(root / "raw") if (root / "raw").is_dir() else {}
        todo = [c for c in cells(g) if c.key not in done]
        for c in todo:
            print(f"{c.task} {c.method} B={c.budget} seed={c.seed}")
        print(f"{len(todo)} of {len(cells(g))} cells to run -> {root}")
        return 0
    llm = L.from_env(tasks=[backend.task(t) for t in g.tasks])
    llm.chat(
        [{"role": "user", "content": "ok"}], seed=0, temperature=0.0, max_tokens=1
    )  # warm-up, unrecorded
    memory_ok = memguard.for_provider(getattr(llm, "provider", ""))
    disk_ok = backend.space_check
    backend = replace(backend, space_check=lambda: disk_ok() or memory_ok())
    with memguard.Logger(root / "memory.csv"):
        ok, bad, stopped = run_grid(llm, backend, g, root, max_cells=a.max_cells)
    if not a.no_analyze:
        analyze.main([str(root)])
    print(f"cells run: {ok} ok, {bad} failed; rerun the same command to retry failures", flush=True)
    if stopped:
        print(f"grid stopped early: {stopped}", flush=True)
        return 3
    return 1 if bad else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
