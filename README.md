# ForkVM

ForkVM forks a running Firecracker microVM into N copy-on-write children: memory, disk and live processes included.
It is built for AI-agent sandboxes. An agent can branch from any point of its trajectory and continue several ideas from
the same machine state, without replaying the steps that led there. Branches can be forked again, so the states form a
tree.

- **Memory** is checkpointed as layered Diff snapshots. Children load it lazily through a userfaultfd page server, which
  reads each faulting page (plus a 16-page read-ahead) from the layer that last wrote it. Optionally, a spawn prefetches
  only the pages in a fault trace recorded from an earlier child of the same snapshot. Pages not in that trace still load
  on demand. Only RQ2's s-table-pf scheme uses prefetch; the orchestrator records no traces.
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
- The original tree search stopped early. Every run ended with an empty frontier after 3 expansions, having used
  7–27 % of its token budget on average, and it never went past depth 1.
- A post-hoc rerun with that stopping behaviour corrected (ADR-018, not pre-registered) used its budget, but still
  found no difference at any budget.
- So the pilot does not test deep branching.

Why the fork times above differ: RQ1 forks 1 child (113 ms) or 16 of an idle guest; RQ2 forks 1 child after
16 MiB of memory changed per level, 148 ms with prefetch and 179 ms without (s-table); RQ3a forks 4 children of a
real agent state without prefetch and waits for all 4 to answer (178–279 ms).

### Trade-offs

- **Memory sharing vs fork speed.** Lazy loading through userfaultfd copies pages into each child, so children do not
  share page cache.
  - Idle clones use 69 MiB each against 33 MiB for File-backed full-snapshot clones.
  - A 2 GiB budget holds 28 clones against at least 64.
  - In RQ3a, a ForkVM child's memory grows from 9 to 90 MiB once it runs its next step (full-snapshot child: 11 to 42 MiB).
- **Cost moves after the fork.** Fault handling is cheap per page (median in the ≤ 16 µs or ≤ 32 µs bucket at depth 32) but
  happens while the child runs. Prefetching a recorded trace moves much of it off the critical path, at a higher tail.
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

Demo (about 5 s after the build; the initial run also cold-boots the base VM): `bash scripts/demo.sh`. It starts a VM, starts a live counter process, forks it 4 ways and shows each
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

Three recent papers are the closest to ForkVM. DeltaBox's and Shale's timings come from multi-socket
servers, not a nested-virtualization laptop, so they are not compared with ours.

- **DeltaBox** (Dong et al., arXiv 2605.22781, SIGOPS ATC 2026)
  - *What it does:* checkpoint and rollback of an agent sandbox's files and process state, for tree search and RL
    fan-out. DeltaFS checkpoints files by freezing the writable overlayfs layer and inserting a new one. DeltaCR restores
    process state by forking from a frozen template process, with a CRIU lazy-pages fallback.
  - *Where it runs:* inside one Firecracker microVM, and the branches of a task share that VM.
  - *Reported:* on SWE-bench, 10.83 ms of checkpoint work hidden under inference and a mean 1.86 ms rollback.
  - *Overlap:* the same goal, branching agent state including live processes for search. The difference is the unit:
    DeltaBox branches processes inside one guest, while ForkVM forks the whole VM, so each branch has its own kernel and
    VM isolation.
- **Shale** (Liu et al., arXiv 2612.20824, preprint)
  - *What it does:* forkable Firecracker microVM sandboxes for agents. It forks guest memory copy-on-write from RAM
    snapshots and contributes the storage side: it maps layered root-filesystem images into guest-physical space and
    redirects writes to private files through file-backed DAX copy-on-write.
  - *Reported:* 24.2 ms single-fork readiness, 75.7 ms for 100 concurrent forks, and flat 17.3 ms fork latency across
    chained forks.
  - *Overlap:* the largest of the three. Both fork whole microVMs for agents, including forks of forks, and both report
    fork cost staying flat along a chain (our RQ2). Shale's contribution is storage and host density; ForkVM's is a
    layered memory chain served by userfaultfd, measured on real agent states (RQ3a).
- **Returning to Development States** (Graviet and Shah, arXiv 2610.13841, preprint, not peer reviewed)
  - *What it does:* Go-Explore-style search over full Daytona sandbox snapshots for coding agents on Terminal-Bench 2.0.
    It restores saved states; it does not measure fork cost.
  - *Reported:* at a matched budget (5 tasks × 5 seeds, 1M tokens), independent retry solved 17/25 and snapshot branching
    6/25. On a task whose progress lives in a database outside git, a full snapshot restore solved 4/5, against 0/5 from
    a clean start or the git diff.
  - *Overlap:* the closest to our RQ3, search over full machine states against independent attempts at a matched budget.
    It also finds no gain on file-centric tasks. It shows where full state matters (state outside the repository), which
    our pure-Python Tier A tasks do not exercise.
