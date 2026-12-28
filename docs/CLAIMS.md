# Claims table

Every number that may appear in the README, report, demo or a résumé line, with the file it comes from, the conditions
it holds under, and the caveat that travels with it. A number not in this table is not published. All runs are on one
host, labelled `wsl2-nested`: Windows 11 laptop (i7-14650HX, 24 vCPUs), WSL2 Ubuntu 24.04 (kernel 6.18.58.1), nested KVM,
Firecracker v1.18.0, btrfs loop-file data fs. WSL memory was 7 GiB for RQ1/RQ2 (November 2026) and 11 GiB for RQ3/RQ3a.
Statistics: warm-up rows dropped; p50/p99 are type-7 percentiles; CIs are 95 % percentile bootstrap (`scripts/plot.py`,
`agent.analyze`, `agent.rq3a_report`).

Common caveat for every latency: **nested virtualization under Hyper-V on one laptop; absolute values are not bare-metal
values.** Comparisons between schemes measured in the same run are what these numbers support.

## RQ1: fork latency, memory per clone, density

Source `results/wsl2-nested/rq1-latency-20261118T055320Z.csv` (3 warm-up + 30 reps per cell, 0 error rows; fan-out 32/64
capped on this host and not reported). Fork = `Env::fork` call until every child answers after PostFork.

| id | claim | number | conditions | caveat |
|---|---|---|---|---|
| R1.1 | ForkVM fork (diff-uffd) latency does not grow with guest memory size | p50 **104–116 ms** at n=1 for 256 MiB–2 GiB; 512 MiB: **113 / 142 ms** (p50 / p99) | idle guest, 1 child | lazy loading: the cost moves to page faults after the fork (see R1.5, A.6) |
| R1.2 | A full-snapshot fork (full-file) grows with guest size | p50 **266 ms** (256 MiB) → **681 ms** (512 MiB) → **2 858 ms** (2 GiB) | same run, same conditions | full-file at 512 MiB is slower at n=1 (681) than at n=4 (433); not explained |
| R1.3 | 16-way fork of a 512 MiB guest | diff-uffd **438 / 1 040 ms**; full-file **918 / 3 277 ms** | idle guest | n=16 is the largest uncapped fan-out on this host |
| R1.4 | Cost of the HTTP orchestrator path | `POST /envs/{id}/fork` p50 **143 ms** vs 113 ms in-process at n=1 (≈ 30 ms) | 512 MiB, n=1 | |
| R1.5 | Memory per clone (PSS median, 8 clones of 512 MiB) | diff-uffd **69.1 MiB** idle, **86.7 MiB** running Python; full-file **33.1 / 50.1 MiB** | `rq1-memory-20261117T182223Z.csv`, 240 samples per cell | **trade-off:** userfaultfd copies pages into each clone, so clones do not share page cache; full-file clones do |
| R1.6 | Density in a 2 GiB budget | diff-uffd **28 clones** (budget-bound, 5/5 reps); full-file **64** (the run's max-clones stop, so a lower bound) | `rq1-density-20261117T182956Z.csv`, 512 MiB clones | consequence of R1.5; full-file wins on density |
| R1.7 | Reference points | cold boot to first agent reply p50 **1 662 ms**; naive full copy (`cp` of 512 MiB + restore) **349 ms**; spawn from a Full node (File) **70 ms**; spawn from a depth-8 Diff chain (Uffd) **59 ms** | `baselines-20261117T173153Z.csv`, 30 reps | spawn-only times (no checkpoint); Docker and Docker+CRIU **not runnable** on this host (reasons in the CSV): no container comparison is claimed |

## RQ2: fork cost vs tree depth

Source `results/wsl2-nested/rq2-depth-20261119T181423Z.csv`, the only valid full RQ2 run: 3 warm-up + 30 chains × 5
schemes × depth 32, 512 MiB guest, 16 MiB dirtied per level, all 5 schemes interleaved in one run, WSL memory 7 GiB,
clean tree at `5a7b2f1`. Fork = checkpoint (+ rebase) + spawn of one child.

| id | claim | number | conditions | caveat |
|---|---|---|---|---|
| R2.1 | Layered-snapshot fork cost stays flat with depth | s-table-pf p50 **148 ms** at d=1, **140 ms** at d=32 (p99 262 / 222) | as above | fault-time quantiles are log2-bucket upper bounds, not exact |
| R2.2 | Full-snapshot fork (s-full) | p50 **766 ms** at d=1 (p99 1 540), **839 ms** at d=32 (p99 1 946) | as above | see "s-full figure" below |
| R2.3 | Bytes written per fork | **33.5 MiB** (layered schemes) vs **512 MiB** (s-full) at d=32, ≈ 15× fewer | median, d=32 | depends on the 16 MiB dirtied per level |
| R2.5 | Page-fault service time | median fault in the **≤ 16 µs** bucket (s-walk, s-table) and **≤ 32 µs** (s-table-pf) at d=32; p99 ≤ 64 µs and ≤ 8 192 µs | median of per-run bucket bounds | log2 buckets, not exact values |
| R2.6 | Why fork times differ between RQs | RQ1 113 ms (1 idle child); RQ2 148 ms with prefetch, **179 ms** without (s-table, p50 d=1; 1 child, 16 MiB changed per level); RQ3a 178–279 ms (4 children, real agent state, no prefetch) | as in each row's source | different children per fork, memory changed and prefetch; not one comparison |
| R2.4 | First exec after fork | s-table-pf **55 ms** vs s-full **125 ms** p50 at d=32 | | prefetch moves fault time off the critical path; s-table-pf's remaining faults have a larger p99 bucket (≤ 8 192 µs) |

### The s-full figure: 766 ms, not 513 ms or "≈ 840–880 ms"

- **766 ms** (p50, depth 1) and **839 ms** (p50, depth 32) are the published s-full values, both from the valid run above.
- **513 ms** is s-full depth 1 in `rq2-depth-20261118T065854Z.csv`, a run **aborted** when the host slept after 30 of 33
  chains (HANDOFF "Overnight runs": do not use). It must not be published or used as a baseline. ADR-019 amendment 2, HANDOFF
  and `RQ3A_ANALYSIS.md` had called it a published value; corrected with this table.
- **≈ 840–880 ms** is not an s-full depth-1 value: 839 ms is s-full at depth 32 and 878 ms is s-rebase at depth 32.
- The storage checks (`results/storage-check/`, `results/storage-check-awake/`; 1 885 and 542 ms) use `--quick` (depth 4, 2
  schemes, 1 + 2 chains per run, 11 GiB WSL memory) and are not comparable like for like with R2.2; they are not published as
  RQ2 numbers. What they support: the 2.5× slowdown seen in the first check (taken during a night of standby spells) did not
  reproduce with the laptop awake (542 ms median, 454–802, n=10). November `--quick` runs (`results/wsl2-nested-quick/`,
  uncommitted tree, 7 GiB, 3 × 2 chains) gave 412–438 ms; a difference of that size cannot be established or excluded.

## RQ3: tree search vs independent rollouts at a matched token budget (pilot)

Source `results/wsl2-nested/RQ3_ANALYSIS.md` (tables rebuilt by `agent.analyze` from `results/wsl2-nested/rq3/`). 10 Tier A
tasks (injected bugs in 5 pure-Python repositories), `qwen2.5-coder:7b` (Q4_K_M, Ollama, 8k context), budgets 50k/100k/200k
tokens, 3 seeds, 360 cells, 0 failed.

| id | claim | number | conditions | caveat |
|---|---|---|---|---|
| R3.1 | No difference between tree search and IR-1/4/8 was detected | all **9/9** paired-difference CIs include 0 (TS − IR-N from −0.03 to −0.20) | pre-registered analysis | pilot scale (10 tasks, SPEC asks 30); wide CIs; not evidence of equality |
| R3.2 | Tree search never went past depth 1 | 90/90 cells stopped on an empty frontier after 3 expansions; 7–27 % of B used | original TS (harness v2.2) | the comparison is TS *as configured*, not branching vs no branching |
| R3.3 | Post-hoc follow-up (TS-persist, ADR-018) | still **no difference detected** at any budget; point estimates 0.03–0.07 closer to IR | not pre-registered; report beside R3.1, not instead | |
| R3.4 | Resolved rates | IR-4 at 100k **0.67 [0.37, 0.90]**; TS at 100k **0.57 [0.27, 0.87]** (full grid in §2.1) | task-mean, bootstrap over tasks | one 7B model; injected bugs are easier than real ones |

## RQ3a: branching real agent states (replayed RQ3 traces)

Source `results/wsl2-nested/RQ3A_ANALYSIS.md` and `results/wsl2-nested/rq3a/rq3a_report.{md,json}` (raw rows in
`rq3a/raw.tar.xz`; invalid points in `rq3a/invalid.json` left out). 5 traces, 26 branch points, 4-way branching; (b), (c),
(a3) 10 measured reps in each of two runs; (a2) 10 reps in run 1; (a) 3 reps in run 1. 2026-12-28.

| id | claim | number | conditions | caveat |
|---|---|---|---|---|
| A.1 | ForkVM branch latency stays flat along the trajectory | (c) **178–279 ms** median per (trace, point, run), steps 1–60 | branch call until all 4 children answer | 10 reps per cell (not 30, ADR-019 am. 2) |
| A.2 | ForkVM vs a shared full snapshot | c/b **0.15–0.27** (≈ 4–7× faster); called different at **26/26** points (CI excludes 1 in both runs) | (b) = one Full snapshot shared by 4 children, the stronger baseline | |
| A.3 | ForkVM vs copying the repo into fresh VMs from a base node | c/a3 **0.11–0.67**; different at **25/26** points (not at L2 step 20) | (a3) copies files only, loses live processes (see A.5) | (a3) is cheapest on small repositories (L1, L2) |
| A.4 | Replay-based alternatives grow with trajectory length | (a2) base node + replay **1.3–84 s**; (a) cold boot + replay **3.1–86 s** (L1 step 60 ≈ 84 s) | one run, descriptive | replay times include the trace's test runs |
| A.5 | Fidelity | (c) and (b) children match the parent on every check in 2 080/2 080 children (b: 1 process-list miss, a transient `sort`); (a3) keeps files but no live process (0/2 080 sentinel) | non-planted children | the sentinel is a proxy for live state; every next-step mismatch is at L2 step 20 in every mechanism (the trace's own nondeterminism) |
| A.6 | Memory per child grows after the first step for ForkVM | (c) PSS **8.9 → 90.3 MiB** (median over points) from ready to after the next step; (b) **11.1 → 41.6 MiB**; (a3) **31.7 → 64.4 MiB** | 200 ms after ready / after the next step | **trade-off:** lazy loading makes ready-time PSS understate memory; (b) shares page cache via `MAP_PRIVATE` |
| A.7 | Bytes written per branch | (c) **7–11 MiB**, (b) **512 MiB**, (a3) 0.6–19.5 MiB | | |
| A.9 | README key figure (L1, run 1, medians) | step 1/10/30/60: (c) 198/209/192/196 ms; (a3) 402/440/426/421; (b) 1 204/1 154/1 162/1 199; (a2) 3 072/11 820/35 623/84 159 | `rq3a_report.json` latency rows, trace L1, run 1 | one trace, one run; other traces in the report |
| A.8 | Integrity of the run | 0 error rows; 4 points invalid (host standby or reboot) and redone in full; standby check over all 53 valid points: no other overlap | | the laptop slept and rebooted during run 1 (HANDOFF) |

## Cited from other papers (not our measurements; never compared with ours)

| paper | numbers cited | where in the paper |
|---|---|---|
| DeltaBox (Dong et al., arXiv 2605.22781v3, SIGOPS ATC 2026) | 10.83 ms checkpoint work hidden under inference; mean 1.86 ms rollback (SWE-bench) | abstract |
| Shale (Liu et al., arXiv 2612.20824v1) | 24.2 ms single-fork readiness; 75.7 ms for 100 concurrent forks; flat 17.3 ms across chained forks | §1 |
| Returning to Development States (Graviet and Shah, arXiv 2610.13841v1) | retry 17/25 vs snapshot branching 6/25 (5 tasks × 5 seeds, 1M tokens); full snapshot 4/5 vs clean start and git diff 0/5 on a database task | §1, Table 1, Fig. 4 |

## Not published

- Pilot timings (RQ3a pilots 1 and 2; pilot 2 overlaps standby), the aborted runs listed in HANDOFF, storage checks as RQ2
  values, `ckpt-stall` development runs, and any number computed from fewer reps than stated above.
