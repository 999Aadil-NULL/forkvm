"""Free-space guard (HANDOFF 'Disk churn'): no disk is touched, usage is faked."""

from __future__ import annotations

from collections import namedtuple
from pathlib import Path

import pytest

from agent import diskguard as D

Usage = namedtuple("Usage", "total used free")


def fake_usage(free_gb: dict[Path, float]):  # type: ignore[no-untyped-def]
    return lambda p: Usage(0, 0, int(free_gb[p] * 1e9))


def test_low_space_names_every_path_below_the_limit(tmp_path: Path) -> None:
    data, win = tmp_path / "data", tmp_path / "c"
    data.mkdir()
    win.mkdir()
    ok = fake_usage({data: 50.0, win: 10.0})
    assert D.low_space([data, win], 10 * 10**9, ok) is None  # exactly at the limit is enough
    low = D.low_space([data, win], 10 * 10**9, fake_usage({data: 3.2, win: 9.9}))
    assert low is not None and f"{data}: 3.2 GB free" in low and f"{win}: 9.9 GB free" in low


def test_missing_paths_are_skipped(tmp_path: Path) -> None:
    data = tmp_path / "data"
    data.mkdir()
    assert D.low_space([data, tmp_path / "no-mnt-c"], 10 * 10**9, fake_usage({data: 20.0})) is None


def test_limit_and_paths_from_environment(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("FORKVM_MIN_FREE_GB", "2.5")
    monkeypatch.setenv("FORKVM_DATA", str(tmp_path / "d"))
    monkeypatch.setenv("FORKVM_WIN_DRIVE", str(tmp_path / "w"))
    assert D.min_free_bytes() == 2_500_000_000
    assert D.guarded_paths() == [tmp_path / "d", tmp_path / "w"]
