"""Summaries (and, from M6 task 10, figures) for forkvm-bench CSVs.

Usage:
    python3 scripts/plot.py results/                 # one PNG next to every CSV (needs matplotlib)
    python3 scripts/plot.py summary results/<host>/ckpt-stall.csv
    python3 scripts/plot.py rq3 results/<host>/rq3      # RQ3 figures (after agent.analyze)
    python3 scripts/plot.py rq3a results/<host>/rq3a    # RQ3a figures (after agent.rq3a_report)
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
import json
import math
import random
import sys
from collections import defaultdict
from collections.abc import Sequence
from pathlib import Path
from typing import Any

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


# ---- figures ---------------------------------------------------------------------


def _host_label(csv_path: Path) -> str:
    meta = csv_path.with_suffix(".meta.json")
    try:
        return str(json.loads(meta.read_text())["host_label"])
    except (OSError, ValueError, KeyError):
        return csv_path.parent.name


def _ok_rows(path: Path) -> list[dict[str, str]]:
    return [r for r in read_rows(path) if r.get("status", "ok") == "ok"]


def _median_by(
    rows: list[dict[str, str]], keys: tuple[str, ...], metric: str
) -> dict[tuple[str, ...], float]:
    groups: dict[tuple[str, ...], list[float]] = defaultdict(list)
    for r in rows:
        if r.get(metric, "") != "":
            groups[tuple(r[k] for k in keys)].append(float(r[metric]))
    return {k: median(v) for k, v in groups.items()}


def _fig_ckpt_stall(ax: Any, rows: list[dict[str, str]]) -> None:
    med = _median_by(rows, ("variant", "parent_backend", "dirty_mib"), "parent_stall_ms")
    series: dict[tuple[str, str], list[tuple[int, float]]] = defaultdict(list)
    for (v, b, d), m in med.items():
        series[(v, b)].append((int(d), m))
    for (v, b), pts in sorted(series.items()):
        pts.sort()
        ax.plot([p[0] for p in pts], [p[1] for p in pts], marker="o", label=f"{v} / {b} parent")
    ax.set_xlabel("dirty memory before checkpoint (MiB)")
    ax.set_ylabel("parent stall, median (ms)")


def _fig_rq1_latency(ax: Any, rows: list[dict[str, str]]) -> None:
    med = _median_by(rows, ("scheme", "mem_mib", "dirty_mib", "fanout"), "fork_ms")
    series: dict[tuple[str, str, str], list[tuple[int, float]]] = defaultdict(list)
    for (s, m, d, n), v in med.items():
        series[(s, m, d)].append((int(n), v))
    for (s, m, d), pts in sorted(series.items()):
        pts.sort()
        ax.plot([p[0] for p in pts], [p[1] for p in pts], marker="o", label=f"{s}, {m} MiB, dirty {d}")
    ax.set_xscale("log", base=2)
    ax.set_xlabel("fan-out n")
    ax.set_ylabel("fork latency to all children ready, median (ms)")


def _fig_rq1_memory(ax: Any, rows: list[dict[str, str]]) -> None:
    med = _median_by(rows, ("scheme", "workload"), "pss_kib")
    labels = [f"{s}\n{w}" for s, w in sorted(med)]
    ax.bar(labels, [med[k] / 1024 for k in sorted(med)])
    ax.set_ylabel("PSS per clone, median (MiB)")


def _fig_rq1_density(ax: Any, rows: list[dict[str, str]]) -> None:
    med = _median_by(rows, ("scheme", "budget_mib"), "clones")
    labels = [f"{s}\nbudget {b} MiB" for s, b in sorted(med)]
    ax.bar(labels, [med[k] for k in sorted(med)])
    ax.set_ylabel("clones that fit, median")


def _fig_rq2_depth(ax: Any, rows: list[dict[str, str]]) -> None:
    med = _median_by(rows, ("scheme", "depth"), "fork_ms")
    series: dict[str, list[tuple[int, float]]] = defaultdict(list)
    for (s, d), v in med.items():
        series[s].append((int(d), v))
    for s, pts in sorted(series.items()):
        pts.sort()
        ax.plot([p[0] for p in pts], [p[1] for p in pts], marker=".", label=s)
    ax.set_xlabel("chain depth d")
    ax.set_ylabel("fork latency (checkpoint + spawn), median (ms)")


def _fig_baselines(ax: Any, rows: list[dict[str, str]]) -> None:
    all_rows = read_rows_all(rows)
    med = _median_by(all_rows["ok"], ("baseline",), "latency_ms")
    names = sorted({r["baseline"] for r in all_rows["any"]})
    vals = [med.get((b,), 0.0) for b in names]
    bars = ax.bar(names, vals)
    for b, bar in zip(names, bars, strict=True):
        if (b,) not in med:
            ax.annotate(
                "not runnable", (bar.get_x() + bar.get_width() / 2, 1), ha="center", va="bottom", rotation=90
            )
    ax.set_yscale("log")
    ax.set_ylabel("time to first command, median (ms)")
    ax.tick_params(axis="x", rotation=20)


def read_rows_all(rows: list[dict[str, str]]) -> dict[str, list[dict[str, str]]]:
    return {"any": rows, "ok": [r for r in rows if r.get("status") == "ok"]}


FIGURES: dict[str, tuple[Any, str]] = {
    "ckpt-stall": (_fig_ckpt_stall, "Diff checkpoint parent stall"),
    "rq1-latency": (_fig_rq1_latency, "RQ1 fork latency"),
    "rq1-memory": (_fig_rq1_memory, "RQ1 per-clone memory"),
    "rq1-density": (_fig_rq1_density, "RQ1 clone density"),
    "rq2-depth": (_fig_rq2_depth, "RQ2 fork latency vs depth"),
    "baselines": (_fig_baselines, "RQ1 baselines"),
}


def render(path: Path) -> Path | None:
    """One PNG next to `path`; None for an unknown CSV kind or no data."""
    import matplotlib

    matplotlib.use("Agg")
    import matplotlib.pyplot as plt

    kind = next((k for k in FIGURES if path.name.startswith(k + "-")), None)
    if kind is None:
        return None
    fn, title = FIGURES[kind]
    rows = read_rows(path) if kind == "baselines" else _ok_rows(path)
    if not rows:
        return None
    fig, ax = plt.subplots(figsize=(8, 5))
    fn(ax, rows)
    ax.set_title(f"{title} [{_host_label(path)}]")
    ax.grid(True, alpha=0.3)
    if ax.get_legend_handles_labels()[0]:
        ax.legend(fontsize=7)
    fig.tight_layout()
    out = path.with_suffix(".png")
    fig.savefig(out, dpi=120)
    plt.close(fig)
    return out


def cmd_render(root: Path) -> int:
    csvs = sorted(root.rglob("*.csv")) if root.is_dir() else [root]
    made = 0
    for c in csvs:
        out = render(c)
        print(f"{c} -> {out if out else 'skipped (unknown kind or no rows)'}")
        made += out is not None
    print(f"{made} PNG(s) from {len(csvs)} CSV(s)")
    return 0 if made == len(csvs) else 1


RQ3_METHODS = ("IR-1", "IR-4", "IR-8", "TS")


def rq3_method_order(m: str) -> tuple[int, int]:
    return (1, 0) if m == "TS" else (0, int(m.split("-")[1]))


def cmd_rq3(root: Path) -> int:
    """Two pilot RQ3 figures from analyze's summary.csv and cells.csv in `root`:
    resolved rate vs budget per method (95 % bootstrap CI over tasks), and a
    task x (budget, method) heatmap of resolved seeds (k of 3)."""
    import matplotlib

    matplotlib.use("Agg")
    import matplotlib.pyplot as plt

    label = f"pilot, 10 Tier A tasks, 3 seeds [{root.parent.name}]"
    summary = read_rows(root / "summary.csv")
    methods = sorted({r["method"] for r in summary}, key=rq3_method_order)
    fig, ax = plt.subplots(figsize=(7, 4.5))
    for i, m in enumerate(methods):
        rows = sorted((r for r in summary if r["method"] == m), key=lambda r: int(r["budget"]))
        dodge = 1 + 0.04 * (i - (len(methods) - 1) / 2)  # multiplicative: the x axis is log
        x = [int(r["budget"]) * dodge for r in rows]
        y = [float(r["resolved_rate"]) for r in rows]
        err = [
            [y_ - float(r["resolved_ci_lo"]) for y_, r in zip(y, rows, strict=True)],
            [float(r["resolved_ci_hi"]) - y_ for y_, r in zip(y, rows, strict=True)],
        ]
        ax.errorbar(x, y, yerr=err, marker="o", capsize=3, label=m)
    budgets = sorted({int(r["budget"]) for r in summary})
    ax.set_xscale("log")
    ax.set_xticks(budgets, [f"{b // 1000}k" for b in budgets])
    ax.minorticks_off()
    ax.set_ylim(-0.05, 1.05)
    ax.set_xlabel("token budget B per task")
    ax.set_ylabel("resolved rate, selected patch (95 % bootstrap CI over tasks)")
    ax.set_title(f"RQ3 resolved rate vs budget\n{label}", fontsize=10)
    ax.grid(True, alpha=0.3)
    ax.legend()
    fig.tight_layout()
    out1 = root / "rq3-resolved-vs-budget.png"
    fig.savefig(out1, dpi=130)
    plt.close(fig)

    cells = read_rows(root / "cells.csv")
    tasks = sorted({r["task"] for r in cells})
    cols = [(b, m) for b in budgets for m in methods]
    k = {(t, b, m): 0 for t in tasks for b, m in cols}
    for r in cells:
        k[(r["task"], int(r["budget"]), r["method"])] += int(r["resolved"])
    grid = [[k[(t, b, m)] for b, m in cols] for t in tasks]
    fig, ax = plt.subplots(figsize=(1.0 + 0.55 * len(cols), 0.9 + 0.42 * len(tasks)))
    im = ax.imshow(grid, cmap="Blues", vmin=0, vmax=3, aspect="auto")
    for i, row in enumerate(grid):
        for j, v in enumerate(row):
            ax.text(j, i, str(v), ha="center", va="center", color="white" if v >= 2 else "black", fontsize=8)
    ax.set_xticks(range(len(cols)), [f"{m}\n{b // 1000}k" for b, m in cols], fontsize=7)
    ax.set_yticks(range(len(tasks)), tasks, fontsize=8)
    for j in range(len(methods), len(cols), len(methods)):
        ax.axvline(j - 0.5, color="black", lw=1)
    fig.colorbar(im, ax=ax, ticks=[0, 1, 2, 3], label="seeds resolved (of 3)")
    ax.set_title(f"RQ3 per task: resolved seeds\n{label}", fontsize=10)
    fig.tight_layout()
    out2 = root / "rq3-per-task-heatmap.png"
    fig.savefig(out2, dpi=130)
    plt.close(fig)
    print(f"{out1}\n{out2}")
    return 0


RQ3A_MECHS = ("c", "b", "a3", "a2", "a")
RQ3A_LABELS = {
    "c": "(c) ForkVM fork",
    "b": "(b) shared Full snapshot",
    "a3": "(a3) base node + file copy",
    "a2": "(a2) base node + replay",
    "a": "(a) cold boot + replay",
}


def cmd_rq3a(root: Path) -> int:
    """Two RQ3a figures from agent.rq3a_report's rq3a_report.json in `root`
    (invalid points already left out): branch latency vs step per trace for
    the five mechanisms (log y; median per run, 95 % bootstrap CI where the
    report has one), and PSS per child at ready and after the next step
    (median over branch points, whiskers = min..max over points)."""
    import matplotlib

    matplotlib.use("Agg")
    import matplotlib.pyplot as plt

    data = json.loads((root / "rq3a_report.json").read_text())
    label = f"[{root.parent.name}; 4 children per branch]"
    lat = data["latency"]
    traces = sorted({r["trace"] for r in lat}, key=lambda t: (t[0] != "D", t))
    fig, axes = plt.subplots(1, len(traces), figsize=(3.1 * len(traces), 3.9), sharey=True)
    for ax, t in zip(axes, traces, strict=True):
        for i, m in enumerate(RQ3A_MECHS):
            for run, ls in (("1", "-"), ("2", "--")):
                rows = sorted(
                    (r for r in lat if r["trace"] == t and r["mechanism"] == m and r["run"] == run),
                    key=lambda r: r["point"],
                )
                if not rows:
                    continue
                x = [r["point"] for r in rows]
                y = [r["median_ms"] for r in rows]
                lo = [
                    y_ - (r["ci_lo"] if r["ci_lo"] is not None else y_) for y_, r in zip(y, rows, strict=True)
                ]
                hi = [
                    (r["ci_hi"] if r["ci_hi"] is not None else y_) - y_ for y_, r in zip(y, rows, strict=True)
                ]
                ax.errorbar(
                    x,
                    y,
                    yerr=[lo, hi],
                    marker="o",
                    ms=3,
                    capsize=2,
                    ls=ls,
                    color=f"C{i}",
                    label=RQ3A_LABELS[m] if t == traces[0] and run == "1" else None,
                )
        ax.set_yscale("log")
        ax.set_ylim(bottom=100)
        ax.set_title(t, fontsize=10)
        ax.set_xlabel("branch step")
        ax.grid(True, which="both", alpha=0.3)
    axes[0].set_ylabel("branch latency, ms (log; median, 95 % CI)")
    fig.legend(loc="lower center", ncol=5, fontsize=8, frameon=False)
    fig.suptitle(f"RQ3a branch latency vs step (solid run 1, dashed run 2) {label}", fontsize=10)
    fig.tight_layout(rect=(0, 0.08, 1, 1))
    out1 = root / "rq3a-latency-vs-step.png"
    fig.savefig(out1, dpi=130)
    plt.close(fig)

    costs = data["costs"]
    fig, ax = plt.subplots(figsize=(9, 4.4))
    w = 0.38
    for j, (col, name) in enumerate((("pss_kib", "ready"), ("pss_after_kib", "after the next step"))):
        meds, los, his = [], [], []
        for m in RQ3A_MECHS:
            v = [r[col] / 1024 for r in costs if r["mechanism"] == m and r[col] is not None]
            mv = median(v)
            meds.append(mv)
            los.append(mv - min(v))
            his.append(max(v) - mv)
        xs = [k + (j - 0.5) * w for k in range(len(RQ3A_MECHS))]
        ax.bar(xs, meds, w, yerr=[los, his], capsize=3, label=f"PSS {name}", color=f"C{j}", alpha=0.85)
    ax.set_xticks(
        range(len(RQ3A_MECHS)), [RQ3A_LABELS[m].replace(" ", "\n", 1) for m in RQ3A_MECHS], fontsize=8
    )
    ax.set_ylabel("PSS per child, MiB (median over branch points, min..max)")
    ax.set_title(f"RQ3a memory per child before and after the next step {label}", fontsize=10)
    ax.grid(True, axis="y", alpha=0.3)
    ax.legend()
    fig.tight_layout()
    out2 = root / "rq3a-memory-per-child.png"
    fig.savefig(out2, dpi=130)
    plt.close(fig)
    print(f"{out1}\n{out2}")
    return 0


def main(argv: list[str]) -> int:
    if argv and argv[0] == "rq3":
        if len(argv) != 2:
            print("usage: python3 scripts/plot.py rq3 results/<platform>/rq3", file=sys.stderr)
            return 2
        return cmd_rq3(Path(argv[1]))
    if argv and argv[0] == "rq3a":
        if len(argv) != 2:
            print("usage: python3 scripts/plot.py rq3a results/<platform>/rq3a", file=sys.stderr)
            return 2
        return cmd_rq3a(Path(argv[1]))
    if argv and argv[0] not in ("summary", "compare", "-h", "--help"):
        return cmd_render(Path(argv[0]))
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
