# ForkVM

Millisecond `fork()` for AI-agent sandboxes on Firecracker microVMs, with deep fork trees and a tree-search agent that branches over full machine states.

**Status:** design complete; layered-memory page server implemented and tested standalone; Firecracker integration not started. See `HANDOFF.md`.

| Read this | For |
|---|---|
| `SPEC.md` | problem, research questions, metrics, evaluation protocol |
| `ARCHITECTURE.md` | design decisions D1–D9, invariants I1–I6, formats, protocols |
| `MILESTONES.md` | M0–M10 with commands and acceptance tests |
| `HANDOFF.md` | current state and the next exact step |
| `scripts/README.md` | Windows + WSL2 setup |

```bash
cargo test --workspace
```
