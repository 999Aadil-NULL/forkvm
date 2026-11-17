# HANDOFF — living state of the project

Update this file at the end of every session and after every milestone.

## Current state (2026-11-17, end of session 7: M0–M5 done, M6 tasks 1–5 done)

Target machine: Windows 11, WSL2 Ubuntu 24.04, kernel 6.18.58.1-microsoft-standard-WSL2, 24 vCPUs, 7 GiB RAM, Rust 1.100.0. `$FORKVM_DATA` = btrfs loop fs. Image `base` (CI kernel 6.1.188, see `images/base/manifest.json`).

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

**Explicitly out of scope for M6:** compaction; any trim or dedup of diff layers; fixing the cause of Y2; any change to §8 (no backend option, no VM size, no file routes, no prewarm route, no queueing); a trace or prefetch policy in the orchestrator; `exec` on a parent during ingest; pager session sharding; durability across host crashes beyond the quarantine guard; bare-metal runs; anything in M7+. Numbers reach README/paper only from `results/` produced by these harness runs.

## Decisions for Aadil (M7; recommendations only, no ADR written)

8. **File access: extend §8** with `GET` and `PUT /envs/{id}/files?path=…` on top of the agent's existing `ReadFile`/`WriteFile`, serialised by the env lock like exec, with a size cap. *Trade-off:* two more routes and an ADR for §8, against pushing model-written file content through shell quoting and argv limits and getting it back as lossy UTF-8, which is the fragile path for exactly the tool the agent uses most.
9. **Prewarming: not at image-build time.** Keep base nodes owned by the orchestrator and add an explicit prewarm at startup (`--prewarm base,…`), so the first `POST /envs` no longer pays the cold boot. *Trade-off:* a snapshot is tied to the VM size, the Firecracker version and the host CPU, and `build_image.sh` would have to write into `nodes/` and `layers/`, which the orchestrator owns and cleans. The cost is that an image is still not self-contained, and D3's "at build time" wording needs a one-line ADR whichever way you decide.
10. **Capacity: keep HTTP 429**, and give the SDK an opt-in bounded retry. *Trade-off:* a server-side queue is friendlier to a naive client but can deadlock tree search at the limit (parents hold slots while waiting for their children's slots) and hides the limit from the scheduler that should be sizing its batches. With 429 the client must keep its parallelism under `max_live_envs`, and a `fork(n)` that does not fit fails whole.

## Other open issues

- A dropped `Env` (not `destroy`ed) still leaks its layer pins; the orchestrator always destroys, including on SIGTERM. After SIGKILL the next startup's recovery cleans up.
- Recovered nodes lose `spawns` counts and timings (in-memory only), so the fanout policy restarts from zero after a restart.
- `usermod -aG kvm` is still not effective in the login session used here; KVM work needs `sg kvm -c`. The udev ACL race (X9) stands.
- Tree search (§9) destroys each parent right after its checkpoint, so for RQ3 the quantity that matters is checkpoint latency, which ADR-004 does not shorten. Only task 4 can, and only if FIEMAP passes its rule. If it does not and A14 points at writeback, the remaining ideas (none evaluated) are a design question for a later session.

## Next exact step

1. After any `wsl --shutdown`: `bash scripts/setup_storage.sh` (sudo). Stop any orchestrator with Ctrl+C first (scripts/README.md).
2. **Aadil: rerun `rq1-latency`** (command under "Overnight runs").
3. **Fix the `rq2-depth` abort** (see "Overnight chain of 2026-11-17" under task 10b), then rerun `rq2-depth`.
4. With valid rq1-latency, rq1-memory, rq1-density and rq2-depth CSVs: `python3 scripts/plot.py results/wsl2-nested`, put the headline numbers (with file names) into HANDOFF, mark M6 ✅ in MILESTONES.md. Then M7.

## Overnight runs

Nothing else running (no orchestrator, tests or builds).

**Rerun only rq1-latency** (≈ 1.5–2.5 h; 30 + 3 repetitions; includes the via=http series):
```bash
cd ~/forkvm && cargo build --release -p forkvm-bench -p forkvm-orch && nohup sg kvm -c "target/release/forkvm-bench rq1-latency --host-label wsl2-nested" > ~/forkvm-rq1-latency.log 2>&1 &
```
Done when `~/forkvm-rq1-latency.log` ends with `rq1-latency: repetition 33/33 (… s)`; any `cell … failed` lines in it are recorded as `status=error` rows in the CSV.

`rq2-depth` is **not** ready to rerun (abort fix pending, see Next exact step). `rq1-memory` and `rq1-density` results of 2026-11-17 are valid; `baselines` and the ckpt-stall runs need no rerun.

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
| Z5 | (task 3, `examples/probe_m6_zero.rs`) A guest Python loop that stamps pages with `struct.pack_into` and is SIGSTOPped at random shows a 0 stamp in ≈ 1 of 15–25 stops, always at exactly the page being stamped, in a cold-booted VM as well as File/Uffd restored ones, with and without checkpoints; the pager reported no zero pages and no REMOVE events, and the writer's own verification never saw a wrong page. Cause: CPython zero-fills the target of `pack_into` before writing it. Guest-side artefact, not a memory fault. |

Observed by running code in the sandbox (kernel 6.18, ext4):

| # | Fact |
|---|---|
| V1 | `UFFDIO_COPY` with multi-page read-ahead, `EEXIST` tolerance, `UFFDIO_ZEROPAGE`, and `UFFD_EVENT_REMOVE` after `MADV_DONTNEED` behave as the pager assumes. |
| V2 | A uffd passed over a Unix socket with SCM_RIGHTS can be served by the receiver (same-process test; cross-process is what Firecracker does and is untested). |
| V3 | On ext4, `SEEK_DATA/SEEK_HOLE` on a file written with `pwrite` at page offsets reports exactly the written pages, including pages whose content is all zeros. |

## To verify by experiment (M2/M4) — do not assume

A1, A2, A4, A5, A8, A9, A10 confirmed, A6 refuted and A3 partly refuted in session 3 (see X1–X8, Y1–Y3); A7 resolved in session 2 (W5); A12, A13 confirmed and A14 confirmed in M6 task 1 (Z1–Z4).

| # | Assumption | Where it matters | How to check |
|---|---|---|---|
| A11 | CRIU works under WSL2 for the Docker baseline. | M6 task 9 | try; report "not runnable" with the error if not |

## Known gaps and gotchas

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

## Session log

- **2026-11-17, session 6:** M6 task 1: `examples/probe_m6.rs`; A12, A13, A14 confirmed (Z1–Z4). Task 2: `forkvm-bench ckpt-stall`, timing split, `plot.py` stats, baseline run. Task 3: ADR-004 order, I8, `m6_checkpoint` tests, two comparison runs; Z5. Task 4 stopped after the adoption checks (all passed), before flipping the default (WIP commit); task 5 drafted only.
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
