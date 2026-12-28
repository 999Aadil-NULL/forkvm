"""RQ3a analysis (ADR-019, planned before any full-run data): cost and fidelity
of branching replayed RQ3 states 4 ways with five mechanisms.

    python -m agent.rq3a_report OUT_DIR RUN1.csv [RUN2.csv ...]

Statistics (ADR-019 "Repetitions and statistics"), warm-up rows excluded,
planted rows only in the planted-fault table:

- (b), (c), (a3): per (trace, point, mechanism, run) the median branch latency
  with a 95 % percentile-bootstrap CI over repetitions (10 000 resamples);
  (c) vs (b) and (c) vs (a3) as the ratio of medians with a bootstrap CI
  (repetitions of each mechanism resampled independently); "different" only
  if the CI excludes 1 in every run;
- (a2): median and range (min–max), no CI; (c) / (a2) ratio of medians, descriptive;
- (a): median and range, descriptive;
- bytes, child disk writes, PSS, MemAvailable drop: medians per cell;
- fidelity: matching children per check and mechanism, and every distinct
  mismatch (from ``*.mismatches.jsonl``) counted.

Latency is one value per repetition (the branch call until all 4 children
answer), so it is taken from child 0's row.
"""

from __future__ import annotations

import csv
import json
import sys
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any

import numpy as np

BOOT_SEED = 20261227
N_BOOT = 10_000
FORKS = ("b", "c", "a3")
ORDER = ("c", "b", "a3", "a2", "a")
CHECKS = (
    "work_eq",
    "ignored_eq",
    "status_eq",
    "index_eq",
    "tmp_eq",
    "sentinel_alive",
    "sentinel_pid_eq",
    "sentinel_counter_eq",
    "sentinel_buf_eq",
    "procs_eq",
    "next_obs_eq",
    "next_files_eq",
)
IDENTITY = ("boot_id_eq", "rng_eq")
Cell = tuple[str, int, str]  # trace, point, mechanism


Invalid = set[tuple[str, str, int]]  # csv file name, trace, point


def load_invalid(path: Path | None) -> tuple[Invalid, list[dict[str, Any]]]:
    """Points declared invalid after the fact (e.g. interrupted by host sleep).

    Raw rows are never deleted; the report leaves these (file, trace, point)
    cells out and lists them. Format: JSON list of {csv, trace, point, reason}.
    """
    if path is None:
        return set(), []
    entries = json.loads(path.read_text())
    return {(e["csv"], e["trace"], int(e["point"])) for e in entries}, entries


def is_invalid(inv: Invalid, file: str, trace: str, point: int | str) -> bool:
    return (file, trace, int(point)) in inv


def load(paths: list[Path], inv: Invalid | None = None) -> list[dict[str, str]]:
    rows: list[dict[str, str]] = []
    for p in paths:
        with p.open() as f:
            rows += [
                r for r in csv.DictReader(f) if not is_invalid(inv or set(), p.name, r["trace"], r["point"])
            ]  # noqa: E501
    return rows


def measured(rows: list[dict[str, str]]) -> list[dict[str, str]]:
    return [r for r in rows if r["status"] == "ok" and r["warmup"] == "0" and r["planted"] == "0"]


def median_ci(x: np.ndarray, rng: np.random.Generator) -> tuple[float, float, float]:
    m = float(np.median(x))
    if len(x) < 2:
        return m, m, m
    idx = rng.integers(0, len(x), size=(N_BOOT, len(x)))
    meds = np.median(x[idx], axis=1)
    return m, float(np.percentile(meds, 2.5)), float(np.percentile(meds, 97.5))


def ratio_ci(a: np.ndarray, b: np.ndarray, rng: np.random.Generator) -> tuple[float, float, float]:
    """median(a) / median(b) with a percentile-bootstrap CI (independent resampling)."""
    r = float(np.median(a) / np.median(b))
    if len(a) < 2 or len(b) < 2:
        return r, r, r
    ia = rng.integers(0, len(a), size=(N_BOOT, len(a)))
    ib = rng.integers(0, len(b), size=(N_BOOT, len(b)))
    rs = np.median(a[ia], axis=1) / np.median(b[ib], axis=1)
    return r, float(np.percentile(rs, 2.5)), float(np.percentile(rs, 97.5))


def per_rep(rows: list[dict[str, str]], col: str) -> dict[tuple[str, int, str, str], np.ndarray]:
    """One value per repetition (child 0), by (trace, point, mechanism, run)."""
    out: dict[tuple[str, int, str, str], list[float]] = defaultdict(list)
    for r in rows:
        if r["child"] == "0" and r[col] != "":
            out[(r["trace"], int(r["point"]), r["mechanism"], r["run"])].append(float(r[col]))
    return {k: np.array(v) for k, v in out.items()}


def per_child(rows: list[dict[str, str]], col: str) -> dict[Cell, np.ndarray]:
    out: dict[Cell, list[float]] = defaultdict(list)
    for r in rows:
        if r.get(col, "") != "":
            out[(r["trace"], int(r["point"]), r["mechanism"])].append(float(r[col]))
    return {k: np.array(v) for k, v in out.items()}


def cells(rows: list[dict[str, str]]) -> list[tuple[str, int]]:
    return sorted({(r["trace"], int(r["point"])) for r in rows})


def mech_order(m: str) -> int:
    return ORDER.index(m) if m in ORDER else len(ORDER)


def latency_table(rows: list[dict[str, str]]) -> list[dict[str, Any]]:
    rng = np.random.default_rng(BOOT_SEED)
    lat = per_rep(rows, "total_ms")
    stall = per_rep(rows, "parent_stall_ms")
    out = []
    for k in sorted(lat, key=lambda k: (k[0], k[1], mech_order(k[2]), k[3])):
        x = lat[k]
        t, p, m, run = k
        row: dict[str, Any] = {"trace": t, "point": p, "mechanism": m, "run": run, "reps": len(x)}
        if m in FORKS:
            med, lo, hi = median_ci(x, rng)
            row.update(median_ms=med, ci_lo=lo, ci_hi=hi)
        else:
            row.update(median_ms=float(np.median(x)), ci_lo=None, ci_hi=None)
        row.update(min_ms=float(x.min()), max_ms=float(x.max()))
        s = stall.get(k)
        row["stall_median_ms"] = float(np.median(s)) if s is not None and len(s) else None
        out.append(row)
    return out


def contrasts(rows: list[dict[str, str]]) -> list[dict[str, Any]]:
    """(c) vs (b), (c) vs (a3) per run with CIs; (c) / (a2) descriptive."""
    rng = np.random.default_rng(BOOT_SEED + 1)
    lat = per_rep(rows, "total_ms")
    runs = sorted({k[3] for k in lat})
    out = []
    for t, p in cells(rows):
        for other in ("b", "a3", "a2", "a"):
            per_run = []
            for run in runs:
                c, o = lat.get((t, p, "c", run)), lat.get((t, p, other, run))
                if c is None or o is None:
                    continue
                if other in ("b", "a3"):
                    r, lo, hi = ratio_ci(c, o, rng)
                else:
                    r, lo, hi = float(np.median(c) / np.median(o)), None, None
                per_run.append({"run": run, "ratio": r, "ci_lo": lo, "ci_hi": hi})
            if not per_run:
                continue
            if other in ("b", "a3"):
                excl = [x["ci_hi"] < 1 or x["ci_lo"] > 1 for x in per_run]
                verdict = (
                    "different (CI excludes 1 in every run)"
                    if len(per_run) >= 2 and all(excl)
                    else "not called different" + ("" if len(per_run) >= 2 else " (needs two runs)")
                )
            else:
                verdict = "descriptive"
            out.append(
                {"trace": t, "point": p, "contrast": f"c / {other}", "runs": per_run, "verdict": verdict}
            )
    return out


def costs(rows: list[dict[str, str]]) -> list[dict[str, Any]]:
    cols = (
        "branch_bytes",
        "child_disk_excl_bytes",
        "pss_kib",
        "rss_kib",
        "mem_drop_kib",
        "pss_after_kib",
        "rss_after_kib",
        "mem_drop_after_kib",
        "child_ready_ms",
    )
    med = {c: per_child(rows, c) for c in cols}
    keys = sorted({k for m in med.values() for k in m}, key=lambda k: (k[0], k[1], mech_order(k[2])))
    out = []
    for k in keys:
        row: dict[str, Any] = {"trace": k[0], "point": k[1], "mechanism": k[2]}
        for c in cols:
            x = med[c].get(k)
            row[c] = float(np.median(x)) if x is not None and len(x) else None
        out.append(row)
    return out


def fidelity(rows: list[dict[str, str]]) -> list[dict[str, Any]]:
    by: dict[str, Counter[str]] = defaultdict(Counter)
    n: Counter[str] = Counter()
    for r in rows:
        m = r["mechanism"]
        n[m] += 1
        for k in (*CHECKS, *IDENTITY):
            by[m][k] += r[k] == "1"
    return [
        {"mechanism": m, "children": n[m], **{k: by[m][k] for k in (*CHECKS, *IDENTITY)}}
        for m in sorted(n, key=mech_order)
    ]


def planted(rows: list[dict[str, str]]) -> list[dict[str, Any]]:
    out = []
    for r in rows:
        if r["status"] == "ok" and r["planted"] == "1" and r["child"] in ("0", "1", "2"):
            out.append(
                {
                    "trace": r["trace"],
                    "point": int(r["point"]),
                    "mechanism": r["mechanism"],
                    "child": int(r["child"]),
                    "work_eq": r["work_eq"],
                    "sentinel_alive": r["sentinel_alive"],
                }
            )
    return out


def planted_verdict(p: list[dict[str, Any]]) -> str:
    """Heading word for the planted-fault table; an input with no planted rows is not a failure."""
    if not p:
        return "not run in these inputs"
    return "all detected" if planted_ok(p) else "NOT all detected"


def planted_ok(p: list[dict[str, Any]]) -> bool:
    """Child 0's changed file and child 1's killed sentinel were both detected, everywhere."""
    groups: dict[tuple[str, int, str], dict[int, dict[str, Any]]] = defaultdict(dict)
    for r in p:
        groups[(r["trace"], r["point"], r["mechanism"])][r["child"]] = r
    return bool(groups) and all(
        g.get(0, {}).get("work_eq") == "0" and g.get(1, {}).get("sentinel_alive") == "0"
        for g in groups.values()
    )


def mismatches(paths: list[Path], inv: Invalid | None = None) -> Counter[tuple[str, str, str]]:
    """(mechanism, check, detail with parent/child values cut) for non-planted children."""
    c: Counter[tuple[str, str, str]] = Counter()
    for p in paths:
        f = p.with_suffix("").with_suffix(".mismatches.jsonl") if p.suffix == ".csv" else p
        if not f.exists():
            continue
        for ln in f.read_text().splitlines():
            d = json.loads(ln)
            if "check" not in d or d.get("planted"):
                continue
            if is_invalid(inv or set(), p.name, d["trace"], d["point"]):
                continue
            c[(d["mechanism"], d["check"], str(d["detail"])[:120])] += 1
    return c


def fmt(x: float | None, nd: int = 0) -> str:
    return "–" if x is None else f"{x:,.{nd}f}"


def report(paths: list[Path], invalid: Path | None = None) -> tuple[str, dict[str, Any]]:
    inv, inv_entries = load_invalid(invalid)
    rows = load(paths, inv)
    errors = [r for r in rows if r["status"] != "ok"]
    meas = measured(rows)
    lat, con, cost, fid = latency_table(meas), contrasts(meas), costs(meas), fidelity(meas)
    pl = planted(rows)
    mm = mismatches(paths, inv)
    L: list[str] = []
    L.append(
        f"Inputs: {', '.join(p.name for p in paths)}. Rows {len(rows)}, measured child rows {len(meas)}, error rows {len(errors)}."  # noqa: E501 - one markdown table row
    )
    L.append("")
    for e in inv_entries:
        L.append(
            f"Left out (invalid, raw rows kept): {e['csv']} {e['trace']} point {e['point']}: {e['reason']}"
        )  # noqa: E501
        L.append("")
    L.append("### Branch latency (ms; branch call until all 4 children answer)")
    L.append("")
    L.append("| trace | point | mechanism | run | reps | median [95% CI] | range | parent stall (median) |")
    L.append("|---|---|---|---|---|---|---|---|")
    for r in lat:
        ci = f" [{fmt(r['ci_lo'])}, {fmt(r['ci_hi'])}]" if r["ci_lo"] is not None else ""
        L.append(
            f"| {r['trace']} | {r['point']} | {r['mechanism']} | {r['run']} | {r['reps']} | {fmt(r['median_ms'])}{ci} "  # noqa: E501 - one markdown table row
            f"| {fmt(r['min_ms'])}–{fmt(r['max_ms'])} | {fmt(r['stall_median_ms'], 1)} |"
        )
    L.append("")
    L.append("### Contrasts (ratio of median latencies; < 1 means ForkVM (c) is faster)")
    L.append("")
    L.append("| trace | point | contrast | per run: ratio [95% CI] | verdict |")
    L.append("|---|---|---|---|---|")
    for c in con:
        runs = "; ".join(
            f"run {x['run']}: {x['ratio']:.3f}"
            + (f" [{x['ci_lo']:.3f}, {x['ci_hi']:.3f}]" if x["ci_lo"] is not None else "")
            for x in c["runs"]
        )
        L.append(f"| {c['trace']} | {c['point']} | {c['contrast']} | {runs} | {c['verdict']} |")
    L.append("")
    L.append("### Cost per child (medians)")
    L.append("")
    L.append(
        "Memory is read 200 ms after all 4 children answer (ready) and again 200 ms after parent and children have run the next step (after next). PSS and RSS are per child; MemAvailable drop is host-wide for the whole branch (4 children and the parent's next step), from just before the branch call."  # noqa: E501 - one markdown line
    )
    L.append("")
    L.append(
        "| trace | point | mechanism | branch bytes (MiB) | child disk writes (MiB) | PSS ready (MiB) | PSS after next (MiB) | RSS ready (MiB) | RSS after next (MiB) | MemAvailable drop ready (MiB) | MemAvailable drop after next (MiB) |"  # noqa: E501 - one markdown table row
    )
    L.append("|---|---|---|---|---|---|---|---|---|---|---|")
    mib = 1 << 20
    for r in cost:

        def b(x: float | None, div: float) -> str:
            return fmt(None if x is None else x / div, 1)

        L.append(
            f"| {r['trace']} | {r['point']} | {r['mechanism']} | {b(r['branch_bytes'], mib)} | "
            f"{b(r['child_disk_excl_bytes'], mib)} | "
            f"{b(r['pss_kib'], 1024)} | {b(r['pss_after_kib'], 1024)} | "
            f"{b(r['rss_kib'], 1024)} | {b(r['rss_after_kib'], 1024)} | "
            f"{b(r['mem_drop_kib'], 1024)} | {b(r['mem_drop_after_kib'], 1024)} |"
        )
    L.append("")
    L.append("### Fidelity: children matching their parent, per check (measured, non-planted)")
    L.append("")
    L.append("| mechanism | children | " + " | ".join(CHECKS) + " | " + " | ".join(IDENTITY) + " |")
    L.append("|---|---|" + "---|" * (len(CHECKS) + len(IDENTITY)))
    for r in fid:
        L.append(
            f"| {r['mechanism']} | {r['children']} | "
            + " | ".join(str(r[k]) for k in (*CHECKS, *IDENTITY))
            + " |"
        )
    L.append("")
    L.append(
        "Identity columns (`boot_id_eq`, `rng_eq`) record clone identity, not fidelity: PostFork reseeds the RNG by design."  # noqa: E501 - one markdown table row
    )
    L.append("")
    verdict = planted_verdict(pl)
    L.append(f"### Planted faults (child 0: changed tracked file; child 1: killed sentinel): **{verdict}**")
    L.append("")
    if not pl:
        L.append("These inputs have no planted rows (the planted-fault check runs in the pilots and tests).")
        L.append("")
    L.append("| trace | point | mechanism | child 0 work_eq | child 1 sentinel_alive | child 2 work_eq |")
    L.append("|---|---|---|---|---|---|")
    g: dict[tuple[str, int, str], dict[int, dict[str, Any]]] = defaultdict(dict)
    for r in pl:
        g[(r["trace"], r["point"], r["mechanism"])][r["child"]] = r
    for (t, p, m), d in sorted(g.items(), key=lambda kv: (kv[0][0], kv[0][1], mech_order(kv[0][2]))):
        L.append(
            f"| {t} | {p} | {m} | {d.get(0, {}).get('work_eq', '?')} | {d.get(1, {}).get('sentinel_alive', '?')} "  # noqa: E501 - one markdown table row
            f"| {d.get(2, {}).get('work_eq', '?')} |"
        )
    L.append("")
    L.append(
        "### Mismatches by mechanism and check (non-planted; detail truncated; full list in *.mismatches.jsonl)"  # noqa: E501 - one markdown table row
    )
    L.append("")
    L.append("| mechanism | check | count | example detail |")
    L.append("|---|---|---|---|")
    agg: dict[tuple[str, str], list[Any]] = defaultdict(lambda: [0, ""])
    for (m, k, d), n in mm.items():
        agg[(m, k)][0] += n
        agg[(m, k)][1] = agg[(m, k)][1] or d
    for (m, k), (n, d) in sorted(agg.items(), key=lambda kv: (mech_order(kv[0][0]), kv[0][1])):
        d2 = d.replace("|", "/")
        L.append(f"| {m} | {k} | {n} | `{d2}` |")
    if errors:
        L.append("")
        L.append("### Error rows")
        L.append("")
        for r in errors:
            L.append(f"- {r['trace']} t={r['point']} {r['mechanism']} rep {r['rep']}: {r['error']}")
    data = {
        "latency": lat,
        "contrasts": con,
        "costs": cost,
        "fidelity": fid,
        "planted": pl,
        "planted_ok": planted_ok(pl),
        "errors": len(errors),
        "invalid": inv_entries,
    }
    return "\n".join(L) + "\n", data


def main(argv: list[str]) -> int:
    invalid = None
    if len(argv) >= 2 and argv[0] == "--invalid":
        invalid, argv = Path(argv[1]), argv[2:]
    if len(argv) < 2:
        usage = "usage: python -m agent.rq3a_report [--invalid FILE] OUT_DIR RUN.csv [RUN.csv ...]"
        print(usage, file=sys.stderr)
        return 2
    out = Path(argv[0])
    out.mkdir(parents=True, exist_ok=True)
    md, data = report([Path(a) for a in argv[1:]], invalid)
    (out / "rq3a_report.md").write_text(md)
    (out / "rq3a_report.json").write_text(json.dumps(data, indent=1, default=str) + "\n")
    print(md)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
