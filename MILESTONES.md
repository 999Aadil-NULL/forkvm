# ForkVM — Milestones

Rules:
- Work top to bottom unless `HANDOFF.md` says otherwise. A milestone is done only when every acceptance test passes and `HANDOFF.md` is updated.
- `[CORE]` = design-critical. The design is in `ARCHITECTURE.md`; implement it as written.
- `[LABOR]` = routine. No design decisions should be needed. If one seems needed, re-read ARCHITECTURE; if it is truly missing, pick the simplest option and record it in the ADR log.
- All commands run inside WSL2 from the repo root (`~/forkvm`) unless marked **PowerShell**.
- Tests that need KVM are gated behind `FORKVM_KVM_TESTS=1` so `cargo test` stays green on machines without it.

Status legend: ✅ done · 🟡 partly done · ⬜ not started

| # | Milestone | Owner | Status |
|---|---|---|---|
| M0 | Environment, storage, images | LABOR | ✅ |
| M1 | Boot a microVM, guest agent, exec over vsock | LABOR | ✅ |
| M2 | Snapshot → restore (depth 1, File backend) | CORE | ✅ |
| M3 | N-way fork with disk reflink and identity fix-ups | CORE | ✅ |
| M4 | Fork-of-fork: layer chain + uffd pager + GC | CORE | ✅ (optional task 5, compaction, not done) |
| M5 | Orchestrator daemon, HTTP API, Python SDK | LABOR | ✅ |
| M6 | Benchmark harness, baselines, plots (RQ1, RQ2) | LABOR | ✅ |
| M7 | Task suite + independent-rollout baseline | LABOR | 🟡 (planned; HANDOFF "M7 plan") |
| M8 | Tree-search agent | LABOR (algorithm fixed in ARCHITECTURE §9) | ⬜ |
| M9 | RQ3 experiments | LABOR | ⬜ |
| M10 | Write-up, README, demo | LABOR | ⬜ |

---

## M0 — Environment, storage, images `[LABOR]`

**Goal:** a WSL2 machine where `scripts/check_env.sh` prints all PASS.

**Files:** `scripts/check_env.sh` (exists), `scripts/setup_storage.sh`, `scripts/get_firecracker.sh`, `scripts/build_image.sh`, `scripts/README.md`.

**Tasks**
1. `scripts/get_firecracker.sh`: download the **v1.18.0** x86_64 release tarball from the Firecracker GitHub releases page, verify its sha256 file, install `firecracker` and `snapshot-editor` into `~/.local/bin`.
2. `scripts/setup_storage.sh`: create a sparse 40 GiB file `~/forkvm-data.img`, `mkfs.btrfs` it, loop-mount at `~/forkvm-data` (sudo), `chown` to the user. Idempotent. If `mkfs.btrfs`/mount fails because the kernel lacks btrfs, fall back to `mkfs.xfs -m reflink=1` and record that in HANDOFF.
3. `scripts/build_image.sh <name>`: follow `docs/getting-started.md` **at tag v1.18.0** to fetch the CI guest kernel (6.1) and Ubuntu squashfs from the `spec.ccfc.min` S3 bucket; unsquash; add python3, pip, pytest, git; install `forkvm-agent` (built with `--target x86_64-unknown-linux-musl`) at `/usr/local/bin/` with a systemd unit `forkvm-agent.service` (`After=basic.target`, `Restart=always`); build `rootfs.ext4` (2 GiB) with `mkfs.ext4 -d`; write to `$FORKVM_DATA/images/<name>/`.
4. Host permissions: add user to `kvm`; `sudo setfacl -m u:$USER:rw /dev/userfaultfd`; document in `scripts/README.md` including the **PowerShell** `.wslconfig` step.

**Acceptance**
- `bash scripts/check_env.sh` exits 0 with every line PASS.
- `time cp --reflink=always $FORKVM_DATA/images/base/rootfs.ext4 $FORKVM_DATA/probe.ext4` completes in < 100 ms for the 2 GiB image (then delete the probe).

## M1 — Boot, guest agent, exec `[LABOR]`

**Goal:** `create_env` + `exec` work end to end.

**Files:** `crates/forkvm-agent/` (new), `crates/forkvm-vmm/src/{fc_api.rs, env.rs}`, `crates/forkvm-vmm/src/agent_client.rs`.

**Tasks**
1. `forkvm-agent`: blocking std + `libc` (no async runtime; keep the static binary small). `socket(AF_VSOCK)`, bind `VMADDR_CID_ANY:5252`, accept loop, one thread per connection, protocol from `forkvm-proto`. `Exec` uses `std::process::Command` in a new process group, streams stdout/stderr as `Output` frames, enforces `timeout_ms` by killing the group. `PostFork` per ARCHITECTURE §6.
2. `fc_api.rs`: minimal HTTP/1.1 client over a Unix socket (hand-rolled or `hyper` + `hyperlocal`; pin the choice in Cargo.toml). Methods: `put_machine_config`, `put_boot_source`, `put_drive`, `put_vsock`, `instance_start`, `pause`, `resume`, `snapshot_create`, `snapshot_load`. Non-2xx → error carrying `fault_message`.
3. `env.rs`: implement `Env::create` per ARCHITECTURE §3.1 (cwd = env dir, relative paths, D2). Kernel args: `console=ttyS0 reboot=k panic=1 pci=off` (check the getting-started doc at the pinned tag for the current recommended set).
4. `agent_client.rs`: connect to `v.sock`, `CONNECT 5252\n`, expect `OK `, then frames. Retry policy from ARCHITECTURE §7.

**Commands**
```bash
cargo build --workspace
cargo build -p forkvm-agent --release --target x86_64-unknown-linux-musl
FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm --test m1_boot -- --nocapture
```

**Acceptance** (`crates/forkvm-vmm/tests/m1_boot.rs`)
- Boot to first successful `Ping` in < 10 s (nested).
- `exec(["sh","-c","echo hi; echo err >&2; exit 3"])` → stdout `hi\n`, stderr `err\n`, code 3.
- `exec(["sleep","60"], timeout_ms=500)` → `timed_out == true` within 3 s and no `sleep` process left in the guest.
- `WriteFile` then `ReadFile` round-trips 1 MiB of random bytes.
- Destroying the env leaves no firecracker process and no env dir.

## M2 — Snapshot → restore `[CORE]`

**Goal:** checkpoint a cold-booted env with a Full snapshot and spawn one env from it with the File backend. This also verifies the facts in `HANDOFF.md` → "To verify by experiment".

**Files:** `crates/forkvm-vmm/src/{node.rs, env.rs}`.

**Tasks:** implement `Env::checkpoint` (Full) and `Node::spawn` (File backend) exactly per ARCHITECTURE §3.2–3.3. Record each experiment result in HANDOFF "Verified facts".

**Acceptance** (`tests/m2_snapshot.rs`, KVM-gated)
- **State equivalence:** before checkpoint, in the parent: write `/root/marker` with random content; start `sh -c 'i=0; while true; do i=$((i+1)); echo $i > /dev/shm/counter; sleep 0.1; done' &`; load 64 MiB of random bytes into a Python process that stays alive and prints its sha256 on SIGUSR1 to a file. After spawn, in the child: marker content matches; the counter keeps increasing; the Python process answers with the same sha256.
- **Clock:** child wall clock within 1 s of host after `PostFork`.
- **Paths:** the child's Firecracker opened `envs/<child>/rootfs.ext4`, not the parent's (check `/proc/<pid>/fd`).
- Parent continues to work after the checkpoint (exec succeeds, counter still increasing).

## M3 — N-way fork `[CORE]`

**Goal:** `fork(env, n)` at depth 1 with correct isolation and sharing.

**Tasks:** `Env::fork(n)` = checkpoint + n × spawn (spawns in parallel, bounded by a semaphore); `PostFork`; destroy.

**Acceptance** (`tests/m3_fork.rs`)
- Fork n = 8 from a 512 MiB guest. Every child answers `Ping`.
- **Isolation:** each child writes its env id to `/root/who` and into a tmpfs file; no child sees another's value; the parent sees neither.
- **Identity:** `/run/forkvm/env_id` differs per child; 32 bytes from `/dev/urandom` differ pairwise; `cat /proc/sys/kernel/random/boot_id` is identical (expected: same kernel instance) — documents what is and is not fixed.
- **Memory sharing:** sum of children PSS after idle < 0.5 × (8 × guest memory).
- **Disk sharing:** `btrfs filesystem du` (or `st_blocks` deltas) shows each child's exclusive disk usage < 16 MiB after boot-idle.
- Print the latency breakdown from SPEC §4; no threshold yet (M6 measures).

## M4 — Fork-of-fork `[CORE]` (hardest)

**Goal:** fork a restored env again, to arbitrary depth, without merging memory files.

**Done already (standalone, no Firecracker needed):** `crates/forkvm-pager` — layer format, sparse ingest, chain walk + owner table, materialise, layer store GC, uffd session with read-ahead / REMOVE handling / fault trace / prefetch, Firecracker handshake parser. `cargo test -p forkvm-pager` covers these, including an end-to-end test that serves a real userfaultfd region from a 3-layer chain.

**Remaining tasks**
1. `Env::checkpoint` for a restored env: `Diff` snapshot → `Layer::ingest_sparse(mem, parent = env.chain_top)` → `LayerStore::insert`.
2. `Node::spawn` with the Uffd backend: build the `Chain` and `OwnerTable` for the node (cache the table on the node; child table = parent table + overlay), bind `envs/<id>/uffd.sock`, start `Session::serve_firecracker` on a thread, then issue `snapshot/load` with `mem_backend {Uffd, "uffd.sock"}`.
3. Wire `destroy`/`drop` to `LayerStore::unpin` and unlink reclaimed layer files.
4. Flattener (`Chain::materialize` exists): background task + policy from ARCHITECTURE §4.5.
5. Compaction: implement `LayerStore::compact_into_child` (skeleton + ignored test exist). Optional; do last.

**Acceptance** (`tests/m4_deep.rs`, KVM-gated)
- **Correctness oracle:** build a depth-4 chain by repeated checkpoint with distinct memory writes at each level. `Chain::materialize` of the top equals, byte for byte, the file produced by applying `snapshot-editor edit-memory rebase` of each diff in order onto a copy of the base. (This validates D6 / invariant I1 on the real filesystem.)
- **Deep state equivalence:** at each depth d = 1…8, set a Python dict entry `d → random` in a long-lived guest process and write `/root/level_d`; fork; continue in one child. At depth 8 every earlier level's value is present in memory and on disk.
- **Sibling isolation at depth:** two children of the depth-5 node diverge and neither sees the other's writes.
- **GC:** destroy all envs and drop all nodes except the base; `layers/` contains only the base layer files.
- **Pager failure:** killing the pager session kills its Firecracker process (no hung VM).
- **Unit suite:** `cargo test -p forkvm-pager` green, including with `FORKVM_REQUIRE_UFFD=1`.

## M5 — Orchestrator + SDK `[LABOR]`

**Files:** `crates/forkvm-orch/` (tokio + axum), `python/forkvm_sdk/` (requests-based, typed dataclasses).

**Tasks:** implement the API table in ARCHITECTURE §8. The orchestrator owns the `LayerStore`, env/node tables (persist `node.json`; on startup, kill stray firecracker processes and rebuild the node tree from disk), per-env mutex, live-env semaphore. Blocking VMM calls run in `spawn_blocking`.

**Commands**
```bash
cargo run -p forkvm-orch -- --data ~/forkvm-data --listen 127.0.0.1:7878
python -m venv .venv && . .venv/bin/activate && pip install -e python/forkvm_sdk pytest
FORKVM_KVM_TESTS=1 pytest python/forkvm_sdk/tests -q
```

**Acceptance:** SDK test creates an env, execs, forks 4, forks one child 4 again, checks isolation, destroys everything, and `/stats` reports 0 live envs and 1 layer. Concurrent `exec` + `fork` on the same env: the fork returns HTTP 409 while the exec runs. Orchestrator restart preserves nodes.

## M6 — Benchmarks `[LABOR]` ✅ (acceptance `all --quick` passed 3×; full runs `rq1-latency-20261118T055320Z`, `rq2-depth-20261119T181423Z`, headline numbers in HANDOFF)

**Ordered task list, gates and per-task acceptance: `HANDOFF.md` → "M6 plan" (session 5 design, ADR-004…008).** The text below is the original scope and final acceptance.

**Files:** `crates/forkvm-bench/`, `scripts/plot.py`, `scripts/baselines/{docker.sh, criu.sh}`.

**Tasks:** subcommands `rq1-latency`, `rq1-memory`, `rq1-density`, `rq2-depth`, `baselines`, each implementing the sweeps in SPEC §2 and metric definitions in SPEC §4, with `--reps` (default 30) and `--host-label`. `rq2-depth` runs all five schemes from SPEC §2 (S-full, S-rebase, S-walk, S-table, S-table+pf) by pinning backend policy. Dirty-set size is controlled by a guest helper that touches M MiB of fresh memory before each fork.

**Acceptance:** `cargo run -p forkvm-bench --release -- all --quick` finishes in < 20 min and writes non-empty CSVs for every subcommand; `python scripts/plot.py results/` produces one PNG per CSV; a run metadata JSON is written (Firecracker version, kernel, CPU, commit).

## M7 — Tasks + baseline agent `[LABOR]`

**Files:** `tasks/<task_id>/{task.json, issue.md, bug.patch, visible_tests.txt, hidden_tests.txt}`, `scripts/build_task_image.sh`, `python/agent/{llm.py, tools.py, rollout.py, grade.py}`.

**Tasks:** build the Tier A suite per SPEC §6 (start with 10 tasks, grow to 30). Each task env starts from a per-task node with the bug applied and hidden tests absent from the guest. `rollout.py` = linear ReAct loop with tools `bash`, `read_file`, `write_file`, `run_visible_tests`, `submit`; token accounting from the endpoint's `usage`. `grade.py` copies hidden tests into a fresh spawn of the candidate's node and runs them.

**Acceptance:** for every task, the reference fix passes hidden tests and the buggy state fails them (`python -m agent.grade --selfcheck`). IR-1 runs end to end on 3 tasks against a configured endpoint and writes `results/rq3/ir/*.jsonl` with per-step token counts.

## M8 — Tree search `[LABOR, algorithm fixed]`

**Files:** `python/agent/tree_search.py`, tests with a scripted fake LLM.

**Tasks:** implement ARCHITECTURE §9 exactly, including budget accounting, progressive widening, frontier pruning with `drop(node)`, hot path, and the shared selection rule.

**Acceptance:** with a deterministic fake LLM on a toy task where only one of three first actions can succeed, tree search finds the fix within the budget and IR-1 with the "wrong" seed does not; token accounting matches the fake LLM's counter exactly; after the run `/stats` shows only task base layers remain.

## M9 — RQ3 experiments `[LABOR]`

Run SPEC §5: methods IR-N (N ∈ {1, 4, 8}) and TS, ≥ 3 budgets, ≥ 3 seeds, all Tier A tasks. Output `results/rq3/summary.csv` + plot of resolved rate vs budget with bootstrap CIs.

**Acceptance:** `python -m agent.analyze results/rq3` reproduces the table from raw JSONL; every (task, method, budget, seed) cell is present or listed in `results/rq3/missing.txt` with a reason.

## M10 — Write-up `[LABOR]`

`paper/forkvm.md` (intro, design, evaluation RQ1–RQ3, limitations from SPEC §7, related work: Firecracker snapshots/REAP, Catalyzer, SnowFlock, Potemkin, CRIU, agent sandboxes, LATS/tree-search agents), `README.md` with quickstart + asciinema demo of an 8-way fork, and three résumé bullets with real measured numbers only.
