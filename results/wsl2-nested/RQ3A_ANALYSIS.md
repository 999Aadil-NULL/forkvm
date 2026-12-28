# RQ3a analysis: branching replayed agent states (ADR-019 + amendments 1–2)

Model-independent: recorded RQ3 traces (`qwen2.5-coder:7b`, harness-v2.2) are replayed with `RecordedLLM`, no endpoint.
Host `wsl2-nested` (Windows 11, WSL2, nested KVM; labelled, SPEC §7). 5 traces (D1, D3, D4, L1, L2), 26 branch points, 4 children per
branch. (b), (c), (a3): 3 warm-up + 10 measured per point in each of two full runs; (a2) 10 in run 1; (a) 3 in run 1.
Runs on 2026-12-28 with one binary (`forkvm-bench` sha256 a5aabe1e…, built from `1672994`).

Reproduce (no VM): `PYTHONPATH=python/forkvm_sdk:python python3 -m agent.rq3a_report --invalid results/wsl2-nested/rq3a/invalid.json
results/wsl2-nested/rq3a <the six CSVs below>` after extracting `results/wsl2-nested/rq3a/raw.tar.xz`. Full tables:
[`rq3a/rq3a_report.md`](rq3a/rq3a_report.md) (+ `.json`). Figures (PNGs, not committed): `.venv/bin/python scripts/plot.py rq3a results/wsl2-nested/rq3a` → `rq3a-latency-vs-step.png`, `rq3a-memory-per-child.png`.

## 1. Integrity

| check | result |
|---|---|
| inputs | run 1: `rq3a-run1-20261227T233911Z` (partial, all invalid), `-part1` (D1 10, 20, 24), `-part2` (D3, D4, L1, L2), `-part3` (D1 1, 5 redone), `-part4` (D1 10 redone); run 2: `rq3a-run2-20261228T052916Z` (all 26 points) |
| points in the analysis | 26 / 26 in each run, each from exactly one valid CSV |
| left out (raw rows kept, `rq3a/invalid.json`) | 4 points, all D1 of run 1: partial CSV points 1 and 5 (power log), point 10 (interrupted by the host reboot); part1 point 10 (overlaps standby 02:46:19–21 UTC). All redone in full. |
| standby rule (ADR-019 am. 2) | `agent.rq3a_standby` over every status file and CSV of the valid runs: 53 points checked, 0 problems, 1 overlap (part1 D1 10, already invalid); no standby spell after 02:46:21 UTC |
| error rows | 0 (9 776 rows, 7 592 measured child rows) |
| Firecracker processes left after each run | 0 |
| planted faults | not in the full run (by plan); detected in pilot 1, pilot 2 and the KVM test |

Disclosed: run 1 D1 points are measured in different bench calls from the rest of run 1 (each call rebuilds base and parent nodes;
every rebuild in every call: 0 actions disagreed with pass 1); pilot 2's timings are affected by standby (its fidelity results stand).

## 2. Branch latency (branch call until all 4 children answer)

Medians over 10 reps per (trace, point, run); range over the 52 (trace, point, run) cells.

| mechanism | latency median, range of cells (ms) | parent stall (ms) | bytes written per branch (MiB) |
|---|---|---|---|
| (c) ForkVM fork | **178–279** | 44–105 | 7.0–11.1 |
| (b) shared Full snapshot | 991–1 280 | 883–1 149 | 512 |
| (a3) base node + file copy | 390–1 583 (D3 ≈ 1 550–1 580; L1, L2 ≈ 390–460) | 123–315 | 0.6–19.5 |
| (a2) base node + replay (run 1) | 1 346–84 159 (grows with step; L1 t=60 ≈ 84 s) | 0 | 0 |
| (a) cold boot + replay (run 1) | 3 083–85 579 | 0 | 0 |

(c)'s latency does not grow with step (D1: 185–261 ms from step 1 to 24; L1: 192–271 ms from step 1 to 60); (a2)/(a) grow with
the replayed length.

## 3. Contrasts (pre-registered rule: different only if the 95 % bootstrap CI of the ratio of medians excludes 1 in both runs)

| contrast | points called different | ratio range (both runs) | per trace |
|---|---|---|---|
| c / b | **26 / 26** | 0.148–0.266 | D1 0.165–0.257, D3 0.156–0.214, D4 0.187–0.224, L1 0.155–0.227, L2 0.148–0.266 |
| c / a3 | **25 / 26** | 0.113–0.672 | D1 0.257–0.387, D3 0.113–0.152, D4 0.274–0.414, L1 0.450–0.646, L2 0.440–0.672 |
| c / a2 | descriptive (one run) | 0.002–0.163 | |
| c / a | descriptive (one run) | 0.002–0.079 | |

The one point not called different: **L2 t=20, c / a3**, run 1 0.542 [0.484, 0.918], run 2 0.672 [0.375, 1.368]; (c) was
more variable there (run 2 range 131–925 ms). (a3) is cheapest relative to (c) on L1/L2, whose repositories are small; it is
dearest on D3 (larger tree to tar).

## 4. Costs per child (medians; memory 200 ms after ready and 200 ms after the next step)

| mechanism | PSS ready (MiB) | PSS after next (MiB) | RSS after next (MiB) | host MemAvailable drop, whole branch: ready → after next (MiB) |
|---|---|---|---|---|
| (c) | 8.4–35.5 | 44–136 | 47–138 | 39–146 → 204–584 |
| (b) | 10.6–19.3 | 27–88 | 70–147 | 492–537 → 530–770 |
| (a3) | 20–68 | 26–110 | 65–167 | 63–317 → 93–497 |
| (a2) | 66–394 | 70–395 | 115–463 | 200–1 460 → 247–1 549 |
| (a) | 213–510 | 214–510 | 216–512 | 845–1 985 → 872–2 063 |

Ranges are over (trace, point) medians. As amendment 2 expected, (c)'s PSS at ready understates what a working child holds:
it rises ≈ 4–10× after one step (median 8.9 → 90.3 MiB), as the pager installs pages privately. (b)'s children map one shared file `MAP_PRIVATE`,
so its PSS splits shared page cache and stays lower, but (b) writes and caches the full 512 MiB image per branch (MemAvailable
drop ≈ 0.5 GiB at ready). After one step (c)'s per-child PSS is higher than (b)'s or (a3)'s (medians 90.3, 41.6, 64.4 MiB), RSS is similar (92.6,
100.9, 109.2 MiB), and the host-wide drop is lower for (c) than for (b) (medians 412 vs 579 MiB). *(Medians corrected
2026-12-28: first written from KiB values divided by 1 000.)*

## 5. Fidelity (measured children, non-planted)

| check | (c) | (b) | (a3) | (a2) | (a) |
|---|---|---|---|---|---|
| work tree, status, `/tmp`, next step's files | 2 080 / 2 080 | 2 080 / 2 080 | 2 080 / 2 080 | 1 040 / 1 040 | 312 / 312 |
| git index | 2 080 | 2 080 | 2 080 | 840 / 1 040 | 0 / 312 |
| ignored files (`__pycache__`) | 2 080 | 2 080 | 2 080 | 240 / 1 040 | 72 / 312 |
| sentinel alive, same pid, counter, buffer | 2 080 (all four) | 2 080 (all four) | 0 (by design: no live state copied) | alive/pid/counter 1 040, buffer 0 | alive/counter 312, pid 73, buffer 0 |
| process list | 2 080 | 2 079 | 0 | 1 040 | 305 |
| next step's observation | 2 046 | 2 039 | 2 040 | 1 019 | 304 |

- Every next-observation mismatch is at **L2 t=20**, in every mechanism including cold boot (children there: c 45 / 80, b 50 / 80,
  a3 54 / 80, a2 26 / 40, a 8 / 12): that step's test output differs from run to run (an `FF.` test result line), so it is the trace's own
  nondeterminism, not branching.
- (b)'s one process-list miss and (a)'s 7 are a short-lived `sort` seen only in the parent.
- `rng_eq` = 0 and (a)'s `boot_id_eq` = 0 record clone identity, not fidelity (PostFork reseeds the RNG by design).

## 6. Side result: storage check repeated with the laptop awake

`rq2-depth --quick --variants s-full,s-table-pf`, 5 runs, depth 1, 10 measured (`results/storage-check-awake/`, 2026-12-28
07:03–07:06 UTC, no standby spell): s-full fork **542 ms median (454–802)**, s-table-pf **139 ms (109–293)**, The earlier check's
1 885 ms (`results/storage-check/`, taken during a night of standby spells) is not reproduced. *Corrected 2026-12-28:* this was
first compared with "513/766 ms published"; 513 ms comes from an aborted run and only 766 ms (full run, depth 32 chains) is
published, which is not a like-for-like baseline for a `--quick` run. November `--quick` runs gave 412–438 ms (n=6), so a
smaller difference can be neither established nor excluded (`docs/CLAIMS.md`, "The s-full figure").

## 7. Limits

Two runs of 10 reps (not ≥ 30; amendment 2); (a2) and (a) in one run; traces from one 7B model on 4 tasks, the diverging ones
short (≤ 24 steps) and on 2 tasks; L1/L2 barely diverge; nested virtualization; the sentinel is a proxy for live state.
