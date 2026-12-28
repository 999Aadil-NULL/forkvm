# ForkVM

ForkVM forks a running Firecracker microVM into N copy-on-write children: memory, disk and live processes included.
It is built for AI-agent sandboxes. An agent can branch from any point of its trajectory and continue several ideas from
the same machine state, without replaying the steps that led there. Branches can be forked again, so the states form a
tree.

- **Memory** is checkpointed as layered Diff snapshots. Children load it lazily through a userfaultfd page server, which
  reads each page from the layer that last wrote it and prefetches the rest.
- **Disks** are reflink copies on btrfs.
- **Interface:** a Rust library (`forkvm-vmm`), an HTTP orchestrator (`forkvm-orch`) and a Python SDK (`forkvm_sdk`).
- **Agent layer:** a tree-search agent and an independent-rollouts baseline, used for the experiments below.

## Key figure

Branching a real agent state 4 ways, along a 60-step recorded agent trajectory (RQ3a, trace L1, run 1; median of 10
repetitions per mechanism and step; bars are log scale, 100 ms to 100 s):

```text
                             ForkVM fork stays flat; replaying the trajectory grows with its length
step 1   ForkVM fork (c)            ████                                          198 ms
         base node + file copy (a3) ████████                                      402 ms
         shared full snapshot (b)   ██████████████                              1,204 ms
         base node + replay (a2)    ████████████████████                        3,072 ms
step 10  ForkVM fork (c)            ████                                          209 ms
         base node + file copy (a3) █████████                                     440 ms
         shared full snapshot (b)   ██████████████                              1,154 ms
         base node + replay (a2)    ████████████████████████████               11,820 ms
step 30  ForkVM fork (c)            ████                                          192 ms
         base node + file copy (a3) ████████                                      426 ms
         shared full snapshot (b)   ██████████████                              1,162 ms
         base node + replay (a2)    ██████████████████████████████████         35,623 ms
step 60  ForkVM fork (c)            ████                                          196 ms
         base node + file copy (a3) ████████                                      421 ms
         shared full snapshot (b)   ██████████████                              1,199 ms
         base node + replay (a2)    ███████████████████████████████████████    84,159 ms
```

The file copy (a3) is cheap here because L1's repository is small, but it loses every running process. Plots for all five
traces: `.venv/bin/python scripts/plot.py rq3a results/wsl2-nested/rq3a` (PNGs are not committed).

## Results

Every number below is in [`docs/CLAIMS.md`](docs/CLAIMS.md) with its source file, conditions and caveat. All runs are on
one Windows 11 laptop under WSL2 with **nested** KVM (Firecracker v1.18.0): absolute times are not bare-metal times, and
the comparisons hold between schemes measured in the same run.

**Branching real agent states (RQ3a).** Recorded agent trajectories are replayed without a model, and each state is branched
4 ways: 5 traces, 26 branch points, two runs.

- ForkVM's branch latency is 178–279 ms (medians) from step 1 to step 60.
- Against one full snapshot shared by the 4 children, ForkVM's latency ratio is 0.15–0.27. That difference holds at
  26 of 26 points in both runs.
- Against copying the repository into VMs spawned from a saved base node, the ratio is 0.11–0.67, a difference at
  25 of 26 points.
- Replaying the trajectory from a base node takes 1.3–84 s and grows with the step.
- ForkVM and full-snapshot children match the parent on every fidelity check, including a live background process. The
  file copy keeps the files but not the process.
- Writes per branch: 7–11 MiB for ForkVM against 512 MiB for the full snapshot.

**Fork latency and memory (RQ1, 512 MiB guest).**

- ForkVM forks one child in 113 ms (p50; p99 142). This stays at 104–116 ms from 256 MiB to 2 GiB of guest memory.
- A full-snapshot fork grows with guest size, from 266 ms to 2,858 ms.
- A 16-way fork takes 438 ms (p50), against 918 ms for the full snapshot.

**Fork cost vs tree depth (RQ2).**

- With layered snapshots and prefetch, a fork takes 148 ms at depth 1 and 140 ms at depth 32.
- A full snapshot takes 766 ms and 839 ms at the same depths.
- Each fork writes 33.5 MiB, against 512 MiB for the full snapshot.

**Does tree search over forked states solve more tasks? (RQ3, pilot).**

- Setup: 10 tasks with injected bugs, a local 7B model, budgets of 50k–200k tokens, 360 runs.
- No difference between tree search and independent rollouts was detected at any budget: all 9 paired intervals
  include 0, and every point estimate favours the rollouts.
- In this setup the tree search never went past depth 1, so the pilot does not test deep branching.

### Trade-offs

- **Memory sharing vs fork speed.** Lazy loading through userfaultfd copies pages into each child, so children do not
  share page cache.
  - Idle clones use 69 MiB each against 33 MiB for File-backed full-snapshot clones.
  - A 2 GiB budget holds 28 clones against at least 64.
  - In RQ3a, a ForkVM child's memory grows from 9 to 90 MiB once it runs its next step (full-snapshot child: 11 to 42 MiB).
- **Cost moves after the fork.** Fault handling is cheap per page (median in the ≤ 16 µs or ≤ 32 µs bucket at depth 32) but
  happens while the child runs. Prefetch hides most of it, at a higher tail.
- **Copying files is cheaper than it sounds** when the state is only a small repository. The fork is what keeps live
  processes, caches and anything outside the copied paths.

## Quick start

Linux with KVM (developed on WSL2 Ubuntu 24.04), Rust stable, Python 3.12, btrfs for the data directory. Windows and WSL2
setup is in [`scripts/README.md`](scripts/README.md).

```bash
bash scripts/get_firecracker.sh            # Firecracker v1.18.0 + snapshot-editor into ~/.local/bin
bash scripts/setup_storage.sh              # btrfs loop fs at ~/forkvm-data (sudo)
bash scripts/build_image.sh base           # guest kernel + rootfs with the guest agent
bash scripts/check_env.sh                  # every line should say PASS

cargo test --workspace                                                   # no KVM needed
sg kvm -c "FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm -- --nocapture"   # boots real microVMs
```

Orchestrator and SDK:

```bash
cargo build --release -p forkvm-orch
sg kvm -c "target/release/forkvm-orch --data ~/forkvm-data --listen 127.0.0.1:7878"
python3 -m venv .venv && .venv/bin/pip install -e python/forkvm_sdk
```

```python
from forkvm_sdk import Client

c = Client()                                  # http://127.0.0.1:7878
env = c.create_env("base")
c.sh(env, "echo hello > /root/state")
fork = c.fork(env, 4)                         # 4 copy-on-write clones of the running VM
print([c.sh(e, "cat /root/state").stdout for e in fork.envs])
```

Demo (about 5 s after the build; the very first run also cold-boots the base VM): `bash scripts/demo.sh`. It starts a VM, starts a live counter process, forks it 4 ways and shows each
child diverge while its copy of the process keeps counting.

Experiments: [`RUNBOOK.md`](RUNBOOK.md) lists every command with expected runtimes. Analyses:
[`RQ3_ANALYSIS.md`](results/wsl2-nested/RQ3_ANALYSIS.md), [`RQ3A_ANALYSIS.md`](results/wsl2-nested/RQ3A_ANALYSIS.md).
Design: [`SPEC.md`](SPEC.md), [`ARCHITECTURE.md`](ARCHITECTURE.md) (decisions and ADRs), [`MILESTONES.md`](MILESTONES.md).

## Limits

- **One host, nested virtualization.**
  - Every number comes from one laptop under Hyper-V.
  - Fault-path and boot costs are inflated.
  - Nothing was measured on bare metal.
  - Docker and CRIU baselines could not run on this host, so no container comparison is made.
- **Firecracker Diff snapshots are a developer preview** in the pinned version.
- **Small samples in places.**
  - RQ3a uses 10 repetitions per point (not 30) and runs two of its baselines once.
  - RQ3 is a pilot with 10 tasks and one 7B model.
- **RQ3a traces** come from one model on 4 tasks. The traces whose files change along the way are ≤ 24 steps long; the long
  ones barely change files.
- **Fidelity checks use a proxy.** A sentinel process stands in for live agent state.
- **Not built:** layer compaction, durability across host crashes beyond crash-consistent recovery, multi-host placement.

## Related work

- **Firecracker** snapshots: this work builds on Full and Diff snapshots and the userfaultfd memory backend.
- **REAP** (Ustiugov et al., ASPLOS 2021): records a function's working set and prefetches it on snapshot restore. ForkVM's
  prefetch has the same aim for forked children.
- **Catalyzer** (Du et al., ASPLOS 2020): restores sandboxes from checkpoints on demand and forks warm sandboxes for
  serverless start-up.
- **SnowFlock** (Lagar-Cavilla et al., EuroSys 2009): VM fork for cloud computing, cloning a VM to many hosts and fetching
  state lazily.
- **Potemkin** (Vrable et al., SOSP 2005): flash cloning and delta virtualization of VMs for a large honeyfarm.
- **CRIU**: checkpoint/restore of Linux process trees, used by container checkpointing.
- **Agent sandboxes:** hosted code-execution sandboxes for agents, several built on microVMs. ForkVM asks what forking
  mid-trajectory costs in such a sandbox.
- **Tree-search agents** such as LATS (Zhou et al., 2023): search over agent trajectories. ForkVM lets each tree node be a
  full machine state.

## How AI tools were used

- **What the assistant did:** an AI coding assistant wrote most of the code, tests, scripts and initial drafts of the
  documents.
- **What the author did:** directed the work, reviewed it and made the decisions. That covers the design (decisions D1–D9
  and every ADR), the research questions, the experiment plans and analysis plans (fixed before the data), and every
  amendment and accept/reject call. Those decisions are recorded in `ARCHITECTURE.md` and `HANDOFF.md`.
- **Guards on the numbers:** each one comes from a harness run committed under `results/`, with its source listed in
  `docs/CLAIMS.md`.
  - Acceptance tests are run three times before a milestone counts as done.
  - Measurements that could be compromised were marked invalid and redone, never edited. Examples: host sleep, standby
    spells, aborted runs.
- **The model in RQ3** (`qwen2.5-coder:7b`, run locally) is the subject of the experiment, not a development tool.
