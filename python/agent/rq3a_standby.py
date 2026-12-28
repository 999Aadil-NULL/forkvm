"""RQ3a standby rule (ADR-019 amendment 2): points that overlap a Windows standby spell.

A point's window runs from the end of the previous point in the same runner status file
(or the start of its bench call, from the CSV name) to its "point complete" line, widened by
the runner's polling interval. Spells are Kernel-Power 506 (enter Modern Standby) to 507
(exit), or to the next OS start (Kernel-General 12), in the Windows System log, read
through `powershell.exe` (WSL interop).

    python -m agent.rq3a_standby [--apply INVALID.json] STATUS [STATUS ...] -- RUN.csv [RUN.csv ...]
"""

from __future__ import annotations

import csv
import json
import re
import subprocess
import sys
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from pathlib import Path

POLL = timedelta(seconds=30)
STATUS_RE = re.compile(r"^(\S+Z) point complete: run (\d+) (\S+) t=(\d+)")
CSV_TS_RE = re.compile(r"-(\d{8}T\d{6}Z)\.csv$")


@dataclass(frozen=True)
class Window:
    csv: str
    run: int
    trace: str
    point: int
    start: datetime
    end: datetime


def _ts(s: str) -> datetime:
    if re.fullmatch(r"\d{8}T\d{6}Z", s):
        return datetime.strptime(s, "%Y%m%dT%H%M%SZ").replace(tzinfo=UTC)
    m = re.fullmatch(r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?(Z|[+-]\d\d:\d\d)", s)
    if not m:
        raise ValueError(f"bad timestamp {s!r}")
    frac = (m[2] or ".0")[:7].ljust(7, "0")  # PowerShell 'o' has 7 digits; keep microseconds
    tz = "+00:00" if m[3] == "Z" else m[3]
    return datetime.fromisoformat(m[1] + frac + tz).astimezone(UTC)


def announcements(status: Path) -> list[tuple[datetime, int, str, int]]:
    out = []
    for ln in status.read_text(errors="replace").splitlines():
        m = STATUS_RE.match(ln)
        if m:
            out.append((_ts(m[1]), int(m[2]), m[3], int(m[4])))
    return out


def csv_points(path: Path) -> tuple[datetime, set[tuple[int, str, int]]]:
    m = CSV_TS_RE.search(path.name)
    if not m:
        raise ValueError(f"{path.name}: no start timestamp in the name")
    with path.open() as f:
        pts = {(int(r["run"]), r["trace"], int(r["point"])) for r in csv.DictReader(f)}
    return _ts(m[1]), pts


def windows(statuses: list[Path], csvs: list[Path]) -> tuple[list[Window], list[str]]:
    """Point windows; points without a completion line are returned as problems."""
    ann = {s: announcements(s) for s in statuses}
    out: list[Window] = []
    problems: list[str] = []
    for c in csvs:
        start, pts = csv_points(c)
        for run, trace, point in sorted(pts):
            hit = None
            for lines in ann.values():
                for i, (t, r, tr, p) in enumerate(lines):
                    if (r, tr, p) == (run, trace, point) and t >= start and (hit is None or t < hit[0]):
                        prev = lines[i - 1][0] if i > 0 else start
                        hit = (t, max(start, prev))
            if hit is None:
                problems.append(f"{c.name} run {run} {trace} t={point}: no completion line")
                continue
            out.append(Window(c.name, run, trace, point, hit[1] - POLL, hit[0]))
    return out, problems


def overlaps(
    ws: list[Window], spells: list[tuple[datetime, datetime]]
) -> list[tuple[Window, datetime, datetime]]:
    return [(w, a, b) for w in ws for a, b in spells if a <= w.end and b >= w.start]


def pair_spells(events: list[tuple[datetime, int]], now: datetime) -> list[tuple[datetime, datetime]]:
    """506 = enter, 507 = exit, 12 = OS start (Kernel-General; ends a spell the system never left
    because it went down, e.g. Kernel-Power 41). An open enter lasts until `now`; an exit or a
    boot without an open enter is ignored."""
    spells, enter = [], None
    for t, eid in sorted(events):
        if eid == 506 and enter is None:
            enter = t
        elif eid in (507, 12) and enter is not None:
            spells.append((enter, t))
            enter = None
    if enter is not None:
        spells.append((enter, now))
    return spells


def windows_events(since: datetime) -> list[tuple[datetime, int]]:
    hours = max(1, int((datetime.now(UTC) - since).total_seconds() // 3600) + 2)
    ps = (
        "Get-WinEvent -FilterHashtable @{LogName='System'; "
        "ProviderName='Microsoft-Windows-Kernel-Power','Microsoft-Windows-Kernel-General'; "
        f"Id=506,507,12; StartTime=(Get-Date).AddHours(-{hours})}} -ErrorAction SilentlyContinue | "
        "ForEach-Object { $_.TimeCreated.ToUniversalTime().ToString('o') + ' ' + $_.Id }"
    )
    r = subprocess.run(
        ["powershell.exe", "-NoProfile", "-Command", ps], capture_output=True, text=True, timeout=120
    )
    if r.returncode != 0:
        raise RuntimeError(f"powershell failed: {r.stderr.strip()[:300]}")
    ev = []
    for ln in r.stdout.splitlines():
        parts = ln.strip().split()
        if len(parts) == 2:
            ev.append((_ts(parts[0]), int(parts[1])))
    return ev


def main(argv: list[str]) -> int:
    apply = None
    if argv[:1] == ["--apply"]:
        apply, argv = Path(argv[1]), argv[2:]
    if "--" not in argv:
        print(__doc__, file=sys.stderr)
        return 2
    i = argv.index("--")
    statuses, csvs = [Path(a) for a in argv[:i]], [Path(a) for a in argv[i + 1 :]]
    ws, problems = windows(statuses, csvs)
    since = min((w.start for w in ws), default=datetime.now(UTC)) - timedelta(hours=1)
    now = datetime.now(UTC)
    spells = [(a, b) for a, b in pair_spells(windows_events(since), now) if b >= since]
    hits = overlaps(ws, spells)
    report = {
        "checked_at": now.isoformat(),
        "spells": [[a.isoformat(), b.isoformat()] for a, b in spells],
        "points_checked": len(ws),
        "problems": problems,
        "overlapping": [
            {
                "csv": w.csv,
                "run": w.run,
                "trace": w.trace,
                "point": w.point,
                "window": [w.start.isoformat(), w.end.isoformat()],
                "spell": [a.isoformat(), b.isoformat()],
            }  # fmt: skip
            for w, a, b in hits
        ],
    }
    print(json.dumps(report, indent=1))
    if apply is not None:
        inv = json.loads(apply.read_text())
        have = {(e["csv"], e["trace"], int(e["point"])) for e in inv}
        for w, a, b in hits:
            if (w.csv, w.trace, w.point) not in have:
                have.add((w.csv, w.trace, w.point))
                spell = f"{a:%Y-%m-%d %H:%M:%S}-{b:%H:%M:%S} UTC"
                window = f"{w.start:%H:%M:%S}-{w.end:%H:%M:%S} UTC"
                reason = f"overlaps a logged standby spell ({spell}; point window {window})"
                reason += "; invalid because of the power log, not its values"
                inv.append({"csv": w.csv, "trace": w.trace, "point": w.point, "reason": reason})
        apply.write_text(json.dumps(inv, indent=1) + "\n")
    return 1 if problems else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
