# ForkVM

Millisecond `fork()` for AI-agent sandboxes on Firecracker microVMs, with deep fork trees and a tree-search agent that branches over full machine states.

**Status:** M0–M4 done on WSL2: microVM boot, guest agent, snapshot/restore, N-way fork, and fork-of-fork through the layered memory chain with the userfaultfd page server (acceptance tests in `crates/forkvm-vmm/tests/`). Orchestrator, benchmarks and the agent layer (M5–M10) are next. See `HANDOFF.md`.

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
