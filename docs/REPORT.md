# ForkVM report: outline

Headings, the claims each section makes (ids from [`CLAIMS.md`](CLAIMS.md)) and the figures or tables it uses. No prose
yet. Figures are PNGs regenerated locally and not committed:
- `python3 scripts/plot.py results/wsl2-nested`: one figure per CSV (RQ1, RQ2, baselines, ckpt-stall).
- `.venv/bin/python scripts/plot.py rq3 results/wsl2-nested/rq3`
- `.venv/bin/python scripts/plot.py rq3a results/wsl2-nested/rq3a`

## 1. Introduction
- Problem: agents explore by trying alternatives; a sandbox that can branch a running machine state lets them do so without
  replaying the steps that led there.
- Questions: RQ1 fork latency and memory; RQ2 cost vs fork-tree depth; RQ3 does tree search over forked states solve more
  tasks at a matched token budget; RQ3a what does branching real agent states cost, and with what fidelity, against the
  alternatives.
- Claims to state: R1.1, R2.1, A.1, A.2, R3.1 (one line each, with the host caveat).
- Figure: README key figure (A.9) or `rq3a-latency-vs-step.png`.

## 2. Background
- 2.1 Firecracker snapshots (Full, Diff; File and userfaultfd memory backends; developer-preview status).
- 2.2 Copy-on-write building blocks: reflink disks, `MAP_PRIVATE`, userfaultfd.
- 2.3 Agent sandboxes and tree-search agents.
- No claims.

## 3. Design
- 3.1 Fork = Diff checkpoint + N spawns; the checkpoint order (ADR-004, I8) and the parent stall.
- 3.2 Layered memory chain and the page server: table lookup, 16-page read-ahead on a fault; optional prefetch of the
  pages in a fault trace recorded from an earlier child of the same node (ADR-006; RQ2 s-table-pf only; the orchestrator
  records no traces); fork of a fork.
- 3.3 Disks: reflink copies; durability and crash-consistent recovery (ADR-007, ADR-010).
- 3.4 PostFork: clone identity (env id, clock, RNG reseed).
- 3.5 Orchestrator and SDK (the nine routes, ARCHITECTURE §8); flatten policy.
- 3.6 Agent layer: IR-N, tree search (ARCHITECTURE §9, ADR-012), harness v2.2.
- Figure: architecture diagram (to draw; from ARCHITECTURE §2–§4).
- No measured claims (design only).

## 4. Evaluation setup
- Host and pinned versions (CLAIMS.md header); nested virtualization; statistics (warm-up, type-7 percentiles, bootstrap CIs,
  ratio of medians, the "different in both runs" rule).
- Integrity rules: aborted and standby-affected runs are invalid and redone, never edited (A.8; HANDOFF "Overnight runs").
- Table: runs used per RQ with their result files (from CLAIMS.md).
- Why fork times differ between sections (one line, claim R2.6): children per fork (RQ1 1 or 16; RQ3a 4), memory changed
  before the fork (RQ1 idle; RQ2 16 MiB per level; RQ3a real agent state), prefetch (RQ2 s-table-pf only).

## 5. RQ1: fork latency, memory and density
- Claims: R1.1, R1.2, R1.3, R1.4, R1.5, R1.6, R1.7.
- Figures: `rq1-latency-20261118T055320Z.png`, `rq1-memory-20261117T182223Z.png`, `rq1-density-20261117T182956Z.png`,
  `baselines-20261117T173153Z.png`.
- Table: fork_ms p50/p99 by scheme × guest size × fan-out (HANDOFF "M6 full runs", RQ1 headline).
- Trade-off to state: Uffd copies defeat page sharing (R1.5, R1.6).

## 6. RQ2: fork cost vs tree depth
- Claims: R2.1, R2.2, R2.3, R2.4, R2.5, R2.6; the s-full resolution (CLAIMS.md, "The s-full figure").
- Figure: `rq2-depth-20261119T181423Z.png`.
- Table: the five schemes at d=1 and d=32 (fork p50/p99, bytes written, first exec, fault buckets).
- Also: parent stall from `ckpt-stall` (only if a row is added to CLAIMS.md first).

## 7. RQ3a: branching real agent states
- 7.1 Method: replayed traces (ADR-019, amendments 1–2), the five mechanisms, measures, the sentinel, repetitions.
- 7.2 Latency: claims A.1, A.2, A.3, A.4. Figure `rq3a-latency-vs-step.png`; table of contrasts (rq3a_report.md).
- 7.3 Cost: claims A.6, A.7. Figure `rq3a-memory-per-child.png`.
- 7.4 Fidelity: claim A.5; fidelity table (RQ3A_ANALYSIS.md §5).
- 7.5 Integrity: claim A.8 (interruption, standby rule, redone points).

## 8. RQ3: tree search vs independent rollouts (pilot)
- Claims: R3.1, R3.2, R3.3, R3.4.
- Figures: `rq3-resolved-vs-budget.png`, `rq3-per-task-heatmap.png`.
- Tables: paired differences (RQ3_ANALYSIS.md §2.2, §7.2).
- State: pre-registered vs post-hoc; the original search stopped early (empty frontier after 3 expansions, 7–27 % of its
  budget used, never past depth 1; R3.2); the post-hoc corrected rerun (ADR-018) also found no difference (R3.3).

## 9. Limitations and threats to validity
- One host, nested virtualization, no bare metal; Docker/CRIU not runnable (R1.7).
- Sample sizes (RQ3a 10 reps, a2/a one run; RQ3 pilot of 10 tasks, one 7B model).
- RQ3a trace set (one model, 4 tasks, short diverging traces); the sentinel as a proxy.
- Diff snapshots are a developer preview.
- Not built: compaction, multi-host, durability beyond crash-consistent recovery.

## 10. Related work
- Firecracker snapshots, REAP, Catalyzer, SnowFlock, Potemkin, CRIU, agent sandboxes, LATS and tree-search agents (README
  "Related work"; citations to complete).
- Closest work, with the overlap stated plainly (README "Related work"; numbers cited in CLAIMS.md "Cited from other
  papers", not compared with ours):
  - DeltaBox (arXiv 2605.22781, SIGOPS ATC 2026): file + process checkpoint/rollback inside one Firecracker VM, branches
    share the VM. Same goal; ForkVM forks the whole VM instead.
  - Shale (arXiv 2612.20824): forkable microVMs with layered storage co-virtualized with memory; chained forks with flat
    latency. Largest overlap (whole-VM fork, fork of fork, RQ2's question); differs in contribution (storage, density)
    vs ForkVM's userfaultfd memory chain and real-agent-state measurement.
  - Returning to Development States (arXiv 2610.13841): search over full sandbox snapshots vs independent retry at a
    matched budget; retry won on file-centric tasks. Closest to RQ3, with a similar outcome; shows where full state
    matters (state outside the repository), which Tier A does not exercise.

## 11. Conclusion
- Restate A.1/A.2 and R1.1 with their trade-offs (R1.5, A.6) and the RQ3 null result (R3.1).

## Appendix
- A. Reproduction: RUNBOOK.md, analysis commands, raw archives.
- B. Demo transcript (`scripts/demo.sh`).
