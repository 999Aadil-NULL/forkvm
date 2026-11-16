# ForkVM — Specification

**One line:** millisecond `fork()` for AI-agent sandboxes on Firecracker microVMs, with deep fork trees, and a tree-search agent that branches over full machine states.

Read order for any new session: `SPEC.md` → `ARCHITECTURE.md` → `MILESTONES.md` → `HANDOFF.md`.

## 1. Problem

Coding and computer-use agents are trained (RL) and run (inference-time search) inside isolated sandboxes. Two costs dominate at scale:

1. **Environment creation.** Every rollout boots a container or VM and re-creates the task state (clone repo, install deps, warm caches). For short rollouts this is a large share of wall-clock time.
2. **No branching.** Search wants "from this exact machine state, try k different next actions". Without a state fork, each branch must replay the whole prefix. Replay is slow and, for non-deterministic tools (network, time, random, build caches), it does not even reproduce the same state.

Text-only tree search (re-prompting from a shared transcript) avoids neither cost, because the machine state behind the transcript still has to exist once per branch.

**ForkVM** makes the machine state itself forkable: a running microVM (memory, disk, devices, processes) becomes N copy-on-write children, and children can be forked again to arbitrary depth.

## 2. Research questions

| RQ | Question | Primary metric |
|----|----------|----------------|
| **RQ1 Fork cost** | How cheaply can a full microVM be forked? | Fork latency p50/p99 (ms) to "child answers `ping`"; per-clone memory (PSS, MiB); max concurrent clones in a fixed RAM budget. Swept over guest memory size (256 MiB–2 GiB), fan-out N (1–64), and dirty-set size. |
| **RQ2 Deep trees** | Does a layered chain (diff snapshots + userfaultfd page server) keep fork cost flat as depth grows? | Fork latency and bytes written per fork versus depth d = 1…32; fault service time p50/p99; time-to-first-exec after fork. |
| **RQ3 Branching helps agents** | At a matched budget, does tree search over forked states beat independent rollouts? | Resolved rate of the **single selected patch** at token budget B (see §5). Secondary: oracle any-pass rate, wall-clock, VM-seconds. |

### RQ2 systems under comparison

| ID | Scheme | Fork writes | Restore backend |
|----|--------|-------------|-----------------|
| S-full | Full snapshot at every fork | all guest memory | File (MAP_PRIVATE) |
| S-rebase | Diff snapshot, then `snapshot-editor edit-memory rebase` into a per-node full file | dirty pages + full-file copy/merge | File |
| S-walk | Diff snapshot → layer; pager walks the chain per fault | dirty pages | Uffd |
| S-table | As S-walk, with a flattened owner table (O(1) per fault) | dirty pages + table copy | Uffd |
| S-table+pf | As S-table, plus working-set prefetch | dirty pages + table copy | Uffd |

Hypothesis: S-full and S-rebase cost O(guest memory) per fork at every depth; S-walk fork cost is flat but fault latency grows with depth; S-table is flat in both.

### RQ1 baselines

- Firecracker cold boot to agent-ready.
- Docker `create` + `start` of an equivalent image.
- Docker + CRIU checkpoint/restore (if CRIU works under WSL2; otherwise report as "not runnable" with the error, do not drop silently).
- Firecracker full-snapshot restore with a **full memory-file copy per clone** (the naive clone).
- ForkVM depth-1 fork (File backend, shared page cache).
- ForkVM deep fork (Uffd chain).

## 3. What success looks like

Minimum publishable result (workshop paper / strong portfolio project):

1. A working `fork(env, n)` with fork-of-fork, passing the state-equivalence and isolation tests in `MILESTONES.md` (M2–M4).
2. RQ1/RQ2 plots from the harness, reproducible with one command, on WSL2-nested and (if a machine is available) bare metal.
3. RQ3 result on the Tier A task suite with a clearly stated budget. A negative RQ3 result (branching does not help at this budget) is still reportable if RQ1/RQ2 are solid.

Stretch: prefetch (S-table+pf), background flattening, Tier B tasks, egress networking for clones.

## 4. Metrics — exact definitions

- **Fork latency:** time from the orchestrator receiving `fork(env, n)` to all n children having answered an agent `Ping` over vsock. Also report the breakdown: pause, snapshot write, layer ingest, per-child spawn, snapshot load, resume, first ping.
- **Parent stall:** time the parent is paused during a fork.
- **Per-clone memory:** PSS of the Firecracker process (from `/proc/<pid>/smaps_rollup`) after a fixed workload (idle; and "run test suite"). For Uffd clones also report pager RSS divided by clones served.
- **Fault service time:** time from reading a `uffd_msg` to `UFFDIO_COPY` returning, measured inside the pager.
- **Bytes written per fork:** allocated blocks (`st_blocks`) of all new files created by the fork.
- All latency results: ≥ 30 repetitions, report p50/p99 and the raw CSV. Every figure is labelled with the host type (`wsl2-nested` or `bare-metal`).

## 5. RQ3 protocol — "matched budget"

- **Budget B** = total billed LLM tokens (prompt + completion) per task, as reported by the endpoint. It is the binding constraint for both methods. Each method also gets the same cap on environment steps (S_max) and wall-clock (T_max) so neither can win by exhausting something unmetered.
- **Independent rollouts (IR-N):** N rollouts from the initial state, different sampling seeds, each a linear ReAct-style loop. Rollouts run until budget B/N each is spent or the agent submits.
- **Tree search (TS):** the algorithm in `ARCHITECTURE.md` §9, with total budget B.
- **Selection is part of the method.** Both methods must output exactly one patch, chosen using only signals the agent can see (visible tests, exit codes, optional self-evaluation whose tokens count against B). The primary metric is the hidden-test pass rate of that one patch. "Any candidate passes hidden tests" is reported only as a secondary oracle number.
- **Controls:** same model, temperature, prompt templates, tool set, and task images. Report mean ± 95% bootstrap CI over tasks, with ≥ 3 seeds per (task, method, budget). Sweep B over at least three values.

## 6. Task suite

- **Tier A (primary, 30 tasks).** ~10 real, pure-Python, permissively licensed repositories pinned by commit and baked into the rootfs image. Each task is an injected multi-line bug (hand-written or mutation-derived, then human-filtered) with a natural-language issue text. Tests are split into *visible* (given to the agent) and *hidden* (the grading set, including the tests that expose the bug). Fully offline.
- **Tier B (stretch, ~10 tasks).** SWE-bench-Lite instances whose environments are pure-Python and fit in the rootfs, pre-installed at image build time.

Rationale: Tier A is reproducible on a laptop with no network and gives enough tasks for confidence intervals; Tier B answers "does it transfer to a recognised benchmark".

## 7. Threats to validity

- **Nested virtualization.** WSL2 runs KVM nested under Hyper-V. EPT-violation and page-fault paths are much slower than bare metal, which inflates Uffd fault costs relative to File-backed restore. All absolute numbers are labelled; conclusions should rest on trends (scaling with depth/memory), and bare-metal reruns are a stated follow-up.
- **Diff snapshots are "developer preview"** in the pinned Firecracker release. Behaviour may change; the version is pinned and facts are verified by experiment (see `HANDOFF.md`).
- **Uffd copies defeat page sharing.** `UFFDIO_COPY` gives each clone a private copy of every page it touches, whereas File-backed clones share clean pages through the page cache. RQ1 must report both, and ARCHITECTURE §4.5 describes the flattening policy that trades one for the other.
- **Injected bugs are easier than real ones.** Tier B partially addresses this.
- **Selection leakage.** Using hidden tests to pick the final patch would favour whichever method produces more candidates. The protocol forbids it.
- **Small models.** A weak local model may be unable to solve tasks under any strategy, flattening differences. Report the model used; if all rates are near 0 or 1, change task difficulty rather than the protocol.
- **Timer/clock artefacts after restore** can cause spurious test failures (timeouts, TLS). Mitigated by clock fix-up; measured by a "restore-only" control run of each task's test suite.

## 8. Non-goals

- Multi-host / distributed forking, live migration.
- GPU passthrough into microVMs.
- Security hardening for hostile guests beyond Firecracker's defaults (no jailer in v1; noted as future work).
- Windows-native execution. Everything runs in WSL2 Linux.
