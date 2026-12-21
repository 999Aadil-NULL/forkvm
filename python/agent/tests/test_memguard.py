"""Memory guard (ADR-017 (2)-(4)); memory and Ollama are faked, except in the
last test (FORKVM_OLLAMA_TESTS=1: really restarts the running server)."""

from __future__ import annotations

import csv
import os
import time
from pathlib import Path

import pytest

from agent import memguard as M

G = M.GIB


Rig = tuple[M.Guard, list[str], list[str], list[float]]


def guard(samples: list[tuple[float, float]], **kw: object) -> Rig:
    """A guard reading (RSS GiB, MemAvailable GiB) in order; the last one repeats."""
    said: list[str] = []
    restarts: list[str] = []
    slept: list[float] = []
    q = [M.Sample(int(r * G), int(a * G), 0) for r, a in samples]

    def restart() -> str:
        restarts.append("x")
        return "context 8192"

    g = M.Guard(
        max_rss=int(6.5 * G),
        min_available=2 * G,
        wait_s=30.0,
        read=lambda: q.pop(0) if len(q) > 1 else q[0],
        restart=restart,
        say=said.append,
        sleep=slept.append,
    )
    for k, v in kw.items():
        setattr(g, k, v)
    return g, said, restarts, slept


def test_starts_without_restart_below_the_limits() -> None:
    g, said, restarts, _ = guard([(6.5, 2.0)])  # exactly at both limits is fine
    assert g.before_cell() is None and not restarts and not said


def test_restart_above_rss_threshold_is_recorded() -> None:
    g, said, restarts, slept = guard([(7.7, 2.5), (1.4, 8.0)])
    assert g.before_cell() is None and len(restarts) == 1 and not slept
    assert "RSS 7.7 GiB > 6.5 GiB" in said[0] and "now RSS 1.4 GiB" in said[0] and "context 8192" in said[0]


def test_low_memory_restarts_once_then_waits_then_refuses() -> None:
    g, said, restarts, slept = guard([(5.0, 1.0), (1.4, 1.5)])
    why = g.before_cell()
    assert why is not None and "MemAvailable 1.5 GiB < 2.0 GiB" in why
    assert len(restarts) == 1 and slept == [10.0] * 3 and said[-1] == why


def test_low_memory_that_recovers_lets_the_cell_start() -> None:
    g, _, restarts, slept = guard([(0.0, 1.0), (0.0, 1.9), (0.0, 2.1)])  # no llama-server: nothing to restart
    assert g.before_cell() is None and not restarts and len(slept) == 2


def test_failed_restart_stops_the_runner() -> None:
    def boom() -> str:
        raise RuntimeError("Ollama did not come back")

    g, said, _, _ = guard([(7.0, 3.0)], restart=boom)
    assert g.before_cell() == "ollama restart failed: Ollama did not come back"
    assert "restart FAILED" in said[0]


def test_only_the_local_provider_is_guarded() -> None:
    assert M.for_provider("groq")() is None


def test_sample_reads_proc(tmp_path: Path) -> None:
    for pid, comm, kib in ((1, "llama-server", 1024), (2, "python3", 9999)):
        d = tmp_path / str(pid)
        d.mkdir()
        (d / "comm").write_text(comm + "\n")
        (d / "cmdline").write_bytes(comm.encode() + b"\0")
        (d / "status").write_text(f"Name:\t{comm}\nVmRSS:\t {kib} kB\n")
    (tmp_path / "meminfo").write_text("MemAvailable: 2048 kB\nSwapTotal: 100 kB\nSwapFree: 40 kB\n")
    assert M.sample(tmp_path) == M.Sample(1024 * 1024, 2048 * 1024, 60 * 1024)


def test_logger_writes_rows_from_start_to_end(tmp_path: Path) -> None:
    p = tmp_path / "x" / "memory.csv"
    with M.Logger(p, every_s=0.02, read=lambda: M.Sample(3 * G, 4 * G, 0)):
        time.sleep(0.2)
    rows = list(csv.reader(p.open()))
    assert rows[0] == M.FIELDS and len(rows) >= 4 and rows[1][1:] == ["3.00", "4.00", "0.00"]


@pytest.mark.skipif(os.environ.get("FORKVM_OLLAMA_TESTS") != "1", reason="FORKVM_OLLAMA_TESTS != 1")
def test_real_restart_keeps_argv_environment_and_context() -> None:
    def serve_env() -> tuple[bytes, list[bytes]]:
        (pid,) = M.pids("ollama", "serve")
        env = Path(f"/proc/{pid}/environ").read_bytes().split(b"\0")
        return Path(f"/proc/{pid}/cmdline").read_bytes(), sorted(e for e in env if e.startswith(b"OLLAMA"))

    before, old = serve_env(), M.pids("ollama", "serve")
    info = M.restart_ollama()
    assert serve_env() == before and M.pids("ollama", "serve") != old and "context" in info
    assert len(M.pids("llama-server")) == 1
