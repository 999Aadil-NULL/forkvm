"""Summarise calibration runs (HANDOFF "M7 plan", calibration procedure).

    python -m agent.calib results/rq3/calibration/<round>-ir1 [<round>-ir4 …]

Prints one markdown row per task from the ``result`` records: resolved
(selected candidate, hidden tests), oracle any-pass, tokens, steps, wall
time, stop reasons. Rejects records written with LLM_CACHE on.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

from . import tasks as T


def results(d: Path) -> dict[str, dict[str, Any]]:
    out: dict[str, dict[str, Any]] = {}
    for f in sorted(d.glob("*.jsonl")):
        for line in f.read_text().splitlines():
            r = json.loads(line)
            if r.get("llm_cache"):
                raise SystemExit(f"{f}: written with LLM_CACHE=1; not usable for calibration")
            if r["type"] == "result":
                out[r["task"]] = r  # last run per task wins
    return out


def main(argv: list[str]) -> int:
    dirs = [Path(a) for a in argv]
    runs = [(d.name, results(d)) for d in dirs]
    head = "| task | tier |" + "".join(
        f" {n}: resolved | oracle | tokens | steps | wall s | stop |" for n, _ in runs
    )
    print(head)
    print("|" + "---|" * (2 + 6 * len(runs)))
    totals = [[0, 0] for _ in runs]
    for tid in T.all_ids():
        tier = T.load(tid).meta["difficulty"]
        row = f"| {tid} | {tier} |"
        for i, (_, rs) in enumerate(runs):
            r = rs.get(tid)
            if r is None:
                row += " – | – | – | – | – | missing |"
                continue
            totals[i][0] += bool(r["resolved"])
            totals[i][1] += 1
            stops = ",".join(sorted(set(r["reasons"])))
            row += (
                f" {'✅' if r['resolved'] else '✗'} | {'✅' if r['oracle_any'] else '✗'} | {r['tokens']} |"
                f" {r['steps']} | {r['wall_s']} | {stops} |"
            )
        print(row)
    for (n, _), (ok, tot) in zip(runs, totals, strict=True):
        print(f"\n{n}: resolved {ok}/{tot}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
