"""Tier A tasks: loading ``tasks/<id>/`` and preparing per-task nodes.

A task node is the rollout root: an env spawned from the ``tierA`` image with
the repos unpacked into ``/work``, ``bug.patch`` applied, the visible
reproducer (if any) written, everything committed and tagged ``task-start``,
then checkpointed. Hidden test files are never written to it.

    python -m agent.tasks prepare [task_id ...]   # (re)create task nodes
    python -m agent.tasks list
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shlex
import sys
from dataclasses import dataclass
from pathlib import Path

from forkvm_sdk import Client, ExecResult, NotFoundError

REPO_ROOT = Path(__file__).resolve().parents[2]
TASKS_DIR = REPO_ROOT / "tasks"
#: Harness dev set (ADR-015 (17)): loadable by id, never listed by ``all_ids()``.
DEV_DIR = REPO_ROOT / "tasks-dev"
DATA = Path(os.environ.get("FORKVM_DATA", Path.home() / "forkvm-data"))
CACHE = DATA / "cache" / "repos"
NODES_FILE = DATA / "tasks" / "nodes.json"
IMAGE = "tierA"
TARBALL = "/opt/forkvm/tierA.tar"
# Caps on every test run in the guest (ADR-015 (26)); sized so that the guest
# agent survives (idle 512 MiB guest: 438 MiB available; /tmp is tmpfs).
TEST_TIMEOUT_MS = 120_000
TEST_CPU_S = 60
TEST_MEM_BYTES = 320 << 20  # cgroup MemoryMax: resident memory + tmpfs, not address space
TEST_FSIZE_BYTES = 32 << 20
VISIBLE_NAME = "test_issue.py"
HIDDEN_NAME = "test_hidden.py"
#: Bump when build_node changes, so existing task nodes are rebuilt.
NODE_RECIPE = 4

#: The guest agent must outlive an OOM kill (ADR-015 (26)): never the victim, and
#: not stopped by systemd when a process of its unit is. Drop-in + the live process.
PROTECT_AGENT = (
    "d=/etc/systemd/system/forkvm-agent.service.d; mkdir -p $d; "
    r"printf '[Service]\nOOMScoreAdjust=-1000\nOOMPolicy=continue\n' > $d/oom.conf; systemctl daemon-reload; "
    "echo -1000 > /proc/$(systemctl show forkvm-agent -p MainPID --value)/oom_score_adj"
)


@dataclass(frozen=True)
class Task:
    id: str
    meta: dict[str, object]
    issue: str
    bug_patch: str
    visible_tests: list[str]
    hidden_tests: list[str]
    dir: Path

    @property
    def workdir(self) -> str:
        return str(self.meta["workdir"])

    @property
    def tests_dir(self) -> str:
        return str(self.meta["tests_dir"])

    @property
    def repo(self) -> str:
        return str(self.meta["repo"])

    def visible_file(self) -> Path | None:
        p = self.dir / "visible" / VISIBLE_NAME
        return p if p.is_file() else None

    def hidden_files(self) -> dict[str, bytes]:
        """Guest path → content of every hidden test file (original module
        test files from the pinned clone, plus the task's own hidden test)."""
        out: dict[str, bytes] = {}
        clean = CACHE / self.repo
        for rel in self.hidden_tests:
            src = self.dir / "hidden" / HIDDEN_NAME if rel.endswith("/" + HIDDEN_NAME) else clean / rel
            out[f"{self.workdir}/{rel}"] = src.read_bytes()
        return out

    def test_cmd(self, files: list[str]) -> str:
        """Shell command running ``files`` with the repo's sources importable."""
        pp = f"{self.workdir}/{self.meta['pythonpath']}".rstrip("/.") or self.workdir
        return (
            f"cd {shlex.quote(self.workdir)} && PYTHONPATH={shlex.quote(pp)} PYTHONDONTWRITEBYTECODE=1 "
            f"python3 -m pytest -q -p no:cacheprovider -o addopts= {' '.join(map(shlex.quote, files))}"
        )

    def fingerprint(self) -> str:
        """Changes whenever anything that goes into the task node changes."""
        h = hashlib.sha256()
        h.update(f"recipe {NODE_RECIPE}".encode())
        h.update(self.bug_patch.encode())
        vf = self.visible_file()
        h.update(vf.read_bytes() if vf else b"-")
        h.update(json.dumps(self.meta, sort_keys=True).encode())
        manifest = DATA / "images" / IMAGE / "manifest.json"
        h.update(json.loads(manifest.read_text()).get("tarball_sha256", "").encode())
        return h.hexdigest()[:16]


def load(task_id: str) -> Task:
    d = TASKS_DIR / task_id
    if not d.is_dir() and (DEV_DIR / task_id).is_dir():
        d = DEV_DIR / task_id
    meta = json.loads((d / "task.json").read_text())

    def lines(name: str) -> list[str]:
        return [x.strip() for x in (d / name).read_text().splitlines() if x.strip()]

    return Task(
        id=task_id,
        meta=meta,
        issue=(d / "issue.md").read_text(),
        bug_patch=(d / "bug.patch").read_text(),
        visible_tests=lines("visible_tests.txt"),
        hidden_tests=lines("hidden_tests.txt"),
        dir=d,
    )


def all_ids() -> list[str]:
    """The frozen eval tasks (calibration, RQ3). Never includes the dev set."""
    return sorted(p.name for p in TASKS_DIR.iterdir() if (p / "task.json").is_file())


def dev_ids() -> list[str]:
    """The harness dev set (ADR-015 (17))."""
    return sorted(p.name for p in DEV_DIR.iterdir() if (p / "task.json").is_file())


def must(r: ExecResult, what: str) -> ExecResult:
    if not r.ok:
        raise RuntimeError(f"{what} failed (code {r.code}, timed_out {r.timed_out}):\n{r.stdout}\n{r.stderr}")
    return r


GIT = "git -c user.name=forkvm -c user.email=forkvm@localhost -c commit.gpgsign=false"


def build_node(client: Client, task: Task) -> str:
    """Create the task node from the image and return its id."""
    env = client.create_env(IMAGE)
    try:
        must(
            client.sh(
                env,
                f"set -e; test -d /work || {{ mkdir -p /work && tar -xf {TARBALL} -C /work; }}; "
                "chown -R root:root /work; git config --system --add safe.directory '*'; "
                "git config --system core.fileMode false; ln -sf /usr/bin/python3 /usr/local/bin/python; "
                + PROTECT_AGENT,
                timeout_ms=120_000,
            ),
            "unpack",
        )
        client.write_file(env, "/tmp/bug.patch", task.bug_patch)
        vf = task.visible_file()
        if vf is not None:
            client.write_file(env, f"{task.workdir}/{task.tests_dir}/{VISIBLE_NAME}", vf.read_bytes())
        must(
            client.sh(
                env,
                f"set -e; cd {task.workdir}; git apply /tmp/bug.patch; rm /tmp/bug.patch; "
                f"{GIT} add -A; {GIT} commit -qm task-start; {GIT} tag task-start; git status --porcelain",
                timeout_ms=60_000,
            ),
            "apply bug",
        )
        return client.checkpoint(env)
    finally:
        client.destroy_env(env)


def _read_nodes() -> dict[str, dict[str, str]]:
    try:
        return dict(json.loads(NODES_FILE.read_text()))
    except FileNotFoundError:
        return {}


def task_node(client: Client, task: Task, *, rebuild: bool = False) -> str:
    """The task's node, built if missing or out of date (fingerprint)."""
    nodes = _read_nodes()
    entry = nodes.get(task.id)
    known = {n.id for n in client.tree().nodes}
    if not rebuild and entry and entry["fingerprint"] == task.fingerprint() and entry["node"] in known:
        return entry["node"]
    if entry and entry["node"] in known:
        try:
            client.drop_node(entry["node"])
        except NotFoundError:
            pass
    node = build_node(client, task)
    nodes[task.id] = {"node": node, "fingerprint": task.fingerprint()}
    NODES_FILE.parent.mkdir(parents=True, exist_ok=True)
    tmp = NODES_FILE.with_suffix(".tmp")
    tmp.write_text(json.dumps(nodes, indent=2, sort_keys=True) + "\n")
    tmp.replace(NODES_FILE)
    return node


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(prog="python -m agent.tasks")
    ap.add_argument("cmd", choices=["prepare", "list"])
    ap.add_argument("ids", nargs="*")
    ap.add_argument("--rebuild", action="store_true")
    ap.add_argument("--dev", action="store_true", help="the harness dev set instead of the eval tasks")
    ap.add_argument("--url", default=os.environ.get("FORKVM_URL", "http://127.0.0.1:7878"))
    a = ap.parse_args(argv)
    ids = a.ids or (dev_ids() if a.dev else all_ids())
    if a.cmd == "list":
        for i in ids:
            t = load(i)
            repro = t.meta["visible_reproducer"]
            print(f"{i:20} {t.meta['difficulty']} {t.repo:16} visible_reproducer={repro}")
        return 0
    with Client(a.url, timeout=600) as c:
        for i in ids:
            print(i, task_node(c, load(i), rebuild=a.rebuild), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
