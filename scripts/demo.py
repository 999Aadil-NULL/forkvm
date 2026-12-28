"""ForkVM demo: start a VM, start a live process, fork 4 ways, let each child diverge.

Run through scripts/demo.sh (it starts and stops a private orchestrator). Shows that every child keeps
the parent's running process (same pid, same in-memory token, counter still advancing) while its files
and its process's counter diverge from its siblings'.
"""

from __future__ import annotations

import os
import sys
import time

from forkvm_sdk import Client

# The live process: a random token held only in memory, a counter, both written to /tmp/live.
COUNTER = (
    "import os, secrets, time\n"
    "tok = secrets.token_hex(4)\n"
    "n = 0\n"
    "while True:\n"
    "    n += 1\n"
    "    with open('/tmp/live.tmp', 'w') as f: f.write(f'{os.getpid()} {tok} {n}')\n"
    "    os.replace('/tmp/live.tmp', '/tmp/live')\n"
    "    time.sleep(0.05)\n"
)


def live(c: Client, env: str) -> tuple[str, str, int]:
    pid, tok, n = c.sh(env, "cat /tmp/live").stdout.split()
    return pid, tok, int(n)


def say(msg: str) -> None:
    print(msg, flush=True)


def main() -> int:
    t0 = time.monotonic()
    c = Client(os.environ.get("FORKVM_URL", "http://127.0.0.1:7879"))
    envs: list[str] = []
    node = None
    try:
        t = time.monotonic()
        parent = c.create_env("base")
        envs.append(parent)
        say(f"[1] started VM {parent} in {time.monotonic() - t:.1f} s")

        c.write_file(parent, "/root/counter.py", COUNTER)
        c.sh(parent, "setsid python3 /root/counter.py </dev/null >/dev/null 2>&1 & echo $!")
        time.sleep(0.5)
        pid, tok, n = live(c, parent)
        c.sh(parent, "echo 'shared history' > /root/notes")
        say(f"[2] live process in the parent: pid {pid}, in-memory token {tok}, counter {n}")

        t = time.monotonic()
        fork = c.fork(parent, 4)
        node = fork.node
        envs += fork.envs
        ms = (time.monotonic() - t) * 1000
        say(f"[3] forked the running VM 4 ways in {ms:.0f} ms (client side, incl. HTTP)")

        for i, e in enumerate(fork.envs):  # each child takes its own path
            pause = f"kill -STOP {pid}; sleep 0.{2 * i + 1}; kill -CONT {pid}"  # counters drift apart
            c.sh(e, f"echo 'idea {i}: patch variant {i}' >> /root/notes; {pause}")
        time.sleep(0.3)

        say("[4] each child after diverging (same process and token, own files, own counter):")
        say(f"    {'env':<14}{'pid':>6}  {'token':<10}{'counter':>8}  {'+0.3 s':>7}  /root/notes (last line)")
        ok = True
        for name, e in [("parent", parent)] + [(f"child {i}", e) for i, e in enumerate(fork.envs)]:
            p1, t1, n1 = live(c, e)
            time.sleep(0.3)
            p2, t2, n2 = live(c, e)
            last = c.sh(e, "tail -1 /root/notes").stdout.strip()
            alive = p1 == p2 == pid and t1 == t2 == tok and n2 > n1
            ok &= alive
            say(f"    {name:<14}{p2:>6}  {t2:<10}{n1:>8}  {n2:>7}  {last}")
        counters = [live(c, e)[2] for e in fork.envs]
        files = {c.sh(e, "tail -1 /root/notes").stdout for e in fork.envs}
        diverged = len(files) == 4 and len(set(counters)) == 4
        yes = {True: "yes", False: "NO"}
        say(f"[5] process kept in every child: {yes[ok]}; children diverged: {yes[diverged]}")
        return 0 if ok and diverged else 1
    finally:
        for e in envs:
            try:
                c.destroy_env(e)
            except Exception as ex:  # noqa: BLE001 - report and keep cleaning
                say(f"cleanup: {e}: {ex}")
        if node is not None:
            try:
                c.drop_node(node)
            except Exception as ex:  # noqa: BLE001 - report and keep cleaning
                say(f"cleanup: node {node}: {ex}")
        say(f"[6] cleaned up; demo took {time.monotonic() - t0:.1f} s")


if __name__ == "__main__":
    sys.exit(main())
