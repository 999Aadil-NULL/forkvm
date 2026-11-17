"""Summaries (and, from M6 task 10, figures) for forkvm-bench CSVs.

Usage:
    python3 scripts/plot.py summary results/<host>/ckpt-stall.csv
    python3 scripts/plot.py compare results/<host>/ckpt-stall.csv \
        --metric parent_stall_ms --a ingest-in-pause --b resume-first

Method (ARCHITECTURE §10): rows are raw repetitions; warm-up rows
(``warmup == 1``) are never used; percentiles use linear interpolation
between order statistics (numpy's default, "type 7"); two variants are
compared by the ratio of their medians with a 95 % percentile-bootstrap
interval (10 000 resamples, fixed seed). Stdlib only.
"""

from __future__ import annotations

import argparse
import csv
import math
import random
import sys
from collections import defaultdict
from collections.abc import Sequence
from pathlib import Path

BOOTSTRAP_RESAMPLES = 10_000
BOOTSTRAP_SEED = 20261117


def percentile(values: Sequence[float], q: float) -> float:
    """q in [0, 100]; linear interpolation between closest ranks (type 7)."""
    if not values:
        raise ValueError("percentile of an empty sample")
    if not 0.0 <= q <= 100.0:
        raise ValueError(f"q must be in [0, 100], got {q}")
    xs = sorted(values)
    h = (len(xs) - 1) * q / 100.0
    lo = math.floor(h)
    hi = math.ceil(h)
    return xs[lo] + (h - lo) * (xs[hi] - xs[lo])


def median(values: Sequence[float]) -> float:
    return percentile(values, 50.0)


def bootstrap_ratio_of_medians(
    a: Sequence[float],
    b: Sequence[float],
    resamples: int = BOOTSTRAP_RESAMPLES,
    seed: int = BOOTSTRAP_SEED,
    level: float = 0.95,
) -> tuple[float, float, float]:
    """(median(b)/median(a), lower, upper): percentile bootstrap, resampling
    a and b independently with replacement."""
    if not a or not b:
        raise ValueError("bootstrap needs two non-empty samples")
    rng = random.Random(seed)
    point = median(b) / median(a)
    ratios = []
    for _ in range(resamples):
        ra = [a[rng.randrange(len(a))] for _ in a]
        rb = [b[rng.randrange(len(b))] for _ in b]
        ratios.append(median(rb) / median(ra))
    alpha = (1.0 - level) / 2.0
    return point, percentile(ratios, 100 * alpha), percentile(ratios, 100 * (1 - alpha))


def read_rows(path: Path) -> list[dict[str, str]]:
    with path.open(newline="") as f:
        return [r for r in csv.DictReader(f) if r.get("warmup", "0") != "1"]


CELL_KEYS = ("variant", "parent_backend", "dirty_mib")
SUMMARY_METRICS = (
    "parent_stall_ms",
    "checkpoint_total_ms",
    "pause_ms",
    "snapshot_write_ms",
    "disk_reflink_ms",
    "scan_ms",
    "index_write_ms",
    "scan_verify_ms",
    "table_build_ms",
    "layer_ingest_ms",
    "resume_ms",
    "parent_post_fork_ms",
)


def cells(rows: list[dict[str, str]]) -> dict[tuple[str, ...], list[dict[str, str]]]:
    out: dict[tuple[str, ...], list[dict[str, str]]] = defaultdict(list)
    for r in rows:
        out[tuple(r[k] for k in CELL_KEYS)].append(r)
    return out


def cmd_summary(path: Path) -> None:
    rows = read_rows(path)
    print("cell (" + ", ".join(CELL_KEYS) + ")\tmetric\tn\tp50\tp90\tp99\tmax")
    for cell, rs in sorted(cells(rows).items()):
        for m in SUMMARY_METRICS:
            if m not in rs[0]:
                continue
            v = [float(r[m]) for r in rs]
            print(
                f"{'/'.join(cell)}\t{m}\t{len(v)}\t{percentile(v, 50):.2f}\t"
                f"{percentile(v, 90):.2f}\t{percentile(v, 99):.2f}\t{max(v):.2f}"
            )


def cmd_compare(path: Path, metric: str, va: str, vb: str) -> None:
    rows = read_rows(path)
    by = cells(rows)
    print(f"ratio of medians {metric}: {vb} / {va}, 95 % bootstrap interval")
    for (variant, backend, dirty), rs in sorted(by.items()):
        if variant != va:
            continue
        other = by.get((vb, backend, dirty))
        if not other:
            continue
        a = [float(r[metric]) for r in rs]
        b = [float(r[metric]) for r in other]
        point, lo, hi = bootstrap_ratio_of_medians(a, b)
        verdict = "differs" if hi < 1.0 or lo > 1.0 else "no measurable difference"
        print(
            f"{backend}/{dirty} MiB\tn={len(a)},{len(b)}\tmedian {median(a):.2f} -> {median(b):.2f}\t"
            f"ratio {point:.3f} [{lo:.3f}, {hi:.3f}]\t{verdict}"
        )


def main(argv: list[str]) -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("summary")
    s.add_argument("csv", type=Path)
    c = sub.add_parser("compare")
    c.add_argument("csv", type=Path)
    c.add_argument("--metric", required=True)
    c.add_argument("--a", required=True, help="baseline variant")
    c.add_argument("--b", required=True, help="variant divided by the baseline")
    args = p.parse_args(argv)
    if args.cmd == "summary":
        cmd_summary(args.csv)
    else:
        cmd_compare(args.csv, args.metric, args.a, args.b)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
