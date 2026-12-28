# HANDOFF — living state of the project

Update this file at the end of every session and after every milestone.

## Current state (2026-12-28, session 19: M0–M8 done; harness `harness-v2.2`; **RQ3 run complete, 360/360 cells (`ee65b92`); RQ3 analysis done (pilot); ADR-018 follow-up analysed (§7); RQ3a (ADR-019 + amendments 1–2) run complete and analysed (`results/wsl2-nested/RQ3A_ANALYSIS.md`)**; see "Next exact step")

- **M7 🟡 code complete (sessions 14–15), acceptance not yet:** ADR-011, 10 Tier A tasks + task image + task nodes, `grade.py --selfcheck` (10/10), `llm.py`, `tools.py`, `rollout.py` (IR-N), `calib.py`. Calibration rounds 1–3 done, tasks **frozen** below target (IR-4 1/10); IR-8 memory smoke OK ("Calibration record"). ADR-013 round 4 (2026-12-20): IR-4 **2/10 at 200k, 1/10 at 400k** → stop rule. ADR-014 (API model) stopped at its fit check (Groq free tier). Then ADR-015: harness v2 (phase machine + state card, IR and TS), dev set `tasks-dev/`, tag `harness-v2` ("Harness v2 iterations"). Remaining: a new calibration on the frozen 10 with v2 (Aadil decides), RQ3, IR-1 on ≥ 3 tasks into `results/rq3/ir/`.
- **M8 ✅ (sessions 15–16):** `tree_search.py` per §9 + ADR-012; fake-LLM acceptance tests and the microVM variant (`test_tree_search_vm.py`, fixed in session 16) pass ×3. See "M8 as built".
- **M9 🟡 RQ3 run complete, analysis in progress:** tooling from session 15 (`agent.rq3`, `agent.analyze`); grid `configs/rq3.toml` (50k/100k/200k × IR-1/IR-4/IR-8/TS × seeds 0–2 × 10 tasks, harness v2.2, Ollama 8k context). Run 2026-12-21 09:47–20:02 UTC: 360/360 cells, 0 failed cells, 24 Ollama restarts between cells (run record in "Next exact step"). Analysis plan (pre-registered vs exploratory) in `results/wsl2-nested/RQ3_ANALYSIS_PLAN.md` (committed before any result); analysis in `results/wsl2-nested/RQ3_ANALYSIS.md` (session 19). M9 acceptance met (`analyze` rebuilds every table from raw JSONL; `missing.txt` empty).
- **Smoke mode (session 15):** mock LLM + fake backend + `scripts/smoke.sh`; stages 1–4 passed (stages 3–4 in session 16).
- **M10 skeleton (session 15):** README sections, `RUNBOOK.md`, `scripts/run_all_experiments.sh`; paper and demo not started.
- **Environment (2026-12-17):** distro + sparse VHD on D:, WSL memory 11 GB / swap 8 GB; data fs mounted with `discard=async` after `setup_storage.sh` (sudo, run by Aadil after each WSL restart). LLM settings: `source scripts/llm_env.sh`.
- **M6 ✅ (session 12):** full rq1-latency and rq2-depth runs valid; headline RQ1/RQ2 numbers in "M6 plan" → "M6 full runs (session 12)". The bullets below describe the state at session 7 and are kept for reference.

Target machine: Windows 11, WSL2 Ubuntu 24.04, kernel 6.18.58.1-microsoft-standard-WSL2, 24 vCPUs, 7 GiB RAM until 2026-12-17, then 10 GiB visible (`memory=11GB`, `swap=8GB`), Rust 1.100.0. `$FORKVM_DATA` = btrfs loop fs. Image `base` (CI kernel 6.1.188, see `images/base/manifest.json`).

- **M6 tasks 1–5 done (sessions 6–7):** experiments A12–A14 (+ A12 for Full), `forkvm-bench ckpt-stall`, checkpoint resumes before ingest (ADR-004, I8), FIEMAP extent scan (ADR-009), crash-consistent recovery (ADR-007, I7). Code and ARCHITECTURE.md agree again. Details per task in "M6 plan".
- **M0, M1** ✅ (session 2). **M2, M3, M4** ✅ (session 3; details in the session log and facts X/Y below). **M5** ✅ (session 4).
- **M5 — what was built**
  - `crates/forkvm-orch` (tokio 1.54 + axum 0.8): `state.rs` (env table, node tree, per-env mutex, live-env semaphore, image base nodes, flattener wiring, startup recovery, shutdown), `http.rs` (the nine routes of ARCHITECTURE §8), `error.rs`, `main.rs` (flags: `--data --listen --max-live-envs --vcpus --mem-mib --flatten-fanout --flatten-depth --firecracker`).
  - `forkvm-vmm::recover_nodes` (`src/recover.rs`): rebuilds the `LayerStore` from `layers/*.fvl` and the nodes from `nodes/*/node.json`, leaves exactly one pin per node top, reclaims layers no node reaches, skips (never deletes) unreadable nodes.
  - `python/forkvm_sdk` (requests, frozen dataclasses, typed errors `NotFoundError`/`ConflictError`/`CapacityError`), ruff clean.
- **M5 acceptance** (`python/forkvm_sdk/tests/test_orchestrator.py`, 5 tests, **5/5 consecutive runs green**, each run on a fresh orchestrator process per test):
  - create env, exec, fork 4, fork one child 4 again, isolation on disk and tmpfs across all 9 envs, inheritance down the tree, destroy everything → `/stats` reports 0 live envs, 1 layer, 1 node;
  - fork **and** checkpoint return HTTP 409 while an exec runs; the exec is undisturbed; the same fork succeeds afterwards;
  - orchestrator restart preserves nodes, after SIGKILL (2 stray Firecrackers killed, stale env dirs removed) and after SIGTERM; the recovered nodes spawn with the right state at each level and no new cold boot happens;
  - flatten policy wired: with `--flatten-fanout 2` a node forked twice becomes File-backed in the background; earlier children keep working; a later spawn sees the same state.
- **Full suite:** `cargo test --workspace` → **29 passed, 0 failed, 1 ignored** (`compaction_preserves_resolution`). With `FORKVM_KVM_TESTS=1` under `sg kvm`: the 7 Rust KVM tests pass, plus the 5 SDK tests. `FORKVM_REQUIRE_UFFD=1 cargo test -p forkvm-pager` → 12 passed, 1 ignored. `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --check`, `ruff check`, `ruff format --check` clean.

How to run:

```bash
cargo run -p forkvm-orch -- --data ~/forkvm-data --listen 127.0.0.1:7878     # under `sg kvm -c "…"` until a fresh login
python3 -m venv .venv && .venv/bin/pip install -e python/forkvm_sdk pytest
sg kvm -c "FORKVM_KVM_TESTS=1 .venv/bin/pytest python/forkvm_sdk/tests -q"   # starts its own orchestrators on free ports
sg kvm -c "FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm -- --nocapture"
```

Not done: M4 task 5 (compaction, optional), M6–M10.

All latency figures in this file are single test printouts on a noisy 7 GiB WSL2 box. **None is a benchmark result**; nothing here may be quoted in README/paper/résumé (project rule "Numbers are measured").

## M5: choices beyond the written spec

None changes a decision D1–D9 or an invariant; no ADR was written. Review these in the M6 design session.

1. **Image base nodes (D3).** `POST /envs {image}` spawns from the image's base node. The first use of an image cold-boots it once, takes a Full checkpoint, destroys the cold-booted env, and marks the node with a file `nodes/<nid>/image_base` containing the image name. This is why "destroy everything" leaves 1 layer. Base nodes cannot be deleted through the API (409). Nothing prewarms an image at build time; the first `POST /envs` after a fresh data dir pays the cold boot.
2. **One VM shape per orchestrator.** vCPUs and memory come from `--vcpus/--mem-mib` (default 2 / 512) and are baked into each image's base node. The API has no per-env size. Changing the flags does not rebuild an existing base node.
3. **Exec default timeout 120 s** when the request has no `timeout_ms` (so a stuck command cannot hold the env mutex forever); `timeout_ms: 0` still means none. The exec response also carries `signal`; stdout/stderr are returned as lossy UTF-8 strings.
4. **D4 semantics as implemented.** exec waits for the env mutex; fork and checkpoint use try-lock and return 409 if an exec, fork or checkpoint is in flight. `DELETE /envs/{id}` on a busy env SIGKILLs its Firecracker first, so the exec in flight fails fast, then destroys it.
5. **`max_live_envs` is enforced with HTTP 429**, not by queueing (default 16). The transient cold-booted env of item 1 is not counted.
6. **Orchestrator owns its data dir.** At startup it kills every Firecracker whose cwd is under `envs/`, deletes `envs/*`, and deletes layers no node reaches. Never start one against a data dir that another orchestrator or a running Rust KVM test is using.
7. **Flattening.** After every fork and spawn the orchestrator calls `Flattener::maybe_submit` (fanout ≥ 8 spawns, or depth > 16, configurable). `DELETE /nodes/{id}` waits (up to 120 s) for a flatten or spawn in flight on that node.
8. **Fork all-or-nothing.** If any child fails to spawn, the children already started are destroyed and the new node is dropped (this was already `Env::fork` behaviour).
9. `/stats` latency entries are running count/mean/last/max per phase (`checkpoint.*`, `spawn.*`, `fork.total`, `exec.total`), reset at restart. They are operational counters, **not** benchmark output.

## M6 design decisions (session 5)

| # | Question | Decision | ADR |
|---|---|---|---|
| 1 | Diff-checkpoint stall | Resume the parent before ingest (the correctness argument holds; it is in ARCHITECTURE §3.2). This shortens the parent stall only. The scan itself gets a `FIEMAP` trial under a fixed rule (task 4); if adopted, that commit adds its own ADR amending D6. | ADR-004 |
| 2 | A3, bloated diffs from Uffd parents | Not fixed in M6: the cause is outside the repo, and a trim at ingest saves neither stall nor written bytes. Measured in `rq2-depth` instead. §4.1's "exactly the written pages" corrected to "a superset". | ADR-005 |
| 3 | Compaction | **Out of M6.** No RQ or scheme needs it, the flattener already bounds depth, and it is the riskiest open piece (it renumbers chain indices under cached owner tables and live sessions). It stays a stretch item after M9. No ARCHITECTURE change. | none |
| 4 | Benchmark path | `forkvm-bench` calls `forkvm-vmm` in process for all five RQ2 schemes and for RQ1's memory sweep. The HTTP API gets no backend option and no per-env size. One `via=http` series per latency benchmark shows the API's overhead. | ADR-008 |
| 5 | Fault traces | Recorded per node by a donor env, mechanism in `forkvm-vmm`, driven by the harness, persisted as `nodes/<nid>/fault.trace`. No orchestrator policy, no API. | ADR-006 |
| 6 | Method for the stall benchmark | `forkvm-bench ckpt-stall`, specified in task 2 and ARCHITECTURE §10. | ADR-008 |
| 7 | Startup cleanup | The write order (node record last) already makes reclaiming safe after a crash in the middle of a checkpoint. Four other gaps found by code reading are fixed by task 5. | ADR-007 |

**Bugs found by reading the code in session 5 (none observed failing; all fixed by the M6 plan, none fixed yet):**

- **B1 (silent, task 3) — fixed in task 3.** `Env::checkpoint` that fails after `snapshot/create` resumes the env and leaves its chain top unchanged, but the dirty log may already be reset. The env's next Diff would then miss pages and produce a wrong node without any error. → I8 (`chain_broken`).
- **B2 (task 5) — fixed in task 5.** `recover_nodes` skips a node it cannot load and then reclaims the layers only that node referenced, in the same start.
- **B3 (task 5) — fixed in task 5.** `Node::drop_node` unlinks layers before removing the node dir; a crash between the two leaves a `node.json` that points at a missing layer.
- **B4 (task 5) — fixed in task 5.** Leaks after a crash in the middle of a checkpoint: `nodes/<nid>/` without `node.json` (holds a reflinked rootfs) and `layers/<lid>.mem` without `.fvl` are never removed.
- **B5 (task 5, guard only) — guard added in task 5.** Nothing but the layer index is fsynced. After a host crash or a killed WSL VM a `node.json` can exist while its `.mem` lacks data; `Layer::open` would accept it (size and index checksum only).

## M6 plan

`[LABOR]`, but tasks 1–5 touch the checkpoint and recovery paths: do them in order, one commit each, and stop on any failed gate. Everything that boots VMs runs under `sg kvm -c "…"`. All CSVs go to `results/<host-label>/` (keep each under 5 MB) with a run-metadata JSON next to them.

**Task 1 ✅ (session 6): experiments, before any product code changes.** New `crates/forkvm-vmm/examples/probe_m6.rs`; results go into "Verified facts" as Z1…, and A12–A14 below are closed.
- *A12 (gates task 3).* After a Diff `snapshot/create` returns and the VM is resumed: `/proc/<fc pid>/fd` holds no descriptor on `<lid>.mem` or `vmstate`; a guest helper then dirties 64 MiB; the SHA-256, size, mtime and extent bitmap of `<lid>.mem` are unchanged 5 s later. Then a second Diff contains the helper's pages (the dirty log was reset at the first snapshot, not lost at resume). 5 runs, File-restored and Uffd-restored parent.
- *A13 (gates task 4).* On ≥ 20 fresh Diff files (both parent backends, idle and 64 MiB dirty): the bitmap built from one `FIEMAP` walk equals the `SEEK_DATA/SEEK_HOLE` bitmap, scanning in both orders. Record every extent flag seen (`DELALLOC`, `UNWRITTEN`, `ENCODED`, `NOT_ALIGNED`, …) and the extent count. No timing conclusions here.
- *A14 (information only).* Where does the scan time go: time the SEEK scan on a fresh Diff as is, after `fdatasync`, and 2 s later. This tells whether the cost is tied to unwritten-back data (Y4's guess).
- *Acceptance:* the probe runs to completion 5 times; Z-facts written. **If A12 fails: stop, revert ADR-004 in ARCHITECTURE.md with the evidence, report.**

**Task 2 ✅ (session 6): `crates/forkvm-bench` skeleton + `ckpt-stall`.** Workspace crate, in-process on `forkvm-vmm`, own data root (`--data`, default `$FORKVM_DATA/bench`, with `images` reachable from it; refuse to start if the root has a live orchestrator's envs). Run metadata JSON (Firecracker version, host kernel, CPU model, git commit, host label, command line).
- Additions it needs elsewhere: `CheckpointTimings` split of `layer_ingest` into `scan`, `index_write`, `table_build`, plus `extents`; a guest dirty helper (touch M MiB of fresh memory; a script in the image or a `python3 -c` exec, no agent protocol change).
- *Method (the answer to design item 6):*
  - Cell = parent backend {File, Uffd} × dirty size {idle, 16, 64, 256 MiB} × variant. Variants are added by tasks 3 and 4; in task 2 there is one (the current code).
  - One repetition = spawn a fresh env from a fixed node (so depth and starting state are constant) → wait for the agent → run the dirty helper → settle 200 ms → checkpoint → write the row → destroy the env, drop the node.
  - Per cell: 3 warm-up repetitions discarded, then 100 measured (`--reps`; `--quick` = 5 measured, two dirty sizes). Cells interleaved round-robin.
  - Row: cell, repetition, wall time, every `CheckpointTimings` field (pause, snapshot_write, disk_reflink, scan, index_write, table_build, resume, parent_post_fork, parent_stall, **checkpoint_total** = call → node committed), layer_pages, extents, bytes_written, and host state before the repetition (`MemAvailable`, `Dirty`, `Writeback`, load1).
  - Reported by `scripts/plot.py`: per cell p50, p90, p99 and max of `parent_stall`, `checkpoint_total` and each phase; for two variants, the ratio of medians with a 95 % bootstrap interval (10 000 resamples).
  - A remedy is judged on **two full runs** made in separate sessions with nothing else running (no orchestrator, no tests, no build). Same direction and interval excluding 1 in both, or it is "no measurable difference".
  - Caches are not dropped (that needs sudo); the host-state columns are there to spot a disturbed repetition, not to delete it. No row is removed after the fact.
- *Acceptance:* `cargo run -p forkvm-bench --release -- ckpt-stall --quick --host-label wsl2-nested` writes a CSV with 5 measured rows for every cell and the metadata JSON; a full baseline run of the current code is in `results/`; unit test for the percentile and bootstrap code against hand-computed values (in Python, with `plot.py`).
- *Done (session 6):*
  - `crates/forkvm-bench` (`main.rs`, `harness.rs`, `ckpt_stall.rs`); data root `$FORKVM_DATA/bench` by default (refuses a root with an `image_base` node or live Firecrackers under its `envs/`; clears its own `envs/ nodes/ layers/` at start; `images` is a symlink to the main images). Metadata JSON also records `git_dirty` and, for a dirty tree, `git_diff_sha256` (sha256 of `git diff HEAD` + untracked files under `crates/` and `scripts/`), so a run on an uncommitted tree can be matched to a commit.
  - `forkvm-pager`: `Layer::ingest_sparse_with_stats` → `IngestStats {scan, index_write, extents}`. `CheckpointTimings` gained `scan`, `index_write`, `table_build`, `extents`, `checkpoint_total` (call → `node.json` written); `/stats` gained `checkpoint.{scan,index_write,table_build,total}`.
  - Dirty helper: `python3 -c` that writes one byte per page of a fresh anonymous `mmap` of M MiB, then exits. **Not tmpfs:** the first full run aborted at the 256 MiB cell because the guest's `/dev/shm` is capped at half of its 512 MiB. That aborted run and one `--quick` smoke run made with the tmpfs helper were deleted before commit; no other run exists.
  - `scripts/plot.py summary|compare` (stdlib only; PNGs come in task 10) and `scripts/tests/test_plot_stats.py` (4 tests, hand-computed type-7 percentiles and bootstrap bounds). Root `ruff.toml` (line length 110, as in the SDK).
  - `--quick` smoke run: 32 rows (2 backends × {0, 64} MiB × 8 repetitions, 3 of them warm-up), metadata written. Not kept (superseded helper, see above); the full run below covers it.
  - **Baseline** `results/wsl2-nested/ckpt-stall-20261117T035625Z.csv` (variant `current` = ingest inside the pause; 8 cells × (3 warm-up + 100); 1 271 s; tree = commit of task 2, `git_diff_sha256` re-checked after rebuilding it). Medians: parent stall File 300 / 386 / 404 / 552 ms and Uffd 1 020 / 1 070 / 1 080 / 1 260 ms for 0 / 16 / 64 / 256 MiB dirty; scan 248–308 ms (File parent) and 956–979 ms (Uffd parent) of that; snapshot write 35–230 ms (File) and 48–278 ms (Uffd). One run on one host: a baseline, not a comparison.

**Task 3 ✅ (session 6): implement ADR-004** (A12 passed).
- `Env::checkpoint` in the §3.2 order; `node.json` written last; `chain_broken` flag on `Env` (I8) with `checkpoint`/`fork` refusing; orchestrator maps it to HTTP 409 with a message. A bench-only `Ctx` switch keeps the old order selectable (like `post_fork_on_spawn`) so both can be interleaved in one `ckpt-stall` run.
- *Acceptance:* (a) all existing tests unchanged and green: 29/1 non-KVM, the 7 Rust KVM tests and the 5 SDK tests, 3 consecutive runs each (M4's rebase oracle and depth-8 test are the equivalence check for the new order); (b) new KVM test: a guest process keeps writing memory and a file across a checkpoint; a child spawned from the node sees exactly the pre-snapshot state (counter value and file content captured by the last pre-snapshot exec), the parent keeps counting, and a second checkpoint of the parent yields a child with the later state; (c) new test: a checkpoint forced to fail after `snapshot/create` (bench/test hook that makes ingest return an error) leaves an env that still execs and whose `checkpoint` and `fork` return the I8 error; (d) `ckpt-stall` with variants {ingest-in-pause, resume-first}, two full runs, results recorded. The claim to check is about `parent_stall` only.
- *Done (session 6):*
  - `Env::checkpoint` in the §3.2 order (pause → create → reflink → resume → PostFork → ingest, retried once → `node.json` last); split into `checkpoint` + `checkpoint_steps`; nothing in the env's chain state changes before the commit. `Env::chain_broken()` (I8) set on any failure after `snapshot/create` was sent; `checkpoint`/`fork` then refuse with an error naming I8; the orchestrator returns **HTTP 409** for them. `Ctx::checkpoint_order` (`ResumeFirst` default, `IngestInPause` for the benchmark) and `Ctx::inject {fail_ingest, ingest_delay_ms}` (test-only fault injection, zero in production).
  - `tests/m6_checkpoint.rs`: (b) `parent_writes_during_ingest_stay_out_of_the_node` (File and Uffd parent; 1.5 s injected ingest delay so the window is deterministic; a guest writer is SIGSTOPped, the checkpoint starts, a watcher SIGCONTs it over vsock as soon as `nodes/<nid>/rootfs.ext4` exists, and sees the counter advance while `node.json` is still missing; the child's digest of the writer's 16 MiB buffer + tmpfs + disk counters equals the parent's pre-snapshot digest; a second checkpoint gives a child with the later state); (c) `failed_checkpoint_breaks_the_chain` (2 injected failures → I8 error, no files left, exec works, checkpoint/fork refused; 1 injected failure → retry succeeds, env healthy, children correct).
  - **Test fix (justified):** the first version of (b) also asserted that every page stamp in child 2 equals the counter. It failed once (a page read 0) although child == parent digest held. Diagnosis (`examples/probe_m6_zero.rs`, Z5): CPython's `struct.pack_into` zero-fills its target before writing, so a SIGSTOP between the two leaves a 0 at exactly the page being stamped; it happens in a cold-booted VM never snapshotted, with File and Uffd backends, with and without checkpoints. Not a ForkVM defect. The writer now stamps with slice assignment (no zero-fill) and the strict stamp assertion was **kept** (stamps must be iteration c1 or c1+1).
  - *Acceptance (a):* 3 consecutive rounds of `cargo test --workspace` (31 passed, 1 ignored; the 2 new KVM tests count as passed when skipped), `FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm` (10 passed) and the 5 SDK tests: all green. (b) and (c) passed 3/3 after the test fix (plus 3 earlier runs of (c)). Note: the vmm KVM count of 10 = fc_api 1 + m1 1 + m2 1 + m3 1 + m4 3 + recover 1 + m6 2.
  - *Acceptance (d):* `results/wsl2-nested/ckpt-stall-20261117T050827Z.csv` and `…T060227Z.csv` (2 variants × 8 cells × (3 + 100); ≈ 54 min each). The two runs were made back to back in one agent session with nothing else running, not in two separate login sessions. Ratio of median **parent stall** resume-first / ingest-in-pause, 95 % bootstrap interval, run 1 | run 2: File 0 MiB 0.128 [0.118, 0.132] | 0.154 [0.147, 0.158]; File 16 0.139 | 0.156; File 64 0.218 | 0.247; File 256 0.450 [0.436, 0.471] | 0.428 [0.413, 0.442]; Uffd 0 0.052 [0.049, 0.055] | 0.061 [0.059, 0.064]; Uffd 16 0.063 | 0.075; Uffd 64 0.094 | 0.103; Uffd 256 0.234 | 0.216. Every interval excludes 1 in both runs: **the parent stall is shorter in every cell.** Median stall with resume-first: 42–44 ms (File, idle) to 292–414 ms (256 MiB dirty, where the snapshot write dominates). **Checkpoint latency** (`checkpoint_total`): no measurable difference (ratios 0.97–1.00; one cell per run excluded 1, a different cell each time and by ≤ 3 %), as ADR-004 said.

**Task 4 ✅ (sessions 6–7): scan method — FIEMAP adopted (ADR-009).**
- Add a `FIEMAP` extent scanner next to the SEEK one in `forkvm-pager`, selectable (default SEEK). I1–I3 stay asserted for both.
- *Adoption rule, fixed now:* make FIEMAP the default iff (i) in a debug mode that runs both scanners on every ingest, the bitmaps are equal on every checkpoint of two full `ckpt-stall` runs and of the M4 and SDK suites; (ii) M4's rebase oracle passes 5/5 with FIEMAP; (iii) the ratio of median `scan` time FIEMAP/SEEK has a 95 % interval entirely below 0.7 in both runs, for both parent backends. Otherwise SEEK stays, the scanner stays selectable for bare-metal reruns, and the result is recorded here.
- If adopted: ADR-009 amending D6's "(`lseek(SEEK_DATA/SEEK_HOLE)`)" in the same commit, with the CSVs as evidence.
- *Acceptance:* the rule's three checks are run and their outcome written down either way; pager unit tests cover the FIEMAP scanner on the same sparse-file cases as SEEK (including an all-zero written page, V3).
- *Done (session 6):* `forkvm-pager`: `ExtentScanner {Seek (default), Fiemap}`, `ScanConfig {scanner, verify}`, `Layer::ingest_sparse_with`, `fiemap_bitmap` (no `FIEMAP_FLAG_SYNC`; DELALLOC = data, UNWRITTEN = hole, NOT_ALIGNED/INLINE/TAIL refused, I2 alignment checked), `IngestStats::verify`. `Ctx::scan` from `FORKVM_EXTENT_SCANNER` (`seek`|`fiemap`) and `FORKVM_VERIFY_SCAN=1`; `CheckpointTimings::scan_verify`; bench variant `fiemap`, flag `--verify-scan`, CSV column `scan_verify_ms`. Pager test `seek_and_fiemap_scanners_recover_the_written_pages` (both scanners, fresh and fdatasynced files, verify on; passes on tmp and on the btrfs data fs).
- *Adoption rule, all three checks PASS:*
  - (i) verify mode (both scanners on every ingest, any difference fails the checkpoint): no difference in 2 × 1 648 diff ingests of the two full runs below, in 5 runs of the M4 suite and in the SDK suite (both with `FORKVM_EXTENT_SCANNER=fiemap FORKVM_VERIFY_SCAN=1`).
  - (ii) M4 incl. the rebase oracle with FIEMAP: 5/5.
  - (iii) `results/wsl2-nested/ckpt-stall-20261117T065939Z.csv` and `…T074240Z.csv` (variants resume-first vs fiemap, `--verify-scan`, 8 cells × (3 + 100), ≈ 46 min each, back to back in one session): ratio of median `scan` FIEMAP/SEEK 0.005–0.007 in every cell in both runs, all 95 % intervals ≤ 0.007 (File: median 204–313 ms → 1.3–2.1 ms; Uffd: 908–941 ms → 4.6–4.8 ms).
- *Adopted (session 7):* `ExtentScanner::Fiemap` is the default in the pager and in `Ctx::from_env` (unset `FORKVM_EXTENT_SCANNER` = `fiemap`; `seek` still selectable; `forkvm-bench` variants `ingest-in-pause`/`resume-first` pin SEEK explicitly, `fiemap` pins FIEMAP). ADR-009 written, D6 amended in §4.2. With the new default, 3 consecutive rounds: `cargo test --workspace` 32 passed / 1 ignored; `FORKVM_REQUIRE_UFFD=1 cargo test -p forkvm-pager` 13 passed / 1 ignored; `FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm` 10 passed; SDK 5 passed.
- *Folded in from the task 3 review (session 7):*
  - A12 for **Full** snapshots (`probe_m6 --case full`, Z6): passed 10/10.
  - `m6_checkpoint::parent_writes_during_ingest_stay_out_of_the_node` strengthened: the writer verifies every page against its previous stamp before overwriting it (errors counted in `/dev/shm/selfcheck`, reported in each digest), and `assert_consistent` (stamps ∈ {c, c+1} and zero self-check errors) now runs on the parent before checkpoint 1, child 1, the parent before checkpoint 2, child 2, and the parent after running on past checkpoint 2. 3/3 green; all 30 digests had 0 self-check errors.

**Task 5 ✅ (session 7): implement ADR-007.**
- `recover_nodes`: delete uncommitted node dirs and index-less `.mem` files; quarantine unreadable nodes and skip the reclaim when any exists; `Node::drop_node` removes `node.json` first; `node.json` gains `boot_id`; orchestrator `syncfs` + `synced.json` after an image base node and at clean shutdown; `/stats` gains `quarantined_nodes`.
- *Acceptance* (non-KVM, in `crates/forkvm-vmm/tests/recover.rs`, built from synthetic layers): one test per crash point, each asserting what is kept and what is deleted: (a) node dir with vmstate only; (b) `.mem` without `.fvl`; (c) `.fvl` + `.mem` + node dir without `node.json`; (d) complete node; (e) flatten interrupted before and after the `node.json` rewrite; (f) drop interrupted after `node.json` removal; (g) corrupt `node.json` beside a healthy node: nothing reclaimed, the healthy node served, the other quarantined; (h) node with a foreign `boot_id`, listed and not listed in `synced.json`. Plus the existing SDK restart test (SIGKILL and SIGTERM) still green 3 times.
- *Done (session 7):*
  - `forkvm-vmm::recover` (now `pub mod`): `recover(ctx) -> Recovery {nodes, quarantined, deleted, reclaimed_layers, reclaim_skipped}`; deletes `layers/*.tmp`, `.mem` without `.fvl`, node dirs without `node.json`; quarantines a committed node whose `node.json` is unreadable, names a missing file or layer, or was written in another boot (or records none) and is not in `synced.json`; reclaims unreferenced layers only when nothing is quarantined. `recover_nodes` kept as a wrapper. `sync_data(ctx, ids)` = `syncfs` + `synced.json` (temp, fsync, rename, dir fsync). `boot_id()` from `/proc/sys/kernel/random/boot_id`.
  - `Node::write_json` records `boot_id`; `Node::drop_node` removes `node.json` first, then unpins, then removes the dir.
  - Orchestrator: startup uses `recover` and logs deletions/quarantine/reclaim; `/stats` gains `quarantined_nodes` and `quarantined [{id, reason}]` (SDK `Stats.quarantined_nodes`); `sync_data` over all nodes after an image base node is created and at clean shutdown (failures logged, not fatal).
  - `tests/recover.rs` rewritten as one test per crash point (a)–(h) (8 tests; (e) covers both sides of the flatten rewrite, (f) also forces `drop_node` to fail after the un-commit with a read-only `layers/` and checks the restart finishes the drop). **Test replaced, with justification:** the M5 test `recovers_nodes_and_reclaims_unreferenced_layers` asserted that a node with a missing layer is skipped *and* the reclaim still runs (bug B2) and that a node dir without `node.json` is kept (B4); ADR-007 reverses both. Its other checks (chains, owner tables, pins, orphan reclaim, drop reclaims everything) moved into (d) unchanged. `crates/forkvm-orch/tests/api.rs` gains `quarantined_nodes_are_reported_in_stats`.
  - SDK tests now use a session-owned data root `$FORKVM_DATA/sdk-tests` (wiped at session start, `images` symlinked): the main data dir's image base node predates `boot_id`, would be quarantined, and would stop every start from reclaiming layers, breaking the "1 layer" check. This makes the tests hermetic; no test assertion changed.
  - *Acceptance:* 3 consecutive rounds: `tests/recover.rs` 8/8 on the temp fs and on the btrfs data fs; `cargo test --workspace` 40 passed / 1 ignored; `FORKVM_REQUIRE_UFFD=1 cargo test -p forkvm-pager` 13 / 1; `FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm` 17 passed; SDK 5 passed (incl. restart after SIGKILL and SIGTERM). B2–B5 fixed (B5 as the quarantine guard).

**Task 5b ✅ (session 8): review fixes for task 5 (ADR-010, amends ADR-007).** `synced.json` = node id → top layer (read before `syncfs`); recovery serves a foreign-boot node only on an exact match, so sync → flatten → host crash quarantines (test `crash_i`). Background sync every `--sync-interval-s` (default 30, 0 off). `forkvm-orch discard-quarantined --data <dir>` (no accept). `flock` on `<data>/orch.lock`: one owner per data dir (second orchestrator / discard refused while one runs; test `data_dir_lock_and_discard_quarantined`). `try_exists` everywhere in recovery's delete decisions; an error quarantines, never deletes (test `crash_j`, EACCES on a node dir). `store::remove_files` unlinks `.fvl` before `.mem`. Case (d) checks child counts again. `scripts/README.md`: stop the orchestrator with Ctrl+C before `wsl --shutdown`. Acceptance: `tests/recover.rs` 10/10 × 3 on tmp and on btrfs; `forkvm-orch` API tests 3/3 × 3; full suite with VM and SDK tests green (workspace 43 passed / 1 ignored, pager 13 / 1, vmm KVM 19, SDK 5).

**Task 6 ✅ (session 8): harness hooks in `forkvm-vmm`** (ADR-006, ADR-008). Snapshot type selectable per checkpoint (harness-only "always Full"); `Env::take_fault_trace` / `Node::set_fault_trace` with `fault.trace` persistence and loading in `recover_nodes`; resolver and trace recording per spawn rather than only through the `Ctx` template if that is simpler.
- *Acceptance:* KVM test: record a trace on a donor running a fixed command, spawn again with prefetch, the second env's session reports `prefetched_pages > 0` and fewer demand faults for the same command, and its guest state is correct; a Full checkpoint of a restored env spawns correctly with the File backend.
- *Done (session 8):* `Ctx::snapshot_mode` (`SnapshotMode::{Auto, AlwaysFull}`; AlwaysFull makes every checkpoint a Full flat base of depth 1, parent link kept in the tree); `Node::spawn_with(ctx, backend, &SpawnOptions {record_trace, resolver, prefetch})` (`spawn` = defaults: no recording, ctx resolver, prefetch on); `Env::take_fault_trace()`; `Node::set_fault_trace()` writes `nodes/<nid>/fault.trace` (LE u64, temp + rename); recovery loads it (malformed → ignored, never quarantines); `adopt_flat` deletes it. Re-exports `Resolver`, `SnapshotMode`, `SpawnOptions`, `FAULT_TRACE_FILE`.
  - Tests: `tests/m6_hooks.rs` — `fault_trace_recorded_by_donor_is_prefetched_by_later_spawns` (Diff node depth 2; donor with recording runs a fixed Python workload; trace stored and persisted; next Uffd spawn prefetched ≈ 20k pages and took 137 demand faults vs the donor's 3 654 in one printout, same output and marker; `prefetch: false` prefetches nothing) and `always_full_checkpoint_of_a_restored_env` (Uffd and File parents; Full node depth 1 with all 131 072 pages, File child sees disk + tmpfs state; the next Diff chains on it). `tests/recover.rs` + `fault_trace_is_recovered_and_malformed_ones_ignored`. 4/4 runs green.
  - Suite: workspace 46 passed / 1 ignored; pager (REQUIRE_UFFD) 13 / 1; vmm KVM 22; SDK 5.

**Task 7 ✅ (session 9, code + quick runs; full runs overnight): `rq1-latency`, `rq1-memory`, `rq1-density`** per SPEC §2 and §4 (guest memory 256 MiB–2 GiB, fan-out 1–64, dirty size), with the §10 method. Sweeps that cannot fit a 7 GiB host are capped and the cap is written into the CSV and the metadata, never dropped silently.

- *Done (session 9):* `crates/forkvm-bench/src/rq1.rs`. Schemes (ADR-008, pinned per repetition): `diff-uffd` (default fork: Diff + Uffd children) and `full-file` (`SnapshotMode::AlwaysFull`, File children sharing the page cache). Every repetition forks a fresh parent spawned from the Full base node of its guest size (one cold boot per size per run). Cap rule (in metadata; capped cells written once as `status=capped` rows): `(clones + 1) × 128 MiB > 0.6 × MemAvailable at start` — on this host fan-outs ≥ 32 are capped. `rq1-latency`: guest 256/512/1024/2048 MiB × fan-out 1/4/8/16/32/64 × dirty 0/64 MiB; metric = `Env::fork` call → all children answered PostFork, plus checkpoint and per-child spawn breakdown. `rq1-memory`: 8 clones of a 512 MiB guest, workloads `idle` and `python` (stdlib imports + compute; **stand-in for SPEC's "run test suite" until M7's task images exist**); per child PSS/RSS/Private_Dirty/Shared_Clean and bench-process RSS ÷ clones (the pager lives in the bench process). `rq1-density`: idle clones of one node spawned until ΣPSS + bench RSS growth > 2048 MiB, 64 clones, or MemAvailable < 1 GiB. Shared helpers moved to `harness.rs` (`dirty`, `sh`, `base_node`, `smaps_kib`). Default reps: 30 (latency, memory), 5 (density).
- *Acceptance (quick):* each `--quick` run finished and wrote CSV + metadata: latency 27 s, memory 82 s, density 52 s (`results/wsl2-nested-quick/`; smoke output, not results). Full runs: see "Overnight runs".

**Task 8 ✅ (session 9, code + quick run; full run overnight): `rq2-depth`**, d = 1…32, all five schemes, per-fork rows with latency breakdown, bytes written, layer pages, **pages identical to the parent chain** (ADR-005, computed offline after the run), fault service time p50/p99 from pager stats, time to first exec.

- *Done (session 9):* `crates/forkvm-bench/src/rq2.rs`: schemes `s-full` (AlwaysFull, File), `s-rebase` (Diff + `cp --reflink=never` of the parent's flat file + `snapshot-editor edit-memory rebase`, File from the result kept in the node dir), `s-walk` (Uffd, `Resolver::Walk`), `s-table` (Uffd, Table, no prefetch), `s-table-pf` (Uffd, Table, prefetching a trace recorded by an untimed donor spawn running the same first exec). Chains of all schemes interleaved; each level dirties 16 MiB, forks one child (checkpoint (+ rebase) + spawn = `fork_ms`), times the child's first exec, then the child continues the chain. Columns include bytes written (checkpoint files + rebased file), layer pages, **pages identical to the parent chain** (ADR-005, counted after timing), faults, pages installed/prefetched, fault mean and p50/p99 (log2-bucket upper bounds).
  - `forkvm-pager`: `Stats::fault_hist` (24 log2 µs buckets) + `Stats::fault_quantile_us`; unit test `fault_histogram_buckets_and_quantiles`.
  - *Acceptance (quick):* `rq2-depth --quick` (depth 4, 1 warm-up + 2 chains per scheme) finished in 64 s, rows for every scheme and depth, bench root empty afterwards (`results/wsl2-nested-quick/`). One printout, not a result: in that smoke run Uffd-parent diffs at depth ≥ 2 had 60–85 % of their pages identical to the parent chain (Y2/ADR-005 effect); the full run will quantify it.

**Task 9 ✅ (session 9): `baselines`** (`scripts/baselines/{docker.sh, criu.sh}`): cold boot, Docker create+start, Docker+CRIU (verify **A11**; if it does not run under WSL2, the CSV row says "not runnable" with the error), naive full-copy clone. Anything here that needs sudo or a package install is given to Aadil as a command, not run.

- *Done (session 9):* `crates/forkvm-bench/src/baselines.rs` + `scripts/baselines/{docker.sh, criu.sh}` (each prints `ok <ms>` or `not_runnable <reason>`). Baselines: `fc-cold-boot` (cold boot → agent Ping), `fc-naive-full-copy` (`cp --reflink=never` of the base's 512 MiB memory file + File restore → PostFork reply), `forkvm-file` (spawn from the Full base node, File), `forkvm-uffd-deep` (spawn from a depth-8 Diff chain, Uffd), `docker` (create + start + `exec true`, ubuntu:24.04), `docker-criu` (`docker start --checkpoint` + `exec true`). Not-runnable baselines are written once, never as warm-up rows.
  - **A11 resolved: Docker + CRIU is "not runnable" here** — CRIU is not installed (`sudo apt install criu` would be needed) and, for the plain Docker baseline too, the Docker engine is unreachable: the only `docker` on PATH is Docker Desktop's Windows CLI and its engine (`npipe:////./pipe/dockerDesktopLinuxEngine`) is not running. To get these rows: start Docker Desktop with WSL integration (and enable experimental features for checkpoint), `sudo apt install criu`, then rerun `forkvm-bench baselines`. The CSV keeps the exact reasons.
  - *Acceptance:* `baselines --quick` 21 s; **full run done** (83 s, under the 20-min rule): `results/wsl2-nested/baselines-20261117T173153Z.csv` (3 warm-up + 30). fc-cold-boot p50 1662 ms / p99 3248 ms; fc-naive-full-copy p50 349 ms / p99 625 ms; forkvm-file p50 70 ms / p99 93 ms; forkvm-uffd-deep p50 59 ms / p99 82 ms. (A first full run, `…T173011Z`, was deleted before commit: its not-runnable rows were flagged as warm-up, a labelling bug fixed before the rerun.)

**Task 10 ✅ (session 9): `scripts/plot.py`, `all --quick`, `via=http` series.**
- *Acceptance for tasks 7–10 (MILESTONES M6):* `cargo run -p forkvm-bench --release -- all --quick` finishes in < 20 min and writes a non-empty CSV for every subcommand; `python scripts/plot.py results/` produces one PNG per CSV; the metadata JSON is written; `ruff` clean; full suite, clippy and fmt clean.

- *Done (session 9):* `forkvm-bench all` runs ckpt-stall, rq1-latency, rq1-memory, rq1-density, rq2-depth, baselines in order (stops at the first failure). `via=http`: `rq1-latency` adds scheme `http` (guest 512 MiB only): the same fork as `POST /envs/{id}/fork` on a real `forkvm-orch` process started by the bench (`src/http_orch.rs`: own data root `<bench root>/http-orch`, `--sync-interval-s 0`, default policy, SIGTERM at the end); CSV column `via` = `inproc` | `http`. `scripts/plot.py <dir>` renders one PNG next to every CSV (per-kind figure, host label in the title; matplotlib imported only for rendering); `scripts/requirements.txt` pins matplotlib 3.9.2 + pytest; `.gitignore` excludes `results/**/*.png` (no images in git) — PNGs are regenerated, not committed.
  - *Acceptance (MILESTONES M6), 3 consecutive runs:* `cargo run -p forkvm-bench --release -- all --quick` finished in 337 / 329 / 328 s (< 20 min), each with a non-empty CSV + metadata JSON for all 6 subcommands; `python scripts/plot.py <out>` made 6 PNGs from 6 CSVs each time. Full suite: workspace 47 passed / 1 ignored; pager (REQUIRE_UFFD) 14 / 1; vmm KVM 22; SDK 5; clippy, fmt, ruff clean.

**Task 10b (session 10): fix for the failed overnight rq1-latency.**
- *What happened:* the overnight chain (started 2026-11-17 18:20 UTC) failed in `rq1-latency` at the first http cell with fan-out 16: `POST /envs/<id>/fork -> 429: max_live_envs (16) reached` (`~/forkvm-rq1-latency.log`). The bench's `forkvm-orch` ran with the default `--max-live-envs 16`, but a fork of 16 children also holds the parent's slot (17). The error aborted the whole run.
- **`results/wsl2-nested/rq1-latency-20261117T182009Z.csv` is an ABORTED run (warm-up repetition only, stopped at the first http cell with n=16). Do not use it for results.** It is kept as the record of the failure.
- *Fix:* the bench starts its orchestrator with `--max-live-envs` = largest http fan-out that passes the cap rule + 1 (parent), never below 16 (`orch_live_limit`, unit test `orchestrator_live_limit_covers_parent_and_largest_uncapped_fanout`). A failed cell (in-process or http) is written as `status=error` with the message in a new `error` column and the run continues; 10 failed cells in a row abort it. A refused http fork deletes its parent env so it cannot leak into later cells. The quick http series now includes fan-out 20 (> 16), so `rq1-latency --quick` exercises the limit.
- *Acceptance:* `rq1-latency --quick` 3/3 runs (60 / 52 / 54 s): orchestrator started with `--max-live-envs 21`, 8 `ok` http rows at fan-out 20 per run, 0 error rows; unit test passes; workspace suite green. The `status=error` path is reviewed but not exercised by a test.

**Overnight chain of 2026-11-17 18:20 UTC, outcome (`~/forkvm-overnight.status`):** `rq1-latency` FAILED (above), `rq1-memory` ok (`results/wsl2-nested/rq1-memory-20261117T182223Z.csv`), `rq1-density` ok (`rq1-density-…` in the same dir), **`rq2-depth` FAILED** after ≈ 22 min: `forkvm-pager: session failed (No such process (os error 3)); killing pid …` then `forkvm-bench: No such process (os error 3)` (`~/forkvm-rq2-depth.log`), in chain 8 of 33 at depth 22 during the `s-table-pf` level. **`results/wsl2-nested/rq2-depth-20261117T183603Z.csv` is an ABORTED run** (7 complete chain sets, 3 of them warm-up; do not use for results). Not fixed (out of scope of session 10). Likely cause, unverified: ESRCH from `UFFDIO_COPY` means the target process is gone — a Uffd env (probably the untimed `s-table-pf` donor) was destroyed while its session was still serving or prefetching, `Session::stop` returned the session's ESRCH error, and `Env::destroy` passed it up, which aborts the bench. Next: reproduce (e.g. destroy a Uffd env during prefetch in a test), make teardown after a deliberate kill tolerate ESRCH, and give `rq2-depth` the same per-cell `status=error` handling as rq1-latency.

**Task 10c (session 11): rq2-depth abort (ESRCH) diagnosed and fixed; startup guard.**
- *Diagnosis.* The overnight abort was **not reproduced**: `examples/probe_teardown.rs` (spawn Uffd from a depth-22 chain node, first exec, destroy at once) ran 300 rounds idle and 200 rounds with the guest faulting continuously at destroy time; a 9-chain-set `rq2-depth` (1 440 levels, ≈ 25 min) with a new `Env::destroy` diagnostic also passed. No pager failure, no Firecracker exit before destroy. Outputs: `results/wsl2-nested/m6-rq2-abort/`. The kernel log of the failing boot is lost (WSL restarted 2026-11-18 04:46). What the evidence does show: the bench's bare `No such process (os error 3)` can only come from `Env::destroy` returning the pager session's error unwrapped (a spawn/prefetch failure is wrapped with the fc.log tail). Two causes fit and could not be told apart: (a) **teardown race** — `destroy` SIGKILLs and reaps Firecracker, a fault read just before is then installed into a dead mm → ESRCH → session "failed" → `stop()` returns it; (b) **unexpected death** — Firecracker died on its own, the session failed with ESRCH, and the error surfaced only at the next destroy of that env (e.g. `old_env`, which is not exec'd again before destroy). In both, the old failure path then `kill(pid)`-ed a pid already reaped (stale-pid kill).
- *Fix (handles both without guessing):* `Session::expect_exit()` (called by `Env::destroy` **before** the kill) — from then on an install failing with ESRCH ends serving and prefetch **quietly** (deliberate end). ESRCH **before** that point is still a failure (unexpected death), reported, not swallowed; `Env::destroy` now also logs when Firecracker had already exited, with exit status and fc.log tail, before the env dir is removed. **Stale-pid kill fixed:** the failure kill uses a pidfd opened when the session starts (`pidfd_send_signal`), and is skipped when the process is already gone. `Session::prefetcher()` (`Prefetcher`, usable from another thread) stops at the next page once the session is stopping.
- *rq2-depth tolerance:* a failed level writes a `status=error` row (new `status`, `error` columns), cleans up that chain (env, node, rebased file) and drops it for the rest of that chain set; the run continues; 10 failed levels in a row abort. Test hook `FORKVM_BENCH_INJECT_FAIL_INGEST=N` (armed after the base nodes exist; rq1-latency and rq2-depth) — with 2, a quick run recorded 1 error row for `s-full` and finished all chains, no leaked envs/nodes.
- *Tests:* `tests/m6_teardown.rs` — `destroy_during_prefetch_is_quiet` (10 delays 0–200 ms; destroy Ok, prefetch Ok with 0–92 k pages) and `unexpected_death_during_prefetch_is_reported` (external SIGKILL → prefetch returns ESRCH, 5/5). `m4_pager_failure_kills_firecracker` covers the pidfd kill.
- *Startup guard:* `forkvm_vmm::util::check_data_dir` — the data dir must be on a mount other than `/`, reflink must work there, and the image files must exist; else an error that says to run `bash scripts/setup_storage.sh`. Called by `forkvm-bench` (main data dir + `--image`) and the `forkvm-orch` binary (any complete image; `discard-quarantined` checks mount + reflink only). Not in `Orch::start` (the no-VM API tests use plain temp dirs). Verified: both binaries refuse an unmounted dir with that message.
- *Acceptance:* `rq2-depth --quick` 3/3 (60 / 62 / 59 s, 60 ok rows, 0 error rows each); `m6_teardown` 3/3; workspace 50 passed / 1 ignored; pager (REQUIRE_UFFD) 14 / 1; vmm KVM 24; SDK 5; clippy, fmt, ruff clean.
- *Also:* the rq1-latency rerun of 2026-11-18 04:48 never ran: it started right after a WSL restart on the unmounted `~/forkvm-data` and died with "No such file or directory" — the guard now catches that.

**M6 full runs (session 12) — M6 ✅.**
- *Valid:* `results/wsl2-nested/rq1-latency-20261118T055320Z.csv` (commit 5a7b2f1; 3 warm-up + 30 reps; 2 376 `ok`, 36 `capped` = every fan-out 32/64 cell per the cap rule, **0 `error`**) and `results/wsl2-nested/rq2-depth-20261119T181423Z.csv` (commit 5a7b2f1, clean tree; 3 warm-up + 30 chains × 5 schemes × depth 32 = 5 280 rows, **all `ok`**; log ends `chain 33/33 done (5925 s)`). Together with `rq1-memory-20261117T182223Z`, `rq1-density-20261117T182956Z`, `baselines-20261117T173153Z` and the ckpt-stall runs these are the M6 result set. `python3 scripts/plot.py results/wsl2-nested` made 13 PNGs from 14 CSVs (the one skip is the aborted `rq1-latency-20261117T182009Z`, which has no `ok` rows; that is why the exit code is 1).
- *Aborted, do not use (Aadil's account):* `rq1-latency-20261118T053705Z.csv` — killed by a second, concurrent overnight chain started at 05:53 (its last row is `status=error`, "No such file or directory"; the trailing two "No such file or directory" lines in `~/forkvm-rq1-latency.log` and the `FAILED` lines at the top of `~/forkvm-overnight.status` are from that collision, not from the valid run, which logged `rq1-latency ok`). `rq2-depth-20261118T065854Z.csv` — killed when the host went to sleep after 30 of 33 chains; rerun as `…20261119T181423Z`.
- *Method:* warm-up rows dropped, `status=ok` only, p50/p99 = type-7 percentiles over the 30 measured reps (`scripts/plot.py`). One noisy nested-virt WSL2 box (7 GiB); no bare metal.
- **RQ1 headline** (fork = `Env::fork` call → all children answered PostFork; `rq1-latency-20261118T055320Z`):

  | fork_ms p50 / p99 | 256 MiB n=1 | 512 MiB n=1 | 2048 MiB n=1 | 512 MiB n=16 | 512 MiB n=1, dirty 64 MiB |
  |---|---|---|---|---|---|
  | diff-uffd (default) | 109 / 234 | 113 / 142 | 104 / 150 | 438 / 1040 | 166 / 203 |
  | full-file | 266 / 337 | 681 / 1474 | 2858 / 3536 | 918 / 3277 | 504 / 1083 |
  | http (`POST /envs/{id}/fork`) | – | 143 / 231 | – | 522 / 3764 | 202 / 264 |

  diff-uffd fork latency is flat in guest size (104–116 ms p50 at n=1, 256 MiB–2 GiB); full-file grows with it (266 → 2858 ms). The HTTP path adds ≈ 30 ms p50 at n=1. Fan-out 32/64 is capped on this host. full-file at 512 MiB has a higher p50 at n=1 (681 ms) than at n=4 (433 ms); not explained, not investigated.
  Per-clone memory (`rq1-memory-20261117T182223Z`, 8 clones of 512 MiB, 240 samples, PSS median): diff-uffd idle 69.1 MiB, python 86.7 MiB; full-file idle 33.1 MiB, python 50.1 MiB (page-cache sharing, SPEC §"Uffd copies defeat page sharing"). Density (`rq1-density-20261117T182956Z`, 2 GiB budget, 5 reps): diff-uffd 28 clones (budget-bound, every rep); full-file 64 (the max-clones stop, so 64 is a lower bound).
- **RQ2 headline** (`rq2-depth-20261119T181423Z`, 512 MiB guest, 16 MiB dirtied per level; fork = checkpoint (+ rebase) + spawn of one child):

  | scheme | fork_ms p50 / p99, d=1 | d=32 | bytes written per fork, d=32 (median) | first exec p50, d=32 | fault p50 / p99 bucket, d=32 (median of per-run bounds) |
  |---|---|---|---|---|---|
  | s-full | 766 / 1540 | 839 / 1946 | 512.0 MiB | 125 ms | – (File) |
  | s-rebase | 1095 / 1705 | 878 / 4041 | 535.0 MiB | 120 ms | – (File) |
  | s-walk | 233 / 646 | 224 / 710 | 33.5 MiB | 143 ms | ≤ 16 / ≤ 64 µs |
  | s-table | 179 / 452 | 189 / 312 | 33.5 MiB | 137 ms | ≤ 16 / ≤ 64 µs |
  | s-table-pf | 148 / 262 | 140 / 222 | 33.5 MiB | 55 ms | ≤ 32 / ≤ 8192 µs |

  Fork cost of the layered schemes stays flat from d=1 to d=32; s-table+pf is the fastest fork and the fastest first exec (prefetch moves fault time off the critical path, but the faults that remain wait behind prefetch, hence its larger p99 bucket). The layered schemes write ≈ 15× fewer bytes per fork than s-full. Fault quantiles are log2-bucket upper bounds (pager `Stats::fault_hist`), not exact values.

**Explicitly out of scope for M6:** compaction; any trim or dedup of diff layers; fixing the cause of Y2; any change to §8 (no backend option, no VM size, no file routes, no prewarm route, no queueing); a trace or prefetch policy in the orchestrator; `exec` on a parent during ingest; pager session sharding; durability across host crashes beyond the quarantine guard; bare-metal runs; anything in M7+. Numbers reach README/paper only from `results/` produced by these harness runs.

## Decisions for Aadil (M7) — resolved

Items 8–10 decided by Aadil in session 13 as recommended: file routes in §8, prewarm at orchestrator startup (`--prewarm`), keep 429 + opt-in SDK retry. Recorded as **ADR-011** (ARCHITECTURE; §8 table and D3 amended). Not implemented yet.

## M7 plan (session 13; nothing below is built yet)

**Fixed inputs.** LLM: `FORKVM_LLM_BASE_URL=http://localhost:11434/v1`, `FORKVM_LLM_MODEL=qwen2.5-coder:7b`, `FORKVM_LLM_API_KEY=ollama` (local Ollama in WSL, weights in GPU VRAM). Budget B counts `prompt_tokens + completion_tokens` from each response's `usage` (L1); `prompt_tokens` already includes cached tokens (L3), so no adjustment. Sampling diversity comes from `seed` (L2), since `n > 1` is ignored (L2): for M8, §9's "one request, k samples" becomes k requests with distinct seeds — check against §9 before M8 and write an ADR if the wording must change.

**Order of work.**
1. ADR-011 code: `files` routes + `--prewarm` in `forkvm-orch`, SDK `read_file`/`write_file`/`RetryPolicy`, tests (orch `tests/api.rs`, SDK test, KVM-gated), run 3×.
2. `scripts/build_task_image.sh tierA`: reflink `base/rootfs.ext4` → `images/tierA/`, grow it if needed, copy in the five repos at pinned commits (cloned on the host into `$FORKVM_DATA/cache/repos/`, `.git` kept so the guest can `git diff`) under `/work/<repo>`. No sudo: use `debugfs -w` like `update_agent.sh`, or `mkfs.ext4 -d` from an unpacked tree. Repos run from source via `PYTHONPATH`; no pip in the guest, fully offline (SPEC §6).
3. `python/agent/tasks.py prepare`: per task, `create_env(tierA)` → `git apply bug.patch` → delete hidden test files → `git commit -qam task-start` → checkpoint → node id in `$FORKVM_DATA/tasks/nodes.json` (data dir, not repo). The per-task node is the rollout root.
4. `grade.py`: `--selfcheck` (reference state = buggy node + `git apply -R bug.patch` passes hidden; buggy node fails hidden), and `grade(candidate_node)` = spawn → write hidden test files via the file route → run `hidden_tests.txt` → destroy. Resolved = every hidden test passes.
5. `llm.py` (OpenAI-compatible client, `usage` per call, seed, temperature; **`LLM_CACHE=1`** enables an on-disk cache keyed on sha256 of the canonical request JSON (model, messages, seed, temperature, max_tokens) under `$FORKVM_DATA/cache/llm/`; off by default; every result record stores `llm_cache: bool`, and RQ3 analysis must reject records with `true`), `tools.py` (`bash` via exec, `read_file`/`write_file` via the file routes, `run_visible_tests`, `submit`), `rollout.py` (linear ReAct loop, S_max, T_max, budget; writes `results/rq3/ir/<run>.jsonl` with per-step `prompt_tokens`/`completion_tokens`/wall time). Selection rule shared with M8 (§9: highest visible-test value, then fewest steps).
6. Size `max_live_envs` (see L4 below), then calibration (below), then M7 acceptance.

**Files.** `tasks/<task_id>/{task.json, issue.md, bug.patch, visible_tests.txt, hidden_tests.txt}` plus `tasks/<task_id>/hidden/*.py` for test files we write ourselves. `task.json`: `{id, repo, commit, workdir, test_cmd, tier: "A", difficulty: "E|M|H", edit_sites, calibration: [ {date, change, reason} ]}`. Reference fix = `bug.patch` reversed (no separate file). `visible_tests.txt`/`hidden_tests.txt` = pytest node ids; hidden ⊇ the bug-exposing tests and the module's regression tests; hidden files are absent from the task node.

**The 10 tasks** (5 repos × 2; all pure Python, permissive licence, stdlib-only at runtime, pytest-runnable on the guest's Python 3.12). Tags are the intended pins; the exact commit is resolved and recorded in `task.json` at image build, and a task is swapped if its function does not exist at that tag.

| id | repo @ tag (licence) | injected bug (multi-line) | sites | tier | why it suits a 7B model |
|---|---|---|---|---|---|
| mi-chunked-strict | more-itertools @ v10.5.0 (MIT) | `chunked(..., strict=True)` no longer raises on a short final chunk (check moved past the yield) | 1 | E | one generator, issue gives a reproducer |
| mi-windowed-step | more-itertools @ v10.5.0 | `windowed(seq, n, step>1)` drops the last padded window (fill-count arithmetic) | 1 | M | small loop, but the arithmetic must be reasoned about |
| tz-partition-all | toolz @ 1.0.0 (BSD-3) | `partition_all` truncates the last partition when the input is a sequence (fast path slice bound) | 1 | E | two code paths, only one broken; visible repro |
| tz-merge-with | toolz @ 1.0.0 | `merge_with` applies `func` only to keys of the first dict | 1–2 | M | needs reading the accumulation loop |
| tl-unicode-escape | tomli @ 2.0.2 (MIT) | `\U` escapes parsed with 4 instead of 8 hex digits | 2 | M | parser file is long; issue names the symptom, not the file |
| tl-tz-offset | tomli @ 2.0.2 | negative UTC offsets get the wrong sign in `match_to_datetime` | 1 | M | small function, but in `_re.py`, not where the agent looks first |
| sc-bisect-key | sortedcontainers @ v2.4.0 (Apache-2.0) | `SortedKeyList.bisect_key_right` off by one at a sublist boundary | 1–2 | H | index math over `_maxes`/`_lists`; only fails for > load-factor sizes |
| sc-delitem-slice | sortedcontainers @ v2.4.0 | `SortedList.__delitem__` with an extended slice deletes the wrong elements | 2 | H | two-level index translation |
| ct-ttl-expire | cachetools @ v5.5.0 (MIT) | `TTLCache.expire` and `__contains__` disagree at exactly the expiry time (`<` vs `<=`) | 2 | M | fix must keep two sites consistent |
| ct-lru-get | cachetools @ v5.5.0 | `LRUCache.get()` hit does not refresh recency (`__getitem__` override bypassed) | 1–2 | H | requires understanding the class hierarchy, symptom-only issue |

Planned mix 2 E / 5 M / 3 H. Default visible split: E and M tasks include one visible test reproducing the issue (fails before the fix); H tasks have no failing visible test (the agent must reproduce it). Issue texts describe behaviour, never the file or line.

**Calibration procedure** (goal: IR-4 resolves 20–60 % = 2–6 of 10 tasks; numbers here are protocol settings, not measurements).
1. `python -m agent.grade --selfcheck` green for all 10.
2. IR-1, seed 0, once per task at the calibration budget (B_cal = 100k tokens per task, S_max = 30 steps, T_max = 15 min; temperature 0.7). Report per task: resolved, tokens, steps, wall time.
3. IR-4 at the same B_cal (25k per rollout), seed 0, selection rule applied. Calibration runs are not RQ3 results and stay out of `results/rq3/ir/` reported sets (`results/rq3/calibration/`).
4. If IR-4 resolves > 6: harden the easiest resolved tasks one knob at a time — drop the visible reproducer → make the issue symptom-only → add a second edit site → move the bug into a helper. If < 2: apply the same knobs in reverse to the unresolved tasks. Never change the protocol, budget definition, prompts or tools to calibrate (SPEC §7). Record each change in `task.json` → `calibration`. Rerun steps 1–3. Stop at 10 tasks (no growth to 30 in M7).
5. `LLM_CACHE=1` may be used to replay calibration runs while debugging the agent; never for reported numbers.

**Acceptance** = MILESTONES M7 (selfcheck; IR-1 end to end on ≥ 3 tasks writing `results/rq3/ir/*.jsonl` with per-step tokens) + the calibration report + ADR-011 tests run 3×.

### M7 as built (session 14) — choices beyond the plan

- **Task files:** as planned, plus `visible/test_issue.py` (E/M tasks) and `hidden/test_hidden.py` (every task). `task.json` is *generated* by `scripts/make_tasks.py` (bug edits live there, as exact string replacements; `calibration` history too) — edit the spec there and rerun it, never hand-edit `bug.patch`/`task.json`. The builder runs the module's original test files on the buggy copy and **removes the failing test functions from the guest copy** (AST, `removed_tests` in `task.json`); hidden = those original files restored from the pinned clone + `test_hidden.py`; visible = the stripped files (+ `test_issue.py`). Host checks in the builder, VM checks in `--selfcheck`.
- **Image:** `scripts/build_task_image.sh` reflinks `base` and writes one tarball of the five clones (with `.git`) to `/opt/forkvm/tierA.tar` with debugfs; the CI rootfs had no `/opt`. Task nodes unpack it to `/work` (≈ 1 s). The tarball sha is in `images/tierA/manifest.json` and in each task node's fingerprint.
- **Task nodes:** `python -m agent.tasks prepare` / `task_node()`; ids in `$FORKVM_DATA/tasks/nodes.json`, rebuilt when the fingerprint changes (bug.patch, visible test, task.json, tarball sha, `NODE_RECIPE`). Recipe 3: `git config --system safe.directory '*'`, `core.fileMode false`, `/usr/local/bin/python → python3`, repo committed and tagged `task-start`.
- **Tools:** `write_file` has a second, exact-replace form (`<old>`/`<new>`; must match once). It accepts `<old>` text carrying read_file's line-number prefixes, and refuses a whole-file write that would halve a file of > 100 lines. `read_file` takes `start`/`end` (≤ 400 lines). Visible tests always run from their `task-start` content (`git checkout task-start -- <visible files>` first), so editing tests cannot raise the value. These apply to IR and TS alike.
- **Loop:** text actions (XML-style tags; llama-server runs `--no-jinja --chat-template chatml`, so no native tool calls). Observations older than the last 3 are collapsed to 300 chars; an exact repeat of one of the last 3 actions is not executed (error observation). Budget: a request is sent only if `est_prompt + 256 ≤ remaining`, `est_prompt` = characters × the tokens/char ratio measured on the previous request × 1.05; `max_tokens = min(1024, remaining − est)`. So a rollout never exceeds B/N (checked by unit test with a fake LLM). One untimed, unrecorded 1-token warm-up request per CLI invocation (cold model load took 69 s).
- **Candidate** = the env's final state, submitted or not (checkpointed, graded, then dropped). §9 value = visible fraction − 0.1 if the last action errored (tool error, non-zero exit, timeout, unparseable reply, repeat).
- **Agent development before the freeze (commit 05269b4):** 5 rounds on 2–4 tasks, 13 IR-1 runs, 0 resolved. Changes in order: workflow hint in the system prompt (grep → read 60 lines → replace → test → submit); line-number tolerance and repeat note; shrink guard; observation collapse + repeat skip + measured token estimate; `python` symlink. Failure modes seen: hallucinated `<old>` text, identical repeated actions, editing the visible test (graded unresolved, correctly), overwriting a 600-line module with a fragment. These pre-freeze runs were deleted; nothing from them is reported.

### Calibration record (sessions 14–17)

Settings for every round: B_cal = 100k tokens per task, seed 0, S_max 30, T_max 900 s, T = 0.7, `qwen2.5-coder:7b` via Ollama; IR-4 = 4 rollouts sharing B_cal. Raw JSONL and summaries in `results/rq3/calibration/` (`round2.md` = `calib` table).

- **Round 1** (session 14, tasks as built): IR-1 **0/10**, IR-4 **0/10**. Model guessed non-existent paths and repeated actions.
- **Round 2** (issue.md gains a "**Where:**" line naming the function and file; `task.json` → `calibration`): IR-1 **1/10** (mi-chunked-strict). IR-4 **1/9** resolved (tl-unicode-escape) + **tl-tz-offset failed-infra** — not "unresolved": the kernel OOM-killed `llama-server` (anon RSS 6.1 GiB) at **2026-12-17 07:14:34 UTC** while IR-4 had 4 task VMs live on the 7 GiB WSL host (`dmesg`: "Out of memory: Killed process 9076 (llama-server)"); the request got HTTP 500 "connection refused" and `calib run` logged it to `round2-ir4/failures.jsonl`. Ollama reloaded the model by itself, with mmap disabled ("host memory pressure"). The first round-2 IR-4 attempt (2026-11-22) died on an Ollama HTTP 500 too, most likely the same cause.
- **Host change after round 2 (2026-12-17, Aadil):** `.wslconfig` `memory=11GB`, `swap=8GB`; `check_env.sh` all PASS, 10 GiB.
- **Round-2 tl-tz-offset rerun** (after the memory change; `round2-rerun-ir1/`, `round2-rerun-ir4/`): IR-1 ✗ (98,812 tokens, 118 s), IR-4 ✗ (92,768 tokens, 114 s); 0 OOM lines; peak during IR-4 3.6 GiB used, 7.3 GiB available, 4 VMs. So round 2 final: **IR-1 1/10, IR-4 1/10**. Largest single-request prompt in round 2: **8,143 tokens** (IR-1 sc-delitem-slice step 21; IR-4 max 4,085) against the 32,768 context.
- **Round 3** (2026-12-17; `task.json` → `calibration`): visible bug-reproducing test `visible/test_issue.py` for the 3 H tasks (ct-lru-get, sc-bisect-key, sc-delitem-slice; each fails on the buggy code and passes on the reference — builder check + selfcheck 10/10); **ct-ttl-expire reduced to one edit site** (only `TTLCache.__contains__` uses `<=`; `__getitem__` correct; issue text and **Where:** line updated). Result: IR-1 **2/10** (mi-windowed-step, tl-tz-offset), IR-4 **1/10** (tl-tz-offset). ct-ttl-expire IR-4 first **failed-infra** (llama-server died: "unknown CUDA error", not OOM — `dmesg` 0 OOM lines); retried, ✗. Table: `results/rq3/calibration/round3.md`.
- **Tasks FROZEN after round 3** (Aadil's rule, 2026-12-17): no further easing even though IR-4 1/10 < 2/10 target. Stopped here and reported; the IR-8 memory smoke run was not started.
- **Memory during round 3** (1 s samples of `/proc/meminfo` + llama-server RSS): peak **7.9 GiB used, 3.1 GiB available, 4 VMs live, swap 0.35 GiB**, llama-server RSS 6.0 GiB (it grows from ≈1.4 GiB after load to ≈4 GiB within minutes and ≈6 GiB later). 0 OOM lines in `dmesg` for the whole round. IR-8 (8 VMs) is still unmeasured on 10 GiB.
- **IR-8 memory smoke** (2026-12-17, after the distro move to D:; Aadil re-issued the plan with this step): `calib run --round ir8-smoke --n 8 --task tl-tz-offset`, B 100k, seed 0, orchestrator `--max-live-envs 8`. Resolved ✓, 80 840 tokens, 58 steps, **87 s** wall; 0 failures. 1 s samples (158): **8 Firecracker processes live** for 46 s, peak **3.4 GiB used / min 7.25 GiB available**, swap 0, llama-server RSS peak 4.7 GiB; `dmesg`: **0 OOM lines**. Caveat: the run was short; llama-server RSS reached 6.0 GiB in the longer round 3, so expect ≈1.3 GiB less headroom in long IR-8 cells (still > 5 GiB available). Not a calibration result (task set stays frozen). Record: `results/rq3/calibration/ir8-smoke-ir8/`.

- **Round 4 (ADR-013 budget calibration, 2026-12-20, session 17):** IR-4, all 10 frozen tasks, seed 0, at 200k and 400k; everything else as rounds 1–3. `results/rq3/calibration/round4-b200k.md`, `round4-b400k.md` (+ `-ir4/` raw). Stop column is the union over the 4 rollouts.

  | task | tier | 200k | tokens | wall s | stop | 400k | tokens | wall s | stop |
  |---|---|---|---|---|---|---|---|---|---|
  | ct-lru-get | H | ✗ | 188 539 | 244.6 | budget | ✗ | 322 820 | 346.1 | budget,steps |
  | ct-ttl-expire | M | ✗ | 193 028 | 223.5 | budget | ✗ | 363 039 | 270.1 | budget,steps |
  | mi-chunked-strict | E | ✗ | 192 296 | 253.4 | budget | ✗ | 372 356 | 464.5 | budget,steps |
  | mi-windowed-step | M | ✗ | 191 070 | 281.9 | budget | ✗ | 365 337 | 410.6 | budget,steps |
  | sc-bisect-key | H | ✗ | 187 419 | 204.6 | budget | ✗ | 358 723 | 357.1 | budget,steps |
  | sc-delitem-slice | H | ✗ | 186 370 | 300.3 | budget | ✗ | 368 804 | 648.9 | budget,steps |
  | tl-tz-offset | M | ✗ | 191 620 | 215.7 | budget | ✗ | 353 361 | 312.3 | budget,steps |
  | tl-unicode-escape | M | ✅ | 150 784 | 215.7 | budget,submit | ✅ | 196 808 | 149.0 | budget,steps,submit |
  | tz-merge-with | M | ✗ | 175 232 | 168.2 | budget,submit | ✗ | 282 211 | 229.8 | steps,submit |
  | tz-partition-all | E | ✅ | 152 161 | 305.0 | budget,submit | ✗ | 331 258 | 462.2 | budget,steps |
  | **resolved / mean** | | **2/10** | 180.9k | 241.3 | | **1/10** | 331.5k | 365.1 | |

  oracle_any equals resolved on every row (no rollout produced a passing patch that the grader then missed). 0 failures, 0 OOM lines in `dmesg`, data fs 32 GB free after. At 400k (100k per rollout) most rollouts end on the 30-step cap before the budget (≈ 3 200 tokens/step), as ADR-013 foresaw; throughput ≈ 750 tokens/s at 200k, ≈ 910 at 400k. Seed-0 noise is large: tz-partition-all ✅ at 200k but ✗ at 400k; tl-tz-offset ✅ at 100k (round 3, IR-8 smoke) but ✗ at 200k and 400k.
- **ADR-013 rule applied (session 17):** 200k meets the keep rule (2/10), but **4B = 400k is 1/10 < 2/10 → stop rule: RQ3 not started**, `configs/rq3.toml` unchanged. Reported to Aadil.

- **API provider fit check (ADR-014 (5), 2026-12-20, session 17).** Keys in the git-ignored `.env`; values never printed.
  - *Groq models* (`GET /models`, 2026-12-20): `openai/gpt-oss-120b` (production, 131 072 ctx), `openai/gpt-oss-20b`, `openai/gpt-oss-safeguard-20b`, `qwen/qwen3.8-27b` (preview per third-party lists), plus non-chat models. **Pinned `openai/gpt-oss-120b`** (strongest production open-weight coder/instruct model listed).
  - *Groq limits for this account* (response headers of `scripts/agent.sh llm`): `x-ratelimit-limit-requests: 100` (per day), `x-ratelimit-limit-tokens: 8000` (per minute) → **free tier**.
  - *Groq smoke* (IR-1, tl-unicode-escape, B 60k, 15 steps, seed 0; `results/smoke/real-llm/`, not committed): **resolved ✓**, 28 730 tokens in 15 requests (≈ 1 900 tokens/request), every request served by `openai/gpt-oss-120b`, `usage.total_tokens` = prompt + completion on Groq. Wall 136 s of which **122 s throttled** (12 × HTTP 429 on the 8k TPM limit, retried by the client). 3 of 15 replies had no action (`finish_reason: length`: gpt-oss reasoning used the whole 1 024-token completion cap); raise `max_completion` and/or set `reasoning_effort` before calibration (protocol change → ADR-014 amendment).
  - *Gemini* (fallback): `GET /models` OK; one call works on **`gemini-3.5-flash`** (`gemini-2.5-flash` → HTTP 404 "no longer available to new users"). The OpenAI-compatible endpoint rejects `seed` (HTTP 400) → `send_seed = false`. Thinking tokens appear only in `usage.total_tokens` (8 prompt + 1 completion, total 88–102), so the ADR-014 max(total, p + c) rule matters. **No rate-limit headers**: the tier and quotas are visible only in AI Studio.
  - *Estimate* (upper bounds: rollouts mostly spend to budget). Calibration: 2 methods × 10 tasks × 2 seeds × (100k + 200k) ≤ **12 M tokens**, ≈ 4 000–6 000 requests at 2–3k tokens/request. RQ3: 120 cells × B per kept budget ≤ 12 M (100k), 24 M (200k), **36 M** (both). Total ≤ **48 M tokens**.
  - *Fit:* Groq free tier: 100 requests/day → calibration alone ≈ 40–60 days; 8k TPM → ≥ 25 h of pure throttle for calibration, ≥ 75 h for RQ3 at both budgets. **Does not fit.** Groq Developer tier (third-party figures, unverified: ~250k TPM, ~1k RPM, ~500k RPD) would fit: ≥ 48 min throttle floor for calibration, ≤ 2.4 h for RQ3; cost not verified (rough order ≈ $10 for 48 M tokens, mostly input). Gemini: unknown until Aadil reads the project's tier in AI Studio; third-party free-tier figures (≤ 1 500 requests/day on flash models, often far fewer) do not fit.
  - **Decision (ADR-014 (5)): STOP.** Neither provider fits on the limits that can be verified. Recalibration not started; `configs/rq3.toml` unchanged.

### 50k calibration (session 18, 2026-12-21; v2.2, Ollama 8k)

| B = 50k | IR-1 | IR-4 |
|---|---|---|
| seed 0 | 7/10 | 7/10 |
| seed 1 | 4/10 | 7/10 |

40/40 cells, 0 failed runs, 0 crashes, 4 limit hits (all mi-windowed-step). **Mean IR-4 7.0/10: exactly the inclusive upper bound of 2–7/10 → kept**
(one more resolved cell would have dropped it). Per task: `results/rq3/calibration/r5v22-b50k-s0.md`, `-s1.md`. Mean IR-4 falls with B (7.0, 6.5, 5.5):
within noise at 2 seeds, and 50k ran at 8k context, the others at 32k. The memory guard restarted Ollama twice between cells (RSS 6.7 → 0.8 GiB, 44 s and 86 s).

### ADR-017 context reduction (session 18, 2026-12-21)

Ollama restarted at `OLLAMA_CONTEXT_LENGTH=8192`; same model, Q4_K_M, KV f16, flash attention enabled.

| | 32k (round 5) | 8k |
|---|---|---|
| layers on GPU | 28/29 | **29/29** |
| `/api/ps` size_vram / size | 6.26 / 6.84 GB | **4.99 / 4.99 GB (equal)** |
| KV cache | 1 792 MiB | 448 MiB |
| load mode | mmap | none (chosen by Ollama; not mmap as expected) |
| llama-server RSS after warm-up | ≈ 1.4 GiB (session 14) | 0.75 GiB |

- **Equivalence check (32k = `r5v22-b100k-s1`, 8k = `adr017-eq-*`), B 100k, seed 1. NOT PASSED: one resolved status changed.**

  | cell | 32k | 8k | identical replies |
  |---|---|---|---|
  | IR-1 ct-lru-get | ✅ 2 752 tok, 5 req | **✗ 54 458 tok, 60 req** | 3 of 5 |
  | IR-4 ct-ttl-expire | ✅ 9 637 tok, 15 req | ✅ 7 920 tok, 12 req | 7 of 15 |
  | IR-4 tz-partition-all | ✗ 20 106 tok, 21 req | ✗ 24 490 tok, 25 req | 12 of 21 |

  Post-hoc diagnosis (not part of the pre-registered check; `adr017-diag-*`): ct-lru-get is identical through request 3, then one
  sampled hypothesis at request 4 differs in wording (same prompt, same function). Repeating seed 1 at 8k: ✗ in 3/3 (54.5k tokens each);
  seeds 0 and 2 at 8k: ✅ in 3 requests. At 32k (v2.2) the task was ✅ in 4/4 IR-1 cells, but v2.1 had ✗ once at seed 1. Plausible cause: the
  layer that ran on the CPU now runs on the GPU, so logits differ in the last digits and a sampled token flips (not proven).
  Consequence either way: calibration (32k) and RQ3 (8k) are not the same numerical system; per-seed outcomes do not transfer.
- **Cache-token test (2026-12-21, 8k server): PASS.** 12 harness-size prompts, each cold (after an Ollama restart), warm, repeated at once, and with
  a changed ending: `usage.prompt_tokens` equals llama-server's own `/tokenize` count in 48/48 requests while cached tokens go from 391 to 12 042
  of 12 054; total = prompt + completion. So B is counted the same whatever the cache holds, and restarts do not change the accounting (confirms
  L3). Side finding: with the same prompt and seed, the reply text differed from the cold one for 4 of 12 warm prompts: cache state is a
  source of same-seed noise. `results/rq3/cache-token-test/`.
- **IR-8 memory smoke** (`adr017-ir8-smoke`: sc-delitem-slice, B 100k, seed 0; 1 s sampling): 8 VMs live, **peak llama-server RSS 3.57 GiB,
  peak used 5.55 GiB, min MemAvailable 5.14 GiB, swap 1.01 GiB (unchanged from the start), 0 OOM lines.** ✗ (as in every sc-delitem-slice
  cell), 90 578 tokens, 76 requests, 458 s. RSS still grows (2.07 → 3.57 GiB in 7.6 min), so ADR-017 (3)'s restart stays needed.
- Memory guard merged; its real-restart test passed 3/3 (same argv, environment, context). No restart has been needed yet.
- **The host paused WSL during this session**: 9 861 s of guest uptime against ≈ 13 300 s of wall clock since the 04:36 boot (≈ 57 min lost), last
  gap 08:07:31–08:16:12 UTC (`journalctl`: "Clock change detected"). Cell wall times use a monotonic clock that does not run while paused.
  RQ3 would be delayed by such gaps; check Windows sleep/lid settings first.
- RQ3 grid with 50k: 360 cells, rough estimate **≈ 15–16 h** (100k + 200k alone ≈ 12 h) (IR-1 ≈ 80 s, IR-4 ≈ 120/200 s measured in round 5; IR-8 ≈ IR-4 and
  TS ≈ 240/400 s are assumptions from one cell each).

### Round 5 with harness v2.2 (session 18, 2026-12-21) — the calibration result

ADR-016 amendment 2. IR-1/IR-4, B 100k/200k, seeds 0/1, S_max 60, T_max 900 s, `qwen2.5-coder:7b`, Ollama context 32k.
80/80 cells, 0 failed runs. Cell = resolved, tokens, wall. A WSL restart fell between cells 4 and 5.

| task | tier | 100k s0 IR-1 | 100k s0 IR-4 | 100k s1 IR-1 | 100k s1 IR-4 | 200k s0 IR-1 | 200k s0 IR-4 | 200k s1 IR-1 | 200k s1 IR-4 |
|---|---|---|---|---|---|---|---|---|---|
| ct-lru-get | H | ✅ 1.7k 16s | ✅ 45.8k 113s | ✅ 2.8k 11s | ✅ 34.9k 95s | ✅ 1.8k 8s | ✅ 21.7k 62s | ✅ 2.8k 12s | ✅ 12.6k 41s |
| ct-ttl-expire | M | ✅ 2.0k 20s | ✅ 8.0k 22s | ✅ 2.0k 8s | ✅ 9.6k 27s | ✅ 4.5k 16s | ✅ 8.4k 22s | ✅ 2.0k 7s | ✅ 9.6k 32s |
| mi-chunked-strict | E | ✅ 2.7k 33s | ✅ 10.8k 37s | ✅ 2.7k 15s | ✅ 11.3k 49s | ✅ 3.2k 27s | ✅ 12.3k 54s | ✅ 2.7k 16s | ✅ 11.2k 63s |
| mi-windowed-step | M | ✗ 97.1k 257s (1 limit) | ✗ 91.3k 158s | ✗ 97.1k 237s | ✗ 92.3k 139s | ✗ 104.3k 240s (2 limit) | ✗ 192.9k 279s (1 limit) | ✅ 46.6k 124s | ✗ 191.5k 272s (2 limit) |
| sc-bisect-key | H | ✗ 84.3k 161s | ✗ 96.1k 136s | ✅ 13.5k 44s | ✅ 86.8k 167s | ✗ 84.3k 162s | ✗ 192.8k 264s | ✅ 13.5k 47s | ✗ 190.5k 318s |
| sc-delitem-slice | H | ✗ 80.0k 259s | ✗ 91.5k 405s | ✗ 81.0k 278s | ✗ 95.0k 493s | ✗ 81.2k 286s | ✗ 193.2k 761s | ✗ 85.1k 396s | ✗ 194.6k 826s |
| tl-tz-offset | M | ✅ 2.0k 10s | ✅ 22.2k 72s | ✅ 2.0k 10s | ✅ 8.1k 27s | ✅ 2.0k 10s | ✅ 22.4k 74s | ✅ 2.0k 10s | ✅ 8.1k 49s |
| tl-unicode-escape | M | ✅ 2.8k 13s | ✅ 11.2k 38s | ✅ 2.8k 12s | ✅ 14.7k 44s | ✅ 2.8k 13s | ✅ 57.5k 191s | ✅ 6.6k 26s | ✅ 15.0k 65s |
| tz-merge-with | M | ✗ 75.2k 111s | ✅ 80.4k 126s | ✅ 74.1k 106s | ✅ 54.4k 112s | ✅ 7.7k 20s | ✗ 194.1k 289s | ✗ 75.7k 123s | ✅ 147.1k 242s |
| tz-partition-all | E | ✗ 2.7k 12s | ✗ 13.8k 44s | ✗ 5.6k 19s | ✗ 20.1k 70s | ✗ 2.7k 11s | ✗ 13.9k 46s | ✗ 3.7k 16s | ✗ 20.1k 71s |
| **resolved** | | **5/10** | **6/10** | **7/10** | **7/10** | **6/10** | **5/10** | **7/10** | **6/10** |

- Sandbox crashes recovered: **0**. Capped test runs: **6**, all on mi-windowed-step (table), each one failed attempt.
- **Rule (ADR-016 amendment 1), mean IR-4 over seeds: 100k 6.5/10, 200k 5.5/10 → both in 2–7/10, both kept.** 50k is not needed.
- IR-1 means: 6.0/10 (100k), 6.5/10 (200k). IR-4 is not separated from IR-1 here, and IR-4 at 200k is below 100k: with 10 tasks and
  2 seeds a difference of 1 task is within same-seed run-to-run noise. No method claim follows from this table.
- sc-delitem-slice and tz-partition-all were resolved in 0 of 8 cells, five tasks (ct-lru-get, ct-ttl-expire, mi-chunked-strict,
  tl-tz-offset, tl-unicode-escape) in 8 of 8: only mi-windowed-step, sc-bisect-key and tz-merge-with vary, so RQ3 can show
  method differences on about 3 (at most 5) of the 10 tasks.
- Largest request over 3047 requests: 2069 prompt, 2262 prompt + reply tokens (ADR-017: < 6k holds); mean prompt 1158.
- Raw: `results/rq3/calibration/r5v22-*`.

### Round 5 with harness v2.1 — PROVISIONAL (sessions 17–18, superseded by the v2.2 rerun)

IR-1/IR-4, B 100k/200k, seeds 0/1, Ollama context 32k. Cell = resolved, tokens, wall. "crash" = the method run was lost
because a candidate (infinite `windowed()`) exhausted the guest; each crashed cell was rerun once on 2026-12-21
(100k s1 IR-4 and 200k s1 IR-4 crashed again; 200k s0 IR-4 and 200k s1 IR-1 finished, both ✗). Four rerun cells ran
partly alongside test development on the same host, so their wall times are not comparable.

| task | tier | 100k s0 IR-1 | 100k s0 IR-4 | 100k s1 IR-1 | 100k s1 IR-4 | 200k s0 IR-1 | 200k s0 IR-4 | 200k s1 IR-1 | 200k s1 IR-4 |
|---|---|---|---|---|---|---|---|---|---|
| ct-lru-get | H | ✅ 2.9k 11s | ✅ 40.5k 103s | ✅ 30.1k 84s | ✅ 19.2k 67s | ✅ 1.8k 10s | ✅ 59.8k 161s | ✗ 55.1k 144s | ✅ 14.1k 46s |
| ct-ttl-expire | M | ✅ 3.9k 13s | ✅ 30.9k 82s | ✅ 2.0k 9s | ✅ 7.8k 22s | ✅ 2.0k 9s | ✅ 18.8k 57s | ✅ 2.0k 9s | ✅ 8.5k 24s |
| mi-chunked-strict | E | ✅ 3.2k 28s | ✅ 11.4k 51s | ✅ 2.7k 18s | ✅ 11.8k 71s | ✅ 2.7k 20s | ✅ 11.8k 46s | ✅ 2.7k 19s | ✅ 11.7k 65s |
| mi-windowed-step | M | ✗ 98.1k 215s | ✅ 76.5k 128s | ✗ 98.7k 314s | crash | ✅ 58.4k 176s | ✗ 192.6k 592s | ✗ 106.1k 909s | crash |
| sc-bisect-key | H | ✗ 83.2k 148s | ✅ 78.9k 156s | ✗ 84.4k 163s | ✅ 76.6k 173s | ✗ 83.5k 172s | ✅ 132.0k 199s | ✅ 7.2k 25s | ✅ 110.0k 189s |
| sc-delitem-slice | H | ✗ 87.7k 439s | ✗ 90.6k 517s | ✗ 80.8k 292s | ✗ 91.0k 574s | ✗ 81.6k 317s | ✗ 142.3k 941s | ✗ 81.4k 308s | ✗ 193.3k 792s |
| tl-tz-offset | M | ✅ 2.0k 10s | ✅ 9.4k 34s | ✅ 2.0k 12s | ✅ 8.1k 33s | ✅ 2.0k 13s | ✅ 9.4k 36s | ✅ 2.0k 13s | ✅ 9.4k 36s |
| tl-unicode-escape | M | ✅ 2.7k 9s | ✅ 31.3k 110s | ✅ 4.6k 20s | ✅ 12.9k 50s | ✅ 2.8k 17s | ✅ 11.2k 40s | ✅ 4.6k 19s | ✅ 12.9k 46s |
| tz-merge-with | M | ✗ 76.5k 104s | ✅ 71.8k 127s | ✗ 73.1k 128s | ✅ 45.1k 103s | ✅ 59.8k 106s | ✅ 88.0k 145s | ✅ 4.5k 13s | ✅ 110.3k 194s |
| tz-partition-all | E | ✗ 2.7k 12s | ✗ 12.8k 44s | ✗ 6.9k 35s | ✗ 29.5k 127s | ✗ 9.1k 41s | ✗ 27.4k 104s | ✗ 6.9k 32s | ✗ 20.5k 86s |
| **resolved** | | 5/10 | 8/10 | 5/10 | 7/9 | 7/10 | 7/10 | 6/10 | 7/9 |

Mean IR-4 over seeds, both ways: **crash = excluded**: 100k 8/10 and 7/9 → 7.9/10; 200k 7/10 and 7/9 → 7.4/10 (both above
7/10). **crash = failed attempt** (Aadil's classification): 100k 8 and 7 → 7.5/10 (above); 200k 7 and 7 → 7.0/10 (in range).
The classification alone flips the rule's outcome at 200k, so no decision is taken from this table; v2.2 (ADR-015
amendment 3) makes crashes ordinary failed attempts and round 5 is rerun in full (ADR-016 amendment 2).
Raw: `results/rq3/calibration/r5-b*`. Largest single request: 2 087 prompt tokens, 3 023 prompt + reply (ADR-017).

### Harness v2 iterations (ADR-015, session 17, 2026-12-20)

Dev set (`tasks-dev/`, ADR-015 (17)); never in `tasks.all_ids()`; `grade --selfcheck --dev` 3/3 PASS ×3:

| task | tier | repo / function | upstream tests catch it |
|---|---|---|---|
| dev-tz-compose-left | E | toolz `functoolz.compose_left` (drops `reversed`) | yes (`test_compose_left`, removed from the visible copy) |
| dev-mi-unique-everseen | M | more-itertools `recipes.unique_everseen` (unhashable-key branch stores the element) | no (reproducer + hidden test) |
| dev-sc-view-delslice | H | sortedcontainers `sorteddict._view_delitem` (slice keys read after the delete) | no (reproducer + hidden test) |

Old-harness baseline (v1 ReAct, measured from committed calibration JSONL): mean **prompt tokens per request 2 778** (round 3 IR-1, 250 requests), 1 824 (round 3 IR-4), 2 360 (round 4 IR-4 200k), 3 081 (round 4 IR-4 400k).

**Iteration 1** (harness exactly as ADR-015 + amendment 1; code = commit `dd818e9` for IR, the TS-only `Card.files` addition came after the IR runs). IR-1, B = 100k, seed 0, S_max 60, `qwen2.5-coder:7b` via Ollama. Raw: `results/harness-dev/iter1/`.

| task | resolved | tokens | requests | mean prompt tok/req | mean completion | wall s | stop | attempts kept/reverted/rejected |
|---|---|---|---|---|---|---|---|---|
| dev-mi-unique-everseen | ✅ | 3 490 | 4 | 772 | 101 | 15.8 | submit | 1/0/0 |
| dev-sc-view-delslice | ✅ | 32 961 | 31 | 906 | 158 | 122.5 | submit | 1/3/7 |
| dev-tz-compose-left | ✗ | 59 909 | 60 | 935 | 63 | 99.7 | steps | 0/0/19 |

**IR-1 2/3 ≥ target → tuning stopped after iteration 1 (rule: ≥ 2/3 or 5 iterations); harness frozen as tag `harness-v2`.** Mean prompt tokens per request **919** (95 requests) vs 2 778 for v1 IR-1: **−67 %**. 0 truncated replies. Localization put the true function first on all 3 tasks (H: `_view_delitem` reached through the class-alias rule). 0 OOM lines; `free`: ≥ 8 GiB available throughout.
- *Why E failed (known defect, not fixed because the stop rule was met):* the model's fix was right on its first edit (`return compose(*reversed(funcs))`), but every SEARCH block copied the card's line-number prefixes together with the "… docstring lines … omitted …" marker line; `parse_edit` strips numbers only when every line is numbered, so the marker line defeats it and all 19 edits were rejected as "not found". Candidate fix for a future, separately decided harness revision (needs an ADR-015 amendment and a new tag): drop marker lines from SEARCH/REPLACE before the number check, or show the docstring's first line instead of a marker.
- *TS v2 check* (not tuning; same frozen code): TS on dev-mi-unique-everseen, B 100k, seed 0: resolved ✓, 84 requests, 18 children, 8 candidates, 13 duplicates dropped, 6 rejected edits, stop `budget`, mean prompt 1 071 tok/req, 243 s; 0 envs leaked. Raw: `results/harness-dev/ts-check/`.

**Iteration 2 = harness v2.1** (ADR-015 amendment 2, commit `595e892`: exact-source edit view, gutter strip + marker rejection, one keep rule for IR and TS). Same protocol (IR-1, B 100k, seed 0, S_max 60). Raw: `results/harness-dev/iter2-v2.1/`.

| task | resolved | tokens | requests | mean prompt tok/req | wall s | stop | attempts kept/reverted/rejected | truncated |
|---|---|---|---|---|---|---|---|---|
| dev-mi-unique-everseen | ✅ | 6675 | 7 | 874 | 20.6 | submit | 1/0/1 | 0 |
| dev-sc-view-delslice | ✅ | 2686 | 3 | 702 | 17.1 | submit | 1/0/0 | 0 |
| dev-tz-compose-left | ✅ | 7713 | 9 | 703 | 38.4 | submit | 1/3/0 | 0 |

**3/3, no dev task regressed → tag `harness-v2.1`.** E (compose_left) now resolves in 9 requests (iteration 1: 19/19 edits rejected). Mean prompt tokens per request **766** over 19 requests (iteration 1: 919; v1: 2 778). 0 OOM lines. Single seed: the dev set is a gross-failure guard, not a measurement.

**Iteration 3 = harness v2.2** (ADR-015 amendment 3, commit `5d9387d`: cgroup memory cap + CPU/file/wall caps per test run, crash = failed attempt with respawn from the last good node, same in TS). Same protocol. Raw: `results/harness-dev/iter3-v2.2/`. **3/3, no regression → tag `harness-v2.2`.** E 2 396 tokens / 3 requests / 22.3 s; M 2 649 / 3 / 21.6 s; H 2 678 / 3 / 27.1 s; 0 crashes, 0 limit hits. Tests 3×: 48 unit; 4 microVM (infinite generator → "memory > 320 MiB"; agent killed and VM panic → "candidate crashed sandbox", then resolved; 1.4 GiB virtual reservation not flagged). Selfcheck with the caps on: 13/13.

### Disk churn (session 16, 2026-12-17)

C: had **12.5 GB free** on 2026-12-17 (`df /mnt/c`); `~/forkvm-data.img` (40 GiB sparse) held 8.0 GiB. The btrfs data fs lives in a loop file on the WSL ext4 disk, so churn inside it (envs, layers, task nodes rebuilt) grows the Windows drive holding that VHD even when btrfs itself has room. Before the discard fix that VHD filled C:.

**Infra change (Aadil, 2026-12-17):** the Ubuntu-24.04 distro was moved to **D:** and its VHD made **sparse** (so blocks freed inside it can go back to Windows); WSL memory=11GB, swap=8GB. After the move: D: 137 GB free, C: 44 GB free, data fs 32 GB avail.

- `scripts/setup_storage.sh` now mounts btrfs with **`discard=async`** (XFS fallback: `discard`) and remounts an already-mounted btrfs that lacks it; it prints the mount options. **Verified (A15 → D1):** writing then deleting 2 GiB returns the loop file to its previous allocated size within ≈5 min.
- **Free-space guard** (`python/agent/diskguard.py`): before every RQ3 cell (`rq3.run_grid`, orchestrator backend only) and every calibration task (`calib run`) the runner checks `$FORKVM_DATA` and `$FORKVM_WIN_DRIVE` (default **`/mnt/d`**, the drive holding the VHD since the move; was `/mnt/c`); if either has less than `FORKVM_MIN_FREE_GB` (default **10**, decimal GB) free, it does not start the run, prints `STOPPED … low disk space`, and exits 3. Rerun the same command after freeing space; finished cells are skipped. Tests: `test_diskguard.py` (3), `test_rq3.py::test_grid_stops_before_a_cell_when_disk_space_is_low`; ×3 green. After the move the guard passes with ample room (data fs 32 GB, D: 137 GB).
- `fstrim` between cells was not used: it needs root (FITRIM), and the runners run as the user.

### M8 as built (session 15)

ADR-012 written first (ARCHITECTURE ADR log; §9 comment amended): `propose(n=k)` = k requests with seeds `seed·10⁶ + request index`, deduplicated by parsed action; every request's `usage` is charged, duplicates included; plus the points §9 leaves open (widening counts proposals, N/V backup to the root, S_max = trajectory depth, lazy-checkpoint hot path with ≤ 1 hot env, best held node when no candidate, submit is terminal).

- `python/agent/tree_search.py`: `Search` (frontier, priority, widen, propose, expand in parallel ≤ `Params.parallel` envs, backup, prune to F with `drop_node`, hot path), `run_method` (same records as IR + `child`/`candidate`; result has `requests`, `duplicates`, `hot_steps`, `pruned`, `selected_patch`), CLI `python -m agent.tree_search` (writes `results/rq3/ts/`). Prompts, tools, value, repeat rule and token guard are IR's.
- `python/agent/fake_env.py`: `FakeOrchestrator`, an in-memory `Client` stand-in (envs/nodes = dicts of files, `max_live_envs` → `CapacityError`, op counters). `rollout.run_method` gained optional `node=` and `grade_fn=` (defaults unchanged).
- Tests: `python/agent/tests/test_tree_search.py` (5, no VM): **M8 acceptance** — toy task, only seed%3 = 1's first action fixes it: TS resolves within B, IR-1 seed 0 does not; Σ step tokens = fake LLM counter = result tokens; afterwards only the task node remains. Also budget never exceeded, duplicates charged + hot path (no second spawn), frontier cap with drops. ×3 green. `python/forkvm_sdk/tests/test_tree_search_vm.py` (KVM-gated): the same on microVMs with `/stats` (nodes, layers) equal before/after — **not run yet** (data fs unmounted in session 15).

### M9 tooling (session 15)

- `configs/rq3.toml`: the RQ3 grid — all 10 tasks × {IR-1, IR-4, IR-8, TS} × B ∈ {50k, 100k, 200k} × seeds {0, 1, 2} = **360 cells**, S_max 30, T_max 900 s, T = 0.7, TS `parallel = 4`. Protocol settings (budgets chosen around B_cal = 100k); freeze before the first reported cell.
- `python/agent/rq3.py` (`scripts/agent.sh rq3 --config …`): cells in seed → budget → task → method order; raw JSONL in `results/<platform>/rq3/raw/`; a cell with a `result` record is skipped (resume = rerun the same command); a raising cell goes to `failures.jsonl` and the grid moves on; `LLM_CACHE=1` refused; `--dry-run`, `--max-cells`; calls `analyze` at the end.
- `python/agent/analyze.py` (`scripts/agent.sh analyze results/<platform>/rq3`): `cells.csv` (first finished run per cell counts, reruns listed in `duplicates.txt`), `summary.csv` (per method × budget: resolved and oracle rates = mean over tasks of per-task seed means, 95 % bootstrap CI resampling tasks, 10 000 resamples, seed 0), `paired.csv` (TS − IR-N on matched (task, seed) pairs: task-level bootstrap CI, wins/losses/ties, exact sign test), `missing.txt` (every grid cell without a result + reason), `rq3-resolved.png`.
- Tests `python/agent/tests/test_rq3.py` (4, fake backend): grid parsing/order, failure → `failures.jsonl` → `missing.txt`, resume reruns only failed cells, analysis rebuilds all tables from raw JSONL, first-run-wins, `llm_cache` rejection, sign test/bootstrap. ×3 green.
- Not recorded yet: VM-seconds (SPEC §5 secondary metric) — rollout/TS records have per-step `exec_s` and wall times but no per-env lifetime.

### Smoke mode (session 15)

- Mock LLM (`python/agent/mock_llm.py`, `FORKVM_LLM_BASE_URL=mock://`, via `llm.from_env`): recognises the task by its issue text; per trajectory the first request's seed decides — *good* (`sha256(seed)` even) applies the canned fix (`bug.patch` reversed with `git apply -R` through the bash tool; toy tasks: a `write_file` replace), runs the visible tests, submits; *bad* runs `git status` and submits. Fake `usage` = ⌈chars/4⌉. All CLIs (`rollout`, `tree_search`, `calib run`, `rq3`) build their LLM with `llm.from_env`.
- Fake backend: `fake_env.toy_backend()` (2 toy tasks, a fresh in-memory orchestrator per cell); `backend = "fake"` in a grid file selects it.
- `configs/rq3-smoke.toml` (microVMs: mi-chunked-strict + tz-partition-all × {IR-1, IR-4, TS} × {20k, 40k} × seed 0, S_max 6) and `configs/rq3-smoke-fake.toml` (toy tasks). Outputs under `results/smoke*/` (gitignored).
- `scripts/smoke.sh [--real-llm]`: 1 unit tests, 2 fake backend + mock LLM, 3 microVMs + mock LLM (if an orchestrator answers), 4 one IR-1 rollout on mi-chunked-strict against the real endpoint (B = 30k, 10 steps).
- **Session 16 (2026-12-17):** smoke stage 3 (microVMs + mock LLM) **OK**: 12/12 cells, 0 live envs and node/layer counts unchanged afterwards (14/15). `test_tree_search_vm.py` (M8 acceptance on microVMs) **passes ×3** after two test fixes, the test was wrong, not the code: (1) it wrote `/work/r/a.py` before `/work/r` existed (PUT /files does not create parents, ADR-011 → 404), now `mkdir -p` first; (2) it took `/stats` before the `base` image node existed, so the lazily made base node (D3) counted as a leak, now the base node is made before measuring, as `--prewarm` would. Full KVM SDK suite 14 passed. Stage 4 (real LLM) not run yet: Ollama not answering.
- **Session 15 smoke result:** stages 1–2 OK (26 passed / 9 skipped; 12/12 fake cells, analysis + plot built, rerun skips all 12). Stages 3–4 **SKIPPED**: no orchestrator (data fs not mounted, needs sudo).

### M10 skeleton (session 15)

- `README.md`: status, agent layer, experiments table (RQ1–RQ3 → harness → result files), Results section with *placeholders only* (each names the CSV to fill it from), reproducing, limitations (SPEC §7), related work, demo (to record).
- `RUNBOOK.md`: per-restart setup, Ollama start matching L4 (the session-14 start command was not recorded — check `llama-server -c 32768 -np 1`), orchestrator, pre-flight checks, calibration, RQ3, analysis, troubleshooting. Runtimes are labelled estimates; the only measured inputs are calibration rounds 1–2 wall times (IR-1 80 s/task mean, IR-4 116 s/task at 100k).
- `scripts/run_all_experiments.sh [stage …]`: env (check_env, mount, LLM endpoint, release build, orchestrator start) → selfcheck → calibration (`$CALIB_ROUND`, summary `.md`) → rq3 (only with `CALIBRATION_ACCEPTED=1`) → analyze; status lines in `~/forkvm-experiments.status`, logs `~/forkvm-exp-<stage>.log`, stops an orchestrator it started. Tested here only for: syntax, `env` failing cleanly on the unmounted data fs, `rq3` skipped without the flag.
- Not done: `paper/forkvm.md`, the asciinema demo, résumé bullets (need results).

## Other open issues

- A dropped `Env` (not `destroy`ed) still leaks its layer pins; the orchestrator always destroys, including on SIGTERM. After SIGKILL the next startup's recovery cleans up.
- Recovered nodes lose `spawns` counts and timings (in-memory only), so the fanout policy restarts from zero after a restart.
- `usermod -aG kvm` is still not effective in the login session used here; KVM work needs `sg kvm -c`. The udev ACL race (X9) stands.
- Tree search (§9) destroys each parent right after its checkpoint, so for RQ3 the quantity that matters is checkpoint latency, which ADR-004 does not shorten. Only task 4 can, and only if FIEMAP passes its rule. If it does not and A14 points at writeback, the remaining ideas (none evaluated) are a design question for a later session.

## Next exact step

**State (2026-12-27, session 19).** M0–M8 done. M9: harness frozen (tag `harness-v2.2`), calibration done (50k, 100k, 200k kept; mean IR-4
7.0, 6.5, 5.5 of 10), cache-token test passed, **RQ3 run complete**: 360/360 cells = 10 tasks × {IR-1, IR-4, IR-8, TS} × {50k, 100k, 200k} ×
seeds {0, 1, 2} (`configs/rq3.toml`), 2026-12-21 09:47–20:02 UTC, raw data committed (`ee65b92`). Session 19 = RQ3 analysis only (no new runs;
tasks, harness and raw results unchanged): plan `results/wsl2-nested/RQ3_ANALYSIS_PLAN.md` (`3bc0fa4`, before any result), report
`results/wsl2-nested/RQ3_ANALYSIS.md`. **Headline (pilot):** integrity clean (360/360 cells, tokens reconcile, 0 over budget); no TS − IR-N
difference detected at any budget (all 9 task-bootstrap CIs include 0; all point estimates ≤ 0, no task favoured TS); TS stopped on an
empty frontier in 90/90 cells after 3 root expansions (≈ 13k tokens, depth 1), so its budget never bound; only 3–4 of 10 tasks
separate the methods. Read section 4.5 and the caveats before using any of it. The data fs is not mounted after the WSL
restart (`check_env.sh`: 3 FAIL, all data-fs); analysis does not need it.

**RQ3 run record** (`scripts/rq3_autosave.sh` adds an entry here when the runner exits)
- **RQ3 complete** (2026-12-21T20:02:16Z, written by `scripts/rq3_autosave.sh`): 360 of 360 cells done, 0 missing; 0 failed cell attempts (`failures.jsonl`); 24 Ollama restarts between cells; runner exit code 0. Raw data, status and memory log are in `results/wsl2-nested/rq3/`. **Analysis not run.**
- **RQ3 TS-persist follow-up complete** (2026-12-27T18:33:55Z, written by `scripts/rq3_autosave.sh`): 90 of 90 cells done, 0 missing; 0 failed cell attempts (`failures.jsonl`); 10 Ollama restarts between cells; runner exit code 0. Raw data, status and memory log are in `results/wsl2-nested-ts-persist/rq3/`. Frozen analysis run once (session 19): RQ3_ANALYSIS.md §7.
<!-- rq3-run-record -->

**Token counting in RQ3 (confirmed 2026-12-21).** RQ3 charges the budget B with the endpoint's own `usage` numbers: `prompt_tokens +
completion_tokens` per request (`Completion.tokens`: `total_tokens` if that is larger), never an estimate; the pre-request estimate only decides
whether a request still fits. Cached prompt tokens are charged in full. Basis: the cache-token test (`results/rq3/cache-token-test/`): **PASS**,
`usage.prompt_tokens` equals llama-server's `/tokenize` count in 48/48 requests, whatever the cache held, so Ollama restarts do not change the
accounting. Checked on the RQ3 data too: in the first 102 finished cells (3 277 requests) the sum of prompt + completion tokens equals the
cell's recorded `tokens` in 102/102. Each raw step record also keeps `cached_tokens`.

**Startup checklist** (after any Windows/WSL restart nothing below survives)
1. **PowerShell:** `powercfg /change standby-timeout-ac 0`; laptop on mains, lid open; keep one Ubuntu window open.
2. `cd ~/forkvm && git status -sb` (expected: only new files under `results/wsl2-nested/rq3/`).
3. Is RQ3 still running? `pgrep -af "agent.rq3"`. If it prints a line, do **not** start anything; go to "Progress".
4. Data fs: `mountpoint ~/forkvm-data || bash scripts/setup_storage.sh` (sudo password).
5. Ollama, only if `pgrep -af "ollama serve"` prints nothing. **8k context, not `ollama.sh`** (that sets a q8_0 KV cache):
   ```bash
   OLLAMA_CONTEXT_LENGTH=8192 OLLAMA_NUM_PARALLEL=1 OLLAMA_KEEP_ALIVE=30m \
     nohup ~/.local/ollama/bin/ollama serve > ~/forkvm-ollama.log 2>&1 &
   ```
6. `free -h`: more than 2 GiB available, or the guard will not start cells.

**Progress**
```bash
cd ~/forkvm && source scripts/llm_env.sh
scripts/agent.sh rq3 --config configs/rq3.toml --dry-run | tail -1    # "N of 360 cells to run"; 0 = complete
tail -5 ~/forkvm-exp-rq3.log; tail -15 ~/forkvm-experiments.status    # last cells; Ollama restarts, stops, ALL_DONE
cat results/wsl2-nested/rq3/failures.jsonl 2>/dev/null | wc -l        # failed cells (rerun by resuming)
```

**Resume** (skips finished cells, retries failed ones). The first command starts the orchestrator if it is down and must finish before the
second. The second runs the grid without analysis, pushes a raw snapshot every 2 h, and commits everything plus a run record at the end; its
own log is `~/forkvm-autosave.log`.
```bash
cd ~/forkvm
pgrep -x forkvm-orch || (sg kvm -c "setsid nohup target/release/forkvm-orch --data $HOME/forkvm-data --listen 127.0.0.1:7878 \
  --prewarm tierA --max-live-envs 8 > $HOME/forkvm-orch.log 2>&1 &"); until curl -sf localhost:7878/stats > /dev/null; do sleep 2; done
setsid nohup scripts/rq3_autosave.sh > ~/forkvm-autosave.log 2>&1 < /dev/null &
```

**Save the raw results by hand** (only if the autosave did not; `raw/` is gitignored; commit it as an archive, < 5 MB)
```bash
cd ~/forkvm
tar cJf results/wsl2-nested/rq3/raw.tar.xz -C results/wsl2-nested/rq3 raw && ls -lh results/wsl2-nested/rq3/raw.tar.xz
git add results/wsl2-nested/rq3 && git commit -m "RQ3 raw results" && git push
```

**Open decisions for Aadil**
- 8k context for RQ3: recorded as accepted because the launch was ordered after the equivalence check showed one flip (IR-1 ct-lru-get). 100k and
  200k were calibrated at 32k, 50k at 8k. State this in the write-up, or recalibrate.
- Statistical power: in round 5 seven of ten tasks had the same outcome in every 100k/200k cell. Decide how to report RQ3 if no method separates.
- `~/patchpilot/scripts/ollama.sh` has an uncommitted change (default context 8 192; PatchPilot itself needs 32 768). Keep or revert.

**Remaining order**
1. ~~**RQ3**~~ done (360/360, `ee65b92`).
2. ~~**RQ3 analysis**~~ done (session 19, pilot): `results/wsl2-nested/RQ3_ANALYSIS.md`. Regenerate: `scripts/agent.sh analyze
   results/wsl2-nested/rq3`, `scripts/agent.sh rq3_report results/wsl2-nested/rq3`, `.venv/bin/python scripts/plot.py rq3
   results/wsl2-nested/rq3` (PNGs are gitignored).
3. ~~**ADR-018 follow-up**~~ done (90/90, `40ae1d2`; analysis RQ3_ANALYSIS.md §7: every TS-persist − IR-N CI includes 0;
   no cell stops on `frontier`; no search left tree level 1). Record of how it was run: 90 TS cells with
   `ts.persist`, config `configs/rq3-ts-persist.toml`, output `results/wsl2-nested-ts-persist/rq3/`, run by
   `scripts/rq3_autosave.sh` (`RQ3_LABEL="RQ3 TS-persist follow-up"`). When all 90 exist: `scripts/agent.sh rq3_followup
   results/wsl2-nested/rq3 results/wsl2-nested-ts-persist/rq3` (frozen analysis), add it beside the original in RQ3_ANALYSIS.md.
   No further search changes or reruns after this run, whatever the result. Resume if stopped:
   `RQ3_CONFIG=configs/rq3-ts-persist.toml RQ3_OUT=results/wsl2-nested-ts-persist/rq3 RQ3_LABEL="RQ3 TS-persist follow-up"
   RQ3_SINCE=<launch time> setsid nohup scripts/rq3_autosave.sh > ~/forkvm-autosave-ts.log 2>&1 < /dev/null &`
4. ~~**RQ3a (ADR-019 + amendments 1–2)**~~ **done (2026-12-28): run complete, analysis in `results/wsl2-nested/RQ3A_ANALYSIS.md`** (results at the end of this item; figures: `.venv/bin/python scripts/plot.py rq3a results/wsl2-nested/rq3a`). Record of how it ran (`scripts/rq3a_run.sh`, status
   `~/forkvm-rq3a.status`, log `~/forkvm-rq3a.log`; commits/pushes `results/wsl2-nested/rq3a/{raw.tar.xz,status.txt}` every 2 h, hourly after interruption 1, and
   at the end writes a record at the marker below). Pilot 1 (`rq3a-pilot-20261227T193305Z`, estimate 18.9 h) → Aadil chose 3 + 10
   reps and a check of (b). Cause of the slow (b): every child got its own `cp --reflink=never` copy of the 512 MiB memory file
   (4 × 512 MiB written at once, per-child spawn 7.0–8.5 s) plus the 512 MiB snapshot = 2 560 MiB. Amendment 2: (b) = one Full
   snapshot shared by the 4 children (File/`MAP_PRIVATE`, reflinked disks, as RQ1 `full-file`; stronger baseline), memory read again
   after the next step (`pss_after_kib`, `rss_after_kib`, `mem_drop_after_kib`), 10 measured reps. Storage check
   (`results/storage-check/`, not RQ1/RQ2 data): s-full depth 1 now 1 885 ms median (687–3 787, n 10) vs 513/766 ms published;
   s-table-pf 159 vs 143/148 ms → full-image writes looked ≈ 2.5× slower since the move to D: (**unconfirmed**, see the power log below; **2.5× not reproduced** when repeated awake, see the results below). Pilot 2 (b, c, a3; `rq3a-pilot2-20261227T232642Z`,
   report `results/wsl2-nested/rq3a-pilot2-report/`): 0 errors, nothing leaked, planted faults detected, b/c 16/16 on every
   fidelity check; estimate **7.0 h** (≤ 7.8 h). When the run is done: `scripts/agent.sh rq3a_report results/wsl2-nested/rq3a
   <run1.csv> <run2.csv>` (or `PYTHONPATH=python/forkvm_sdk:python python3 -m agent.rq3a_report …`), results doc, commit, push.
   (Point-level resume was added after interruption 1, below.)
   **Interruption 1 (2026-12-28):** the host slept/WSL restarted (uptime from 02:34 UTC) and killed the run. Run 1 had completed
   D1 points 1 and 5 (all mechanisms, 13/13/13/13/3 rounds); D1 point 10 was cut off (2 rounds of a2/a3, 1 of a/b/c). Bench log and CSV
   agree (last row = last log line, D1 t=10 a3 rep 1, at the run's minute 14); the CSV's mtime is 01:22 UTC, so WSL's wall clock
   and the run's clock disagree across the sleep. Round 10 of D1 t=5 ran at load1 4.1 (others 2.0–3.5) and ≈ 2× slower in every
   mechanism: kept (no row is removed after the fact), disclosed. Raw data kept unchanged (`results/wsl2-nested/rq3a/raw-run1-partial.tar.xz`,
   `acba809`; copies in `~/forkvm-data/rq3a/backup/` and `~/forkvm-recovery-20261228T023857Z/`); D1 t=10 of that CSV is listed in
   `results/wsl2-nested/rq3a/invalid.json` and left out by `agent.rq3a_report --invalid` (new, 2 tests ×3). **Why no autosave line:**
   the 2 h save fired only at 02:32 UTC by WSL's wall clock, 2 min before the restart; it committed locally (`4771fdb`) but the
   restart lost every write not yet on disk: its 7 git objects were empty files (HEAD unreadable), `raw.tar.xz`/`status.txt` were 0
   bytes, the status file kept only its first line and the push never ran. Repair: empty objects moved to the recovery folder,
   `master` reset to `1c7d105` (= origin), index rebuilt, `git fsck` clean. The crashed run's envs/nodes/layers (≈ 6 GB) moved to
   `~/forkvm-data/bench-crashed-20261228/` (VM state, not data; can be deleted). **Resumed at point level** with the same binary
   (`target/release/forkvm-bench` sha256 a5aabe1e…, built 2026-12-27 20:10 UTC from `1672994`; no change under `crates/` since),
   same plan and order: `RQ3A_RUN1_SEGMENTS="D1:10,20,24 D3,D4,L1,L2:"` (run 1 = `rq3a-run1-part1`, `-part2` + the D1 points 1, 5
   of the partial CSV), then run 2 in full. The resumed D1 segment rebuilds D1's base and parent nodes. Runner changes (nothing
   measured changes): one status line per completed point, autosave every hour, `sync` after status lines and commits, push with a
   300 s timeout. Analysis: `PYTHONPATH=python/forkvm_sdk:python python3 -m agent.rq3a_report --invalid results/wsl2-nested/rq3a/invalid.json
   results/wsl2-nested/rq3a <run1 partial csv> <part1 csv> <part2 csv> <run2 csv>`.
   **Power log (Aadil, 2026-12-28):** Windows Modern Standby (idle timeout) spells overnight, IST 00:27–00:40, 01:16–01:27,
   01:42–04:55, short spells 04:55–05:16, 05:16–06:49 and from 06:49 until the restart; a keep-awake script now runs. Consequences:
   run 1's D1 points 1 and 5 of the partial CSV (05:09–05:23 IST) are **invalid because of the power log, not their values**
   (`invalid.json`; raw kept) and are redone in full after the resumed run (`RQ3A_RUN1_SEGMENTS="D1:1,5" RQ3A_SKIP_RUN2=1 RQ3A_PART0=2
   RQ3A_STATUS=~/forkvm-rq3a-redo.status RQ3A_LOG=~/forkvm-rq3a-redo.log`, name `rq3a-run1-part3`). Pilot 2 (04:56–05:01 IST) timings are **affected**; the storage check (01:34–01:40 IST, between spells) is
   **unconfirmed** ("slower since the move to D:" not established, also in ADR-019 amendment 2) and is repeated with the laptop
   awake after the redo. The resumed run started 02:44:59 UTC = 08:14 IST, with the keep-awake script running.
   **Standby rule (Aadil, ADR-019 amendment 2):** any point overlapping a logged standby spell is redone, whatever its values;
   checked with `scripts/agent.sh rq3a_standby` / `python -m agent.rq3a_standby [--apply invalid.json] STATUS… -- CSV…` (reads
   Kernel-Power 506/507 and Kernel-General 12 through `powershell.exe`; 4 tests ×3). The resumed run's D1 t=10
   (`rq3a-run1-part1`, 02:44:59–02:50:51 UTC) overlaps 02:46:19–02:46:21 → invalid, redone after chain 1 by
   `~/forkvm-rq3a-chain2.sh` (`rq3a-run1-part4`, status `~/forkvm-rq3a-redo2.status`). From the System log: the night's last
   spell began 01:19:44 UTC and never ended; **Windows itself rebooted** at 02:32:58 (Kernel-General 12, Kernel-Power 41: no
   clean shutdown). Against exact file times: pilot 1 (19:33:05–19:46:00) no overlap (spell from 19:46:07); storage check
   (20:04:17–20:08:29) no overlap (spells to 19:57:23 and from 20:12:07) but stays unconfirmed until repeated; pilot 2
   (23:26:42–23:31:22) overlaps 5 short spells; KVM tests 2–3 ran across 20:12–23:25 standby (pass/fail, not timing; passed).
   Before the analysis the checker runs on every status file and CSV, and any further hits are redone.
   Chain 1 `~/forkvm-rq3a-chain.sh` (log `~/forkvm-rq3a-chain.log`): resumed run → redo D1 1,5 (`rq3a-run1-part3`) → storage
   check with the laptop awake (`results/storage-check-awake/`).
   **Results (2026-12-28; `RQ3A_ANALYSIS.md`, tables `results/wsl2-nested/rq3a/rq3a_report.md`):** runner records: main run
   ended 06:53:23 UTC (9 804 child rows), redo D1 1,5 (`rq3a-run1-part3`) 07:03:08, redo D1 10 (`rq3a-run1-part4`) 07:12:12
   (10 464 rows in `raw.tar.xz`); 0 error rows, 0 Firecracker left each time. Standby check over all 53 points of the valid CSVs:
   0 problems, 1 overlap (part1 D1 10, already invalid); no spell after 02:46:21 UTC. 26/26 points in both runs. Latency
   (branch → 4 children answer, medians per cell): (c) 178–279 ms, (b) 991–1 280, (a3) 390–1 583, (a2) 1 346–84 159, (a)
   3 083–85 579. **c/b called different at 26/26 points** (ratio 0.148–0.266), **c/a3 at 25/26** (0.113–0.672; not at L2 t=20).
   Bytes per branch: (c) 7–11 MiB, (b) 512 MiB, (a3) 0.6–19.5 MiB. (c)'s PSS per child 8.9 → 90.3 MiB (medians) from ready to after the
   next step. Fidelity: (c) and (b) match on every check (b: 1 process-list miss, a transient `sort`); every next-observation miss is
   at L2 t=20 in every mechanism, cold boot included (the trace's own nondeterminism). Storage check repeated awake
   (`results/storage-check-awake/`, 07:03–07:06 UTC): s-full 542 ms (454–802), s-table-pf 139 ms (109–293) → the 2.5× slowdown is **not reproduced**. Correction (M10 claims table): "513 ms" came from the
   aborted run `rq2-depth-20261118T065854Z`; only 766 ms (d=1) is published and neither is a like-for-like baseline for `--quick`;
   November `--quick` gave 412–438 ms, so a smaller difference is neither established nor excluded (ADR-019 amendment 2 updated). Report change (analysis only): an input with no planted
   rows now says "not run in these inputs" instead of "NOT all detected" (the full run plants nothing, by plan); MemAvailable drop
   labelled host-wide (1 new test ×3).
<!-- rq3a-run-record --> The analysis suggests questions (TS never searched
   past depth 1; tz-partition-all's visible tests cannot separate correct from wrong patches), but choosing one is Aadil's call
   and any TS parameter change needs an ADR.
5. **M10 (started 2026-12-28)**: done: RQ3a figures (`scripts/plot.py rq3a`), claims table `docs/CLAIMS.md` (every
   publishable number with source, conditions, caveat; s-full resolved: 766 ms d=1 / 839 ms d=32 from the only valid RQ2 run, 513 ms
   was the aborted run), README rewritten (text key figure, results, trade-offs, quick start, limits, related work),
   `scripts/demo.sh` (private orchestrator on :7879, data `~/forkvm-data/demo`; 3/3 pass, ≈ 5 s), report outline `docs/REPORT.md`
   (headings + claim ids + figures; prose is Aadil's to review). **Next exact step:** Aadil reviews README, CLAIMS and the
   outline; then the report prose, the architecture diagram, citations, résumé bullets (numbers from CLAIMS.md only). Only numbers in CLAIMS.md are published.
   Docs fixes (2026-12-28): no AI-use section anywhere (the no-traces rule applies to the whole repo); related work adds
   DeltaBox, Shale and Returning to Development States (each read in full from arXiv; cited numbers in CLAIMS.md
   "Cited from other papers"); prefetch described as trace-only (pages recorded from an earlier child; RQ2 s-table-pf only);
   RQ3 states the early stop (7–27 % of budget) and the post-hoc rerun; one line on why fork times differ (R2.6).

## Overnight runs

Nothing else running (no orchestrator, tests or builds). One chain: rq1-latency, then rq2-depth; per-step `ok`/`FAILED` lines and `ALL_DONE` in `~/forkvm-overnight.status` (the old file is removed first). **Expected ≈ 3–4 h** (rq1-latency ≈ 1.5–2.5 h incl. via=http; rq2-depth ≈ 1.3–1.5 h — 9 chain sets took ≈ 25 min in session 11, 33 are planned).

```bash
cd ~/forkvm && cargo build --release -p forkvm-bench -p forkvm-orch && rm -f ~/forkvm-overnight.status && nohup sg kvm -c 'for c in rq1-latency rq2-depth; do if target/release/forkvm-bench $c --host-label wsl2-nested > ~/forkvm-$c.log 2>&1; then echo "$c ok" >> ~/forkvm-overnight.status; else echo "$c FAILED" >> ~/forkvm-overnight.status; fi; done; echo ALL_DONE >> ~/forkvm-overnight.status' > /dev/null 2>&1 &
```

Logs: `~/forkvm-rq1-latency.log`, `~/forkvm-rq2-depth.log`. Done: the chain above produced the valid `rq1-latency-20261118T055320Z` and (rerun) `rq2-depth-20261119T181423Z`. Run only **one** chain at a time and keep the host awake (both 2026-11-18 aborts came from breaking these). Aborted, do not use: `rq1-latency-20261117T182009Z`, `rq2-depth-20261117T183603Z`, `rq1-latency-20261118T053705Z` (concurrent second chain), `rq2-depth-20261118T065854Z` (host sleep after 30/33 chains).

## Verified facts

Read from the Firecracker repository at tag **v1.18.0** (docs + source). "Read" means taken from the text, not yet observed on a running VM.

| # | Fact | How |
|---|---|---|
| F1 | Latest release at time of writing is v1.18.0; snapshot data format `12.0.0`. | git tags; `src/vmm/src/persist.rs` |
| F2 | `PUT /snapshot/load` accepts `mem_backend {backend_type: File\|Uffd, backend_path}`, `track_dirty_pages`, `resume_vm`, `network_overrides`, `vsock_override`, `clock_realtime`. `drive_overrides` is **not** in v1.18.0 (it is under "Unreleased" on main). | swagger at tag; CHANGELOG on main |
| F3 | `PUT /snapshot/create` takes `snapshot_type: Full\|Diff` and `sync_snapshot_files` (default true). Block device files are always drained and fsynced during create. | `docs/snapshotting/snapshot-support.md` |
| F4 | A Diff memory file is sparse and contains pages dirtied since the last snapshot/boot/restore. Exact only with `track_dirty_pages: true`; otherwise `mincore`-based and includes pages merely accessed. The flag is not stored in the snapshot. | same |
| F5 | Diff snapshots of a restored VM are not resumable alone; official merge tool is `snapshot-editor edit-memory rebase --memory-path base --diff-path layer`. Diff snapshots are "developer preview". | same |
| F6 | Creating a snapshot resets the vsock device: existing connections die on resume, **for the snapshotted VM too**; listening sockets survive. | same, "Vsock device reset" |
| F7 | Host-initiated vsock: connect to the UDS, send `CONNECT <port>\n`, Firecracker replies with an `OK` line. | `docs/vsock.md` |
| F8 | Uffd handshake: one message on the UDS = JSON array of `{base_host_virt_addr, size, offset, page_size, page_size_kib}` + the uffd via SCM_RIGHTS; nothing afterwards. Handler crash ⇒ VM hangs on next fault; handler can get Firecracker's pid via SO_PEERCRED. | `handling-page-faults-on-snapshot-resume.md`; `persist.rs` (`GuestRegionUffdMapping`) |
| F9 | Firecracker creates the uffd itself, via `/dev/userfaultfd` on kernels ≥ 6.1, so the **Firecracker user** needs rw access to that device. | same doc |
| F10 | On restore Firecracker bumps VMGenID and injects its interrupt; snapshots taken very early in boot can crash on resume. Wall clock continues from snapshot time unless `clock_realtime: true` (x86_64 kvm-clock, host ≥ 5.16). | snapshot-support.md |
| F11 | Host resources (disk files, taps, vsock UDS) must be available to the restoring process "at the same relative paths". | snapshot-support.md, Loading snapshots → Prerequisites |
| F12 | Guest kernel/rootfs for testing come from the `spec.ccfc.min` S3 bucket, discovered by listing a prefix; procedure in `docs/getting-started.md`. | getting-started.md at tag |

Observed on the target machine (WSL2, kernel 6.18.58.1, btrfs data fs), session 2:

| # | Fact |
|---|---|
| W1 | Firecracker v1.18.0 release tarball + `.sha256.txt` verify; binaries run on WSL2 nested KVM. `snapshot-editor --version` = v1.18.0. |
| W2 | Cold boot of CI kernel 6.1.188 + Ubuntu 24.04 rootfs (2 vCPU, 512 MiB, MMIO virtio, `console=ttyS0 reboot=k panic=1 pci=off`) to the agent answering Ping over vsock: 1.7–1.8 s (nested). |
| W3 | Host-initiated vsock (`CONNECT 5252\n` → `OK <port>`) works against an AF_VSOCK listener bound to `VMADDR_CID_ANY`. Before the guest listens, the connection is closed with no `OK` line (the client treats that as "retry"). |
| W4 | **KVM emits a udev `change` event on VM create/destroy; udev then re-applies the device permissions and erases a manually added ACL on `/dev/kvm`.** Fixed with `/etc/udev/rules.d/99-forkvm.rules` (RUN+=setfacl); survived 10 consecutive create/destroy cycles. `/dev/userfaultfd` gets no such events. |
| W5 | btrfs on a loop file in WSL2 works (module `btrfs.ko` loads on demand; not listed in `/proc/filesystems` until loaded). Reflink of a 2 GiB file: 2 ms. Sparse probe stays sparse. A7 resolved: btrfs, no XFS fallback needed. |
| W6 | All `forkvm-pager` tests (incl. sparse ingest V3 and uffd e2e) pass with `FORKVM_TEST_DIR` on the btrfs data fs and with `FORKVM_REQUIRE_UFFD=1`. |
| W7 | CI kernel 6.1.188 config: `CONFIG_VIRTIO_VSOCKETS=y`, `CONFIG_VMGENID=y`, `CONFIG_ACPI=y`, no btrfs. In the guest, the `vmgenid` ACPI driver is registered and an ACPI device with HID `VMGENCTR` exists (dmesg prints nothing about it). Reseed-on-restore (rest of A5) still to observe in M3. |
| W8 | The CI `ubuntu-24.04.squashfs` ships `/tmp` as 0755, no `/var/tmp`, an **empty dpkg database**, and no apt cache dirs. `build_image.sh` repairs these; apt then installs 88 packages (the full dependency closure) over the existing files, keeping existing conffiles (`--force-confold`). |
| W9 | The CI bucket's latest artifact set (2026-11-11) holds kernels 5.10.271, 6.1.188, 6.18.62. getting-started's "sort -V \| tail -1" would pick 6.18; `build_image.sh` selects 6.1 explicitly per ARCHITECTURE §12. |

Observed on the target machine, session 3 (`cargo run -p forkvm-vmm --example probe_m2`; 2 vCPU / 512 MiB guest):

| # | Fact |
|---|---|
| X1 (A1 ✓) | Firecracker stores drive and vsock paths as given. With relative paths + per-env cwd, each restored clone opens `envs/<own id>/rootfs.ext4` and listens on its own `v.sock`; `/proc/<pid>/fd` of a clone shows no parent file. Writes to `/root/who` in two clones and the parent stay separate. |
| X2 (A2 ✓) | `snapshot_path` / `mem_file_path` / `mem_backend.backend_path` accept relative paths that leave cwd (`../../nodes/<n>/vmstate`, `../../layers/<l>.mem`). vmstate ≈ 25 KiB. |
| X3 | A **Full** memory file is not sparse: 512 MiB guest → 536 870 912 bytes allocated. `snapshot/create` Full took ≈ 0.52–0.54 s for 512 MiB on the btrfs loop fs (`sync_snapshot_files: false`). |
| X4 (A6 ✗) | **`clock_realtime: true` has no effect here**: guest − host = −6.75 s with it vs −6.89 s without, after a 6 s wait. Cause: the CI 6.1 guest uses clocksource `tsc`, and the flag only applies with `kvm-clock` (snapshot-support.md). Not a design problem: `PostFork` sets the clock (M2 test: skew −0.04 s). The flag is still passed (harmless). Do not rely on guest wall time before `PostFork`. |
| X5 (A8 ✓) | After a File-backed `snapshot/load` (≈ 9–24 ms) the agent's vsock listener answers the first request ≈ 57–62 ms after the load call returns. The parent answers a Ping 3 ms after resume. |
| X6 (A10 ✓, mapping) | File-backed restore maps the memory file `rw-p` (MAP_PRIVATE). Two idle clones of one node: Rss 62–74 MiB, Shared_Clean 40 MiB each, Private_Dirty 16–22 MiB. Sharing under load is measured by M3's PSS test. |
| X8 (A5 ✓, observed) | Two clones spawned **without** the host's `PostFork` return different `/dev/urandom` bytes (3/3 runs), consistent with the VMGenID reseed on restore; `/run/forkvm/env_id` does not exist before `PostFork` (it is on tmpfs state from the snapshot of a never-forked parent). |
| X9 | **udev ACL race on `/dev/kvm`.** On each KVM create/destroy event udev first resets the node's permissions and only then runs the `RUN+=setfacl` rule. With 8 concurrent spawns one `open("/dev/kvm")` landed in that window and failed with EACCES. Group access (`root:kvm 0660`) is never removed: with the process in group `kvm` (`sg kvm -c …`, or a fresh login after `usermod -aG kvm`) parallel spawns passed 3/3. |
| X10 | Depth-1 fork of 8 idle 512 MiB clones (File backend): PSS 24–35 MiB per clone; exclusive disk ≈ 0.8 MiB per clone after boot-idle. |
| X7 | Creating a snapshot does not disturb a detached guest process or its memory: a 64 MiB Python heap hashes identically before the snapshot, in the parent afterwards, and in the child. |

Observed on the target machine, session 3, M4 (`examples/probe_m4.rs`, `tests/m4_deep.rs`; 2 vCPU / 512 MiB guest):

| # | Fact |
|---|---|
| Y1 (A9 ✓) | Uffd-backed `snapshot/load` touches little memory: by the time the agent answered its first request, 766–894 faults had installed 7.7k–9.0k of 131 072 pages (5.9–6.8 %) with 16-page read-ahead; ≈ 18k pages after 2 s idle. Uffd spawn end-to-end 63–91 ms in those runs, similar to File. Firecracker's cross-process uffd handshake (V2's open half) works. |
| Y2 (A3 partly ✗) | A Diff of a **Uffd-restored** VM does *not* contain every page the pager installed (11.8k present vs 19.8k installed), **but it over-approximates**: under the same idle workload a File-restored clone's diff had 8 061 pages (10 % byte-identical to the base) and a Uffd-restored clone's 11 846 (37 % identical). Likely cause (not verified in KVM source): anonymous pages installed by `UFFDIO_COPY` are host-writable, so KVM maps them writable on a guest *read* and logs them dirty, whereas MAP_PRIVATE file pages are mapped read-only first. Correctness is unaffected (extra pages hold the right content); fork size is inflated by roughly the read-touched set. Measure in M6 (bytes written per fork, Uffd vs File parent). |
| Y3 (A4 ✓) | On the btrfs data fs, Firecracker Diff files ingest cleanly (I1–I3 hold; extents page-aligned) and the materialised chain equals `snapshot-editor edit-memory rebase` output byte for byte at depth 1 (probe) and depth 4 (acceptance test), 5/5 runs. |
| Y4 | **Extent scan is slow on fresh diff files.** `Layer::ingest_sparse` spent 140–980 ms in the `SEEK_DATA/SEEK_HOLE` loop for ≈ 8k-page diffs just written by Firecracker (index write + fsync 12–70 ms, mmap negligible). The same shape of file written by a script scanned in ≈ 70–90 ms, so the cost is probably tied to writeback/ordered extents of the just-written file, not to the syscall count alone. It sits inside the pause window (§3.2 step 4), so it dominates the parent stall of a Diff checkpoint (snapshot write itself: 20–110 ms). Candidate remedies, none tried: one `FIEMAP` call instead of ~16k lseeks (same extent map; must pass the rebase oracle and handle delalloc/unwritten flags), or resuming the parent before ingest (changes the §3.2 order → needs an ADR). |
| Y5 | An idle Ubuntu guest dirties ≈ 8k pages (≈ 31 MiB) within a few seconds of a restore plus one trivial exec; diff layers in the depth test were 1.6k–8.5k pages per level. |
| Y6 | Flattening a depth-8 chain of a 512 MiB guest (`Chain::materialize` + ingest as a new base) took ≈ 0.9–1.0 s (3 runs). An env spawned before its node was flattened keeps working from the old chain (I6), and the old layers are reclaimed once it is destroyed. |
| Y7 | When a pager session ends with an error, the session thread SIGKILLs the Firecracker pid from the handshake's `SO_PEERCRED`; the process is gone within the 5 s the test allows (typically immediately). |

Observed on the target machine, session 6, M6 task 1 (`examples/probe_m6.rs`, 5 invocations × 5 runs × {File, Uffd parent}, 2 vCPU / 512 MiB guest; raw output in `results/wsl2-nested/m6-task1/`). Timings are probe printouts, not benchmark results.

| # | Fact |
|---|---|
| Z1 (A12 ✓, 50/50 runs) | After a Diff `snapshot/create` returns, Firecracker has **no** fd and no mapping on the memory file or vmstate (checked while still paused, right after resume, and ≥ 5 s later). While a guest job wrote 64 MiB into tmpfs after the resume (concurrently with the host scanning the file), the memory file's sha256, size, `st_blocks`, mtime, ctime and extent map and the vmstate's sha256/mtime/ctime stayed identical. A second Diff then held ≥ 16 384 pages; end to end, a Uffd child of the first node does not see the tmpfs file and a Uffd child of the second (base + d1 + d2) sees it with the parent's sha256. So the dirty log is reset at `snapshot/create` and nothing written after the resume is lost or leaks backwards. ADR-004's precondition holds. |
| Z2 (A13 ✓, 100/100 files) | On fresh Diff files (both parent backends; idle 4.1k–9.7k pages, 64 MiB dirty 19k–22k pages; 984–1 928 extents) one `FS_IOC_FIEMAP` walk without `FIEMAP_FLAG_SYNC` (1 024 extents per call, 2 calls) gives exactly the SEEK page set, whichever scanner runs first, and both are stable across 4 rescans. Before writeback **every** extent carries `DELALLOC|UNKNOWN` (no `UNWRITTEN`, `ENCODED`, `NOT_ALIGNED`, `SHARED` seen); after `fdatasync` no flags but `LAST`. No misaligned extents (I2). Counting DELALLOC extents as data is therefore required, and correct here. |
| Z3 (A14 ✓) | The SEEK scan cost is tied to delayed-allocation (not yet written back) data, and is paid on **every** scan, not only the first: as is 50–1 035 ms (typ. 230–350 ms), rescans equally slow; 2 s later still 228–1 053 ms (writeback had not run); after `fdatasync` (48–143 ms) 1.4–2.9 ms. FIEMAP on the same not-yet-written-back files: 1.2–15 ms. |
| Z4 | A raw pause → Diff create → reflink → resume took 40–55 ms in these runs; `snapshot/create` alone is most of it. |
| Z6 (A12 for Full ✓, 10/10) | (`probe_m6 --case full`, 5 invocations × 2 runs; output in `results/wsl2-nested/m6-task1/probe_m6_full_invocation*.txt`) After a **Full** `snapshot/create` of a cold-booted env returns: no fd/mapping on the memory file or vmstate (paused, resumed, ≥ 5 s later); while the guest writes 64 MiB into tmpfs after the resume, the 512 MiB memory file and vmstate keep their sha256, size, blocks, mtime, ctime. File- and Uffd-backed children of the Full node do not see the tmpfs file; a Diff taken afterwards holds it (child of Full + Diff has the parent's sha256). ADR-004's precondition holds for D3's first checkpoint too. |
| Z7 | (task 10c, `tests/m6_teardown.rs`) `UFFDIO_COPY` into a Uffd-backed Firecracker that has been SIGKILLed fails with **ESRCH** (5/5); after a deliberate `Env::destroy` the pager now treats that as a quiet end. |
| Z5 | (task 3, `examples/probe_m6_zero.rs`) A guest Python loop that stamps pages with `struct.pack_into` and is SIGSTOPped at random shows a 0 stamp in ≈ 1 of 15–25 stops, always at exactly the page being stamped, in a cold-booted VM as well as File/Uffd restored ones, with and without checkpoints; the pager reported no zero pages and no REMOVE events, and the writer's own verification never saw a wrong page. Cause: CPython zero-fills the target of `pack_into` before writing it. Guest-side artefact, not a memory fault. |

Observed on the target machine, session 13 (LLM endpoint and memory, `curl` against Ollama; single probes, not benchmarks):

| # | Fact |
|---|---|
| L1 | `POST $FORKVM_LLM_BASE_URL/chat/completions` (Ollama, `qwen2.5-coder:7b`, Q4_K_M, 7.6B) returns `usage {prompt_tokens, completion_tokens, total_tokens, prompt_tokens_details.cached_tokens}`. RQ3's budget accounting can use it. |
| L2 | `n: 3` is **ignored** (always 1 choice). `seed` is honoured: same seed + prompt at temperature 1.0 gave the same text twice, another seed a different one. |
| L3 | `prompt_tokens` counts the full prompt even when `cached_tokens` > 0 (37 prompt tokens with 24 and 36 cached). |
| L4 | Ollama runs inside WSL; `llama-server` is started with `-c 32768 -np 1` (32k context, **one request slot**: concurrent requests are served one at a time) and the weights sit in VRAM (RTX 4060 Laptop, 8 GiB). With the model loaded: llama-server RSS 0.8 GiB, `MemAvailable` 6.06 GiB of 7.6 GiB, swap 1 GiB used. `max_live_envs` is still the default 16; set it in M7 from measured PSS of task envs under pytest. |

Observed on the target machine, session 14 (probe printouts, not benchmarks; `memprobe` script, 2 vCPU / 512 MiB task VMs from Uffd task nodes):

| # | Fact |
|---|---|
| L5 | Task VMs running their visible pytest suite: PSS 72–110 MiB per Firecracker process (1 VM: 110; 8 concurrent: 72–81 each); 8 concurrent VMs lowered `MemAvailable` by 352–773 MiB. Orchestrator RSS went 145 → 452 MiB over the 8-VM Uffd run and stayed there after the envs were destroyed (not investigated: allocator retention or a leak). |
| L6 | On 2026-11-22 `llama-server` RSS was **4.0 GiB** (0.8 GiB on 11-19, L4) with the weights still reported in VRAM; `MemAvailable` with no VMs was 2.2–2.6 GiB and swap was almost exhausted (37 MiB free of 2 GiB). Memory headroom on this host is set by Ollama's state, not by the VMs. |
| L7 | Generation speed seen in rollout records: 1 024 completion tokens in 24–25 s (≈ 41 tok/s); short replies (≈ 50 tokens) 1–2 s with a cached prefix. First request after Ollama unloaded the model: 69 s. |
| L8 | Guest execs run with no `$HOME` (git fails with "$HOME not set" for `--global`); the bash tool exports `HOME=/root`. Guest: Python 3.12.3, pytest 7.4.4, git 2.43.0. |

Observed by running code in the sandbox (kernel 6.18, ext4):

| # | Fact |
|---|---|
| V1 | `UFFDIO_COPY` with multi-page read-ahead, `EEXIST` tolerance, `UFFDIO_ZEROPAGE`, and `UFFD_EVENT_REMOVE` after `MADV_DONTNEED` behave as the pager assumes. |
| V2 | A uffd passed over a Unix socket with SCM_RIGHTS can be served by the receiver (same-process test; cross-process is what Firecracker does and is untested). |
| V3 | On ext4, `SEEK_DATA/SEEK_HOLE` on a file written with `pwrite` at page offsets reports exactly the written pages, including pages whose content is all zeros. |

Observed on the target machine, session 16 (2026-12-17):

| # | Fact |
|---|---|
| D1 | btrfs on the loop file mounted `discard=async` (A15): `du ~/forkvm-data.img` 8.1 G → **11 G** after `dd` of 2 GiB + `sync` → 9.5 G 2 min after `rm` + `sync` → **8.0 GiB** (8215 MiB) ≈5 min after. Freed blocks are punched out of the image, but with a lag (async discard is rate-limited: `/sys/fs/btrfs/*/discard/iops_limit` = 1000). Whether the sparse VHD on D: then shrinks on the Windows side was not measured. |

Observed in session 19 (2026-12-27), RQ3a tooling (`forkvm-bench rq3a` KVM test, tierA image, 3 runs):

| # | Fact |
|---|---|
| R1 | A guest process blocked on a FIFO (the RQ3a sentinel) survives Diff and Full snapshot/restore with the same PID, counter and buffer; (a2) children spawned from the same base node get the **same sentinel PID** as the parent but a different buffer; (a) cold boots get different PIDs. |
| R2 | After a spawn the children's RNG output differs from the parent's in every mechanism (PostFork entropy); `boot_id` is shared by spawned children and differs only for cold boots. |
| R3 | Restored VMs (Full-copy spawns, cold boots) briefly run transient `(udev-worker)` processes; a `/proc` scan also races with exiting processes. The RQ3a process check skips both. |
| R4 | `python3 -m py_compile` (harness edit check) writes `__pycache__` even with `PYTHONDONTWRITEBYTECODE=1`; the task repos ignore it, so it shows only in RQ3a's "ignored files" check. |
| R5 | In the RQ3 logs a reply is stored only up to 2 000 characters; edit replies longer than that do not parse when replayed (D2, D3, and 7 replies of sc-delitem-slice IR-4 200k s1 r0). |

## To verify by experiment (M2/M4) — do not assume

A1, A2, A4, A5, A8, A9, A10 confirmed, A6 refuted and A3 partly refuted in session 3 (see X1–X8, Y1–Y3); A7 resolved in session 2 (W5); A12, A13 confirmed and A14 confirmed in M6 task 1 (Z1–Z4).

| # | Assumption | Where it matters | How to check |
|---|---|---|---|
| A11 | CRIU works under WSL2 for the Docker baseline. | M6 task 9 | try; report "not runnable" with the error if not |

## Known gaps and gotchas

- **Host sleep kills runs and loses unflushed writes** (2026-12-28): WSL restarted after the lid closed; files written in the last minutes were empty after the restart, including git objects of an unpushed commit. Lid action on AC is now "do nothing" (Aadil). `scripts/rq3a_run.sh` syncs after status lines and commits.

- **Flattening (D5) as implemented:** `Node::prepare_flat` materialises the chain into a *new FULL base layer* (`layers/<new id>.mem`), `Node::adopt_flat` swaps the node's `top_layer` to it (depth 1, `flat_mem` set) and releases the node's pin on the old chain. Envs spawned earlier keep the old chain alive through their pins. `Flattener` runs this on a worker thread for `Arc<RwLock<Node>>`. Nobody calls the policy automatically yet: the orchestrator (M5) should call `Flattener::maybe_submit` after forks.
- `Session::abort` (new, pager) ends a session as failed, which kills Firecracker; `Session::stop` is the clean path used by `Env::destroy` (which kills Firecracker first).
- `Env::fork` picks the backend with `Node::default_backend()` (File iff the node has a flat file). The first fork of a cold-booted env is Full + File; every later fork is Diff + Uffd until a node is flattened.
- Uffd spawn failure after `snapshot/load` errors leaves the accept thread to end by itself (10 s accept timeout); harmless but it holds a chain reference until then.
- The data dir normally contains one node and two layer files after the SDK tests: the `base` image's base node. `tests/m4_deep.rs` tolerates pre-existing layer files; delete `nodes/*` and `layers/*` (with no orchestrator running) to force a new cold boot.
- `examples/probe_m2.rs` and `probe_m4.rs` re-run the experiments behind X1–X6 and Y1–Y3.
- **Pins (I5/I6) as implemented:** a node holds 1 pin on its `top_layer` (from `store.insert`). A spawned env holds 2: one on its spawn node's top (`spawn_pin`, for life, I6) and one on its current `chain_top` (moves at each checkpoint). A cold-booted env holds only the chain-top pin, from its first checkpoint on. `Env::destroy` releases them; **dropping an `Env` without `destroy` kills Firecracker but leaks its pins** (no `Ctx` in `Drop`).
- `Node` gained fields `depth`, `timings`, `spawns`; `Env` gained `timings` and private chain state; `Ctx` gained `max_parallel_spawns` (8) and `pager` (session template). `MemBackend` is `Copy`.
- After a checkpoint, `Env::node` becomes the new node's id (so the next node's `parent` is right).
- A checkpoint that fails after the pause still resumes the VM and removes the partial node/layer. Since task 3 the env is then marked `chain_broken` (I8) and refuses checkpoint/fork.
- **Legacy nodes are quarantined.** Nodes written before task 5 have no `boot_id` in `node.json` and are not in `synced.json`, so an orchestrator started on a data dir that holds them quarantines them and keeps every layer (reclaim skipped) until they are resolved. `~/forkvm-data` holds one such node (`nodes/494d60887b57fcdb`, the old `base` image base node, + its 2 layer files). To clear it: `cargo run -p forkvm-orch -- discard-quarantined --data ~/forkvm-data` (since task 5b; the next start then reclaims its layers and the next `POST /envs` cold-boots a new base). Left as is on purpose (data outside the repo).
- **A failed resume leaves the VM paused** (review of task 3, finding 5; not fixed): if `PATCH /vm Resumed` fails in `Env::checkpoint`, the env is marked `chain_broken` (I8) but stays paused, so later execs hang until their timeout. Destroying the env is the only way out.
- Guest clocksource is `tsc`; forcing `clocksource=kvm-clock` in boot args would make `clock_realtime` effective but changes the pinned boot args (not done).

- **Permissions:** run anything that starts VMs in parallel with the `kvm` group (`sg kvm -c "…"`, or a fresh login). The udev `setfacl` rule alone has a race under concurrent VM creation (X9); it is still needed for `/dev/userfaultfd`. A plain `setfacl` on `/dev/kvm` lasts only until the first VM exits (W4). The kvm-group membership added by `usermod` takes effect only in a fresh login (`wsl --shutdown`); this session ran without it.
- **Storage mount is not persistent:** re-run `scripts/setup_storage.sh` after each `wsl --shutdown`.
- **Agent changes need an image update:** `bash scripts/update_agent.sh base` (no sudo, debugfs). Do not run it while a VM is using the image. Envs reflink the image at create time, so existing nodes keep the old agent.
- **Exec semantics:** the request ends 50 ms after the direct child exits even if a background process still holds stdout/stderr; that process keeps running but loses its pipe (writes get SIGPIPE/EPIPE). Background jobs should redirect output (`nohup … >/dev/null 2>&1 &`). A timeout SIGKILLs the whole process group.
- **WriteFile mode 0** is treated as 0644 (agent), to avoid creating unreadable files.
- `Env` has a private `process: Option<Child>`; `Drop` SIGKILLs and reaps Firecracker (env dir kept for debugging). `destroy` also removes the dir. Firecracker is not started with PDEATHSIG on purpose: it is per-thread, and M3 spawns from worker threads. M5's orchestrator must kill strays at startup.
- `fc.log` in each env dir holds the serial console and Firecracker's log; `Env::create` errors include its tail.
- The CI artifact set is pinned in `build_image.sh` (`FORKVM_CI_PREFIX`); changing it changes the guest kernel/rootfs and needs a note here.

- `LayerStore::compact_into_child` is `todo!()`; its ignored test defines the behaviour. After compaction, cached `OwnerTable`s of descendant nodes hold stale chain indices and must be rebuilt.
- The pager supports 4 KiB pages only; huge pages are rejected at handshake.
- A `Session` serves under one mutex. Fine for one vCPU-fault stream plus prefetch; if M6 shows contention with many vCPUs, shard by region (needs an ADR).
- `Stats::fault_ns` is wall time inside the pager only; it excludes the kernel's wake-up of the faulting vCPU.
- `forkvm-pagerd serve` handles one VM and builds its owner table from scratch; the orchestrator should pass the node's cached table instead.
- Tests create directories under the system temp dir; set `FORKVM_TEST_DIR` to test another filesystem. tmpfs is not suitable for the reflink checks in M0+.
- Nested virtualization makes userfaultfd round trips slow. Do not tune read-ahead on WSL2 numbers alone.
- Rust: the code uses `is_multiple_of`, `Option::is_none_or`, `io::Error::other` and C-string literals, so it needs a recent stable toolchain (`rust-toolchain.toml` selects stable).

- **`pkill -f 'forkvm-orch --data'` kills your own shell** (the pattern matches the command line running it). Stop the orchestrator with `kill -TERM $(pidof forkvm-orch)`.
- **Reading a VM's `/proc/<pid>/smaps_rollup` needs the `kvm` group** (Firecracker runs under `sg kvm`): run probes with `sg kvm -c …`.
- **On 7 GiB WSL, llama-server + 4 task VMs got llama-server OOM-killed** (round-2 calibration, 2026-12-17); the client sees LLM HTTP 500. Check `dmesg | grep -i oom` after any HTTP 500.
- **llama-server can also die with "unknown CUDA error"** (round 3, 10 GiB, no OOM); Ollama reloads it by itself, the client sees HTTP 500. Calibration and RQ3 log the cell to `failures.jsonl`; rerun the same command.
- **Free space on the VHD's drive (D: since 2026-12-17; was C:, which filled)**: runners stop with exit 3 below 10 GB on the data fs or `$FORKVM_WIN_DRIVE` (`diskguard.py`, default `/mnt/d`). Freed btrfs space reaches the image only minutes after a delete (D1).
- A crashing client script leaks its envs (they hold `max_live_envs` slots and memory); clean up with `for e in tree.envs: destroy_env`.
- **Agent modules need `python/forkvm_sdk` first on `PYTHONPATH`** (session 15): from `python/` or with `PYTHONPATH=python`, `import forkvm_sdk` finds the *project folder* `python/forkvm_sdk/` as a namespace package before the editable install's finder and fails with "cannot import name … (unknown location)". Use `scripts/agent.sh <module> …`; pytest uses `--import-mode=importlib` (`pytest.ini`).
- `ruff` is not installed in `.venv`; session 15 used `uvx ruff check python scripts` / `uvx ruff format python scripts` (ruff 0.17.7).
- The orchestrator for M7/M9 runs as `sg kvm -c "nohup target/release/forkvm-orch --data ~/forkvm-data --listen 127.0.0.1:7878 --prewarm tierA --max-live-envs 8 > ~/forkvm-orch.log 2>&1 &"`.

## Session log

- **2026-12-28, session 19 (cont., M10 docs fixes):** README/REPORT/CLAIMS: AI-use section removed, three related papers
  added and checked against their full texts, prefetch wording corrected, RQ3 early stop and rerun stated, fork-time line.
- **2026-12-28, session 19 (cont., M10 start):** RQ3a figures, claims table (s-full figure resolved; RQ3a memory medians
  and storage-check wording corrected), README, demo (3/3), report outline. No new experiments; no result data changed.
- **2026-12-28, session 19 (cont., RQ3a done):** resumed run, redo of D1 1, 5 and 10, awake storage check finished
  (07:12 UTC); standby check over every point (no new overlap); analysis + `RQ3A_ANALYSIS.md`; ADR-019 storage check resolved
  (not slower). Nothing running.
- **2026-12-28, session 19 (cont., RQ3a interruption):** WSL restart killed the full run at D1 t=10 of run 1; git repaired
  (empty objects of an unpushed autosave), partial raw data committed (`acba809`), interrupted point marked invalid, runner gets
  point-level resume, per-point status lines, hourly autosave; resumed.
- **2026-12-27, session 19 (cont., RQ3a amendment 2 and launch):** (b) cause found (per-child memory copies); storage check
  (full-image writes looked ≈ 2.5× slower since the D: move; unconfirmed, power log); ADR-019 amendment 2; `forkvm-bench rq3a` (b) shared snapshot + memory after
  the next step, KVM test ×3 (123/140/146 s); `rq3a_report` shows both readings; `rq3a_run.sh` dry-run against a local bare remote
  (autosave, end record, push OK); pilot 2 passed; full run launched. Cargo 55 passed / 1 ignored. Python 91 passed / 14 skipped in
  3 of 4 runs; 1 run had 1 failure that did not recur and was not captured (unidentified flake, to look at).
- **2026-12-27, session 19 (cont., RQ3a amendment 1 and pilot):** ADR-019 amendment 1 (`0751210`); double export identical for
  D1, D3, D4, L1, L2 (`f4369a1`); pilot passed every launch condition except the time estimate (18.9 h > 9 h) → stopped before the
  full run. New `agent.rq3a_report` (pilot report) and `scripts/rq3a_run.sh` (not run). Orchestrator and Ollama not running.
- **2026-12-27, session 19 (cont., follow-up analysis and RQ3a start):** ADR-018 follow-up 90/90 analysed with the frozen script
  (RQ3_ANALYSIS §7, `80d5bb2`); ADR-019 merged and accepted (`95fb562`); RQ3a replayer + `forkvm-bench rq3a` built and tested
  (`fb8b9a4`; Python 85 passed / 5 skipped, cargo 55 passed / 1 ignored, rq3a KVM test ×3); trace verification: D2 and D3 do not
  reproduce (cut replies, R5) → stopped before the pilot. Ollama and the orchestrator stopped.
- **2026-12-27, session 19 (cont., TS diagnosis):** cause of TS's 7–27 % budget use found and written up (RQ3_ANALYSIS §6);
  ADR-018 draft; `ts.persist` in `SearchV2` + `tree_search --persist` (IR-N untouched); 6 new test functions (11 cases), agent+scripts
  78 passed / 5 skipped ×3, workspace 50 passed / 1 ignored. Dev validation on microVMs (data fs mounted by Aadil): 3/3 solved,
  stop `solved`; mock unsolved search stops on `budget`. Orchestrator and Ollama started for the dev runs and stopped after.
- **2026-12-27, session 19 (RQ3 analysis only):** HANDOFF state fixed; analysis plan committed before any result (`3bc0fa4`);
  `analyze.py` (unchanged) + new `agent/rq3_report.py` (integrity, per-task, costs, exploratory E1–E4; 6 tests ×3) + `plot.py rq3`
  (2 figures; 1 test ×3); report `results/wsl2-nested/RQ3_ANALYSIS.md`. No runs; tasks, harness, raw results untouched. Data fs not
  mounted (no VM needed). Workspace 50 passed / 1 ignored; agent + scripts tests 67 passed / 5 skipped. Ruff: `python/` and `scripts/`
  check clean; two older files fail format/lint and were left alone this session (`python/agent/tests/test_harness.py` format,
  `tasks-dev/dev-sc-view-delslice/hidden/test_hidden.py` E501). ruff is not in `.venv`; used `uvx ruff` (0.17.8).
- **2026-12-21, session 18:** round 5 (v2.1) finished, provisional (crash classification flips 200k); cause of the lost runs found (OOM-killed pytest takes the agent unit down); ADR-017 (8k context, not applied yet); ADR-015 amendment 3 → harness v2.2 (cgroup caps, crash = failed attempt), tests 3×, dev 3/3, tagged; v2.2 round 5 started and paused at 4/80 cells for a restart; `scripts/resume_round5.sh`. Later: round 5 (v2.2) complete, memory guard, 8k context, IR-8 smoke, cache-token test passed, 50k kept, RQ3 (360 cells) launched 09:47 UTC; paused to 2026-12-28.
- **2026-12-20, session 17 (harness v2):** ADR-015 + amendment 1; dev set `tasks-dev/` (3 tasks, selfcheck ×3); `agent/harness.py` (IR + TS v2), `llm.chat(response_format=…)`, `harness` setting; 7 new tests ×3, smoke 1–3 OK. Iteration 1: IR-1 2/3 on the dev set, 919 prompt tok/req (v1: 2 778) → frozen, tag `harness-v2`. E-task SEARCH-copy defect recorded, not fixed. Eval tasks not run.
- **2026-12-20, session 17 (later):** ADR-014 (API model swap, S_max 60, two-seed recalibration). `.env.example` + `.env` ignored; backend: `configs/llm.toml` providers, 429 backoff with throttle excluded from T_max, concurrency cap, per-request served model, `agent.sh llm` probe (7 new tests). Pinned Groq `openai/gpt-oss-120b`; 1-task IR-1 smoke resolved; Gemini call OK on `gemini-3.5-flash`. Fit check: Groq free tier (100 RPD, 8k TPM) → STOP; recalibration not run.
- **2026-12-20, session 17:** ADR-013 round 4 run (IR-4, 10 tasks, seed 0): 200k 2/10, 400k 1/10, 0 failures, 0 OOM. Stop rule hit; RQ3 not started, `configs/rq3.toml` unchanged. Options for Aadil in "Next exact step".
- **2026-12-17, session 16 (later):** disk churn: `setup_storage.sh` mounts btrfs with `discard=async` (unverified, A15); free-space guard (10 GB on data fs and C:) before every RQ3 cell and calibration task.
- **2026-12-17, session 16 (end):** ADR-013 (RQ3 budget axis {B, 2B, 4B}, round-4 IR-4 keep rule, pilot-scale paired analysis); `scripts/llm_env.sh` + agent.sh LLM-env guard + `CALIB_BUDGET` in the runner; round3.md regenerated with the ct-ttl-expire IR-4 retry (1/10); "Next exact step" rewritten for a cold resume. Paused until 2026-12-20; nothing running.
- **2026-12-17, session 16 (after distro move to D:):** guard's host-drive default `/mnt/c` → `/mnt/d`; A15 verified (D1: discard returns freed space to the loop file in ≈5 min). IR-8 memory smoke on tl-tz-offset: 8 VMs live, min 7.25 GiB available, 0 OOM, resolved in 87 s. RQ3 still waits on Aadil's frozen-tasks decision.
- **2026-12-17, session 16:** fixed `test_tree_search_vm.py` (2 test bugs) → M8 acceptance on microVMs passes ×3; smoke stages 3–4 OK. Round-2 IR-4 finished (1/9 + OOM-killed llama-server on the 7 GiB host); WSL raised to 11 GB; tl-tz-offset rerun ✗. Round 3 easing (H-task reproducers, single-site ct-ttl-expire): IR-1 2/10, IR-4 1/10; tasks frozen; stopped before the IR-8 smoke per Aadil's rule.
- **2026-12-13, session 15:** HANDOFF "Current state"/"Next exact step" were still at session 13; brought in line with git (M7 steps 1–5 + calibration rounds 1–2 committed in session 14). M7 rest: `calib run` (resumable calibration round, failures logged, not run), `scripts/agent.sh`, `pytest.ini` (importlib mode). Then M8 (ADR-012, `tree_search.py`, fake orchestrator, acceptance tests), M9 tooling (`rq3.py`, `analyze.py`, `configs/rq3.toml`), smoke mode (mock LLM, toy backend, `smoke.sh`: stages 1–2 OK, 3–4 not run), M10 skeleton (README, RUNBOOK, `run_all_experiments.sh`). Data fs unmounted (sudo), so nothing VM-backed ran. Workspace 50 passed / 1 ignored; Python 26 passed / 9 skipped (KVM), every new test ×3.
- **2026-11-19, session 13 (short, docs only):** verified the Ollama endpoint (L1–L4); Aadil decided Part B items 8–10 → ADR-011 (§8 file routes, `--prewarm`, 429 + opt-in SDK retry; D3 wording amended), not implemented; wrote "M7 plan" (10 Tier A tasks, layout, calibration). Workspace 50 passed / 1 ignored. No code changed.
- **2026-11-19, session 12:** recorded the valid full runs (rq1-latency 20261118T055320Z, rq2-depth 20261119T181423Z, 0 error rows) and the two aborted ones; plots; headline RQ1/RQ2 tables; M6 ✅. Workspace 50 passed / 1 ignored. M7 not started.
- **2026-11-17, session 6:** M6 task 1: `examples/probe_m6.rs`; A12, A13, A14 confirmed (Z1–Z4). Task 2: `forkvm-bench ckpt-stall`, timing split, `plot.py` stats, baseline run. Task 3: ADR-004 order, I8, `m6_checkpoint` tests, two comparison runs; Z5. Task 4 stopped after the adoption checks (all passed), before flipping the default (WIP commit); task 5 drafted only.
- **2026-11-18, session 11:** rq2-depth ESRCH abort: not reproduced in 500 stress rounds + 1 440 levels; fixed both possible causes (quiet end after deliberate destroy via `expect_exit`, unexpected death still reported + diagnosed), stale-pid kill → pidfd, prefetch stops with its session; rq2-depth per-level `status=error`; startup guard for unmounted data dir.
- **2026-11-17, session 10:** overnight chain: rq1-memory/density ok; rq1-latency failed (HTTP 429, fixed: orchestrator live-env limit, per-cell status=error, fan-out 20 in the quick http series); rq2-depth failed (ESRCH on Uffd teardown, not fixed). Both aborted CSVs marked.
- **2026-11-17, session 9:** M6 tasks 7–10: rq1-latency/memory/density, rq2-depth (+ pager fault histogram), baselines (A11: Docker/CRIU not runnable here; full baselines run done), all, via=http, plot.py PNGs. Full RQ1/RQ2 runs left for overnight.
- **2026-11-17, session 8:** task 5b (ADR-010: synced top layers, background sync, discard-quarantined, data-dir lock, try_exists, index-first unlink); task 6 (snapshot mode, spawn options, fault traces). Stopped before task 7 (context).
- **2026-11-17, session 7:** task 3 review items folded in (A12 Full case Z6, stronger `m6_checkpoint` test); task 4 finished (FIEMAP default, ADR-009); task 5 (ADR-007 recovery, quarantine, `synced.json`, crash-point tests).
- **2026-11-17, session 5 (design only):** M6 design. ADR-004…008 and matching ARCHITECTURE edits (checkpoint order, I7, I8, crash consistency, trace ownership, benchmark path and method); M6 plan with acceptance per task; Part B recommendations. Found B1–B5 by code reading. No source file changed; suite still 29 passed / 1 ignored.
- **2026-11-16/17, session 4:** M5 complete (`forkvm-orch`, `recover_nodes`, `python/forkvm_sdk`, 5 SDK acceptance tests); flattener wired to the policy; no design decision changed.
- **2026-11-16, session 3 (cont.):** experiments A3/A4/A9 (`examples/probe_m4.rs`); M4 complete except optional compaction (Diff checkpoint, Uffd spawn, flattener, `Session::abort`, `tests/m4_deep.rs`); found the extent-scan cost (Y4) and the Uffd dirty-set over-approximation (Y2).
- **2026-11-16, session 3 (cont.):** M3 complete (`tests/m3_fork.rs`); found the udev ACL race (X9).
- **2026-11-16, session 3:** experiments A1/A2/A6/A8/A10 (`examples/probe_m2.rs`); M2 complete (`Env::checkpoint`, `Node::spawn`, `Node::drop_node`, `tests/m2_snapshot.rs`).
- **2026-11-16, session 2:** confirmed sandbox test results on WSL2; fixed new clippy lint; M0 (scripts, btrfs storage, `base` image) and M1 (guest agent, Firecracker API client, agent client, `Env::create/request/destroy`, `m1_boot` test) complete.
- **2026-11-16, session 1:** verified Firecracker v1.18.0 facts from the repo; wrote Phase 1 documents; implemented and tested `forkvm-pager` and `forkvm-proto`; wrote `forkvm-vmm` skeleton and `check_env.sh`.
