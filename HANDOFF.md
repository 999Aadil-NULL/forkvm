# HANDOFF — living state of the project

Update this file at the end of every session and after every milestone.

## Current state (2026-11-16, end of session 2: M0 + M1 done)

**M0 and M1 are complete on the target machine** (Windows 11, WSL2 Ubuntu 24.04, kernel 6.18.58.1-microsoft-standard-WSL2, 24 vCPUs, 7 GiB RAM, Rust 1.100.0).

Done this session:
- **M0.** `get_firecracker.sh`, `setup_storage.sh`, `build_image.sh`, plus `update_agent.sh` (swaps the agent inside an image with debugfs, no sudo). `check_env.sh` → ALL CHECKS PASSED (only WARN: 7 GiB WSL memory). `cp --reflink=always` of the 2 GiB `base` rootfs: 2 ms (3 runs). `$FORKVM_DATA` is btrfs on a 40 GiB loop file (`~/forkvm-data.img`), 4096-byte blocks. Image `base` = CI prefix `firecracker-ci/20261111-778a26c0594c-0/`, kernel `vmlinux-6.1.188`, `ubuntu-24.04.squashfs`, + python3 3.12.3, pytest 7.4.4, pip 24.0, git 2.43.0 (see `images/base/manifest.json`).
- **M1.** `crates/forkvm-agent` (static musl, vsock 5252, exec via poll over stdout/stderr/pidfd with process-group kill, read/write file, PostFork); `forkvm-vmm`: `fc_api.rs` (hand-rolled HTTP/1.1 over UDS, no dependency), `agent_client.rs`, `env.rs` (`Env::create`, `request` + helpers `ping/exec/read_file/write_file/post_fork`, `destroy`, `Drop` kills the process as a safety net), `util.rs` (FICLONE reflink, ids). `examples/vm_exec.rs` boots an image and runs one command (handy for debugging).
- `FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm --test m1_boot` passed 5/5 consecutive runs on `base`: boot→first Ping 1.68–1.84 s, `sleep 60` with 500 ms timeout returned in 0.52–0.55 s (SIGKILL, `timed_out`), 1 MiB round-trip exact, no leftover process or env dir.
- `cargo test --workspace` → 22 passed, 0 failed, 1 ignored (`compaction_preserves_resolution`). `FORKVM_REQUIRE_UFFD=1` and `FORKVM_TEST_DIR=~/forkvm-data` (btrfs) pager runs both green. clippy `-D warnings` and `fmt --check` clean.

Discrepancy found at session start and fixed: HANDOFF said clippy was clean, but Rust 1.100 added `clippy::chunks_exact_to_as_chunks`, which flagged `forkvm-pager/src/bitmap.rs`; rewritten with `as_chunks::<8>()` (same behaviour, tests unchanged and green). Test counts otherwise matched (16 passed, 1 ignored).

Not done: M2–M10. `Env::checkpoint`, `Env::fork`, `Node::spawn`, `Node::drop_node` are still `todo!()`.

## Next exact step

1. After any `wsl --shutdown`: `bash scripts/setup_storage.sh` (re-mounts; needs sudo). Device ACLs are restored automatically by the udev rule (see gotchas).
2. **M2** `[CORE]`: implement `Env::checkpoint` (Full) and `Node::spawn` (File backend) exactly per ARCHITECTURE §3.2–3.3; write `crates/forkvm-vmm/tests/m2_snapshot.rs`; work through "To verify by experiment" A1, A2, A6, A8, A10 and move results to "Verified facts". `Env::spawn_process` (crate-private) already does steps 1+3 of §3.3 (reflink + start Firecracker with cwd = env dir); `FcApi::snapshot_create` / `snapshot_load` exist with the §3.2/§3.3 bodies.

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
| A5 | The CI 6.1 guest kernel has `CONFIG_VMGENID` (**yes, W7**) and reseeds on restore (open). | M3 identity | `dmesg \| grep -i vmgenid`; urandom differs across clones before `PostFork` |
| A6 | `clock_realtime: true` works on the WSL2 host kernel. | M2 clock test | check guest `date` before `PostFork` |
| A7 | ~~The WSL2 kernel supports btrfs loop mounts.~~ **Resolved: yes (W5).** | M0 | — |
| A8 | The agent's vsock listener accepts a host connection within a few ms of resume. | fork latency | measure in M2 |
| A9 | With the Uffd backend, snapshot load does not touch most guest memory (faults during load are few). | fork latency | pager stats right after load |
| A10 | File-backed restore maps the memory file `MAP_PRIVATE` so clones share clean pages (seen in source `vstate/memory.rs`, not measured). | M3 PSS test | `smaps_rollup` of two clones |
| A11 | CRIU works under WSL2 for the Docker baseline. | M6 | try; report "not runnable" with the error if not |

## Known gaps and gotchas

- **Permissions:** a plain `setfacl` on `/dev/kvm` lasts only until the first VM exits (W4). Use the udev rule in `scripts/README.md`. The kvm-group membership added by `usermod` takes effect only in a fresh login (`wsl --shutdown`); this session ran without it.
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

- **2026-11-16, session 2:** confirmed sandbox test results on WSL2; fixed new clippy lint; M0 (scripts, btrfs storage, `base` image) and M1 (guest agent, Firecracker API client, agent client, `Env::create/request/destroy`, `m1_boot` test) complete.
- **2026-11-16, session 1:** verified Firecracker v1.18.0 facts from the repo; wrote Phase 1 documents; implemented and tested `forkvm-pager` and `forkvm-proto`; wrote `forkvm-vmm` skeleton and `check_env.sh`.
