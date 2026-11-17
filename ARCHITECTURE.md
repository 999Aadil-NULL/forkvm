# ForkVM — Architecture

Design decisions are numbered **D1…** and are binding. To change one, add an entry under **ADR log** at the bottom saying what changed and why; never silently diverge.

Pinned versions: see §12.

## 1. Components

```
                        Python                       Rust
 ┌──────────────────────────────┐   HTTP    ┌─────────────────────────────────────┐
 │ agent layer (python/agent)   │──────────▶│ forkvm-orch   (daemon, axum)        │
 │  tree search / IR baseline   │           │  env table, node tree, policies     │
 │  forkvm_sdk (HTTP client)    │           └───────┬──────────────┬──────────────┘
 └──────────────────────────────┘                   │              │
                                         ┌──────────▼───┐   ┌──────▼─────────────┐
                                         │ forkvm-vmm   │   │ forkvm-pager (lib) │
                                         │ spawn FC,    │   │ layers, chains, GC │
                                         │ API client,  │   │ uffd page server   │
                                         │ snapshot/load│   └──────▲─────────────┘
                                         └──────┬───────┘          │ uffd fd + mappings
                                                │ API socket       │ (UDS, SCM_RIGHTS)
                                         ┌──────▼──────────────────┴─────┐
                                         │ firecracker (one per env)     │
                                         │  guest: Linux + forkvm-agent  │◀── vsock (v.sock UDS)
                                         └───────────────────────────────┘
```

| Crate / dir | Role | Milestone |
|---|---|---|
| `crates/forkvm-pager` | Layer format, chain resolution, owner table, GC store, userfaultfd server, Firecracker UFFD handshake, `forkvm-pagerd` test binary | M4 (done) |
| `crates/forkvm-proto` | Guest-agent wire protocol types + framing | M1 (done) |
| `crates/forkvm-vmm` | Firecracker process + API client, snapshot, restore, fork, flattener | M1–M4 (done) |
| `crates/forkvm-agent` | Static guest binary serving the protocol over vsock | M1 (done) |
| `crates/forkvm-orch` | Daemon + HTTP API | M5 (done) |
| `crates/forkvm-bench` | RQ1/RQ2 harness | M6 |
| `python/forkvm_sdk`, `python/agent` | SDK (done), IR baseline, tree search | M5, M7, M8 |
| `scripts/` | env check, storage setup, image build | M0 |
| `tasks/` | task suite definitions | M7 |

## 2. Core data model

**D1 — Nodes are snapshots; VMs are ephemeral workers.**

- A **Node** is an immutable machine state: `{ vmstate file, memory chain (top layer id), disk image }`. Nodes form the fork tree.
- An **Env** is a live Firecracker process started from a node. It has a private dirty set (memory pages dirtied since restore, disk blocks written since reflink).
- `fork(env, n)` = *checkpoint* the env into a new node, then *spawn* n new envs from that node. The parent env keeps running; its future dirty pages are relative to the new node.
- An env can be destroyed while its node lives on. A search frontier is therefore a set of nodes on disk, not a set of paused VMs holding RAM.

Rejected: "paused VMs as tree nodes" (RAM cost per frontier node, bounded by host memory, and fork still needs a snapshot anyway).

On-disk layout (`$FORKVM_DATA`, default `~/forkvm-data`, a reflink-capable filesystem, see D6):

```
$FORKVM_DATA/
  images/<image>/{vmlinux, rootfs.ext4}
  layers/<layer_id>.fvl          # layer index (header + bitmap)
  layers/<layer_id>.mem          # layer data (Firecracker memory file, as written)
  nodes/<node_id>/{vmstate, rootfs.ext4, node.json}
  envs/<env_id>/                 # cwd of that env's firecracker process
        api.sock  v.sock  uffd.sock  rootfs.ext4  fc.log
```

**D2 — Every Firecracker process runs with `cwd = envs/<env_id>/` and every path given to Firecracker is relative** (`rootfs.ext4`, `v.sock`, …). A snapshot records host resource paths, and the pinned release requires them "at the same relative paths" on restore. Relative paths + per-env cwd make every clone find its own disk and vsock socket with no override API. (`vsock_override` and `network_overrides` exist in v1.18.0 and may be used; `drive_overrides` does not exist in v1.18.0.)

## 3. Lifecycle

### 3.1 create_env(image)
1. `mkdir envs/<id>`; reflink `images/<image>/rootfs.ext4` → `envs/<id>/rootfs.ext4`.
2. Spawn `firecracker --api-sock api.sock` with cwd = env dir.
3. Configure: `PUT /machine-config {vcpu_count, mem_size_mib, track_dirty_pages: true}`, `/boot-source`, `/drives/rootfs`, `/vsock {guest_cid: 3, uds_path: "v.sock"}`, then `PUT /actions InstanceStart`.
4. Wait for agent `Ping`.

A cold-booted env has no node yet. **D3 — the first fork of a cold-booted env takes a `Full` snapshot** and creates the tree's *base layer*. Images get a pre-warmed base node at build time so that `create_env` is normally "spawn from the image's base node" and cold boot happens once per image.

### 3.2 checkpoint(env) → node
Precondition: no `Exec` in flight on this env (**D4**: creating a snapshot resets the vsock device and kills open connections, for the parent too; the orchestrator serialises exec and fork per env and rejects a fork while an exec is running).

1. `PATCH /vm {"state":"Paused"}`.
2. `PUT /snapshot/create {snapshot_type: "Diff" (or "Full" for D3), snapshot_path: "../../nodes/<nid>/vmstate", mem_file_path: "../../layers/<lid>.mem", sync_snapshot_files: false}`.
   Firecracker drains and fsyncs the block device file during this call, so the disk image is consistent with the memory image.
3. Reflink `envs/<id>/rootfs.ext4` → `nodes/<nid>/rootfs.ext4` (while still paused).
4. Ingest the memory file as a layer whose parent is the env's current top layer (§4.2). Zero data copy.
5. `PATCH /vm {"state":"Resumed"}`. The env's chain top becomes the new layer (its dirty log was reset by the snapshot, so its later diffs are relative to this node).
6. Send the agent `PostFork` (clock + entropy), since its connections were reset.

### 3.3 spawn(node) → env
1. `mkdir envs/<id>`; reflink `nodes/<nid>/rootfs.ext4` → `envs/<id>/rootfs.ext4`.
2. Choose the memory backend (**D5**, §4.5):
   - node has a flat full memory file → `mem_backend {backend_type:"File", backend_path}`.
   - otherwise → register a pager session for the node's chain on `envs/<id>/uffd.sock` and use `mem_backend {backend_type:"Uffd", backend_path:"uffd.sock"}`.
3. Spawn `firecracker`, then `PUT /snapshot/load {snapshot_path, mem_backend, track_dirty_pages: true, clock_realtime: true, resume_vm: true}`.
4. Connect to the agent (retry loop), send `PostFork`, wait for the reply.

### 3.4 destroy(env) / drop(node)
Kill the Firecracker process, stop its pager session, remove the env dir, unpin its chain top in the layer store. Dropping a node unpins its layer; the layer store reclaims layers that are unpinned and childless, cascading towards the base (§4.4).

## 4. Memory fork (the hard part)

### 4.1 Facts this design rests on (verified against Firecracker v1.18.0 docs/source; re-verify by experiment in M2/M4)

- A snapshot memory file is laid out by guest-physical offset. A `Diff` memory file is the same layout, **sparse**: only dirty pages are written, the rest are holes.
- With `track_dirty_pages: true` the diff contains exactly the pages written since boot / restore / the previous snapshot (KVM dirty log + Firecracker's own bitmap). Without it, `mincore` is used and read-touched pages are included too. The flag is not saved in the snapshot and must be passed on every load.
- A diff of a restored VM is not resumable by itself; Firecracker expects users to merge it into the base. ForkVM does not merge; the pager serves pages through the chain instead.
- With the `Uffd` backend Firecracker maps guest memory anonymously, registers it with userfaultfd, connects to the UDS at `backend_path`, and sends one message: a JSON array of `{base_host_virt_addr, size, offset, page_size, page_size_kib}` plus the uffd file descriptor via `SCM_RIGHTS`. Nothing else is ever sent on that socket.
- If the handler dies, the VM hangs on the next fault. The handler can find Firecracker's pid with `SO_PEERCRED`.
- Balloon inflation sends `UFFD_EVENT_REMOVE`; later faults in a removed range must be served as zero pages. ForkVM does not configure a balloon, but the pager implements this anyway.

### 4.2 Layer format (`FVL1`)

A layer is two files:

- `<id>.mem` — page data. **Identity placement**: page `pfn` lives at byte offset `pfn * page_size`. This is exactly the file Firecracker wrote (full or sparse diff), used in place.
- `<id>.fvl` — index: a fixed 4096-byte header followed by a presence bitmap.

Header (little-endian, see `crates/forkvm-pager/src/layer.rs` for the authoritative struct):

| Field | Type | Meaning |
|---|---|---|
| magic | `[u8;8]` | `FVMLAYR1` |
| version | u32 | 1 |
| page_size | u32 | 4096 |
| mem_pages | u64 | guest memory size in pages |
| present_pages | u64 | popcount of the bitmap |
| layer_id | `[u8;16]` | random id |
| parent_id | `[u8;16]` | all zero = base layer |
| flags | u64 | bit0 `FULL` (every page present; bitmap omitted) |
| bitmap_len | u64 | bytes of bitmap following the header |
| checksum | u64 | FNV-1a 64 over header (checksum field zeroed) + bitmap |

**D6 — Zero-copy ingest.** The bitmap of a diff layer is derived from the sparse file's extent map (`lseek(SEEK_DATA/SEEK_HOLE)`): data extent ⇒ page present. Fork cost is then "pages Firecracker wrote" + O(extents), with no second copy of page data.

Ingest invariants (asserted in code):
- I1. The filesystem block size of `<id>.mem` equals `page_size` (4096). If a filesystem allocated in larger units, a "data" extent could cover pages Firecracker never wrote; those would read as zeros and wrongly shadow the parent. Ingest refuses such files.
- I2. Extent boundaries are page-aligned.
- I3. `st_size == mem_pages * page_size`.

Over-approximation hazard: I1 covers the known case. M4's acceptance test compares a materialised chain byte-for-byte with `snapshot-editor edit-memory rebase` output, which catches any other source of spurious data extents.

Rejected: dense packed layers (extra copy of every dirty page on the fork path; kept as a possible *compaction* output only), qcow2 (needs a block driver, no benefit for memory).

### 4.3 Chain resolution

A **Chain** is the list of layers from a top layer down to the base. Invariant **I4: the content of page `pfn` is the content in the topmost layer whose bitmap contains `pfn`; the base layer is FULL, so every page resolves.**

Two resolvers, both implemented and property-tested against each other and against a naive model:

- **Walk** (`Chain::resolve_walk`): scan layers top-down. O(depth) per fault. This is RQ2 scheme S-walk.
- **Owner table** (`OwnerTable`): one `u16` per guest page holding the index (from the base) of the owning layer. A child's table = copy of the parent's table, then overwrite the entries of the new layer's present pages. Build cost O(mem_pages) memcpy (512 KiB for a 1 GiB guest) + O(dirty pages). Lookup O(1) at any depth. RQ2 scheme S-table. Chains longer than 65 535 layers must be flattened first.

### 4.4 Layer store and garbage collection

`LayerStore` tracks, per layer: parent, number of child layers, and a pin count (live envs whose chain top is this layer + nodes that reference it).

**I5: a layer may be deleted iff pins == 0 and children == 0.** Deleting it decrements its parent's child count, which may make the parent deletable (cascade). `unpin` returns the list of reclaimed layer ids so the caller can unlink files.

Compaction (stretch, skeleton only): a layer with pins == 0 and exactly one child can be merged into that child (child gains every page it lacks). This shortens chains after pruning.

### 4.5 Sharing versus speed — backend policy

**D5.** Two restore modes exist, with opposite strengths:

| | File backend | Uffd chain |
|---|---|---|
| Needs | one flat full memory file | any chain |
| Clean pages | shared between clones via page cache (MAP_PRIVATE CoW) | **copied** into each clone on first touch |
| Fork cost | O(guest memory) to produce the flat file | O(dirty pages) |
| Fault cost | kernel | userspace round trip (worse when nested) |

Policy: spawn from a flat file when the node has one, otherwise from the chain. A background **flattener** materialises a node's chain into a flat file (`Chain::materialize`) when the node has been forked ≥ `flatten_fanout` times (default 8) or its depth exceeds `flatten_depth` (default 16); later spawns from that node use the File backend and the node becomes a new base for its subtree. The image's base node is always flat. The benchmark harness can pin either mode to produce the RQ2 schemes.

### 4.6 Page server

One pager **session** per Uffd-backed env; one OS thread per session (blocking `poll` on the uffd and a shutdown pipe). Sessions live inside the orchestrator process.

Per fault at `addr`:
1. Map `addr` to a region, then to `pfn = (region.offset + (addr - region.base)) / page_size`.
2. If `pfn` is in the session's `removed` set → `UFFDIO_ZEROPAGE`.
3. Resolve the owner layer; the source is the layer's read-only shared mmap at `pfn * page_size`.
4. **Read-ahead:** extend the copy forward up to `readahead_pages` (default 16) while the next page has the same owner, is inside the region, and is not yet populated. One `UFFDIO_COPY` for the run.
5. `EEXIST` is success (another path populated the page). Partial copies advance by the reported length.

The session keeps a `populated` bitmap (pages it installed) and, optionally, a **fault trace** (ordered list of first-touched pfns). **Prefetch** (S-table+pf): a spawn may pass the parent node's recorded trace; a helper thread installs those pages ahead of demand using the same copy path.

**I6 — a session keeps serving the chain its env was spawned from, for the env's whole life, even after that env is checkpointed.** A checkpoint moves the env's logical chain top to the new layer, but the new layer contains only pages the env wrote, and a written page is already populated and never faults again. So every page that can still fault resolves identically in the old chain. The spawning node's layers must therefore stay pinned while the env lives (the env holds a pin on its spawn node's top layer, released at destroy).

Layer mmaps are `MAP_SHARED | PROT_READ`, so all sessions on the host share one page-cache copy of each layer.

Failure handling: on any unrecoverable error the session kills its Firecracker process (pid from `SO_PEERCRED`) rather than leaving it hung. The accept on `uffd.sock` has a timeout.

## 5. Disk fork

**D7 — raw image files on a reflink filesystem, cloned with `FICLONE` (`cp --reflink=always`).** `$FORKVM_DATA` is a btrfs filesystem in a loop file on the WSL2 ext4 disk (XFS with `reflink=1` is the fallback if the WSL kernel lacks btrfs). A clone is O(1) metadata, shares all blocks, and clone-of-clone needs no chain management, so deep trees are free.

Rejected: device-mapper snapshots (root for every operation; chained dm-snapshot origins degrade with depth), dm-thin (more setup, same benefit as reflink here), qcow2 backing chains (Firecracker only takes raw block devices), overlayfs (file-level, cannot back a block device).

Consistency: the reflink is taken while the VM is paused, after `snapshot/create` has fsynced the block device, so the node's disk and memory images describe the same instant.

## 6. Clone identity

**D8 — default profile "isolated": no virtio-net device at all.** The control plane is vsock; tasks are offline. With no NIC there is no MAC/IP collision to fix. An optional "egress" profile (stretch) follows Firecracker's `network-for-clones.md`: one network namespace per env containing a tap with the name recorded in the snapshot, a veth pair to the host, and NAT giving each clone a unique external address.

After every restore (and for the parent after every checkpoint) the orchestrator sends `PostFork {env_id, realtime_ns, entropy[32]}` and the agent:
- sets the wall clock (`clock_settime(CLOCK_REALTIME)`); the load call also passes `clock_realtime: true` (x86_64 kvm-clock, host ≥ 5.16),
- mixes the entropy into the kernel pool (`RNDADDENTROPY`); the kernel RNG is additionally reseeded by VMGenID, which Firecracker bumps on every restore (guest ≥ 5.18 with `CONFIG_VMGENID`),
- writes `env_id` to `/run/forkvm/env_id`.

Known gap (documented, not solved): userspace PRNG state inside already-running guest processes is duplicated across clones. Agent tool processes are short-lived and started after the fork, so this does not affect the experiments.

Snapshots are only taken after the agent is serving (well past early boot), per the VMGenID limitation in the Firecracker docs.

## 7. Guest agent and wire protocol

`forkvm-agent`: static (musl) Rust binary, started by the guest init system, listening on `AF_VSOCK` port **5252**.

Transport: the host connects to the env's `v.sock` Unix socket, writes `CONNECT 5252\n`, and reads a line starting with `OK `. Then:

**D9 — one connection per request.** Frames are `u32` big-endian length + UTF-8 JSON, max 16 MiB. The client sends one `Request` frame; the server replies with zero or more stream frames and exactly one terminal frame, then closes. Listening sockets survive snapshot/restore while connections do not, so connection-per-request needs no reconnect state machine. Types are in `crates/forkvm-proto` (authoritative).

| Request | Reply |
|---|---|
| `Ping` | `Pong {agent_version, boot_id, env_id}` |
| `Exec {argv, cwd, env, timeout_ms, stdin_b64}` | `Output {stream, data_b64}`* then `Exit {code, signal, timed_out, duration_ms}` |
| `ReadFile {path, offset, len}` | `File {data_b64, eof}` |
| `WriteFile {path, mode, data_b64, append}` | `Ok` |
| `PostFork {env_id, realtime_ns, entropy_b64}` | `Ok` |
| any | `Error {kind, message}` |

Timeouts (host side): connect 2 s with retry every 20 ms up to 5 s after a restore; `Exec` = `timeout_ms` + 2 s; everything else 5 s. On timeout the agent kills the process group.

## 8. Orchestrator API (M5)

HTTP/JSON on `127.0.0.1:7878`.

| Method | Path | Body → Result |
|---|---|---|
| POST | `/envs` | `{image}` → `{env}` |
| POST | `/envs/{id}/exec` | `{argv, cwd?, env?, timeout_ms?}` → `{code, stdout, stderr, timed_out, duration_ms}` |
| POST | `/envs/{id}/fork` | `{n, keep_parent?}` → `{node, envs:[…]}` |
| POST | `/envs/{id}/checkpoint` | → `{node}` |
| POST | `/nodes/{id}/spawn` | `{n}` → `{envs:[…]}` |
| DELETE | `/envs/{id}`, `/nodes/{id}` | |
| GET | `/tree`, `/stats` | tree of nodes/envs; counters and latency breakdowns |

Per-env operations are serialised by a per-env mutex (D4). A global semaphore caps live envs (`max_live_envs`).

## 9. Tree-search agent (M8)

Search tree node = ForkVM **node** + transcript + stats `{value, visits, depth, tokens_spent}`.

```
frontier ← {root}
while tokens_spent < B and frontier not empty:
    s ← argmax over frontier of  priority(s)
    k ← widen(s)                                  # progressive widening
    actions ← LLM.propose(s.transcript, n=k)      # one request, k samples; dedupe
    envs ← spawn(s.node, len(actions))
    for (a, e) in zip(actions, envs) in parallel:
        obs ← exec(e, a)
        v ← value(e, obs)
        if a is SUBMIT or v == 1.0: record candidate(e's patch, v)
        c ← checkpoint(e); destroy(e)
        add child(c, transcript + a + obs, v) to frontier
    backup(s, max child value); if s fully widened: remove s from frontier
    prune: keep the top F frontier nodes by priority; drop(node) for the rest   # triggers layer GC
select the candidate with the highest (visible-test value, then fewest steps)
```

- `priority(s) = V(s) + c·sqrt(ln(1 + N_parent) / (1 + N_s)) − λ·depth(s)`; defaults c = 0.5, λ = 0.02.
- `widen(s) = min(k_max, ceil(k_0 · (1 + N_s)^α))`; defaults k_0 = 3, k_max = 6, α = 0.5.
- `value(e, obs)`: fraction of **visible** tests passing (run inside the env, cached per node), minus 0.1 if the last command failed to execute. Optional LLM self-evaluation is off by default; if enabled its tokens count against B.
- Hot path: when exactly one action is proposed, the env continues without checkpoint/spawn.
- Frontier cap F = 32 nodes; `max_live_envs` bounds parallelism.

The independent-rollout baseline uses the same prompts, tools, value function and selection rule, with no forking.

## 10. Benchmarks (M6)

`forkvm-bench` subcommands write CSV to `results/<host>/<name>.csv`; `scripts/plot.py` renders figures. Sweeps and metrics are in SPEC §2–§4. The harness takes `--host-label` and has no WSL-specific code so it runs unchanged on bare metal. Each run records Firecracker version, host kernel, CPU model, and git commit.

## 11. WSL2 notes

- Repo and `$FORKVM_DATA` live on the WSL filesystem, never under `/mnt/c`.
- `/dev/kvm` needs group access; `/dev/userfaultfd` needs an ACL for the user (or `vm.unprivileged_userfaultfd=1`), because Firecracker (not the pager) creates the uffd.
- The btrfs loop mount needs `sudo` once per WSL boot (`scripts/setup_storage.sh`).
- Windows-side steps are limited to `.wslconfig` and are documented in `scripts/README.md` as "run in PowerShell".

## 12. Pinned versions

| Thing | Version | Notes |
|---|---|---|
| Firecracker | **v1.18.0** | snapshot format 12.x; has `network_overrides`, `vsock_override`, `clock_realtime`, `sync_snapshot_files`; no `drive_overrides` |
| Guest kernel | Firecracker CI 6.1 microVM kernel | needs `CONFIG_VIRTIO_VSOCKETS`, `CONFIG_VMGENID`, ACPI |
| Guest rootfs | Ubuntu 24.04 based ext4 | + python3, pytest, git, forkvm-agent |
| Host | WSL2, Ubuntu 24.04, kernel ≥ 6.6 | |
| Rust | current stable (developed on 1.97), edition 2021 | `rust-toolchain.toml` |
| Crates | exact versions in `Cargo.lock` (committed) | |

## ADR log

- **ADR-001 (Phase 1).** Firecracker's memory files are used as layer data in place (D6) instead of a packed format, to keep page copies off the fork path.
- **ADR-002 (Phase 1).** Default network profile has no NIC (D8); per-clone namespaces are deferred to a stretch profile. This removes the highest-risk part of clone identity from the critical path.
- **ADR-003 (Phase 1).** Tree nodes are snapshots, not paused VMs (D1), so frontier size is bounded by disk rather than RAM.
