# HANDOFF — living state of the project

Update this file at the end of every session and after every milestone.

## Current state (2026-11-16, session 3: M0–M3 done; M4 in progress)

Target machine: Windows 11, WSL2 Ubuntu 24.04, kernel 6.18.58.1-microsoft-standard-WSL2, 24 vCPUs, 7 GiB RAM, Rust 1.100.0. `$FORKVM_DATA` = btrfs loop fs. Image `base` (CI kernel 6.1.188, see `images/base/manifest.json`).

- **M0, M1** ✅ (session 2).
- **M2** ✅ `tests/m2_snapshot.rs` passed 4/4 runs: Full checkpoint of a cold-booted 512 MiB env, File-backed spawn; marker / counter loop / 64 MiB Python heap sha256 identical in the child; child clock skew −0.04 s after PostFork; child opened only its own `envs/<child>/rootfs.ext4`; parent keeps running; destroy + `drop_node` reclaim layer files and node dir. Observed once (not benchmark numbers, no `results/` run): checkpoint ≈ 0.59 s of which snapshot write 0.52 s (Full, 512 MiB), spawn ≈ 95 ms.
- **M3** ✅ `tests/m3_fork.rs` passed 3/3 runs with parallel spawns (plus 1 serial run): fork n = 8 from a 512 MiB guest; all children answer Ping; disk and tmpfs writes isolated; env ids and `/dev/urandom` unique, `boot_id` shared (documented); children PSS sum 187–273 MiB against a 2048 MiB limit; exclusive disk per child ≈ 0.8 MiB against a 16 MiB limit. Fork wall time in those runs ranged 0.86–2.4 s, dominated by the Full snapshot write (≈ 0.5 s) and noisy first replies; these are test printouts, not benchmark results.
- **KVM tests must run under the kvm group**: `sg kvm -c "FORKVM_KVM_TESTS=1 cargo test -p forkvm-vmm --test <name> -- --nocapture"` (or from a fresh login after `wsl --shutdown`). See gotchas.
- Code state: `Env::checkpoint` (Full **and** Diff paths written), `Node::spawn` (File **and** Uffd paths written), `Env::fork`, `Node::drop_node`, pin accounting in `Env::destroy` are all implemented in `crates/forkvm-vmm/src/{env.rs,node.rs}`. **Only the Full/File path and depth-1 `fork` have been exercised**; the Diff/Uffd path is untested until M4.
- `cargo test --workspace` → 24 passed, 0 failed, 1 ignored. clippy/fmt clean.

## Next exact step

1. After any `wsl --shutdown`: `bash scripts/setup_storage.sh` (sudo).
2. **M4**: first experiments A3, A4, A9; then `tests/m4_deep.rs`; flattener (`Chain::materialize` → new base layer for the node, D5); pager-failure test.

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

Observed by running code in the sandbox (kernel 6.18, ext4):

| # | Fact |
|---|---|
| V1 | `UFFDIO_COPY` with multi-page read-ahead, `EEXIST` tolerance, `UFFDIO_ZEROPAGE`, and `UFFD_EVENT_REMOVE` after `MADV_DONTNEED` behave as the pager assumes. |
| V2 | A uffd passed over a Unix socket with SCM_RIGHTS can be served by the receiver (same-process test; cross-process is what Firecracker does and is untested). |
| V3 | On ext4, `SEEK_DATA/SEEK_HOLE` on a file written with `pwrite` at page offsets reports exactly the written pages, including pages whose content is all zeros. |

## To verify by experiment (M2/M4) — do not assume

A1, A2, A5, A8, A10 confirmed and A6 refuted in session 3 (see X1–X8); A7 resolved in session 2 (W5).

| # | Assumption | Where it matters | How to check |
|---|---|---|---|
| A3 | A `Diff` snapshot of a **Uffd-restored** VM with `track_dirty_pages: true` contains only guest-written pages, not pages the pager installed. | M4 fork cost | compare `present_pages` of the ingested layer with a known write pattern |
| A4 | On the btrfs (or XFS) data filesystem, Firecracker's diff file has page-aligned extents and no spurious data (I1/I2). | M4 correctness | the rebase-oracle acceptance test |
| A9 | With the Uffd backend, snapshot load does not touch most guest memory (faults during load are few). | fork latency | pager stats right after load |
| A11 | CRIU works under WSL2 for the Docker baseline. | M6 | try; report "not runnable" with the error if not |

## Known gaps and gotchas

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

- **2026-11-16, session 3 (cont.):** M3 complete (`tests/m3_fork.rs`); found the udev ACL race (X9).
- **2026-11-16, session 3:** experiments A1/A2/A6/A8/A10 (`examples/probe_m2.rs`); M2 complete (`Env::checkpoint`, `Node::spawn`, `Node::drop_node`, `tests/m2_snapshot.rs`).
- **2026-11-16, session 2:** confirmed sandbox test results on WSL2; fixed new clippy lint; M0 (scripts, btrfs storage, `base` image) and M1 (guest agent, Firecracker API client, agent client, `Env::create/request/destroy`, `m1_boot` test) complete.
- **2026-11-16, session 1:** verified Firecracker v1.18.0 facts from the repo; wrote Phase 1 documents; implemented and tested `forkvm-pager` and `forkvm-proto`; wrote `forkvm-vmm` skeleton and `check_env.sh`.
