"""Hand-computed checks for the statistics in scripts/plot.py (M6 task 2)."""

from __future__ import annotations

import importlib.util
import sys
from pathlib import Path

import pytest

_spec = importlib.util.spec_from_file_location("plot", Path(__file__).resolve().parents[1] / "plot.py")
assert _spec and _spec.loader
plot = importlib.util.module_from_spec(_spec)
sys.modules["plot"] = plot
_spec.loader.exec_module(plot)


def test_percentile_type7_hand_values() -> None:
    xs = [15.0, 20.0, 35.0, 40.0, 50.0]
    # h = (n - 1) q / 100; value = x[floor h] + frac(h) (x[ceil h] - x[floor h])
    assert plot.percentile(xs, 0) == 15.0
    assert plot.percentile(xs, 100) == 50.0
    assert plot.percentile(xs, 50) == 35.0  # h = 2
    assert plot.percentile(xs, 40) == pytest.approx(29.0)  # h = 1.6: 20 + 0.6 * 15
    assert plot.percentile(xs, 90) == pytest.approx(46.0)  # h = 3.6: 40 + 0.6 * 10
    assert plot.percentile(xs, 99) == pytest.approx(49.6)  # h = 3.96: 40 + 0.96 * 10


def test_percentile_unsorted_and_even() -> None:
    assert plot.median([4.0, 1.0, 3.0, 2.0]) == pytest.approx(2.5)
    assert plot.percentile([7.0], 99) == 7.0
    with pytest.raises(ValueError):
        plot.percentile([], 50)
    with pytest.raises(ValueError):
        plot.percentile([1.0], 101)


def test_bootstrap_constant_samples_is_exact() -> None:
    point, lo, hi = plot.bootstrap_ratio_of_medians([2.0] * 10, [3.0] * 7, resamples=200)
    assert (point, lo, hi) == (1.5, 1.5, 1.5)


def test_bootstrap_bounds_and_determinism() -> None:
    a = [10.0, 11.0, 12.0, 13.0, 14.0]
    b = [5.0, 6.0, 7.0, 8.0, 9.0]
    point, lo, hi = plot.bootstrap_ratio_of_medians(a, b, resamples=2000)
    assert point == pytest.approx(7.0 / 12.0)
    # Any resampled median lies in [min, max] of its sample, so every ratio
    # lies in [5/14, 9/10].
    assert 5.0 / 14.0 <= lo <= point <= hi <= 9.0 / 10.0
    assert plot.bootstrap_ratio_of_medians(a, b, resamples=2000) == (point, lo, hi)
    # Disjoint samples: the interval excludes 1.
    assert hi < 1.0


def test_rq3_figures(tmp_path: Path) -> None:
    pytest.importorskip("matplotlib")
    root = tmp_path / "plat" / "rq3"
    root.mkdir(parents=True)
    head = "method,budget,tasks,cells,resolved_rate,resolved_ci_lo,resolved_ci_hi\n"
    rows = [f"{m},{b},2,4,0.5,0.25,0.75\n" for m in ("IR-1", "TS") for b in (50000, 100000)]
    (root / "summary.csv").write_text(head + "".join(rows))
    cells = "task,method,budget,seed,resolved\n" + "".join(
        f"{t},{m},{b},{s},{(s + len(t)) % 2}\n"
        for t in ("a", "bb")
        for m in ("IR-1", "TS")
        for b in (50000, 100000)
        for s in (0, 1, 2)
    )
    (root / "cells.csv").write_text(cells)
    assert plot.main(["rq3", str(root)]) == 0
    for name in ("rq3-resolved-vs-budget.png", "rq3-per-task-heatmap.png"):
        assert (root / name).stat().st_size > 1000


def test_rq3a_figures_render(tmp_path: Path) -> None:
    pytest.importorskip("matplotlib")
    import json

    lat, costs = [], []
    for t in ("D1", "L1"):
        for p in (1, 5):
            for m in plot.RQ3A_MECHS:
                for run in ("1", "2") if m in ("c", "b", "a3") else ("1",):
                    ci = (90.0, 120.0) if m in ("c", "b", "a3") else (None, None)
                    lat.append({"trace": t, "point": p, "mechanism": m, "run": run, "median_ms": 100.0 + p,
                                "ci_lo": ci[0], "ci_hi": ci[1]})  # fmt: skip
                costs.append(
                    {"trace": t, "point": p, "mechanism": m, "pss_kib": 1024.0, "pss_after_kib": 2048.0}
                )
    root = tmp_path / "rq3a"
    root.mkdir()
    (root / "rq3a_report.json").write_text(json.dumps({"latency": lat, "costs": costs}))
    assert plot.main(["rq3a", str(root)]) == 0
    assert (root / "rq3a-latency-vs-step.png").stat().st_size > 0
    assert (root / "rq3a-memory-per-child.png").stat().st_size > 0
