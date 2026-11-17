# ForkVM

Millisecond `fork()` for AI-agent sandboxes on Firecracker microVMs, with deep fork trees and a tree-search agent that branches over full machine states.

**Status:** M0–M5 done on WSL2: microVM boot, guest agent, snapshot/restore, N-way fork, fork-of-fork through the layered memory chain with the userfaultfd page server, and the orchestrator daemon with its HTTP API and Python SDK. Benchmarks and the agent layer (M6–M10) are next. See `HANDOFF.md`.

| Read this | For |
|---|---|
| `SPEC.md` | problem, research questions, metrics, evaluation protocol |
| `ARCHITECTURE.md` | design decisions D1–D9, invariants I1–I6, formats, protocols |
| `MILESTONES.md` | M0–M10 with commands and acceptance tests |
| `HANDOFF.md` | current state and the next exact step |
| `scripts/README.md` | Windows + WSL2 setup |

```bash
cargo test --workspace                                                   # no KVM needed
sg kvm -c "FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm -- --nocapture"   # boots real microVMs
```

Orchestrator and SDK:

```bash
sg kvm -c "cargo run -p forkvm-orch -- --data ~/forkvm-data --listen 127.0.0.1:7878"
python3 -m venv .venv && .venv/bin/pip install -e python/forkvm_sdk pytest
```

```python
from forkvm_sdk import Client

c = Client()                                  # http://127.0.0.1:7878
env = c.create_env("base")
c.sh(env, "echo hello > /root/state")
fork = c.fork(env, 4)                         # 4 copy-on-write clones of the running VM
print([c.sh(e, "cat /root/state").stdout for e in fork.envs])
```
