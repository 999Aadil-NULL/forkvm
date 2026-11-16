# HANDOFF — living state of the project

Update this file at the end of every session and after every milestone.

## Current state (2026-11-16, end of session 1)

**Nothing has run on the target machine yet.** Everything below was built and tested in a cloud Linux sandbox (x86_64, kernel 6.18, ext4, Rust 1.97, no KVM). First job on WSL2 is to confirm the same test results there.

Done:
- Phase 1 documents: `SPEC.md`, `ARCHITECTURE.md`, `MILESTONES.md`, this file.
- `scripts/check_env.sh` (syntax-checked and smoke-run; its KVM/Firecracker/storage branches have only been seen failing, never passing).
- `crates/forkvm-pager` — the M4 core, **complete as a library and tested without Firecracker**:
  - layer format `FVL1`, zero-copy sparse ingest (D6) with invariants I1–I3, open with checksum;
  - `Chain` (walk resolver, `materialize`, `open` by parent links), `OwnerTable` (O(1) resolver, incremental `child`);
  - `LayerStore` reference-counted GC with cascade (I5);
  - raw userfaultfd bindings; `Session` page server with read-ahead, `UFFD_EVENT_REMOVE` handling, fault trace, prefetch, kill-on-failure;
  - Firecracker UFFD handshake (`fc::recv_handshake`, `serve_firecracker`);
  - `forkvm-pagerd` CLI (`ingest-full`, `ingest-diff`, `info`, `materialize`, `serve`) for manual experiments.
- `crates/forkvm-proto` — agent wire protocol types, framing, base64, with tests.
- `crates/forkvm-vmm` — **skeleton only**: final types and signatures, exact Firecracker API sequences in doc comments, `todo!()` bodies.

Test status in the sandbox: `FORKVM_REQUIRE_UFFD=1 cargo test --workspace` → 16 passed, 0 failed, 1 ignored (`compaction_preserves_resolution`, which specifies the unimplemented stretch feature). `cargo clippy --workspace --all-targets -- -D warnings` clean. The uffd end-to-end test was run 6 times without a failure, and a seeded resolver bug made it fail as expected.

Not done: everything that needs Firecracker or KVM (M0 scripts, M1–M3, the Firecracker half of M4), M5–M10.

## Next exact step

1. On WSL2: follow `scripts/README.md`, then
   ```bash
   cd ~/forkvm && cargo test --workspace && FORKVM_REQUIRE_UFFD=1 cargo test -p forkvm-pager
   ```
   If `sparse_ingest_recovers_exactly_the_written_pages` or the uffd tests fail on WSL2, stop and record the failure here: the layer design depends on them.
2. M0: write `get_firecracker.sh`, `setup_storage.sh`, `build_image.sh`; get `check_env.sh` to all PASS.
3. Re-run the pager tests on the btrfs data filesystem: `FORKVM_TEST_DIR=~/forkvm-data cargo test -p forkvm-pager` (validates D6 on the filesystem that will hold real layers).
4. M1, then M2. During M2 work through "To verify by experiment" below and move each item to "Verified facts".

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

Observed by running code in the sandbox (kernel 6.18, ext4):

| # | Fact |
|---|---|
| V1 | `UFFDIO_COPY` with multi-page read-ahead, `EEXIST` tolerance, `UFFDIO_ZEROPAGE`, and `UFFD_EVENT_REMOVE` after `MADV_DONTNEED` behave as the pager assumes. |
| V2 | A uffd passed over a Unix socket with SCM_RIGHTS can be served by the receiver (same-process test; cross-process is what Firecracker does and is untested). |
| V3 | On ext4, `SEEK_DATA/SEEK_HOLE` on a file written with `pwrite` at page offsets reports exactly the written pages, including pages whose content is all zeros. |

## To verify by experiment (M2/M4) — do not assume

| # | Assumption | Where it matters | How to check |
|---|---|---|---|
| A1 | Firecracker stores drive/vsock paths as given, so relative paths + per-env cwd give each clone its own files (D2). | M2 | spawn a child; inspect `/proc/<pid>/fd` |
| A2 | `snapshot_path` / `mem_file_path` may be relative paths pointing outside cwd (`../../…`). | M2 | try it; fall back to absolute paths for these two only (they are not stored in the snapshot) |
| A3 | A `Diff` snapshot of a **Uffd-restored** VM with `track_dirty_pages: true` contains only guest-written pages, not pages the pager installed. | M4 fork cost | compare `present_pages` of the ingested layer with a known write pattern |
| A4 | On the btrfs (or XFS) data filesystem, Firecracker's diff file has page-aligned extents and no spurious data (I1/I2). | M4 correctness | the rebase-oracle acceptance test |
| A5 | The CI 6.1 guest kernel has `CONFIG_VMGENID` and reseeds on restore. | M3 identity | `dmesg \| grep -i vmgenid`; urandom differs across clones before `PostFork` |
| A6 | `clock_realtime: true` works on the WSL2 host kernel. | M2 clock test | check guest `date` before `PostFork` |
| A7 | The WSL2 kernel supports btrfs loop mounts (else use XFS reflink). | M0 | `setup_storage.sh` |
| A8 | The agent's vsock listener accepts a host connection within a few ms of resume. | fork latency | measure in M2 |
| A9 | With the Uffd backend, snapshot load does not touch most guest memory (faults during load are few). | fork latency | pager stats right after load |
| A10 | File-backed restore maps the memory file `MAP_PRIVATE` so clones share clean pages (seen in source `vstate/memory.rs`, not measured). | M3 PSS test | `smaps_rollup` of two clones |
| A11 | CRIU works under WSL2 for the Docker baseline. | M6 | try; report "not runnable" with the error if not |

## Known gaps and gotchas

- `LayerStore::compact_into_child` is `todo!()`; its ignored test defines the behaviour. After compaction, cached `OwnerTable`s of descendant nodes hold stale chain indices and must be rebuilt.
- The pager supports 4 KiB pages only; huge pages are rejected at handshake.
- A `Session` serves under one mutex. Fine for one vCPU-fault stream plus prefetch; if M6 shows contention with many vCPUs, shard by region (needs an ADR).
- `Stats::fault_ns` is wall time inside the pager only; it excludes the kernel's wake-up of the faulting vCPU.
- `forkvm-pagerd serve` handles one VM and builds its owner table from scratch; the orchestrator should pass the node's cached table instead.
- Tests create directories under the system temp dir; set `FORKVM_TEST_DIR` to test another filesystem. tmpfs is not suitable for the reflink checks in M0+.
- Nested virtualization makes userfaultfd round trips slow. Do not tune read-ahead on WSL2 numbers alone.
- Rust: the code uses `is_multiple_of`, `Option::is_none_or`, `io::Error::other` and C-string literals, so it needs a recent stable toolchain (`rust-toolchain.toml` selects stable).

## Session log

- **2026-11-16, session 1:** verified Firecracker v1.18.0 facts from the repo; wrote Phase 1 documents; implemented and tested `forkvm-pager` and `forkvm-proto`; wrote `forkvm-vmm` skeleton and `check_env.sh`.
