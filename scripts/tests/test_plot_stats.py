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
