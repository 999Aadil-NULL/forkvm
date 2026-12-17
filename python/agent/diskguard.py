"""Free-space guard for the experiment runners (HANDOFF "Disk churn").

A cell (RQ3) or task run (calibration) is not started when the ForkVM data
filesystem or the Windows drive holding the WSL disk has less than
``FORKVM_MIN_FREE_GB`` (default 10, decimal GB) free. The WSL ext4 disk and
the sparse btrfs loop file inside it both grow on the Windows drive that
holds the distro's VHD, so that drive running full stalls or corrupts long
runs; the data fs running full fails checkpoints.

Checked paths: ``$FORKVM_DATA`` (default ``~/forkvm-data``) and
``$FORKVM_WIN_DRIVE`` (default ``/mnt/d``: the Ubuntu-24.04 VHD was moved
to D: on 2026-12-17). A path that does not exist is skipped (bare metal has
no ``/mnt/d``).
"""

from __future__ import annotations

import os
import shutil
from collections.abc import Callable
from pathlib import Path
from typing import Any

DEFAULT_MIN_FREE_GB = 10.0


def min_free_bytes() -> int:
    return int(float(os.environ.get("FORKVM_MIN_FREE_GB", DEFAULT_MIN_FREE_GB)) * 1e9)


def guarded_paths() -> list[Path]:
    data = Path(os.environ.get("FORKVM_DATA", str(Path.home() / "forkvm-data")))
    win = Path(os.environ.get("FORKVM_WIN_DRIVE", "/mnt/d"))
    return [data, win]


def low_space(
    paths: list[Path] | None = None,
    min_bytes: int | None = None,
    usage: Callable[[Path], Any] = shutil.disk_usage,
) -> str | None:
    """``None`` if every existing path has at least ``min_bytes`` free, else
    a message naming each path below the limit."""
    limit = min_free_bytes() if min_bytes is None else min_bytes
    low = []
    for p in guarded_paths() if paths is None else paths:
        if not p.exists():
            continue
        free = usage(p).free
        if free < limit:
            low.append(f"{p}: {free / 1e9:.1f} GB free < {limit / 1e9:.0f} GB")
    if not low:
        return None
    return "low disk space, not starting the next run: " + "; ".join(low) + " (HANDOFF 'Disk churn')"
