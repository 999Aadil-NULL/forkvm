"""M9 tooling without VMs: grid runner (resumable, failures recorded) and
analysis (tables, paired stats, missing cells, plot) on fake cells."""

from __future__ import annotations

import csv
import json
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path

import pytest

from agent import analyze as A
from agent import rq3 as Q
from agent import tasks as T
from agent.tests.test_tree_search import ToyLLM, fake, fake_grade, toy_task


def grid_file(tmp_path: Path, **over: object) -> Path:
    body = {
        "platform": "unit",
        "tasks": ["toy"],
        "methods": ["IR-1", "IR-2", "TS"],
        "budgets": [8000, 20000],
        "seeds": [0, 1],
        "steps": 6,
        **over,
    }

    def toml(v: object) -> str:
        if isinstance(v, dict):
            return "{" + ", ".join(f"{k} = {json.dumps(x)}" for k, x in v.items()) + "}"
        return json.dumps(v)

    lines = [f"{k} = {toml(v)}" for k, v in body.items()]
    p = tmp_path / "grid.toml"
    p.write_text("\n".join(lines) + "\n")
    return p


REAL_RUN_CELL = Q.run_cell


def toy_backend() -> Q.Backend:
    @contextmanager
    def client() -> Iterator[object]:
        yield fake()

    def task(tid: str) -> T.Task:
        return toy_task()

    def node(client: object, task: T.Task) -> str:
        return "task-node"

    return Q.Backend(client=client, task=task, node=node, grade_fn=fake_grade)  # type: ignore[arg-type]


def test_grid_parsing_and_order(tmp_path: Path) -> None:
    g = Q.load_grid(grid_file(tmp_path, tasks=["b", "a"]))
    cs = Q.cells(g)
    assert len(cs) == 2 * 2 * 2 * 3 and cs[0] == Q.Cell(0, 8000, "b", "IR-1")
    assert [c.seed for c in cs[:12]] == [0] * 12  # seed-major: all of seed 0 first
    assert Q.parse_method("IR-8") == 8 and Q.parse_method("TS") is None
    with pytest.raises(ValueError):
        Q.parse_method("IR-0")
    with pytest.raises(TypeError):
        Q.load_grid(grid_file(tmp_path, ts={"widen": 3}))  # unknown TS parameter


def test_runner_resumes_records_failures_and_analysis_reproduces(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    g = Q.load_grid(grid_file(tmp_path))
    root, b = tmp_path / "out", toy_backend()

    def flaky(llm, backend, g, cell, raw):  # type: ignore[no-untyped-def]
        if cell.method == "IR-2":
            raise RuntimeError("LLM HTTP 500: runner connection reset")
        return REAL_RUN_CELL(llm, backend, g, cell, raw)

    monkeypatch.setattr(Q, "run_cell", flaky)
    assert Q.run_grid(ToyLLM(), b, g, root, log=lambda m: None) == (8, 4, None)  # type: ignore[arg-type]
    assert len((root / "failures.jsonl").read_text().splitlines()) == 4
    assert len(A.build(root)["missing"]) == 4  # failed cells are listed with their error

    # Resume: finished cells are skipped; only the four failed IR-2 cells run again.
    calls: list[str] = []

    def recording(llm, backend, g, cell, raw):  # type: ignore[no-untyped-def]
        calls.append(cell.method)
        return REAL_RUN_CELL(llm, backend, g, cell, raw)

    monkeypatch.setattr(Q, "run_cell", recording)
    assert Q.run_grid(ToyLLM(), b, g, root, log=lambda m: None) == (4, 0, None)  # type: ignore[arg-type]
    assert calls == ["IR-2"] * 4

    r = A.build(root)  # every table comes from raw JSONL alone
    assert r["cells"] == 12 and r["missing"] == []
    rows = list(csv.DictReader((root / "cells.csv").open()))
    assert len(rows) == 12 and {x["method"] for x in rows} == {"IR-1", "IR-2", "TS"}
    summary = {(x["method"], x["budget"]): x for x in r["summary"]}
    assert summary[("TS", 20000)]["resolved_rate"] == 1.0  # TS finds the toy fix for both seeds
    # IR-1's first request seed: 0 for seed 0 (wrong edit), 100000 for seed 1 (100000 % 3 = 1: the fix).
    assert summary[("IR-1", 20000)]["resolved_rate"] == 0.5
    assert {x["comparison"] for x in r["paired"]} == {"TS - IR-1", "TS - IR-2"}
    assert (root / "rq3-resolved.png").stat().st_size > 0


def write_result(raw: Path, name: str, **r: object) -> None:
    raw.mkdir(parents=True, exist_ok=True)
    rec = {
        "type": "result",
        "run_id": name,
        "oracle_any": r.get("resolved"),
        "tokens": 1,
        "steps": 1,
        "wall_s": 1.0,
        **r,
    }
    with (raw / f"{name}.jsonl").open("a") as f:
        f.write(json.dumps(rec) + "\n")


def test_analysis_first_run_wins_rejects_cache_and_lists_missing(tmp_path: Path) -> None:
    raw = tmp_path / "raw"
    base = {"task": "a", "method": "TS", "budget": 10, "seed": 0}
    write_result(raw, "1-first", **base, resolved=False)
    write_result(raw, "2-second", **base, resolved=True)  # a rerun must not replace the first result
    write_result(raw, "3-cached", **{**base, "method": "IR-1"}, resolved=True, llm_cache=True)
    (tmp_path / "grid.json").write_text(
        json.dumps({"seeds": [0], "budgets": [10], "tasks": ["a", "b"], "methods": ["IR-1", "TS"]})
    )
    (tmp_path / "failures.jsonl").write_text(
        json.dumps({"task": "b", "method": "TS", "budget": 10, "seed": 0, "error": "boom"}) + "\n"
    )
    cells, dups, rejected = A.load(tmp_path)
    assert cells[("a", "TS", 10, 0)]["resolved"] == 0 and len(dups) == 1
    miss = A.missing(tmp_path, cells, rejected)
    assert len(miss) == 3
    assert any("llm_cache" in m for m in miss) and any("failed: boom" in m for m in miss)
    assert any(m.startswith("b\tIR-1") and m.endswith("not run") for m in miss)


def test_sign_test_and_bootstrap() -> None:
    assert A.sign_test_p(0, 0) == 1.0
    assert A.sign_test_p(5, 0) == pytest.approx(2 / 32)
    assert A.sign_test_p(3, 3) == 1.0
    import numpy as np

    lo, hi = A.bootstrap_ci([1.0, 1.0, 1.0], np.random.default_rng(0))
    assert lo == hi == 1.0
    lo, hi = A.bootstrap_ci([0.0, 1.0], np.random.default_rng(0))
    assert 0.0 <= lo < 0.5 < hi <= 1.0


def test_grid_stops_before_a_cell_when_disk_space_is_low(tmp_path: Path) -> None:
    """HANDOFF 'Disk churn': the space check runs before every cell; low space
    stops the grid without starting the cell, and a later run resumes."""
    g = Q.load_grid(grid_file(tmp_path))
    root, b = tmp_path / "out", toy_backend()
    free = iter([None, None, "low disk space: /mnt/c: 9.0 GB free < 10 GB"])
    b.space_check = lambda: next(free)
    ok, bad, stopped = Q.run_grid(ToyLLM(), b, g, root, log=lambda m: None)  # type: ignore[arg-type]
    assert (ok, bad) == (2, 0) and stopped is not None and "/mnt/c" in stopped
    assert len(Q.finished(root / "raw")) == 2  # the third cell never started
    b.space_check = lambda: None
    assert Q.run_grid(ToyLLM(), b, g, root, log=lambda m: None) == (10, 0, None)  # type: ignore[arg-type]
