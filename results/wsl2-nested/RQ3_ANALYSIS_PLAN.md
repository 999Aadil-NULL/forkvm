# RQ3 analysis plan (pilot): what was pre-registered, and what is exploratory

Written 2026-12-27, before any RQ3 result table was computed; committed before the analysis is run.
Data: `results/wsl2-nested/rq3/` at `ee65b92` (360 cells, raw records in `raw.tar.xz`).

**Disclosure.** Before this plan was written, some outcomes had already been seen while the run was monitored (session 18):
the per-method resolved counts of 50k seed 0 over its first 8–9 tasks, and single per-cell log lines in later progress checks.
The exploratory definitions below were written after looking at the field names in the raw records and at the outcome
labels they use (for example `kept`, `rejected`, `budget`), not at how often each occurs.

## Pre-registered (where it is fixed, and how it is computed)

| # | Item | Source | Computation |
|---|---|---|---|
| P1 | **Primary metric:** hidden-test pass ("resolved") of the **single selected patch** per cell | SPEC §3 (RQ3 row), §5 | `result.resolved` |
| P2 | **Primary comparison:** paired **TS − IR-N** difference in resolved rate, **per budget**, on the (task, seed) pairs both methods have | ADR-013 (6), kept by ADR-014 (8) / ADR-016 | per task: mean over its seeds of (TS − IR-N); mean over tasks; **95 % percentile bootstrap resampling tasks** (a task's seeds stay together), 10 000 resamples, fixed seed (`analyze.py` `paired.csv`) |
| P3 | Sign test over cell pairs: **descriptive only** (cells of one task are not independent) | ADR-013 (6) | exact two-sided binomial on discordant pairs |
| P4 | Per-method resolved rate per budget: **secondary** | SPEC §5, ADR-013 (6) | mean over tasks of the per-task mean over seeds, 95 % bootstrap CI over tasks (`summary.csv`) |
| P5 | Secondary: oracle any-pass rate; wall-clock | SPEC §3, §5 | `oracle_any`, `wall_s` (`summary.csv`) |
| P6 | **Pilot** label on every RQ3 table and figure (10 Tier A tasks, one model) | ADR-013 (7) | — |
| P7 | Completeness: every grid cell present or listed in `missing.txt` with a reason; if a cell ran twice, the first finished run counts | MILESTONES M9 acceptance, `analyze.py` | `missing.txt`, `duplicates.txt` |
| P8 | A run never spends more than B tokens | ADR-012 (1), ADR-015 (14) | integrity check: `result.tokens ≤ budget` |
| P9 | Budget accounting = `usage` tokens per request | ADR-014 (3), ADR-015 (14); cache-token test (HANDOFF) | integrity check: Σ step tokens = `result.tokens` |
| P10 | `crashes` and `limit_hits` are recorded per run | ADR-015 amendment 3 (28) | reported as counts; how to use them in the analysis was not fixed |

Fixed by these sources: methods IR-1, IR-4, IR-8, TS; budgets 50k/100k/200k; seeds 0–2; 10 tasks; the primary analysis is
`python -m agent.analyze results/wsl2-nested/rq3` with `analyze.py` unchanged since before the run.

**Not fixed in advance, and therefore stated here:**
- **No single primary contrast.** P2 gives 9 comparisons (3 IR-N × 3 budgets); none was named as the primary one, and **no
  correction for multiple comparisons** was pre-registered. All 9 are reported with unadjusted 95 % CIs, and the reader is
  reminded that with 9 intervals one may exclude 0 by chance.
- **VM-seconds** (SPEC §3 secondary) was never recorded by the runner; it is not reported.
- **The 2–7/10 rule on the mean IR-4** (ADR-016 amendment 1, applied to the ADR-017 server for 50k) is a **calibration**
  rule. Applying it to the RQ3 data is a requested check, not a pre-registered RQ3 analysis; its result changes nothing in
  the grid.
- The per-task table (k/3 per method and budget), the token, wall-time and limit-hit tables, and the figures are
  **descriptive**.

## Exploratory (labelled as such wherever reported)

- **E1 Separating tasks.** Per (task, budget), over its 12 cells (4 methods × 3 seeds): *always solved* (12/12), *never
  solved* (0/12), otherwise *separating*. Also per task over all 36 cells.
- **E2 Selection loss.** A cell with `oracle_any = 1` and `resolved = 0`: some trajectory (IR) or candidate (TS) passed
  the hidden tests, but the selected patch did not. Counted per method and budget. For IR-1, oracle and resolved coincide
  by construction (one trajectory), so its selection loss is 0 by definition.
- **E3 Localization.** The *buggy function* of a task is every localization candidate whose line range (in the buggy file)
  contains a line added by `tasks/<id>/bug.patch` (new-side line numbers of `+` lines; for a pure deletion, the line after
  it). A localization *misses* when none of its ranked ids is a buggy function. TS localizes once per cell (at the root);
  IR-N localizes once per rollout. Reported: miss rate per localization, and per cell "every localization missed" vs "at
  least one hit", by method and budget; and resolved rate given a TS root miss.
- **E4 Failure phase of unresolved cells**, first matching category, from the selected trajectory (IR) or the whole search (TS):
  (a) *localization missed* (every localization of the cell missed, E3);
  (b) *no edit kept* (IR: no `attempt` with outcome `kept` in the selected rollout; TS: no `child` record);
  (c) *visible pass, hidden fail* (the selected patch passed every visible test: IR `rollout_end.visible_failed = 0`;
  TS `selected_value = 1.0`);
  (d) *partial progress* (anything else).
  Reported with the stop reasons (`result.reasons`: budget, steps, tmax, frontier, submit).

Exploratory results generate hypotheses for a later run; they are not claims of RQ3.
