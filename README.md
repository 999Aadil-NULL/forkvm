# ForkVM

Millisecond `fork()` for AI-agent sandboxes on Firecracker microVMs, with deep fork trees and a tree-search agent that branches over full machine states.

**Status:** M0–M6 done on WSL2 (microVM boot, guest agent, snapshot/restore, N-way fork, fork-of-fork through the layered memory chain with the userfaultfd page server, orchestrator + Python SDK, RQ1/RQ2 benchmark runs). The agent layer is written: Tier A tasks, independent rollouts (IR-N), tree search over forked VM states (M8), the RQ3 runner and analysis (M9). Calibration (M7) and the RQ3 experiments have not finished; see `HANDOFF.md` and `RUNBOOK.md`.

| Read this | For |
|---|---|
| `SPEC.md` | problem, research questions, metrics, evaluation protocol |
| `ARCHITECTURE.md` | design decisions D1–D9, invariants I1–I6, formats, protocols |
| `MILESTONES.md` | M0–M10 with commands and acceptance tests |
| `HANDOFF.md` | current state and the next exact step |
| `RUNBOOK.md` | exact commands and expected runtimes for the remaining experiments |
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

## Agent layer (M7–M9)

`python/agent/` drives a local OpenAI-compatible model (Ollama, `qwen2.5-coder:7b`) against Tier A tasks: injected multi-line bugs in five pinned pure-Python repositories, with visible tests for the agent and hidden tests for grading (SPEC §6). Both methods share prompts, tools (`bash`, `read_file`, `write_file`, `run_visible_tests`, `submit`), value function and selection rule, and spend the same token budget B counted from the endpoint's `usage`.

| Method | What it does | Code |
|---|---|---|
| IR-N | N independent ReAct rollouts from the task node, B/N tokens each; pick the best final state | `rollout.py` |
| TS | Search over checkpointed VM states: priority with progressive widening, k proposals per expansion as k seeded requests, children forked from the parent's snapshot, frontier capped with node drops (ARCHITECTURE §9, ADR-012) | `tree_search.py` |

```bash
scripts/agent.sh rollout --task mi-chunked-strict --n 4 --budget 100000 --seed 0
scripts/agent.sh tree_search --task mi-chunked-strict --budget 100000 --seed 0
scripts/agent.sh rq3 --config configs/rq3.toml          # the full RQ3 grid, resumable
scripts/smoke.sh                                         # whole pipeline with a mock LLM
```

## Experiments

| RQ | Question (SPEC §2) | Harness | Results |
|---|---|---|---|
| RQ1 | fork latency, per-clone memory, density | `forkvm-bench rq1-latency / rq1-memory / rq1-density`, `baselines` | `results/wsl2-nested/rq1-*` (full run `rq1-latency-20261118T055320Z`) |
| RQ2 | fork cost vs tree depth, fault service time | `forkvm-bench rq2-depth` | `results/wsl2-nested/rq2-depth-20261119T181423Z*` |
| RQ3 | tree search vs independent rollouts at a matched token budget | `agent.rq3` + `agent.analyze` | `results/wsl2-nested/rq3/` (not run yet) |

## Results

Numbers appear here only when copied from a harness run in `results/`. All runs are on one nested-virtualization WSL2 laptop (7 GiB); see Limitations.

- **RQ1:** *to fill from* `results/wsl2-nested/rq1-latency-20261118T055320Z.csv` and the rq1-memory/density CSVs (p50/p99 fork latency vs fan-out and memory size; PSS per clone).
- **RQ2:** *to fill from* `results/wsl2-nested/rq2-depth-20261119T181423Z.csv` (fork latency and bytes written vs depth for the five schemes).
- **RQ3:** *to fill from* `results/wsl2-nested/rq3/summary.csv` and `paired.csv` (resolved rate of the selected patch vs budget, 95 % bootstrap CIs; TS − IR-N paired differences).

## Reproducing

`RUNBOOK.md` lists every command in order with expected runtimes; `scripts/run_all_experiments.sh` runs the chain (environment checks, task self-check, calibration, RQ3, analysis) unattended and writes one status line per stage to `~/forkvm-experiments.status`.

## Limitations

From SPEC §7: nested virtualization under Hyper-V inflates fault-path costs (absolute numbers are labelled `wsl2-nested`; conclusions rest on trends); diff snapshots are a developer preview in the pinned Firecracker; `UFFDIO_COPY` clones do not share pages; injected bugs are easier than real ones; a small local model may flatten differences between methods; selection uses visible signals only, never hidden tests.

## Related work

Firecracker snapshots and REAP; Catalyzer; SnowFlock; Potemkin; CRIU; agent sandboxes; LATS and other tree-search agents. *(To be written up in `paper/forkvm.md`, M10.)*

## Demo

*To record:* an asciinema of an 8-way fork through the SDK (M10).
