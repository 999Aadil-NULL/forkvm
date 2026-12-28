"""agent.rq3a_standby: point windows from runner status lines, overlap with standby spells."""

from datetime import UTC, datetime
from pathlib import Path

from agent import rq3a_standby as S


def t(hms: str) -> datetime:
    return datetime.fromisoformat(f"2026-12-28T{hms}+00:00").astimezone(UTC)


def test_timestamps() -> None:
    assert S._ts("2026-12-28T02:46:21.9099551Z") == datetime(2026, 12, 28, 2, 46, 21, 909955, tzinfo=UTC)
    assert S._ts("20261228T024459Z") == t("02:44:59")
    assert S._ts("2026-12-28T02:50:51Z") == t("02:50:51")


def test_pair_spells() -> None:
    ev = [(t("02:46:19"), 506), (t("02:46:21"), 507), (t("01:00:00"), 507), (t("03:00:00"), 506)]
    assert S.pair_spells(ev, t("03:10:00")) == [
        (t("02:46:19"), t("02:46:21")),
        (t("03:00:00"), t("03:10:00")),
    ]


def test_windows_and_overlaps(tmp_path: Path) -> None:
    status = tmp_path / "status"
    status.write_text(
        "2026-12-28T02:44:59Z RQ3a full run start\n"
        "2026-12-28T02:50:51Z point complete: run 1 D1 t=10\n"
        "2026-12-28T02:55:15Z point complete: run 1 D1 t=20\n"
    )
    c = tmp_path / "rq3a-run1-part1-20261228T024459Z.csv"
    c.write_text("trace,point,run\nD1,10,1\nD1,20,1\nD1,24,1\n")
    ws, problems = S.windows([status], [c])
    by = {w.point: w for w in ws}
    assert by[10].start == t("02:44:29") and by[10].end == t("02:50:51")
    assert by[20].start == t("02:50:21") and by[20].end == t("02:55:15")
    assert problems == ["rq3a-run1-part1-20261228T024459Z.csv run 1 D1 t=24: no completion line"]
    hits = S.overlaps(ws, [(t("02:46:19"), t("02:46:21")), (t("02:50:40"), t("02:50:45"))])
    assert [(w.point, a) for w, a, _ in hits] == [
        (10, t("02:46:19")),
        (10, t("02:50:40")),
        (20, t("02:50:40")),
    ]
    assert S.overlaps(ws, [(t("03:00:00"), t("03:01:00"))]) == []


def test_spell_without_exit_ends_at_os_start() -> None:
    # 2026-12-28: standby entered at 01:19:44, never left; Windows rebooted (Kernel-Power 41) at 02:32:58
    ev = [(t("01:19:03"), 507), (t("01:19:44"), 506), (t("02:32:58"), 12)]
    ev += [(t("02:46:19"), 506), (t("02:46:21"), 507)]
    want = [(t("01:19:44"), t("02:32:58")), (t("02:46:19"), t("02:46:21"))]
    assert S.pair_spells(ev, t("03:00:00")) == want
