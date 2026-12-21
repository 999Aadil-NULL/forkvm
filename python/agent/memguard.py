"""Memory guard for the experiment runners (ADR-017 (2)-(4)).

llama-server's resident memory grows while it serves (7.3 to 8.1 GiB in round 5
on the 10 GiB VM). Before each cell, never inside one, ``before_cell``:

1. restarts Ollama if llama-server RSS exceeds ``FORKVM_LLAMA_RSS_GIB`` (6.5);
2. refuses to start the cell while MemAvailable is below ``FORKVM_MIN_AVAIL_GIB``
   (2.0): one restart is tried first, then it waits ``WAIT_S``, then the runner stops
   (resume with the same command).

A restart reuses the running server's own command line and environment, so the
context length, KV type and parallelism cannot change. Each one is a line in the
status file. ``Logger`` samples RSS, MemAvailable and swap once a minute.
"""

from __future__ import annotations

import csv
import datetime as dt
import os
import signal
import subprocess
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path
from types import TracebackType

import requests

GIB = 1 << 30
OLLAMA_URL = "http://127.0.0.1:11434"
WAIT_S = 300.0
LOG_EVERY_S = 60.0
FIELDS = ["utc", "llama_rss_gib", "mem_available_gib", "swap_used_gib"]


def _utc() -> str:
    return dt.datetime.now(dt.UTC).strftime("%Y-%m-%dT%H:%M:%SZ")


def _kib(text: str, key: str) -> int:
    return next((int(ln.split()[1]) for ln in text.splitlines() if ln.startswith(key + ":")), 0)


def pids(comm: str, arg: str = "", proc: Path = Path("/proc")) -> list[int]:
    """Processes named ``comm`` whose command line has the argument ``arg``."""
    out = []
    for d in proc.iterdir():
        if not d.name.isdigit():
            continue
        try:
            if (d / "comm").read_text().strip() != comm:
                continue
            args = (d / "cmdline").read_bytes().decode(errors="replace").split("\0")
        except OSError:  # gone meanwhile, or not ours
            continue
        if not arg or arg in args:
            out.append(int(d.name))
    return out


@dataclass(frozen=True)
class Sample:
    llama_rss: int
    available: int
    swap_used: int


def sample(proc: Path = Path("/proc")) -> Sample:
    rss = 0
    for p in pids("llama-server", proc=proc):
        try:
            rss += _kib((proc / str(p) / "status").read_text(), "VmRSS")
        except OSError:
            continue
    m = (proc / "meminfo").read_text()
    swap = _kib(m, "SwapTotal") - _kib(m, "SwapFree")
    return Sample(rss * 1024, _kib(m, "MemAvailable") * 1024, swap * 1024)


def status_line(msg: str) -> None:
    path = Path(os.environ.get("FORKVM_STATUS", str(Path.home() / "forkvm-experiments.status")))
    with path.open("a") as f:
        f.write(f"{_utc()} {msg}\n")


def _loaded() -> dict[str, object]:
    models = requests.get(f"{OLLAMA_URL}/api/ps", timeout=10).json()["models"]
    return dict(models[0]) if models else {}


def restart_ollama(timeout_s: float = 60.0) -> str:
    """Stop ``ollama serve`` and start it again with the same argv and environment,
    load the same model, and check that its context length is unchanged."""
    serve = pids("ollama", "serve")
    if len(serve) != 1:
        raise RuntimeError(f"expected one 'ollama serve', found {serve}")
    base = Path(f"/proc/{serve[0]}")
    argv = [a for a in (base / "cmdline").read_bytes().decode().split("\0") if a]
    env = dict(kv.split("=", 1) for kv in (base / "environ").read_bytes().decode().split("\0") if "=" in kv)
    before = _loaded()
    if not before:
        raise RuntimeError("no model loaded; nothing to restart")
    os.kill(serve[0], signal.SIGTERM)
    end = time.monotonic() + timeout_s
    while pids("ollama", "serve") or pids("llama-server"):
        if time.monotonic() > end:
            raise RuntimeError("Ollama did not stop")
        time.sleep(0.5)
    log = str(Path.home() / "forkvm-ollama.log")
    # Through a shell, so that init (not this process) becomes the server's parent.
    subprocess.run(
        ["sh", "-c", 'log=$1; shift; nohup "$@" >> "$log" 2>&1 &', "sh", log, *argv],
        env=env,
        start_new_session=True,
        check=True,
    )
    end = time.monotonic() + timeout_s
    while True:
        try:
            requests.get(f"{OLLAMA_URL}/v1/models", timeout=2).raise_for_status()
            break
        except requests.RequestException:
            if time.monotonic() > end:
                raise RuntimeError("Ollama did not come back") from None
            time.sleep(0.5)
    body = {"model": before["name"], "prompt": "ok", "stream": False, "options": {"num_predict": 1}}
    requests.post(f"{OLLAMA_URL}/api/generate", json=body, timeout=300).raise_for_status()
    after = _loaded()
    for k in ("name", "digest", "context_length"):
        if after.get(k) != before.get(k):
            raise RuntimeError(f"Ollama came back with {k}={after.get(k)!r}, was {before.get(k)!r}")
    return f"context {after['context_length']}, size_vram/size {after['size_vram']}/{after['size']}"


def _env_gib(name: str, default: float) -> int:
    return int(float(os.environ.get(name, default)) * GIB)


@dataclass
class Guard:
    max_rss: int = field(default_factory=lambda: _env_gib("FORKVM_LLAMA_RSS_GIB", 6.5))
    min_available: int = field(default_factory=lambda: _env_gib("FORKVM_MIN_AVAIL_GIB", 2.0))
    wait_s: float = WAIT_S
    read: Callable[[], Sample] = sample
    restart: Callable[[], str] = restart_ollama
    say: Callable[[str], None] = status_line
    sleep: Callable[[float], None] = time.sleep

    def before_cell(self) -> str | None:
        """``None`` if the next cell may start, else why not. Call only between cells."""
        s = self.read()
        why = ""
        if s.llama_rss > self.max_rss:
            why = f"llama-server RSS {s.llama_rss / GIB:.1f} GiB > {self.max_rss / GIB:.1f} GiB"
        elif s.available < self.min_available and s.llama_rss:
            why = f"MemAvailable {s.available / GIB:.1f} GiB < {self.min_available / GIB:.1f} GiB"
        if why:
            t0 = time.monotonic()
            try:
                info = self.restart()
            except Exception as e:  # noqa: BLE001 - reported; the runner stops, resumable
                self.say(f"ollama restart FAILED ({why}): {e}")
                return f"ollama restart failed: {e}"
            n = self.read()
            self.say(
                f"ollama restarted between cells: {why}; now RSS {n.llama_rss / GIB:.1f} GiB, "
                f"MemAvailable {s.available / GIB:.1f} -> {n.available / GIB:.1f} GiB, "
                f"{time.monotonic() - t0:.0f} s; {info}"
            )
            s = n
        waited = 0.0
        while s.available < self.min_available:
            if waited >= self.wait_s:
                msg = (
                    f"low memory, not starting the next run: MemAvailable {s.available / GIB:.1f} GiB "
                    f"< {self.min_available / GIB:.1f} GiB after {waited:.0f} s"
                )
                self.say(msg)
                return msg
            self.sleep(10.0)
            waited += 10.0
            s = self.read()
        return None


class Logger:
    """Appends one CSV row (``FIELDS``) at start, every minute, and at the end."""

    def __init__(self, path: Path, every_s: float = LOG_EVERY_S, read: Callable[[], Sample] = sample) -> None:
        self.path, self.every_s, self.read = path, every_s, read
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)

    def _row(self) -> None:
        s = self.read()
        new = not self.path.exists()
        with self.path.open("a", newline="") as f:
            w = csv.writer(f)
            if new:
                w.writerow(FIELDS)
            w.writerow([_utc(), *(f"{x / GIB:.2f}" for x in (s.llama_rss, s.available, s.swap_used))])

    def _run(self) -> None:
        while not self._stop.wait(self.every_s):
            self._row()

    def __enter__(self) -> Logger:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self._row()
        self._thread.start()
        return self

    def __exit__(
        self, et: type[BaseException] | None, e: BaseException | None, tb: TracebackType | None
    ) -> None:
        self._stop.set()
        self._thread.join()
        self._row()


def for_provider(provider: str) -> Callable[[], str | None]:
    """The between-cells check; a no-op unless the LLM is the local Ollama."""
    return Guard().before_cell if provider == "ollama" else lambda: None
