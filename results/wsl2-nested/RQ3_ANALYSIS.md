# RQ3 analysis: tree search vs independent rollouts at a matched token budget (**pilot**)

**Pilot scale** (ADR-013 (7)): 10 Tier A tasks (SPEC §6 asks for 30), one model (`qwen2.5-coder:7b`, Q4_K_M, Ollama with an 8k
context), harness `harness-v2.2`, host `wsl2-nested`. Grid: {IR-1, IR-4, IR-8, TS} × B ∈ {50k, 100k, 200k} × seeds {0, 1, 2} × 10
tasks = 360 cells, run 2026-12-21 (`ee65b92`). The analysis plan, committed before any result here was computed, is
[`RQ3_ANALYSIS_PLAN.md`](RQ3_ANALYSIS_PLAN.md) (`3bc0fa4`). Sections 1–3 are pre-registered or descriptive; section 4 is
**exploratory**.

Reproduce (no VM, no LLM): `scripts/agent.sh analyze results/wsl2-nested/rq3` (pre-registered tables: `cells.csv`,
`summary.csv`, `paired.csv`, `missing.txt`), `scripts/agent.sh rq3_report results/wsl2-nested/rq3` (integrity, per-task, costs,
exploratory CSVs), `.venv/bin/python scripts/plot.py rq3 results/wsl2-nested/rq3` (figures; PNGs are not committed).
`analyze.py` is unchanged since 2026-12-13, before the run.

## 1. Integrity

| check | result |
|---|---|
| grid cells with a result record | **360 / 360**, no duplicates, `missing.txt` empty |
| raw files without a result | 1: `ir1-tl-tz-offset-B200000-s0-20261221T124235Z.jsonl`, the cell interrupted when the runner was switched to `--no-analyze` (2026-12-21 12:42 UTC); it was rerun from the start and the rerun counts |
| token totals reconcile (Σ per-request `usage` tokens = cell's `tokens`) | **360 / 360** cells, 12 049 requests |
| cells over budget B | **0** (rule: a run never exceeds B, ADR-012 (1)); IR rollouts over B/N: 0; trajectories over S_max = 60: 0 |
| `llm_cache` records | 0 |
| model / provider / harness | one each in all 360 cells |
| truncated replies | 0 |
| failed cells / sandbox crashes | 0 / 0 |

No exceptions.

## 2. Main results (pre-registered)

### 2.1 Resolved rate of the selected patch (P1, P4; secondary)

Rate = mean over the 10 tasks of the per-task mean over 3 seeds; 95 % bootstrap CI resampling tasks. In brackets: cells resolved of 30.

| B | IR-1 | IR-4 | IR-8 | TS |
|---|---|---|---|---|
| 50k | 0.57 [0.30, 0.83] (17) | 0.60 [0.30, 0.87] (18) | 0.57 [0.27, 0.87] (17) | 0.50 [0.23, 0.77] (15) |
| 100k | 0.63 [0.37, 0.87] (19) | 0.67 [0.37, 0.90] (20) | 0.70 [0.43, 0.93] (21) | 0.57 [0.27, 0.87] (17) |
| 200k | 0.60 [0.33, 0.87] (18) | 0.70 [0.43, 0.93] (21) | 0.77 [0.50, 1.00] (23) | 0.57 [0.27, 0.83] (17) |

The oracle any-pass rate (P5) equals the resolved rate in every cell (section 4.2). TS 200k shows CI [0.27, 0.87] for the oracle
and [0.27, 0.83] for resolved although the 30 values are identical: `analyze.py` draws both from one random stream.

![resolved vs budget](rq3/rq3-resolved-vs-budget.png)

### 2.2 Paired difference TS − IR-N (P2; the RQ3 comparison)

Per budget, on the 30 (task, seed) pairs; per-task mean over seeds; 95 % percentile bootstrap resampling **tasks** (a task's
three seeds stay together), 10 000 resamples. The sign test (P3) is descriptive only.

| B | comparison | mean diff | 95 % CI | TS better / IR better / tie (pairs) | sign test p (descriptive) |
|---|---|---|---|---|---|
| 50k | TS − IR-1 | −0.07 | [−0.17, 0.00] | 0 / 2 / 28 | 0.50 |
| 50k | TS − IR-4 | −0.10 | [−0.20, 0.00] | 0 / 3 / 27 | 0.25 |
| 50k | TS − IR-8 | −0.07 | [−0.17, 0.00] | 1 / 3 / 26 | 0.63 |
| 100k | TS − IR-1 | −0.07 | [−0.17, 0.00] | 1 / 3 / 26 | 0.63 |
| 100k | TS − IR-4 | −0.10 | [−0.23, 0.00] | 0 / 3 / 27 | 0.25 |
| 100k | TS − IR-8 | −0.13 | [−0.27, 0.00] | 0 / 4 / 26 | 0.13 |
| 200k | TS − IR-1 | −0.03 | [−0.10, 0.00] | 0 / 1 / 29 | 1.00 |
| 200k | TS − IR-4 | −0.13 | [−0.27, 0.00] | 0 / 4 / 26 | 0.13 |
| 200k | TS − IR-8 | −0.20 | [−0.43, 0.00] | 0 / 6 / 24 | 0.03 |

**Every one of the 9 intervals includes 0: under the pre-registered analysis, no difference between tree search and any IR-N
was detected at any budget.** All 9 point estimates are ≤ 0.

How to read the upper bound of exactly 0.00 (descriptive): in each of the 9 comparisons, no task had a positive mean
difference (TS better); 1–3 tasks had a negative one and the rest 0. A percentile bootstrap over tasks then cannot produce a
resample mean above 0, so the upper bound sits at 0 by construction. The negative tasks were only ever mi-windowed-step,
sc-bisect-key, tz-merge-with and ct-lru-get. No multiple-comparison correction was pre-registered; with 9 unadjusted
intervals, one excluding 0 by chance would not be surprising, and none does. The one nominal sign-test p < 0.05 (200k,
TS − IR-8) is descriptive only (ADR-013 (6)) and unadjusted.

### 2.3 Per task: resolved seeds (k of 3), descriptive

| task | 50k IR-1 | IR-4 | IR-8 | TS | 100k IR-1 | IR-4 | IR-8 | TS | 200k IR-1 | IR-4 | IR-8 | TS |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| ct-lru-get | 3 | 3 | 3 | **2** | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 |
| ct-ttl-expire | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 |
| mi-chunked-strict | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 |
| mi-windowed-step | 1 | 1 | 0 | 0 | 1 | 0 | 1 | 0 | 1 | 1 | 2 | 0 |
| sc-bisect-key | 0 | 0 | 0 | 0 | 1 | 2 | 2 | 0 | 0 | 2 | 3 | 0 |
| sc-delitem-slice | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| tl-tz-offset | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 |
| tl-unicode-escape | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 | 3 |
| tz-merge-with | 1 | 2 | 2 | 1 | 2 | 3 | 3 | 2 | 2 | 3 | 3 | 2 |
| tz-partition-all | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

![per-task heatmap](rq3/rq3-per-task-heatmap.png)

### 2.4 Cost: tokens, wall time, limit hits (P5, P10; descriptive)

| method | B | mean tokens | median | max | mean share of B | mean wall s | limit hits (cells) | crashes | trajectory stop reasons |
|---|---|---|---|---|---|---|---|---|---|
| IR-1 | 50k | 19 711 | 6 897 | 49 882 | 0.39 | 55.2 | 4 (3) | 0 | submit 20, budget 10 |
| IR-1 | 100k | 27 377 | 6 897 | 99 818 | 0.27 | 83.2 | 5 (3) | 0 | submit 22, steps 6, budget 2 |
| IR-1 | 200k | 31 077 | 6 897 | 107 656 | 0.16 | 82.7 | 5 (3) | 0 | submit 21, steps 9 |
| IR-4 | 50k | 26 804 | 27 565 | 45 342 | 0.54 | 74.8 | 1 (1) | 0 | submit 69, budget 51 |
| IR-4 | 100k | 45 683 | 35 024 | 96 666 | 0.46 | 119.7 | 4 (2) | 0 | submit 76, budget 44 |
| IR-4 | 200k | 79 889 | 32 071 | 196 732 | 0.40 | 183.9 | 6 (2) | 0 | submit 80, budget 40 |
| IR-8 | 50k | 28 962 | 29 071 | 40 750 | 0.58 | 78.0 | 0 (0) | 0 | submit 119, budget 121 |
| IR-8 | 100k | 48 957 | 46 063 | 89 268 | 0.49 | 138.1 | 1 (1) | 0 | submit 148, budget 92 |
| IR-8 | 200k | 90 199 | 78 978 | 188 406 | 0.45 | 223.5 | 2 (1) | 0 | submit 157, budget 82, tmax 1 |
| TS | 50k | 13 258 | 13 247 | 25 854 | 0.27 | 51.3 | 3 (3) | 0 | frontier 30 |
| TS | 100k | 13 592 | 14 005 | 25 807 | 0.14 | 51.6 | 1 (1) | 0 | frontier 30 |
| TS | 200k | 13 084 | 13 411 | 21 391 | 0.07 | 47.4 | 2 (1) | 0 | frontier 30 |

"Submit" for IR means all visible tests passed (ADR-015 (16)). A limit hit is a test run stopped by a guest cap (ADR-015 (26)),
counted as a failed attempt. VM-seconds (SPEC §3) was not recorded and is not reported.

### 2.5 Calibration-rule check (requested; not a pre-registered RQ3 analysis)

Mean IR-4 resolved count over seeds 0–2 against ADR-016 amendment 1's bounds (2–7/10 inclusive): 50k **6.0** (6, 5, 7), 100k
**6.67** (6, 7, 7), 200k **7.0** (7, 7, 7). All three are inside; 200k is at the upper bound. No budget is flagged.

## 3. What this does and does not show

- No difference between TS and IR-1, IR-4 or IR-8 was detected at 50k, 100k or 200k (section 2.2). This is not evidence that
  the methods are equal: the intervals are wide (down to −0.43) and the comparison rests on few tasks (section 4.1).
- Point estimates favour IR-N in all 9 comparisons, and no task favoured TS in any of them.

## 4. Exploratory (not pre-registered; generates hypotheses only)

### 4.1 Which tasks separate the methods (E1)

Over each budget's 12 cells: **4 tasks were solved in all 36 of their cells** (ct-ttl-expire, mi-chunked-strict, tl-tz-offset,
tl-unicode-escape) and ct-lru-get in 35 of 36 (the miss: one TS seed at 50k), **2 were never solved** (sc-delitem-slice,
tz-partition-all), and **3 separated the methods** (mi-windowed-step, sc-bisect-key, tz-merge-with; plus ct-lru-get at 50k).
The paired differences come entirely from these 3–4 tasks, so the effective sample for RQ3 is about 3 tasks × 3 seeds per budget.

### 4.2 Selection loss (E2)

**0 of 360 cells**: whenever any IR rollout or TS candidate passed the hidden tests, the selected patch did too
(`explore_selection.csv`). Selection did not cost either method anything here. (IR-1 has no selection by construction.)

### 4.3 Localization (E3)

The buggy function (from `bug.patch`) was among the ranked candidates in **every** localization: 0 misses in 1 260 localizations
(IR: one per rollout; TS: one per cell). The single root localization of TS therefore never missed where IR-N's repeated
localizations hit. The issue texts name the file and function (calibration round 2, `task.json`), which plausibly explains it.
In 3 tasks the ranking also included other functions (e.g. `Cache.get` next to `LRUCache.get`).

### 4.4 Failure phase of unresolved cells (E4)

| method | B | unresolved | (a) localization missed | (b) no edit kept | (c) visible pass, hidden fail | (d) partial progress |
|---|---|---|---|---|---|---|
| IR-1 | 50k / 100k / 200k | 13 / 11 / 12 | 0 / 0 / 0 | 10 / 8 / 9 | 3 / 3 / 3 | 0 / 0 / 0 |
| IR-4 | 50k / 100k / 200k | 12 / 10 / 9 | 0 / 0 / 0 | 9 / 6 / 5 | 3 / 3 / 3 | 0 / 1 / 1 |
| IR-8 | 50k / 100k / 200k | 13 / 9 / 7 | 0 / 0 / 0 | 10 / 6 / 3 | 3 / 3 / 3 | 0 / 0 / 1 |
| TS | 50k / 100k / 200k | 15 / 13 / 13 | 0 / 0 / 0 | 12 / 10 / 10 | 3 / 3 / 3 | 0 / 0 / 0 |

- (c) is always **tz-partition-all** (36/36 cells): every method produced a patch that passes all visible tests and fails the
  hidden ones. The visible tests do not pin the bug down for that task; no search strategy using visible signals can recover it.
- (b) is sc-delitem-slice (33), mi-windowed-step (28), sc-bisect-key (26), tz-merge-with (10), ct-lru-get (1): the model never
  produced an edit that gained on the visible tests. More IR rollouts lower the count (IR-8: 10 → 3 from 50k to 200k); TS stays
  at 10–12.
- (d) is sc-delitem-slice only (the one task with 4 failing visible tests at the start).

### 4.5 How much tree search actually searched

- **Every TS cell stopped because its frontier was empty** (90/90), after exactly **3 expansions** of the root, i.e. 6 proposals
  (progressive widening k_0 = 3 → 5 → 6 = k_max), ≈ 13 requests and on average 7–27 % of B. TS's tokens and resolved rate are flat across
  budgets because the budget never bound.
- All **99 children** in the 90 TS cells were children of the root and all were candidates (every visible test passing), so
  no child was ever expanded: the tree never went past depth 1. 32 TS cells produced no child at all. In 9 of 10 tasks the
  bug starts with 1–2 failing visible tests, so under the gain-only rule (ADR-015 (25)) any kept edit is usually already a full
  visible pass.
- So in this pilot TS behaved like "one localization, then up to 6 hypothesis/edit samples from the task state, keep the best".
  IR-4 and IR-8 drew more samples (up to 4 or 8 trajectories of up to 60 requests each) and used 40–58 % of B on average. The
  measured contrast is therefore between TS *as configured here* and IR-N, not between branching and not branching at equal
  spend.

## 5. Caveats

1. **Pilot:** 10 tasks, of which 3–4 discriminate; one 7B model; SPEC §6's 30 tasks not met. CIs are wide.
2. **TS did not use its budget** (4.5); "matched budget" held as a cap, not as spend. Whether TS with deeper search (e.g. other
   k_max or a non-gain-only child rule) would differ is untested, and changing either is a design change (ADR needed).
3. **Calibration and RQ3 ran on different model-server settings:** 100k and 200k were calibrated at 32k context, 50k and RQ3 at
   8k (ADR-017; one equivalence cell flipped). The budget axis was chosen on IR-4 outcomes, i.e. on one compared method
   (ADR-013 "Consequences", ADR-016 amendment 1 disclosure).
4. **Same-seed noise:** the cache-token test showed the prompt cache can change the reply for the same prompt and seed; seeds are
   not exact replicates.
5. **Unadjusted multiplicity:** 9 paired comparisons, no correction pre-registered.
6. **Nested virtualization** (`wsl2-nested`) affects wall times, not resolved rates; wall times are host-specific.

## 6. Diagnosis: why tree search used only 7–27 % of B (post-hoc, 2026-12-27)

Written after the analysis above, from code, git history and the RQ3/dev raw records. No eval task was run. Nothing above
is changed by it; the pre-registered result stays as reported.

**What ended the search.** `SearchV2.run` (`python/agent/harness.py`, harness v2.2) loops `while frontier`. A node leaves the
frontier when it is *fully widened*: `if s.proposed >= self.p.k_max: frontier.remove(s)` (ADR-012 (2)); `k_max = 6`, `k0 = 3`,
`alpha = 0.5` (`tree_search.Params`, ARCHITECTURE §9 defaults; RQ3 set no `ts` overrides). Widening gives the root
3, then 2 (ceil(3·√2) = 5), then 1 (ceil(3·√3) = 6) proposals, so the root is retired after exactly **3 expansions / 6
proposals** (observed: 3 expansions in 90/90 cells). Children enter the frontier only if they are **not** candidates
(`frontier += [c for c in children if not c.candidate]`); a candidate (all visible tests pass) is never expanded. With no
non-candidate child, the frontier is empty after the root's sixth proposal and the search returns with stop reason
`frontier`. Requests per cell = 1 localize + ≤ 6 × (hypothesize + edit, + 1 edit retry) = 11–19 (observed median 13); a
duplicate hypothesis still uses up one of the 6 proposals (median 2 per cell). The token budget B never enters this
condition, which is why TS tokens are flat across 50k/100k/200k.

**What happens to edits that do not improve the visible tests.** Since ADR-015 amendment 2 (25) (`harness-v2.1`, commit
`595e892`), an applied edit becomes a child only if it *gains* on the visible tests (`accepts`: more passed, or fewer failed
with no fewer passed). Otherwise no child is created, no node is checkpointed, and only a history line ("no gain,
discarded") is added to the parent's card, so later proposals from the same parent see it. Rejected edits (bad SEARCH
block, compile error) and capped test runs are handled the same way. IR uses the same rule (revert + history line), but
an IR trajectory then simply asks again from the same state until S_max = 60 requests, B/N, T_max or a full visible pass.
TS asks again from the same state only until the node's 6 proposals are used up.

**Why the v2 dev check made 84 requests and RQ3 cells 11–19.** The dev TS check (`results/harness-dev/ts-check/`,
dev-mi-unique-everseen, B 100k) ran on tag `harness-v2` (`dd818e9`), **before** amendment 2. Then every applied edit
became a child valued by its visible-test fraction: 18 children, **10 of them non-candidates** with value 0.977 (128/131
passing, *below* the root's 130/131), which entered the frontier and were expanded in turn: 16 expansions, depth 11, stop
`budget` (97 779 of 100 000 tokens). The dev task starts with 1 failing visible test, like 7 of the 10 eval tasks, so the
task is not the difference. Amendment 2 removed exactly those non-gain children (to stop TS reaching states IR could never
keep). Its consequence for the frontier was not measured: iterations 2 (v2.1) and 3 (v2.2) re-ran only IR-1 on the dev
set (`results/harness-dev/iter2-v2.1/`, `iter3-v2.2/`: IR-1 files only), and the TS unit tests use `k_max = 3` toy
searches that solve at the root. So: **not a code regression** (the code does what ADR-012 (2) and ADR-015 (25) say), but
a **rule change whose interaction with ADR-012's retirement rule was never re-validated for TS**.

**Can visible tests show partial progress (depth > 1)?** Under the gain rule, a non-candidate child needs an edit that
fixes some but not all failing visible tests (or passes more without failing more). Visible counts at the task node
(RQ3 `reproduce` records) and what RQ3 observed:

| task | visible passed / failed at start | depth > 1 possible under the gain rule | partial progress observed in RQ3 |
|---|---|---|---|
| ct-lru-get | 15 / 1 | no | — |
| ct-ttl-expire | 18 / 1 | no | — |
| mi-chunked-strict | 535 / 1 | no | — |
| mi-windowed-step | 534 / 2 | yes (in principle) | none (the only TS edits with fewer failures were 5 capped test runs, 0 passed) |
| sc-bisect-key | 121 / 1 | no | — |
| sc-delitem-slice | 127 / 4 | yes | IR kept 3 partial edits |
| tl-tz-offset | 9 / 1 | no | — |
| tl-unicode-escape | 8 / 2 | yes | IR kept 2 partial edits |
| tz-merge-with | 45 / 1 | no | — |
| tz-partition-all | 50 / 1 | no | — |

"No" means one failing visible test: any kept edit makes it pass, so the child is a candidate and is never expanded.
Depth > 1 is therefore impossible on 7 tasks and possible on 3. That does not make the search short by itself: a search
whose nodes stay in the frontier keeps proposing from the root (as an IR trajectory keeps retrying) until a candidate, the
budget, T_max or the depth cap.

**Classification.** **Configuration (a design-rule interaction), not a code bug,** with a task limitation that makes it
bite. ADR-012 (2) retires a node after k_max = 6 proposals; that was harmless while every proposal made a child (§9 as
written, and v2 before amendment 2), because children kept the frontier non-empty. ADR-015 (25) made no-gain proposals
childless; on tasks with one failing visible test (7 of 10) every kept child is a candidate, so the frontier held only the
root and emptied after 6 proposals. The process gap is that TS was not re-run on the dev set after amendment 2.
Consequence for RQ3: the arms did not differ "only in search" as ADR-015 (25) intended; TS had a hard cap of 6 proposals
per node that IR-N trajectories did not have.

### 6.1 ADR-018 validation and rerun estimate (post-hoc follow-up preparation; no eval task run)

**Eval tasks with more than one failing visible test** (the only ones where tree depth > 1 is possible under the gain rule):
mi-windowed-step (2), sc-delitem-slice (4), tl-unicode-escape (2). Of these, only **mi-windowed-step** is among the tasks
that separated the methods (section 4.1; TS 0/9 there). sc-delitem-slice was never solved by any method, and
tl-unicode-escape was solved in every cell. The other two separating tasks (sc-bisect-key, tz-merge-with) have one
failing visible test, so under ADR-018 TS can only retry from the root on them, not go deeper.

**Dev set, real microVMs** (`ts.persist`, B 100k, seed 0, same model and 8k server; raw `results/harness-dev/ts-persist/`):

| dev task | resolved | stop | tokens (share of B) | requests | expansions | max depth (requests on path) | children / candidates | wall s |
|---|---|---|---|---|---|---|---|---|
| dev-tz-compose-left | ✓ | solved | 5 546 (5.5 %) | 7 | 1 | 3 | 1 / 1 | 28.5 |
| dev-mi-unique-everseen | ✓ | solved | 6 313 (6.3 %) | 7 | 1 | 3 | 1 / 1 | 25.7 |
| dev-sc-view-delslice | ✓ | solved | 6 347 (6.3 %) | 7 | 1 | 3 | 2 / 2 | 44.1 |

All three solved in the first expansion (depth 3 = localize + hypothesize + edit, i.e. one tree level), so these runs do
not exercise the changed stop rule.

**Unsolved search, scripted mock LLM** (edits that never improve the visible tests, ≈ 1 100 prompt tokens per request,
real git and pytest, no VM; `test_ts_unsolved_search_stop_reason`, output `results/harness-dev/ts-persist-mock/unsolved.txt`):

| B | persist | stop | tokens | requests | expansions |
|---|---|---|---|---|---|
| 50k | false (v2.2) | frontier | 14 560 | 13 | 3 |
| 50k | true | budget | 49 280 | 44 | 19 |
| 100k | false (v2.2) | frontier | 14 560 | 13 | 3 |
| 100k | true | budget | 98 560 | 88 | 41 |
| 200k | false (v2.2) | frontier | 14 560 | 13 | 3 |
| 200k | true | budget | 199 360 | 178 | 86 |

v2.2 reproduces the RQ3 mechanism (13 requests, 3 expansions, `frontier`); with `persist` the search runs to the budget and
never exceeds it.

**Estimate for rerunning only the 90 TS cells with `persist`** (not run; needs Aadil's decision). Cells that found a
candidate in RQ3 should stop about as early (mean wall 39–41 s; 18 / 20 / 20 cells at 50k / 100k / 200k). The 12 / 10 / 10
cells without a candidate are assumed to run to B or T_max (an upper bound: some may now find one). Throughput from RQ3:
TS 281 tokens/s (median; spawns and test runs included), IR-1 long cells 177–715 (median 452).

| assumed throughput | 50k | 100k | 200k | total |
|---|---|---|---|---|
| 177 tok/s | 1.2 h | 1.8 h | 2.7 h (T_max binds) | ≈ 5.7 h |
| 281 tok/s (central) | 0.8 h | 1.2 h | 2.2 h | ≈ 4.2 h |
| 452 tok/s | 0.6 h | 0.8 h | 1.4 h | ≈ 2.9 h |

Add ≈ 5 % for Ollama restarts between cells (24 in the 10 h RQ3 run). So **about 3–6 h, ≈ 4.5 h central**, using the
`platform = "wsl2-nested-ts-persist"` config of ADR-018 (separate output directory).

## 7. Post-hoc follow-up: tree search with `persist` (ADR-018), **not pre-registered** (2026-12-27)

This section is **post-hoc**. Tree search was changed after its RQ3 results were seen (§6) and rerun alone. The IR-N cells
are the original RQ3 cells: they were not rerun. The analysis is the frozen script `python/agent/rq3_followup.py`,
committed with tag `harness-v2.3` before any follow-up cell ran. It was run once:
`scripts/agent.sh rq3_followup results/wsl2-nested/rq3 results/wsl2-nested-ts-persist/rq3`. Outputs are
`results/wsl2-nested-ts-persist/rq3/followup_*.csv` and `followup_checks.txt`; raw data is in `raw.tar.xz`. Rows marked
"original" are §2.2 reproduced by the same code; the values are identical.

**Run.** 90 of 90 cells with `params.persist = true`, 0 failed attempts, 0 cells over budget, 0 LLM cache. Ollama was
restarted 10 times between cells by the memory guard. The run took 15:28–18:34 UTC (≈ 3.1 h; the estimate in §6.1 was
3–6 h). The setup was otherwise identical to RQ3: same tasks, seeds, budgets, model, S_max and T_max (ADR-018 item 1).

**Limits compared (ADR-018).** B and T_max are per whole run for both methods. S_max = 60 counts every request of an IR
rollout but only the requests on tree search's kept path. So the cap can stop IR-1 where it cannot stop tree search. The
cap stopped IR-1 in **0 / 6 / 9** cells at 50k / 100k / 200k, and IR-4 and IR-8 in 0 cells. The main comparisons are
therefore TS-persist vs IR-4 and IR-8 at all budgets. The comparison with IR-1 is clean only at 50k; at 100k and 200k it
is **confounded in favour of tree search**.

### 7.1 Resolved rate (task-mean, 95 % bootstrap CI over tasks)

| method | 50k | 100k | 200k |
|---|---|---|---|
| IR-1 | .57 [.30, .83] | .63 [.37, .87] | .60 [.33, .87] |
| IR-4 | .60 [.33, .87] | .67 [.37, .90] | .70 [.43, .93] |
| IR-8 | .57 [.27, .87] | .70 [.43, .93] | .77 [.50, 1.00] |
| TS, original (v2.2) | .50 [.23, .77] | .57 [.27, .87] | .57 [.27, .87] |
| **TS-persist** | .53 [.23, .83] | .60 [.30, .87] | .63 [.37, .87] |
| TS-persist, sensitivity A | .53 [.23, .83] | .57 [.27, .87] | .60 [.33, .87] |

### 7.2 Paired difference TS − IR-N (per-task mean over seeds; percentile bootstrap over tasks, 10 000 resamples)

Each entry is the difference with its 95 % CI, followed by cells won by tree search / by IR / tied (of 30).

| B | vs | original TS (pre-registered) | **TS-persist (post-hoc)** | TS-persist, sensitivity A | status |
|---|---|---|---|---|---|
| 50k | IR-1 | −.07 [−.17, .00] 0/2/28 | −.03 [−.10, .00] 1/2/27 | −.03 [−.10, .00] 1/2/27 | IR-1 never capped: valid |
| 50k | IR-4 | −.10 [−.20, .00] 0/3/27 | −.07 [−.17, .00] 0/2/28 | −.07 [−.17, .00] 0/2/28 | main |
| 50k | IR-8 | −.07 [−.17, .00] 1/3/26 | −.03 [−.10, .00] 0/1/29 | −.03 [−.10, .00] 0/1/29 | main |
| 100k | IR-1 | −.07 [−.17, .00] 1/3/26 | −.03 [−.10, .00] 2/3/25 | −.07 [−.17, .00] 1/3/26 | confounded in favour of TS |
| 100k | IR-4 | −.10 [−.23, .00] 0/3/27 | −.07 [−.17, .00] 1/3/26 | −.10 [−.23, .00] 0/3/27 | main |
| 100k | IR-8 | −.13 [−.27, .00] 0/4/26 | −.10 [−.20, .00] 1/4/25 | −.13 [−.27, .00] 0/4/26 | main |
| 200k | IR-1 | −.03 [−.10, .00] 0/1/29 | +.03 [.00, +.10] 2/1/27 | .00 [.00, .00] 1/1/28 | confounded in favour of TS |
| 200k | IR-4 | −.13 [−.27, .00] 0/4/26 | −.07 [−.17, .00] 1/3/26 | −.10 [−.23, .00] 1/4/25 | main |
| 200k | IR-8 | −.20 [−.43, .00] 0/6/24 | −.13 [−.30, .00] 0/4/26 | −.17 [−.40, .00] 0/5/25 | main |

**Every CI includes 0: no difference between tree search and any IR-N was detected, for either version of tree search,
at any budget.** The point estimates for TS-persist are 0.03–0.07 closer to IR than those of the original tree search. In
the main comparisons they are still ≤ 0 everywhere, and no CI excludes 0. With 30 tasks, of which only 2–3 separate the
methods per budget, the experiment can detect only large differences (§3).

- *Status column.* The frozen script leaves the status column empty for the sensitivity-A rows against IR-1. Those rows
  are subject to the same cap confound as the TS-persist rows (the IR-1 cells are the same), so they are labelled here by
  hand. No number was changed.
- *200k vs IR-1, sensitivity A, CI [.00, .00].* The two cells that differ are both on tz-merge-with (one seed each way),
  so that task's mean is 0 and every task ties. This is a real result, not a computation error.
- *Which tasks separate.* Against IR-N, only mi-windowed-step, sc-bisect-key and tz-merge-with differ in any cell.
  Against the original tree search, persist gained cells on ct-lru-get (50k s1), sc-bisect-key (100k s0, 200k s0),
  mi-windowed-step (200k s0) and tz-merge-with (50k s2, 200k s1). It lost 2 cells, tz-merge-with 50k s0 and 200k s0. In
  those, the original search found a resolving candidate within 3 expansions, while the persist search found none and
  ran to B. The cause was not investigated (no further analysis was planned); model sampling differs between the two
  runs.

### 7.3 Stop reasons, budget used, depth

| B | stop: solved / budget / tmax / frontier | mean B used (max) | tree level of deepest node 0 / 1 / ≥ 2 | requests: mean / median / max | time-limited cells |
|---|---|---|---|---|---|
| 50k | 19 / 11 / 0 / 0 | 0.45 (0.996) | 10 / 20 / 0 | 19.0 / 9.5 / 42 | 0 |
| 100k | 21 / 9 / 0 / 0 | 0.37 (0.995) | 9 / 21 / 0 | 28.6 / 8 / 79 | 0 |
| 200k | 22 / 7 / 1 / 0 | 0.30 (0.997) | 7 / 23 / 0 | 43.3 / 8 / 156 | 1 |

In the original run all 90 TS cells stopped on `frontier` and used 0.07–0.27 of B on average. With persist, **no cell
stops on `frontier`**. Cells that do not find a candidate run to B (27 cells, ≥ 0.99 of B) or to T_max (1 cell:
sc-delitem-slice 200k s1). Cells that do find one stop as soon as they find it. The unsolved cells are on four tasks:
mi-windowed-step 8, sc-delitem-slice 9, sc-bisect-key 7, tz-merge-with 4. No search went below tree level 1: every kept
child is a child of the root, so none built on another kept edit. Level 0 means no edit was kept: in all 26 such cells no
proposal gained on the visible tests (gain-only rule, ADR-015), no candidate was found, and the search ran to B or T_max.
The other 2 unsolved cells (sc-delitem-slice 50k s0, 200k s0) kept edits at level 1 but found no candidate.

- *Requests per cell and time-limited cells, all methods* (`followup_costs.csv`). Mean requests at 50k / 100k / 200k:
  - IR-1: 16 / 21 / 23
  - IR-4: 28 / 42 / 64
  - IR-8: 33 / 51 / 82
  - TS original: 14 / 14 / 14
  - TS-persist: 19 / 29 / 43
- *Time-limited cells:* IR-8 1 (200k), TS-persist 1 (200k), all others 0. Request-cap stops: IR-1 0 / 6 / 9, all others 0.
- *Solved but not resolved.* tz-partition-all stops `solved` in all 9 cells, but its candidate fails the hidden tests.
  Visible tests pass and hidden ones don't: this is selection on visible tests, not a search failure.

### 7.4 Sensitivity A (a cell counts as solved only if the selected candidate's kept path has ≤ 60 requests)

- *Exactness.* A is exact in **90 of 90 cells**, because no search left tree level 1 (ADR-018: exact at one level,
  approximate deeper).
- *Effect.* It changes 2 cells, sc-bisect-key s0 at 100k and at 200k, where the selected path had 67 requests. These are
  the only TS-persist cells whose selected path exceeds 60 requests.
- *Conclusion.* The A rows in §7.2 are within 0.04 of the persist rows. Every A CI also includes 0, so the conclusion
  does not depend on how the 60-request cap is read.

### 7.5 What this follow-up shows

- *Mechanism fixed.* The fix ADR-018 targeted happened: tree search no longer stops early on `frontier`. It now spends
  the budget when it does not find a candidate.
- *Outcome.* The resolved rates moved toward IR by 0.03–0.07, and still no difference between tree search and IR-N was
  detected at any budget.
- *Why tree search may not help here.* Searches never went past tree level 1: every kept edit and every solving edit came directly from
  the root. On these tasks, tree search therefore behaves like sampling several first edits from the same state. That is the
  case in which branching from a kept edit is never used.
- *Limit.* This was decided after the original results were seen, and should be reported as a follow-up next to §2,
  not in place of it. No further search changes or reruns follow (ADR-018 decision).
