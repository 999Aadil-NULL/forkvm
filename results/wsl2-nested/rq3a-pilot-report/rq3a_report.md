Inputs: rq3a-pilot-20261227T193305Z.csv. Rows 144, measured child rows 72, error rows 0.

### Branch latency (ms; branch call until all 4 children answer)

| trace | point | mechanism | run | reps | median [95% CI] | range | parent stall (median) |
|---|---|---|---|---|---|---|---|
| L1 | 10 | c | 1 | 2 | 318 [268, 368] | 268–368 | 117.3 |
| L1 | 10 | b | 1 | 2 | 11,879 [9,230, 14,528] | 9,230–14,528 | 2,384.1 |
| L1 | 10 | a3 | 1 | 2 | 512 [482, 542] | 482–542 | 170.1 |
| L1 | 10 | a2 | 1 | 2 | 15,107 | 14,862–15,352 | 0.0 |
| L1 | 10 | a | 1 | 1 | 19,029 | 19,029–19,029 | 0.0 |
| L1 | 30 | c | 1 | 2 | 288 [248, 327] | 248–327 | 122.1 |
| L1 | 30 | b | 1 | 2 | 10,269 [9,209, 11,330] | 9,209–11,330 | 2,864.6 |
| L1 | 30 | a3 | 1 | 2 | 561 [504, 618] | 504–618 | 193.8 |
| L1 | 30 | a2 | 1 | 2 | 44,177 | 42,043–46,311 | 0.0 |
| L1 | 30 | a | 1 | 1 | 41,944 | 41,944–41,944 | 0.0 |

### Contrasts (ratio of median latencies; < 1 means ForkVM (c) is faster)

| trace | point | contrast | per run: ratio [95% CI] | verdict |
|---|---|---|---|---|
| L1 | 10 | c / b | run 1: 0.027 [0.018, 0.040] | not called different (needs two runs) |
| L1 | 10 | c / a3 | run 1: 0.621 [0.495, 0.763] | not called different (needs two runs) |
| L1 | 10 | c / a2 | run 1: 0.021 | descriptive |
| L1 | 10 | c / a | run 1: 0.017 | descriptive |
| L1 | 30 | c / b | run 1: 0.028 [0.022, 0.035] | not called different (needs two runs) |
| L1 | 30 | c / a3 | run 1: 0.513 [0.401, 0.649] | not called different (needs two runs) |
| L1 | 30 | c / a2 | run 1: 0.007 | descriptive |
| L1 | 30 | c / a | run 1: 0.007 | descriptive |

### Cost per child (medians)

| trace | point | mechanism | branch bytes (MiB) | child disk writes (MiB) | PSS (MiB) | RSS (MiB) | MemAvailable drop (MiB) |
|---|---|---|---|---|---|---|---|
| L1 | 10 | c | 7.2 | 0.0 | 8.6 | 10.9 | 80.5 |
| L1 | 10 | b | 2,560.0 | 0.0 | 33.7 | 36.0 | 424.3 |
| L1 | 10 | a3 | 1.0 | 0.0 | 20.9 | 55.2 | 112.8 |
| L1 | 10 | a2 | 0.0 | 29.5 | 390.3 | 458.1 | 1,521.6 |
| L1 | 10 | a | 0.0 | 31.1 | 508.8 | 511.0 | 2,007.2 |
| L1 | 30 | c | 8.3 | 0.0 | 8.4 | 10.6 | 68.0 |
| L1 | 30 | b | 2,560.0 | 0.0 | 33.6 | 35.9 | 568.4 |
| L1 | 30 | a3 | 1.0 | 0.0 | 21.0 | 55.3 | 102.8 |
| L1 | 30 | a2 | 0.0 | 30.3 | 390.9 | 458.9 | 1,422.2 |
| L1 | 30 | a | 0.0 | 32.3 | 507.9 | 510.1 | 1,979.1 |

### Fidelity: children matching their parent, per check (measured, non-planted)

| mechanism | children | work_eq | ignored_eq | status_eq | index_eq | tmp_eq | sentinel_alive | sentinel_pid_eq | sentinel_counter_eq | sentinel_buf_eq | procs_eq | next_obs_eq | next_files_eq | boot_id_eq | rng_eq |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| c | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 0 |
| b | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 0 |
| a3 | 16 | 16 | 16 | 16 | 16 | 16 | 0 | 0 | 0 | 0 | 0 | 16 | 16 | 16 | 0 |
| a2 | 16 | 16 | 0 | 16 | 16 | 16 | 16 | 16 | 16 | 0 | 16 | 16 | 16 | 16 | 0 |
| a | 8 | 8 | 0 | 8 | 0 | 8 | 8 | 4 | 8 | 0 | 8 | 8 | 8 | 0 | 0 |

Identity columns (`boot_id_eq`, `rng_eq`) record clone identity, not fidelity: PostFork reseeds the RNG by design.

### Planted faults (child 0: changed tracked file; child 1: killed sentinel): **all detected**

| trace | point | mechanism | child 0 work_eq | child 1 sentinel_alive | child 2 work_eq |
|---|---|---|---|---|---|
| L1 | 10 | c | 0 | 0 | 1 |
| L1 | 10 | b | 0 | 0 | 1 |
| L1 | 10 | a3 | 0 | 0 | 1 |
| L1 | 10 | a2 | 0 | 0 | 1 |
| L1 | 10 | a | 0 | 0 | 1 |
| L1 | 30 | c | 0 | 0 | 1 |
| L1 | 30 | b | 0 | 0 | 1 |
| L1 | 30 | a3 | 0 | 0 | 1 |
| L1 | 30 | a2 | 0 | 0 | 1 |
| L1 | 30 | a | 0 | 0 | 1 |

### Mismatches by mechanism and check (non-planted; detail truncated; full list in *.mismatches.jsonl)

| mechanism | check | count | example detail |
|---|---|---|---|
| c | rng_eq | 24 | `parent dac1eb5d3657de8e child 16d1d920f789a645` |
| b | rng_eq | 24 | `parent e73514d676b7a5a0 child cf2743255e323709` |
| a3 | procs_eq | 24 | `only in parent ["python3 /run/rq3a/sentinel.py "]; only in child []` |
| a3 | rng_eq | 24 | `parent 88ad8a139d63733b child 4d55c75a8150f260` |
| a3 | sentinel_alive | 24 | `no answer from the sentinel` |
| a3 | sentinel_buf_eq | 24 | `parent Some("4358d63b1ec752a68dfe93afc605e81f240e94948cadccd051e02ee7366a2d26") child None` |
| a3 | sentinel_counter_eq | 24 | `parent Some("10") child None` |
| a3 | sentinel_pid_eq | 24 | `parent Some("723") child None` |
| a2 | ignored_eq | 24 | `~more_itertools/__pycache__/more.cpython-312.pyc` |
| a2 | rng_eq | 24 | `parent 20aed2364098bace child a39b96ea9c115d1e` |
| a2 | sentinel_buf_eq | 24 | `parent 4358d63b1ec752a68dfe93afc605e81f240e94948cadccd051e02ee7366a2d26 child 26c45e3f1c018aa52d65ec73c81131772319f8b346` |
| a | boot_id_eq | 8 | `parent c147bc04-0921-49b4-b549-43d810fc24dc child f0df401b-28e7-46f4-a6e6-5629d62b458d` |
| a | ignored_eq | 8 | `~more_itertools/__pycache__/more.cpython-312.pyc` |
| a | index_eq | 8 | `parent ["588c5fe5b70224d8c0ef5905fdb4d9b06600e0e89c719260594d560c972deff0"] child ["206f69ab2c93c69aa730cd22ddefcab23d32` |
| a | rng_eq | 8 | `parent 07713257216f2a09 child 144755a6f4d43209` |
| a | sentinel_buf_eq | 8 | `parent 4358d63b1ec752a68dfe93afc605e81f240e94948cadccd051e02ee7366a2d26 child 88a30f10dd545ed9d8954c8c4625e06e1130ff945e` |
| a | sentinel_pid_eq | 4 | `parent 723 child 722` |
