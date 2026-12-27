Inputs: rq3a-pilot2-20261227T232642Z.csv. Rows 96, measured child rows 48, error rows 0.

### Branch latency (ms; branch call until all 4 children answer)

| trace | point | mechanism | run | reps | median [95% CI] | range | parent stall (median) |
|---|---|---|---|---|---|---|---|
| L1 | 10 | c | 1 | 2 | 299 [282, 317] | 282–317 | 96.7 |
| L1 | 10 | b | 1 | 2 | 4,544 [4,533, 4,555] | 4,533–4,555 | 4,241.4 |
| L1 | 10 | a3 | 1 | 2 | 541 [491, 591] | 491–591 | 186.8 |
| L1 | 30 | c | 1 | 2 | 210 [202, 219] | 202–219 | 56.0 |
| L1 | 30 | b | 1 | 2 | 3,836 [3,418, 4,254] | 3,418–4,254 | 3,581.7 |
| L1 | 30 | a3 | 1 | 2 | 467 [387, 547] | 387–547 | 157.0 |

### Contrasts (ratio of median latencies; < 1 means ForkVM (c) is faster)

| trace | point | contrast | per run: ratio [95% CI] | verdict |
|---|---|---|---|---|
| L1 | 10 | c / b | run 1: 0.066 [0.062, 0.070] | not called different (needs two runs) |
| L1 | 10 | c / a3 | run 1: 0.553 [0.476, 0.645] | not called different (needs two runs) |
| L1 | 30 | c / b | run 1: 0.055 [0.047, 0.064] | not called different (needs two runs) |
| L1 | 30 | c / a3 | run 1: 0.450 [0.369, 0.566] | not called different (needs two runs) |

### Cost per child (medians)

Memory is read 200 ms after all 4 children answer (ready) and again 200 ms after parent and children have run the next step (after next).

| trace | point | mechanism | branch bytes (MiB) | child disk writes (MiB) | PSS ready (MiB) | PSS after next (MiB) | RSS ready (MiB) | RSS after next (MiB) | MemAvailable drop ready (MiB) | MemAvailable drop after next (MiB) |
|---|---|---|---|---|---|---|---|---|---|---|
| L1 | 10 | c | 7.2 | 0.0 | 8.4 | 115.3 | 10.7 | 117.6 | 58.0 | 533.9 |
| L1 | 10 | b | 512.0 | 0.2 | 10.7 | 86.4 | 34.6 | 140.5 | 503.7 | 691.6 |
| L1 | 10 | a3 | 1.0 | 0.0 | 21.2 | 103.3 | 55.5 | 150.9 | 99.1 | 424.7 |
| L1 | 30 | c | 7.3 | 0.0 | 8.5 | 114.7 | 10.8 | 117.0 | 62.2 | 530.9 |
| L1 | 30 | b | 512.0 | 0.2 | 10.7 | 87.5 | 34.7 | 141.7 | 487.4 | 721.7 |
| L1 | 30 | a3 | 1.0 | 0.0 | 21.2 | 106.4 | 55.7 | 154.2 | 74.1 | 446.9 |

### Fidelity: children matching their parent, per check (measured, non-planted)

| mechanism | children | work_eq | ignored_eq | status_eq | index_eq | tmp_eq | sentinel_alive | sentinel_pid_eq | sentinel_counter_eq | sentinel_buf_eq | procs_eq | next_obs_eq | next_files_eq | boot_id_eq | rng_eq |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| c | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 0 |
| b | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 16 | 0 |
| a3 | 16 | 16 | 16 | 16 | 16 | 16 | 0 | 0 | 0 | 0 | 0 | 16 | 16 | 16 | 0 |

Identity columns (`boot_id_eq`, `rng_eq`) record clone identity, not fidelity: PostFork reseeds the RNG by design.

### Planted faults (child 0: changed tracked file; child 1: killed sentinel): **all detected**

| trace | point | mechanism | child 0 work_eq | child 1 sentinel_alive | child 2 work_eq |
|---|---|---|---|---|---|
| L1 | 10 | c | 0 | 0 | 1 |
| L1 | 10 | b | 0 | 0 | 1 |
| L1 | 10 | a3 | 0 | 0 | 1 |
| L1 | 30 | c | 0 | 0 | 1 |
| L1 | 30 | b | 0 | 0 | 1 |
| L1 | 30 | a3 | 0 | 0 | 1 |

### Mismatches by mechanism and check (non-planted; detail truncated; full list in *.mismatches.jsonl)

| mechanism | check | count | example detail |
|---|---|---|---|
| c | rng_eq | 24 | `parent bf815df27405c5b6 child 906b6c6d509638f5` |
| b | rng_eq | 24 | `parent 40e36d4ce9d46a4b child 2b5adfdb897baafa` |
| a3 | procs_eq | 24 | `only in parent ["python3 /run/rq3a/sentinel.py "]; only in child []` |
| a3 | rng_eq | 24 | `parent 327a2fa5833a5ca0 child 51e56efb6654bdef` |
| a3 | sentinel_alive | 24 | `no answer from the sentinel` |
| a3 | sentinel_buf_eq | 24 | `parent Some("022962156356e67fe574ea906cff1142e2ea0754e9ba5a49272254d4b8f2823a") child None` |
| a3 | sentinel_counter_eq | 24 | `parent Some("10") child None` |
| a3 | sentinel_pid_eq | 24 | `parent Some("723") child None` |
