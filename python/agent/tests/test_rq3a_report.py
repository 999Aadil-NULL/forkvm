"""agent.rq3a_report: invalid points are left out of every table, raw rows untouched."""

import json
from pathlib import Path

from agent import rq3a_report as R


def write_run(tmp: Path, name: str) -> Path:
    cols = R.CHECKS + R.IDENTITY
    hdr = ["trace", "point", "mechanism", "run", "rep", "warmup", "planted", "child", "status", "total_ms"]
    hdr += ["parent_stall_ms", "branch_bytes", "pss_kib", *cols, "error"]
    lines = [",".join(hdr)]
    for point, ms in ((1, 100.0), (10, 9999.0)):
        for mech in ("b", "c"):
            for rep in range(3):
                for child in range(4):
                    vals = [
                        "D1", str(point), mech, "1", str(rep), "0", "0", str(child), "ok",
                        str(ms + rep), "1", "2", "3", *["1"] * len(cols), "",
                    ]  # fmt: skip
                    lines.append(",".join(vals))
    p = tmp / f"{name}.csv"
    p.write_text("\n".join(lines) + "\n")
    mism = [
        {"trace": "D1", "point": 10, "mechanism": "c", "check": "work_eq", "detail": "x"},
        {"trace": "D1", "point": 1, "mechanism": "c", "check": "rng_eq", "detail": "y"},
    ]
    (tmp / f"{name}.mismatches.jsonl").write_text("".join(json.dumps(m) + "\n" for m in mism))
    return p


def test_invalid_point_is_left_out_and_listed(tmp_path: Path) -> None:
    run = write_run(tmp_path, "run1")
    before = run.read_bytes()
    inv = tmp_path / "invalid.json"
    inv.write_text(json.dumps([{"csv": "run1.csv", "trace": "D1", "point": 10, "reason": "host slept"}]))

    md, data = R.report([run], inv)
    assert {r["point"] for r in data["latency"]} == {1}
    assert all(r["point"] == 1 for r in data["contrasts"])
    assert "Left out (invalid, raw rows kept): run1.csv D1 point 10: host slept" in md
    assert "work_eq" not in md.split("### Mismatches")[1]
    assert data["invalid"][0]["point"] == 10
    assert run.read_bytes() == before

    _, full = R.report([run])
    assert {r["point"] for r in full["latency"]} == {1, 10}


def test_invalid_entry_only_matches_its_own_file(tmp_path: Path) -> None:
    a, b = write_run(tmp_path, "a"), write_run(tmp_path, "b")
    inv = tmp_path / "invalid.json"
    inv.write_text(json.dumps([{"csv": "a.csv", "trace": "D1", "point": 10, "reason": "r"}]))
    rows = R.load([a, b], R.load_invalid(inv)[0])
    assert sum(r["point"] == "10" for r in rows) == 2 * 3 * 4


def test_planted_verdict_empty_is_not_a_failure(tmp_path: Path) -> None:
    run = write_run(tmp_path, "run1")
    md, data = R.report([run])
    assert data["planted"] == [] and "**not run in these inputs**" in md
    assert "NOT all detected" not in md
    ok = [
        {"trace": "D1", "point": 1, "mechanism": "c", "child": 0, "work_eq": "0", "sentinel_alive": "1"},
        {"trace": "D1", "point": 1, "mechanism": "c", "child": 1, "work_eq": "1", "sentinel_alive": "0"},
    ]
    assert R.planted_verdict(ok) == "all detected"
    assert R.planted_verdict([{**ok[0], "work_eq": "1"}, ok[1]]) == "NOT all detected"
