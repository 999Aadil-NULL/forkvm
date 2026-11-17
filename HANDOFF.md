# HANDOFF — living state of the project

Update this file at the end of every session and after every milestone.

## Current state (2026-11-17, end of session 4: M0–M5 done)

Target machine: Windows 11, WSL2 Ubuntu 24.04, kernel 6.18.58.1-microsoft-standard-WSL2, 24 vCPUs, 7 GiB RAM, Rust 1.100.0. `$FORKVM_DATA` = btrfs loop fs. Image `base` (CI kernel 6.1.188, see `images/base/manifest.json`).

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

## Open issues (deliberately not touched in M5)

- **Y4 extent-scan stall**: the `SEEK_DATA/SEEK_HOLE` scan dominates a Diff checkpoint's parent stall. Untouched. Remedies to evaluate in M6: `FIEMAP`, or resuming before ingest (the latter changes §3.2's order and needs an ADR).
- **Y2 Uffd diff over-approximation (A3)**: diffs of Uffd-restored VMs include read-touched pages. Untouched.
- **Compaction** (M4 task 5): `LayerStore::compact_into_child` is still `todo!()`.
- **No read/write-file route.** §8 has none, so the SDK has none; M7's `read_file`/`write_file` tools must go through `exec` or §8 must be extended (design question).
- **No fault-trace recording / prefetch in the orchestrator** (`Ctx::pager.record_trace` is off, `Node::fault_trace` is never set), so scheme S-table+pf cannot be driven through the HTTP API yet.
- **Backend pinning for RQ2**: the orchestrator always uses `Node::default_backend()`. M6's five schemes need to pin File/Uffd/Walk/Table; `forkvm-bench` can do that by calling `forkvm-vmm` directly rather than through HTTP.
- A dropped `Env` (not `destroy`ed) still leaks its layer pins; the orchestrator always destroys, including on SIGTERM. After SIGKILL the next startup's recovery cleans up.
- Recovered nodes lose `spawns` counts and timings (in-memory only), so the fanout policy restarts from zero after a restart.
- `usermod -aG kvm` is still not effective in the login session used here; KVM work needs `sg kvm -c`. The udev ACL race (X9) stands.

## Next exact step

1. After any `wsl --shutdown`: `bash scripts/setup_storage.sh` (sudo).
2. **M6** `[LABOR]` (after the M6 design session has decided the open questions above): `crates/forkvm-bench`, `scripts/plot.py`, `scripts/baselines/{docker.sh, criu.sh}` per MILESTONES M6, SPEC §2 and §4. Start with `rq1-latency` on top of `forkvm-vmm` directly (`Env::fork`, `Node::timings`, `Env::timings` already give the SPEC §4 breakdown), writing CSV to `results/<host-label>/`. Verify A11 (CRIU under WSL2) as part of `baselines`.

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

Observed by running code in the sandbox (kernel 6.18, ext4):

| # | Fact |
|---|---|
| V1 | `UFFDIO_COPY` with multi-page read-ahead, `EEXIST` tolerance, `UFFDIO_ZEROPAGE`, and `UFFD_EVENT_REMOVE` after `MADV_DONTNEED` behave as the pager assumes. |
| V2 | A uffd passed over a Unix socket with SCM_RIGHTS can be served by the receiver (same-process test; cross-process is what Firecracker does and is untested). |
| V3 | On ext4, `SEEK_DATA/SEEK_HOLE` on a file written with `pwrite` at page offsets reports exactly the written pages, including pages whose content is all zeros. |

## To verify by experiment (M2/M4) — do not assume

A1, A2, A4, A5, A8, A9, A10 confirmed, A6 refuted and A3 partly refuted in session 3 (see X1–X8, Y1–Y3); A7 resolved in session 2 (W5).

| # | Assumption | Where it matters | How to check |
|---|---|---|---|
| A11 | CRIU works under WSL2 for the Docker baseline. | M6 | try; report "not runnable" with the error if not |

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
- A checkpoint that fails after the pause still resumes the VM and removes the partial node/layer.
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

- **2026-11-16/17, session 4:** M5 complete (`forkvm-orch`, `recover_nodes`, `python/forkvm_sdk`, 5 SDK acceptance tests); flattener wired to the policy; no design decision changed.
- **2026-11-16, session 3 (cont.):** experiments A3/A4/A9 (`examples/probe_m4.rs`); M4 complete except optional compaction (Diff checkpoint, Uffd spawn, flattener, `Session::abort`, `tests/m4_deep.rs`); found the extent-scan cost (Y4) and the Uffd dirty-set over-approximation (Y2).
- **2026-11-16, session 3 (cont.):** M3 complete (`tests/m3_fork.rs`); found the udev ACL race (X9).
- **2026-11-16, session 3:** experiments A1/A2/A6/A8/A10 (`examples/probe_m2.rs`); M2 complete (`Env::checkpoint`, `Node::spawn`, `Node::drop_node`, `tests/m2_snapshot.rs`).
- **2026-11-16, session 2:** confirmed sandbox test results on WSL2; fixed new clippy lint; M0 (scripts, btrfs storage, `base` image) and M1 (guest agent, Firecracker API client, agent client, `Env::create/request/destroy`, `m1_boot` test) complete.
- **2026-11-16, session 1:** verified Firecracker v1.18.0 facts from the repo; wrote Phase 1 documents; implemented and tested `forkvm-pager` and `forkvm-proto`; wrote `forkvm-vmm` skeleton and `check_env.sh`.
