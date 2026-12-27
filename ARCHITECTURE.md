# ForkVM — Architecture

Design decisions are numbered **D1…** and invariants **I1…** (I1–I6 from Phase 1, I7–I8 added by ADR-007 and ADR-004); all are binding. To change one, add an entry under **ADR log** at the bottom saying what changed and why; never silently diverge.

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

A cold-booted env has no node yet. **D3 — the first fork of a cold-booted env takes a `Full` snapshot** and creates the tree's *base layer*. Images get a pre-warmed base node — made by the orchestrator, at startup for images named with `--prewarm`, otherwise on first use (ADR-011) — so that `create_env` is normally "spawn from the image's base node" and cold boot happens once per image.

### 3.2 checkpoint(env) → node
Precondition: no `Exec` in flight on this env (**D4**: creating a snapshot resets the vsock device and kills open connections, for the parent too; the orchestrator serialises exec and fork per env and rejects a fork while an exec is running).

Order as amended by **ADR-004** (ingest moved out of the pause window):

1. `PATCH /vm {"state":"Paused"}`.
2. `PUT /snapshot/create {snapshot_type: "Diff" (or "Full" for D3), snapshot_path: "../../nodes/<nid>/vmstate", mem_file_path: "../../layers/<lid>.mem", sync_snapshot_files: false}`.
   Firecracker drains and fsyncs the block device file during this call, so the disk image is consistent with the memory image.
3. Reflink `envs/<id>/rootfs.ext4` → `nodes/<nid>/rootfs.ext4` (while still paused).
4. `PATCH /vm {"state":"Resumed"}`. The **parent stall** (SPEC §4) is steps 1–4.
5. Send the agent `PostFork` (clock + entropy), since its connections were reset.
6. Ingest the memory file as a layer whose parent is the env's current top layer (§4.2). Zero data copy. The env's chain top becomes the new layer.
7. Write `nodes/<nid>/node.json`. This is the node's commit record (**I7**, §3.5); the node exists from this point and only now may be spawned from.

The env stays locked (D4) from step 1 to step 7: no exec, checkpoint or fork is admitted on it until the node is committed. Only the guest itself runs during steps 5–7. **Checkpoint latency** (request received → step 7 done) is therefore not shortened by this order; only the parent stall is.

Why the node is the same as if ingest had run while paused. The node is `{vmstate, <lid>.mem, nodes/<nid>/rootfs.ext4}`, and all three are complete before step 4:

- *Memory.* `snapshot/create` has returned, so Firecracker has finished writing `<lid>.mem` and `vmstate` (precondition **A12**: it keeps no descriptor on them and never writes them again). Guest memory is Firecracker's anonymous memory, or a `MAP_PRIVATE` mapping of a *different* file (the flat base); nothing the resumed guest does can reach `<lid>.mem`. Ingest is a pure function of that file, so it yields the same bitmap before or after the resume.
- *Disk.* The reflink is taken in step 3, still paused. After the resume the parent's writes go to `envs/<id>/rootfs.ext4` and are copied-on-write away from the node's image.
- *What the parent writes during ingest* (guest processes that were already running): memory pages, recorded in the dirty log that the snapshot reset while the VM was paused, and disk blocks in its own image. Both belong to the env's private dirty set *relative to the new node*, exactly as if they had happened after a longer pause.
- *Later checkpoints of the parent.* The next one starts only after step 7 (env lock). Its Diff holds every page written since the snapshot instant; every other page is unchanged since that instant and resolves in the new layer or below (I4). So the next layer, with the new layer as parent, is exact.
- *Children.* A spawn needs the layer in the store and `node.json`, so it starts after step 7 and reads only immutable files. The parent's pager session is unaffected (I6).

**I8 — an env whose checkpoint failed after `snapshot/create` was sent has a broken chain.** Its dirty log may have been reset without a layer recording those pages, so a later Diff on top of its old chain top would silently miss them. Such an env is marked `chain_broken`: `exec` keeps working, `checkpoint` and `fork` fail with an error that says so. (A failed ingest may first be retried on the intact memory file; the env is marked only if the node cannot be committed.) This hazard predates ADR-004; the earlier order had it too, unhandled.

### 3.3 spawn(node) → env
1. `mkdir envs/<id>`; reflink `nodes/<nid>/rootfs.ext4` → `envs/<id>/rootfs.ext4`.
2. Choose the memory backend (**D5**, §4.5):
   - node has a flat full memory file → `mem_backend {backend_type:"File", backend_path}`.
   - otherwise → register a pager session for the node's chain on `envs/<id>/uffd.sock` and use `mem_backend {backend_type:"Uffd", backend_path:"uffd.sock"}`.
3. Spawn `firecracker`, then `PUT /snapshot/load {snapshot_path, mem_backend, track_dirty_pages: true, clock_realtime: true, resume_vm: true}`.
4. Connect to the agent (retry loop), send `PostFork`, wait for the reply.

### 3.4 destroy(env) / drop(node)
Kill the Firecracker process, stop its pager session, remove the env dir, unpin its chain top in the layer store. Dropping a node first removes its `node.json` (un-commit, I7), then unpins its layer, then removes the node dir; the layer store reclaims layers that are unpinned and childless, cascading towards the base (§4.4).

### 3.5 Crash consistency (ADR-007)

Envs never survive a restart; nodes do. The rules that make startup recovery safe:

**I7 — `node.json` is the commit record of a node.** It is written (temp file + rename) after every other file of the node is complete: `vmstate`, `rootfs.ext4`, the layer's `.mem`, and the layer index `.fvl` (itself temp file + fsync + rename). A node dir without `node.json` is an uncommitted checkpoint. `drop(node)` removes `node.json` first. Flattening rewrites `node.json` to point at the new flat layer before it unpins the old chain.

Recovery at orchestrator start, in this order:

0. Take the exclusive lock `<data>/orch.lock` (`flock`); a data dir has one owner (an orchestrator, or `forkvm-orch discard-quarantined`) at a time (ADR-010).
1. Kill stray Firecracker processes; remove `envs/*`.
2. Open every layer index; load every node dir that has a `node.json`.
3. **Uncommitted leftovers are deleted:** node dirs without `node.json`, `layers/*.tmp`, and `.mem` files without an index. "Without" means a definite answer; an error while checking keeps the file and quarantines the node (ADR-010). Layer files are unlinked index first, so an interrupted unlink leaves only a deletable `.mem`.
4. **Unreferenced layers are reclaimed only if step 2 loaded every committed node.** If any `node.json` is unreadable, or names a missing file or layer, that node is *quarantined* (not served, nothing of it deleted, reported on stderr and in `/stats`) and step 4 is skipped for this start: the layers a quarantined node needs cannot be told from garbage.

Why reclaiming is safe when a checkpoint was interrupted: before step 7 of §3.2 no `node.json` names the new layer, the env that would have used it is dead, so nothing can reference it. After step 7 the node is complete. There is no state in between.

Scope. This holds for a crash of the orchestrator or of Firecracker (the host page cache survives, so unsynced files are intact). It does **not** make nodes durable across a host crash or a killed WSL VM: only the layer index is fsynced, so a `node.json` can outlive part of its `.mem` data. Guard: `node.json` records the host `boot_id`. The orchestrator reads every node's `(id, top layer)`, calls `syncfs` on the data dir, then records that map in `synced.json` (fsynced): every `--sync-interval-s` seconds (default 30, 0 disables), after creating an image base node, and at clean shutdown. At recovery, a node from an earlier boot is served only if `synced.json` records it **with the top layer its `node.json` names**; otherwise (not listed, or flattened after its last sync) it is quarantined (ADR-010). Quarantined nodes are never accepted; `forkvm-orch discard-quarantined --data <dir>` deletes them, after which the next start reclaims their layers.

## 4. Memory fork (the hard part)

### 4.1 Facts this design rests on (verified against Firecracker v1.18.0 docs/source; re-verify by experiment in M2/M4)

- A snapshot memory file is laid out by guest-physical offset. A `Diff` memory file is the same layout, **sparse**: only dirty pages are written, the rest are holes.
- With `track_dirty_pages: true` the diff contains the pages written since boot / restore / the previous snapshot (KVM dirty log + Firecracker's own bitmap). Without it, `mincore` is used and read-touched pages are included too. The flag is not saved in the snapshot and must be passed on every load.
- The diff is a **superset** of the written pages, not always the exact set (HANDOFF Y2, ADR-005): for a Uffd-restored env it also holds part of the read-touched set. The design needs only the superset property: an extra page carries the content the chain would have resolved anyway, so I4 is unaffected; the cost is fork size.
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

**D6 — Zero-copy ingest.** The bitmap of a diff layer is derived from the sparse file's extent map: data extent ⇒ page present. Fork cost is then "pages Firecracker wrote" + O(extents), with no second copy of page data. The extent map is read with one `FS_IOC_FIEMAP` walk without `FIEMAP_FLAG_SYNC` (**ADR-009**): delayed-allocation extents count as data, unwritten (preallocated) extents as holes, and inline, tail-packed or not-aligned extents are refused (I2). The original `lseek(SEEK_DATA/SEEK_HOLE)` loop stays selectable (`FORKVM_EXTENT_SCANNER=seek`), and `FORKVM_VERIFY_SCAN=1` runs both and fails an ingest on any difference.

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

Where traces come from (ADR-006). A trace belongs to a **node**: it is the first-touch order of one env spawned from that node (the *donor*), recorded by the donor's session, and it is valid only for spawns from the same node. `forkvm-vmm` owns the mechanism: a spawn can ask for recording, the caller harvests the trace from the donor at a point it chooses (for the benchmark: when the time-to-first-exec workload has finished), and stores it on the node, in memory and as `nodes/<nid>/fault.trace` (little-endian `u64` pfns, optional, not part of I7). Later Uffd spawns from that node prefetch from it. A flattened node drops its trace (File backend needs none). The orchestrator has no trace policy and the HTTP API does not expose one; who donates and when is the caller's choice (`forkvm-bench` in M6).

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
| GET | `/envs/{id}/files?path=…` | → raw bytes (`application/octet-stream`); 404 if the guest file does not exist, 413 over the cap (ADR-011) |
| PUT | `/envs/{id}/files?path=…&mode=…` | raw bytes → 204; creates/truncates, `mode` octal, default 0644 (ADR-011) |

Per-env operations are serialised by a per-env mutex (D4). A global semaphore caps live envs (`max_live_envs`). File routes take the env mutex like `exec` (they wait; they are not snapshot operations). A request that would exceed `max_live_envs` fails with HTTP 429 before anything is created; there is no server-side queue (ADR-011).

## 9. Tree-search agent (M8)

Search tree node = ForkVM **node** + transcript + stats `{value, visits, depth, tokens_spent}`.

```
frontier ← {root}
while tokens_spent < B and frontier not empty:
    s ← argmax over frontier of  priority(s)
    k ← widen(s)                                  # progressive widening
    actions ← LLM.propose(s.transcript, n=k)      # k requests, distinct seeds; dedupe (ADR-012)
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

ADR-012 fixes how `propose`, budget accounting, widening, the hot path, the step cap and the no-candidate case are implemented.

## 10. Benchmarks (M6)

`forkvm-bench` subcommands write CSV to `results/<host>/<name>.csv`; `scripts/plot.py` renders figures. Sweeps and metrics are in SPEC §2–§4. The harness takes `--host-label` and has no WSL-specific code so it runs unchanged on bare metal. Each run records Firecracker version, host kernel, CPU model, and git commit.

How the harness drives the system (ADR-008):

- **In process, through `forkvm-vmm`, not through HTTP.** The harness builds its own `Ctx` on its own data root (same reflink filesystem as the images; never the root of a running orchestrator) and calls `Env::create/checkpoint/fork` and `Node::spawn` directly. That is where the SPEC §4 phase timings already live, and it is the only place where the five RQ2 schemes can be pinned: memory backend per spawn (File/Uffd), resolver per session (Walk/Table), prefetch trace per node, and snapshot type per checkpoint (a harness-only "always Full" mode for S-full; S-rebase runs `snapshot-editor` on the Diff). RQ1's guest-memory sweep uses one `VmConfig` per size, each with its own cold boot.
- **The HTTP API (§8) gains no benchmark knobs.** No backend option, no per-env VM size. One series per latency benchmark is repeated through a real orchestrator with its default policy, labelled `via=http`, to show what the API adds on top of the in-process path.
- **Method for every latency result.** Raw rows, one per repetition, are the output; summaries are computed from them by `scripts/plot.py`. Per cell: 3 discarded warm-up repetitions, then ≥ 30 measured (≥ 100 when p99 is reported or two variants are compared). Cells are interleaved round-robin, not run one after another, so host drift hits all cells alike. Each repetition starts from the same state (fresh env spawned from a fixed node). Each row also records `MemAvailable`, `Dirty`, `Writeback` and the 1-minute load average. Two variants are called different only if the 95 % bootstrap interval of the ratio of their medians excludes 1 in two separate full runs.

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
- **ADR-004 (2026-11-17, M6 design). Checkpoint resumes the parent before ingesting the layer; a failed checkpoint breaks the env's chain (I8).**
  *What:* §3.2 order changes from pause → snapshot → reflink → ingest → resume → PostFork to pause → snapshot → reflink → resume → PostFork → ingest → `node.json`. The env stays locked until the node is committed. New invariant I8.
  *Why:* in the old order the extent-map scan sat inside the pause window and dominated the parent stall. The node's three files are complete before the resume and ingest only reads one of them, so the pause does not protect anything (argument in §3.2).
  *Evidence:* HANDOFF Y4 (single printouts, not benchmarks): scan 140–980 ms against a snapshot write of 20–110 ms for ≈ 8k-page diffs. The dirty-log reset at snapshot time is already relied on by the old step 5 and exercised by M4's depth-8 test.
  *Open precondition:* A12 (Firecracker neither holds nor rewrites the memory file after `snapshot/create` returns) is read from the design of the API, not yet observed. It is M6 task 1; if it is refuted this ADR is reverted before any code depends on it.
  *Not claimed:* checkpoint latency and fork latency do not improve, because spawns wait for the ingest. Tree search (§9) destroys the parent right after its checkpoint, so that workload gains nothing from this ADR alone; the scan itself is addressed separately (M6 tasks 1 and 4: `FIEMAP` trial under a fixed acceptance rule, with its own ADR amending D6 if it is adopted).
  *Rejected:* letting `exec` run on the parent during ingest (needs a second per-env state and a rule for a checkpoint requested meanwhile; no workload asks for it yet).
- **ADR-005 (2026-11-17, M6 design). Diffs are a superset of the written pages; the Uffd-parent bloat is measured, not trimmed.**
  *What:* §4.1 no longer says a Diff holds "exactly" the written pages. No mechanism changes.
  *Why not fix the cause:* the likely cause (pages installed by `UFFDIO_COPY` are host-writable, so KVM logs them dirty on a guest read) lies in KVM and in how Firecracker registers the region. Write-protect mode would need Firecracker to register it and would add a pager round trip per first write; the pinned release is not patched.
  *Why not trim at ingest* (compare each present page with what the parent chain resolves and drop the identical ones): Firecracker has already written those pages inside the pause window, so a trim recovers neither stall nor bytes written unless it also punches thousands of holes, and it adds a pass over every diff page to the ingest that M6 is trying to shorten. What is left to gain is disk and page-cache space of the order of the read-touched set per layer.
  *Evidence:* HANDOFF Y2 (one idle workload: 11 846 pages with 37 % identical to the base for a Uffd parent, 8 061 with 10 % for a File parent; single runs).
  *Instead:* `rq2-depth` reports, per fork and per parent backend, layer pages and the count of pages identical to the parent chain (computed offline from the layer files). If that shows the bloat matters at depth, a trim is a later ADR.
- **ADR-006 (2026-11-17, M6 design). Fault traces are recorded per node by a donor env, in `forkvm-vmm`; the orchestrator has no trace policy.** Text in §4.6. *Why:* a trace is only valid for the memory image it was recorded on, which is a node; the session already records it; the harness needs to choose the donor and the harvest point to make S-table+pf reproducible. Prefetch stays a stretch goal (SPEC §3), so no API or policy is added for it.
- **ADR-007 (2026-11-17, M6 design). `node.json` is the commit record (I7); recovery deletes only what is provably uncommitted and quarantines what it cannot read.** Text in §3.5 and §3.4. *Why:* review of M5's startup cleanup. The write order already made reclaiming safe after a crash in the middle of a checkpoint (the node record is written last), but four gaps were found by reading the code: (1) a node that fails to load is skipped and its layers are then reclaimed in the same start, turning a readable-later node into a lost one; (2) `drop(node)` unlinks layers before removing the node dir, so a crash between the two leaves a node record that points at nothing; (3) node dirs without `node.json` and `.mem` files without an index are never removed; (4) after a host crash a node record can outlive unsynced memory data, and `Layer::open` checks only the index checksum and the file size. *Evidence:* code reading of `Env::checkpoint`, `Node::drop_node`, `Node::adopt_flat`, `recover_nodes` at e4aacb3; no failure has been observed. Fault-injection tests are M6 task 5.
- **ADR-008 (2026-11-17, M6 design). The benchmark harness calls `forkvm-vmm` in process; the HTTP API gets no benchmark options; one fixed measurement method.** Text in §10. *Why:* the schemes differ in backend, resolver, snapshot type and prefetch, all of which are per-call choices in `forkvm-vmm` already (or small additions there), while exposing them over HTTP would put experiment switches into the agent-facing API and D5's policy. §4.5 already says the harness pins the mode. The method exists because every figure so far is a single printout from a 7 GiB nested host.
- **ADR-009 (2026-11-17, M6 task 4). D6 reads the extent map with `FIEMAP` instead of `SEEK_DATA/SEEK_HOLE`.**
  *What:* the default extent scanner for diff ingest is one `FS_IOC_FIEMAP` walk (1 024 extents per call, no `FIEMAP_FLAG_SYNC`); D6 text amended in §4.2. SEEK stays selectable; a verify mode runs both.
  *Why:* on the btrfs data filesystem the SEEK loop costs 50 ms to ≈ 1 s on every scan while the freshly written memory file is still delayed-allocated, and ≈ 2 ms after writeback (HANDOFF Z3); FIEMAP reports the same extents, flagged `DELALLOC|UNKNOWN`, in a few ms (Z2). Since ADR-004 the scan is no longer in the parent stall, but it is still on the checkpoint and fork latency path, which is what tree search (§9) pays.
  *Evidence:* the adoption rule fixed before measuring (HANDOFF M6 plan, task 4), all three checks passed: (i) with both scanners on every ingest, no difference over 2 × 1 648 diff ingests of two full `ckpt-stall` runs, 5 runs of the M4 suite and the SDK suite; (ii) M4's `snapshot-editor` rebase oracle 5/5 with FIEMAP; (iii) ratio of median scan time FIEMAP/SEEK 0.005–0.007 in every cell of both runs, all 95 % bootstrap intervals ≤ 0.007 (`results/wsl2-nested/ckpt-stall-20261117T065939Z.csv`, `…T074240Z.csv`). Plus A13 (Z2): equal page sets on 100 fresh Diff files.
  *Not claimed:* other filesystems (XFS, ext4) and bare metal are not measured; FIEMAP semantics for delalloc differ between filesystems, so the verify mode and the SEEK scanner are kept for those reruns.
- **ADR-010 (2026-11-17, M6 task 5b). Amends ADR-007: `synced.json` records each node's top layer; background sync; quarantine only by definite answers; discard, never accept.**
  *What:* (1) `synced.json` maps node id → top layer id, read before the `syncfs`; recovery serves a node from another boot only if both match. (2) The orchestrator syncs every 30 s (`--sync-interval-s`, 0 disables) besides the two existing moments; `forkvm-orch discard-quarantined` deletes quarantined nodes; an exclusive `flock` on `<data>/orch.lock` gives a data dir one owner. (3) Existence checks in recovery use `try_exists`: an error quarantines, never deletes. (4) Layer files are unlinked index first.
  *Why:* review of task 5 (`354297f`): (1) a node synced, then flattened, then hit by a host crash was served from a flat layer whose data may not have reached the disk, because `synced.json` held only ids; (2) with syncs only at image-base creation and clean shutdown, a `wsl --shutdown` (routine here) quarantined every node made since, and one quarantined node disables reclaim at every start; (3) `Path::exists()` reads an I/O error as "absent", so recovery could delete a committed node; (4) unlinking `.mem` before `.fvl` could leave an index without data that recovery can neither open nor delete.
  *Evidence:* code review; tests `crash_i_flatten_after_sync_then_host_crash`, `crash_j_check_error_quarantines_never_deletes` (crates/forkvm-vmm/tests/recover.rs), `data_dir_lock_and_discard_quarantined` (crates/forkvm-orch/tests/api.rs). No failure was observed in practice.
  *Rejected:* an "accept quarantined node" action (its files may be incomplete; there is no check that could vouch for them).
- **ADR-011 (2026-11-19, M7; decided by Aadil). File routes in §8; base nodes prewarmed at orchestrator startup; HTTP 429 kept, SDK retry opt-in.** *Status: implemented in M7 step 1 (session 14); tests `crates/forkvm-orch/tests/api.rs`, `python/forkvm_sdk/tests/test_adr011.py`, `test_retry_unit.py`.*
  *What:* (1) §8 gains `GET` and `PUT /envs/{id}/files?path=…` over the agent's existing `ReadFile`/`WriteFile` frames (`forkvm-vmm` `Env::read_file`/`write_file`). Bodies are raw bytes, not JSON; cap 8 MiB per request (below `MAX_FRAME` = 16 MiB; reads are assembled from `MAX_CHUNK` = 1 MiB frames), 413 above it; `path` must be absolute. The routes wait for the env mutex like `exec` (D4). The SDK gets `read_file(env, path) -> bytes` and `write_file(env, path, data, mode=0o644)`; the agent's `read_file`/`write_file` tools use them, never `exec`. (2) `forkvm-orch --prewarm base,…` cold-boots and checkpoints each named image that has no recovered base node before the listener opens; a prewarm failure aborts startup. Images not named still get their base node on first use. D3's "at build time" wording is amended. (3) `max_live_envs` exhaustion stays an immediate HTTP 429 (`CapacityError`). The SDK gains an opt-in bounded retry (`Client(..., retry_429=RetryPolicy(max_attempts, base_delay_s, max_delay_s))`, exponential backoff with jitter, default off) for `create_env`, `spawn` and `fork`; it is safe because the orchestrator takes all live-env permits before any VMM work, so a 429 has changed nothing.
  *Why:* (1) model-written file contents through `sh -c` quoting and argv limits, read back as lossy UTF-8, is the fragile path for the agent's most used tools. (2) A snapshot is tied to VM size, Firecracker version and host CPU, and `nodes/`/`layers/` belong to the orchestrator, so `build_image.sh` must not write them; prewarming at startup keeps the first `POST /envs` of an experiment off the cold-boot path (≈ 1.8 s, HANDOFF W2). (3) A server-side queue can deadlock tree search at the limit (parents hold slots while waiting for children's) and hides the limit from the scheduler that sizes batches.
  *Evidence:* HANDOFF "Decisions for Aadil (M7)" items 8–10 (session 5 recommendations); Aadil's decision recorded in the session 13 log. No measurement involved.
  *Not changed:* D4 (file ops are serialised with exec, and still conflict with snapshots in the same way exec does); no per-request VM size or backend option.
- **ADR-012 (2026-12-13, M8). `propose(n=k)` is k requests with distinct seeds; §9's open points fixed for the implementation.** *Status: implemented in `python/agent/tree_search.py` (session 15); tests `python/agent/tests/test_tree_search.py`.*
  *What:* (1) `LLM.propose(transcript, n=k)` sends **k chat requests** with the same messages and seeds `seed_base + i`, one after another, then drops replies whose action equals an earlier one (same key as IR's repeat check: the parsed action, or the raw text if none parses). Every request's `usage` (`prompt_tokens + completion_tokens`, as reported) is charged to B, deduplicated or not; IR charges the same way. A request is sent only if the estimated prompt + 256 tokens fit in what remains of B (IR's guard), so the run never exceeds B. (2) *Widening:* `widen(s)` is the number of proposals s should have received so far; an expansion sends `widen(s) − proposed(s)` (≥ 1) requests. s is *fully widened* when `proposed(s) ≥ k_max`; it then leaves the frontier and, unless it is a candidate, its node is dropped (its children have their own nodes). (3) *Statistics:* `N_s` = expansions of s or any descendant; `backup` walks from s to the root, adding 1 to N and raising V to the child's value if higher (V = best value seen in the subtree). New children start with N = 0 and V = their own value. (4) *Caps:* S_max bounds the depth of every trajectory (TS node depth ≤ S_max, the same as IR's per-rollout step cap); T_max bounds the method's wall clock, as IR's shared deadline does. (5) *Hot path:* when an expansion yields exactly one distinct action, the child keeps its live env and gets no checkpoint yet. It is checkpointed lazily: before it is expanded (then, if that expansion again yields one action, the action runs in the same env, no spawn), before another node is expanded, before grading, or at the end. At most one such hot env exists. (6) *Output:* candidates are children reached by SUBMIT or with v = 1.0 (§9). If none exists at the end, the selected patch is the highest-value node still held (then smallest depth), so TS, like IR, always outputs exactly one patch. The root (task node) is never dropped; every other node is dropped before the run returns. (7) *Submit is terminal:* a child reached by SUBMIT is a candidate but does not enter the frontier, as an IR rollout ends at SUBMIT.
  *Why:* Ollama ignores `n` (HANDOFF L2) and serves one request at a time (L4); §9's "one request, k samples" cannot be met. Charging deduplicated samples keeps the budget equal to what the endpoint bills. Points (2)–(6) are not specified by §9's pseudocode and must be fixed before RQ3 so both methods are run as written here; none changes the algorithm's defaults (c, λ, k_0, k_max, α, F).
  *Evidence:* HANDOFF L2 (seed honoured, `n` ignored), L4 (one slot); session-14 M8 note.
  *Rejected:* one request asking the model for k numbered actions (changes the prompt between methods, SPEC §5 controls); counting only kept samples (under-reports billed tokens).

- **ADR-013 (2026-12-17, M7/M9; decided by Aadil). RQ3 budget axis is {B, 2B, 4B}, kept by a round-4 IR-4 rule; tasks stay frozen; paired per-(task, seed) analysis, reported at pilot scale.** *Status: decided; round 4 run 2026-12-20: IR-4 2/10 at 200k, 1/10 at 400k → **stop rule (4) applied, RQ3 not started** (HANDOFF "Calibration record"). Amends SPEC §5 (budget sweep) and SPEC §7 "Small models"; supersedes `budgets = [50000, 100000, 200000]` in `configs/rq3.toml`.*
  *What:* (1) *Budget axis.* B = B_cal = **100k** tokens per task (prompt + completion, as billed; SPEC §5 definition unchanged). Candidate budgets are **{B, 2B, 4B} = {100k, 200k, 400k}**. (2) *Round-4 budget calibration:* IR-4, all 10 frozen tasks, seed 0, at **2B and 4B** (`calib run --round round4-b200k|round4-b400k --n 4 --budget …`); same model, temperature 0.7, prompts, tools, S_max 30 and T_max 900 s as rounds 1–3. B's value is the round-3 IR-4 result (1/10), not rerun. (3) *Keep rule:* a budget enters the RQ3 grid iff its IR-4 resolves **≥ 2/10**. Hence B (1/10) is out unless the rule is revisited, and the grid holds the kept subset of {2B, 4B}. (4) *Stop rule:* if **4B < 2/10**, RQ3 is not started. Next options, in order, each its own ADR: agent prompt/scaffolding fixes (same for every method), then a model swap. (5) *Tasks stay frozen* (HANDOFF "Calibration record"): no task is eased again to meet the target. (6) *Analysis:* the RQ3 claim is the **paired** TS − IR-N difference in resolved rate on the (task, seed) cells both methods have, per budget; per-task mean over seeds, then a 95 % bootstrap CI resampling tasks (`analyze.py` `paired.csv`). The sign test over cell pairs is descriptive only (cells of one task are not independent). Per-method rates (`summary.csv`) are secondary. (7) *Pilot scale:* RQ3 is reported as a **pilot** (10 Tier A tasks, not SPEC §6's 30; one model; ≤ 2 budgets), with this label on every RQ3 table and figure.
  *Why:* at B = 100k the frozen suite is near floor (rounds 2–3: IR-1 1–2/10, IR-4 1/10). SPEC §7 says to change task difficulty rather than the protocol, but three easing rounds did not lift IR-4 to 2/10 and Aadil froze the tasks. Raising the budget is the remaining lever that keeps the method comparison (same B for every method) intact. Budgets where even IR-4 resolves < 2/10 would give all-zero cells that cannot separate methods.
  *Consequences, stated so the report does not hide them:* SPEC §5 "sweep B over at least three values" is **not met** (≤ 2 budgets), and the budget axis is chosen on IR-4 seed-0 outcomes, i.e. on data from one of the compared methods (round-4 cells are calibration, never RQ3 results; RQ3 reruns seed 0). S_max and T_max are unchanged. At 4B each IR-4 rollout gets 100k, where IR-1 at B often stopped on the 30-step cap (round 3), so steps or T_max may bind before the budget. Round 4 records stop reasons; a cap change would need a further ADR.
  *Evidence:* HANDOFF "Calibration record" (rounds 1–3, IR-8 smoke); `results/rq3/calibration/round2.md`, `round3.md`.
  *Rejected:* easing tasks again (frozen by Aadil); changing prompts or tools now (left as the next option if 4B fails, since it changes the agent rather than the budget); keeping 50k (below B, where rates are already at the floor).

- **ADR-014 (2026-12-20, M7/M9; decided by Aadil). Model swap to an API-hosted open-weight model (Groq primary, Gemini fallback), S_max 30 → 60, B recalibrated from scratch on two seeds.** *Status: decided. **Pinned 2026-12-20: Groq `openai/gpt-oss-120b`** (production, 131 072-token context; other chat models listed: `openai/gpt-oss-20b`, `qwen/qwen3.8-27b`). Fit check (5) on 2026-12-20: the Groq account is free tier (100 requests/day, 8 000 tokens/min) and does not fit; Gemini's tier is not visible through the API → **stopped before recalibration** (HANDOFF "API provider fit check"). Follows ADR-013's stop rule (option "model swap", chosen by Aadil); supersedes ADR-013 (1)–(4) for the budget axis. Amends ADR-012 (4) (S_max) and SPEC §5's local-model setting.*
  *What:* (1) *Provider and model.* Primary backend: **Groq**, OpenAI-compatible `chat/completions`, **one pinned open-weight model**: the strongest coding/instruct model Groq lists for the account on the pin date, preferring a production model over a preview one (a preview can be withdrawn mid-run). Fallback: **Gemini** (OpenAI-compatible endpoint), used **only** if the fit check (5) shows Groq's rate limits or models cannot carry calibration + RQ3. The provider is chosen **before** calibration and **never mixed** within a calibration or the RQ3 run built on it. Selection is `FORKVM_LLM_PROVIDER` → `configs/llm.toml`; keys come only from the environment (`.env`, git-ignored, loaded by `scripts/llm_env.sh`) and are never logged. Every request logs the model ID the endpoint reports. (2) *Step cap:* **S_max = 60** (IR steps per rollout = TS trajectory depth). T_max stays 900 s, but time during which the client waits on an HTTP 429 (provider rate limit, `retry-after` honoured) is **excluded** from T_max (`llm.Deadline`), so throttling does not cut runs short or favour narrow methods; it is recorded per request (`throttle_s`) and per run. Queueing behind the client's own `max_concurrency` is not excluded (as with the single-slot Ollama server before). (3) *Token accounting:* per request from `usage`: **max(total_tokens, prompt_tokens + completion_tokens)**; cached prompt tokens count in full, reasoning tokens count. (4) *LLM_CACHE off* for calibration and RQ3 (already enforced). *Tasks stay frozen* (ADR-013 (5)). (5) *Fit check before any run:* from the provider's reported limits (rate-limit headers / console) and round-4 token use, estimate tokens, wall time and rate-limit fit for calibration and RQ3 at the candidate budgets; pick the provider by (1); **stop if neither fits**. (6) *Recalibration from scratch:* IR-1 and IR-4, all 10 tasks, **seeds 0 and 1**, at **B ∈ {100k, 200k}**, same prompts, tools, temperature 0.7, T_max as before. (7) *Keep rule:* a budget enters the RQ3 grid iff its IR-4 resolved rate, **averaged over seeds 0 and 1, is ≥ 2/10** (≥ 4 of 20 task-seed runs). *Stop rule:* if the top budget (200k) is < 2/10, RQ3 is not started. (8) *RQ3 grid:* kept budgets × {IR-1, IR-4, IR-8, TS} × seeds {0, 1, 2}; analysis and "pilot" label as ADR-013 (6)–(7).
  *Why:* rounds 1–4 with `qwen2.5-coder:7b` stayed at IR-4 1–2/10 for budgets up to 400k, and at 400k the 30-step cap bound before the budget. A stronger model is the remaining lever that leaves tasks and methods unchanged; S_max 60 removes the step cap as the binding limit at larger budgets. Hosted inference also removes the local memory ceiling (llama-server ≤ 6 GiB next to 8 VMs).
  *Consequences:* calibration rounds 1–4 and the RQ1/RQ2 results are unaffected, but no number from rounds 1–4 carries over to the new model. Hosted models are not bit-reproducible: `seed` is sent but may not be honoured, and the provider may change serving details; the per-request model ID is the record. Runs now depend on network and provider availability; transport errors and 5xx are retried 3 times, 429 for up to 30 min per request, then the cell fails and is retried on rerun. Token cost is real money on a paid tier; the fit check records it.
  *Rejected:* mixing providers inside RQ3 (confounds the method comparison); keeping S_max 30 (bound at 400k in round 4); counting only uncached prompt tokens (B would depend on the provider's cache, not on the method).

- **ADR-015 (2026-12-20, M7/M8; decided by Aadil). Harness v2: a plain-Python phase machine (reproduce → localize → hypothesize → edit → verify ↻ → submit) with a compact state card per request, shared by IR-N and tree search.** *Status: decided; implemented and tuned on a separate dev set (HANDOFF "Harness v2 iterations"), frozen as git tag `harness-v2`. The frozen 10 eval tasks are not run until a new calibration is decided. Supersedes the ReAct loop (M7 `rollout.py` prompts/tools) for all new runs; v1 stays selectable (`harness = "v1"`) only to reproduce rounds 1–4. Amends ADR-012 (1), (4), (5) for TS under v2.*
  Each decision: **choice** / *why (systems rationale)* / rejected alternative / cost.
  (1) **Plain Python state machine, no agent framework** (`python/agent/harness.py`). *Why:* every phase boundary is a place we must count tokens, checkpoint VMs and branch; owning the loop keeps all LLM calls on our client (`usage` accounting, ADR-014 (3)) and makes branch points explicit. Rejected: LangGraph/SWE-agent-style frameworks (hidden prompts and retries, their own token paths, new dependency pinned under ARCHITECTURE §12). Cost: ~600 lines we maintain.
  (2) **One model: `qwen2.5-coder:7b` via Ollama** (provider default `ollama`; ADR-014's Groq path is on hold: free tier does not fit). *Why:* isolates the harness effect from a model change; it is the model rounds 1–4 measured. Rejected: tuning on an API model (free-tier limits, ADR-014 fit check). Cost: harness gains may not transfer to stronger models.
  (3) **Reproduce without the LLM:** run the visible tests at the task node and keep a concise failure summary. *Why:* the model spent its first steps discovering what fails (v1 transcripts); a deterministic run costs 0 tokens and is the same for every rollout. Rejected: letting the model choose when to test. Cost: one test run (≈ 1–5 s of exec) per trajectory.
  (4) **Localize = deterministic candidate generation + LLM ranking.** Candidates: functions enclosing repo (non-test) frames of the failing traceback, plus `def`/`class` names the issue mentions in backticks, found by grep and resolved to exact line ranges by Python `ast` inside the guest; the LLM returns JSON `{"candidates": [1–3 ids]}` constrained to the candidate ids (enum). *Why:* v1 rollouts wasted steps on wrong paths (round 1) and on re-reading files; exact AST ranges give whole-function source with line numbers without the model navigating. Rejected: free-form grep/read by the model (v1); embedding retrieval (new dependency, unneeded at 5 repos). Cost: one guest Python call per localize; a bug outside every candidate cannot be fixed (mitigated: up to 12 candidates, issue names are included).
  (5) **Hypothesize = JSON `{"function": <candidate id>, "hypothesis": "X returns Y because Z"}`**, 1–2 sentences, function constrained to the ranked candidates. *Why:* an explicit causal claim conditions the edit and gives TS a cheap, diverse branch point; the enum stops invented targets. Rejected: no hypothesis step (edit directly; less diverse, harder to explain failures). Cost: one short request per attempt (≈ card size + ≤ 160 completion tokens).
  (6) **Edit = one search/replace block in plain text** (`<<<<<<< SEARCH … ======= … >>>>>>> REPLACE`) applied only inside the target function's current line range; the harness rejects with a specific error when the search text is not found, not unique, outside the function, or the file then fails `py_compile` (the file is restored). One immediate edit retry with that error, then back to hypothesize. *Why:* code inside JSON strings needs escaping that small models get wrong (aider's edit-format reports); a function-scoped block cannot damage other code; precise errors are actionable in one retry. Rejected: JSON edits; whole-file rewrite (v1 needed a shrink guard); unified diffs (line numbers drift). Cost: an edit that must touch two functions needs two attempts.
  (7) **Verify = visible tests, concise summary** (counts + failing test ids + assertion/error lines, ≤ 30 lines). *Why:* the full pytest output dominated v1 prompts; failing ids and the assertion line carry the signal. Rejected: full output (tokens), pass/fail only (no signal). Cost: rare useful context (long tracebacks) is dropped.
  (8) **IR trajectory keeps an edit only if the visible pass count rises** (else the file is restored; the attempt goes to history). *Why:* greedy acceptance stops a 7B model from compounding broken edits; TS needs no revert because every child is its own node. Rejected: always keep (v1 behaviour, error accumulation). Cost: a fix that needs two edits each neutral alone is missed by IR (TS can still find it).
  (9) **Context = a state card per request, never the transcript:** task issue, current failure summary, current target function source with line numbers (re-read after every edit), current hypothesis (edit phase), one line per previous attempt (last 8). *Why:* bounded prompt size makes budget B buy attempts rather than history; v1 prompts grew to ≈ 2.8k tokens mean (round 3 IR-1). Rejected: transcript with collapsed observations (v1). Cost: the model cannot see raw earlier outputs beyond the one-line history.
  (10) **Constrained outputs for structured phases:** Ollama `response_format = json_schema` (verified 2026-12-20 on Ollama 0.40.14: output conforms, `usage` reported). *Why:* parse failures cost a whole request in v1 ("no action found"). Rejected: prompt-only JSON with repair. Cost: provider-specific feature (OpenAI-compatible `json_schema`); a provider without it needs prompt-only fallback.
  (11) **Per-phase temperature:** localize 0.3, hypothesize 0.8, edit 0.2. *Why:* diversity belongs where alternatives are meaningful (hypotheses, the TS/IR-N branch point); edits should be faithful to the hypothesis. Rejected: one temperature 0.7 for all (v1). Cost: IR-N rollouts often localize identically; diversity comes from hypotheses.
  (12) **S_max = 60 LLM requests per trajectory** (IR) and per root-to-leaf path (TS), counting every phase. *Why:* one unit for both arms; ADR-014 (2) raised it from 30. Cost: ≈ 25–30 attempts at most.
  (13) **Reply caps that never silently truncate:** localize 200, hypothesize 200, edit 1 500 completion tokens; `finish_reason = length` is logged (`truncated: true`) and the reply is rejected (an attempt with error), never applied. *Why:* v1 used one 1 024 cap and could apply a cut-off edit. Rejected: one cap. Cost: a truncated edit costs its tokens without effect.
  (14) **Token accounting unchanged:** every request through `llm.LLM`, budget from `usage` (ADR-014 (3)); before each request the guard reserves estimated prompt + phase cap and stops with `budget` otherwise. Cost: a trajectory may stop with up to one phase cap of budget unused.
  (15) **Tree search under v2:** localize once at the root (one request, charged to the run); an expansion of node s sends k (hypothesize, edit) pairs with distinct seeds, deduplicates identical hypotheses and identical edit blocks, applies each edit in an env spawned from s and values the child by the visible-test fraction (§9 value, error penalty kept); widening, priority, frontier cap and the selection rule are ADR-012's. ADR-012's hot path (5) is not used under v2. *Why:* hypothesize and edit are exactly the points where alternatives differ; the same card and phases as IR make the arms differ only in search. Rejected: branching at every LLM call (localize duplicates, wasted budget). Cost: no hot-path saving (one spawn per child).
  (16) **Submission:** a trajectory stops when all visible tests pass (or on budget, S_max, T_max); its final state is its candidate; the selection rule across candidates is unchanged (§9: value, then fewest steps). Cost: none.
  (17) **Dev set for tuning:** 3 new tasks (E/M/H, different functions and modules than the eval tasks) in `tasks-dev/`, never listed by `tasks.all_ids()`; harness tuning only on them; ≤ 5 iterations or IR-1 ≥ 2/3 at B = 100k, seed 0; then tag `harness-v2`. *Why:* tuning on the frozen eval tasks would overfit the measured set. Cost: 3 tasks are a weak signal; they guard against gross failure, not small gains.
  *Amendment 1 (2026-12-20, before the first dev-set iteration): implementation details beyond (1)–(17).*
  (18) **Card source elides docstrings of ≥ 4 lines** (one marker line; real line numbers kept) and shows at most 120 lines per function. *Why:* sortedcontainers docstrings are 30–40 lines and carry no fix information; prompt tokens buy attempts. Rejected: full source. Cost: the model may copy the marker or the numbers into SEARCH (then the edit is rejected with a specific error).
  (19) **Candidate scoring** (deterministic, inspectable): name mentioned in the issue +10, function on a failing traceback +6, method of a mentioned class +3, module function aliased in a mentioned class body (`__delitem__ = _view_delitem`) +3, file mentioned +2, lexical overlap of name parts with issue words ≤ +3; top 12 with score > 0. *Why:* methods bound by assignment are invisible to a name search; weights favour direct evidence. Rejected: model-driven file reading (v1). Cost: weights are hand-set, not fitted.
  (20) **TS: a rejected edit creates no child** (the state is unchanged); the rejection goes into the parent's history so later proposals from it see it. Children whose visible tests all pass are candidates and are not expanded. *Why:* a child identical to its parent costs a spawn and a frontier slot for nothing. Cost: none measured.
  (21) **An unusable hypothesis reply** (invalid JSON or truncated) costs its request and is recorded as "(no usable hypothesis)"; the loop continues under S_max. *Why:* retrying silently would hide cost. Cost: one request.
  (22) **Selection of the harness:** `rollout.Settings.harness` defaults to `v1` in code so the M7/M8 tests and smoke mode keep exercising v1; the `rollout`, `tree_search` and `calib run` CLIs default to `v2`; an RQ3 grid must set `harness = "v2"` (default `v1`). Every record carries `harness`. Cost: a grid that forgets the key runs v1; the config record shows it.
  *Amendment 2 (2026-12-20, before any harness-v2.1 run): fixes the dev-set E defect (HANDOFF "Harness v2 iterations": every SEARCH copied the card's line-number gutter plus a "docstring omitted" marker, 19/19 edits rejected) and aligns the keep/revert rule of the two arms. Tag `harness-v2.1` if no dev task regresses.*
  (23) **The edit-phase view shows the target function's exact source**: the lines `start..end` of the current file verbatim, no line-number gutter, no elision, no omission markers (the line range is given once in the heading). Hypothesize keeps the compact numbered, docstring-elided view of (18). *Why:* the edit model copies what it sees; a view that is byte-identical to the file makes a faithful copy a valid SEARCH. Rejected: keeping the gutter and only post-processing (the marker lines carry no source to recover); showing exact source in every phase (docstring tokens in every hypothesize request). Cost: edit prompts grow by the function's docstring (≈ 15–40 lines on sortedcontainers/toolz).
  (24) **Boundary normalization of SEARCH/REPLACE:** a line-number gutter in our own format (`^ {0,4}\d{1,5}  `) is stripped from every line of SEARCH (and of REPLACE when it carries the gutter too) when all non-blank SEARCH lines carry it; a SEARCH containing an omission marker line (`… docstring lines …`, `… N more lines …`) is rejected with the specific error "SEARCH contains an omission marker; copy the exact source lines". *Why:* defence in depth for replies that mix memories of the numbered hypothesize view into the edit; the marker cannot be repaired, so it must be named. Rejected: fuzzy matching of SEARCH (could patch the wrong lines silently). Cost: a real source line that starts with 1–5 digits and two spaces on every line would be mis-stripped (not seen in the 5 repos).
  (25) **One keep/revert rule after verify, in both arms:** an applied edit survives only if it *gains* on the visible tests (more passed, or fewer failed with no fewer passed) relative to the state it was applied to; otherwise IR restores the file and TS creates no child; in both, the attempt is written to the history of the state it was tried on ("no gain, discarded/reverted"). Until now they differed: IR reverted no-gain edits (8) while TS kept every applied edit as a child valued by the visible fraction. *Why:* the arms must differ only in search (how many alternatives and which state to extend), not in which states may exist; otherwise TS's result mixes a search effect with an acceptance-rule effect. Rejected: keeping TS's permissive rule and justifying it (it would let TS reach two-step fixes through neutral states that IR may never keep, confounding RQ3). Cost: neither arm can now pass through a neutral intermediate edit; a fix needing two individually neutral edits must come as one edit.

  *Amendment 3 (2026-12-21, decided by Aadil; committed before any harness-v2.2 run): a candidate that crashes its sandbox is a failed attempt, not infrastructure. Tag `harness-v2.2` if no dev task regresses.* Trigger: in round 5 (v2.1) the model made `windowed()` infinite on mi-windowed-step; pytest filled the 512 MiB guest and the whole method run was lost ("agent closed the connection"). Cause, reproduced on one VM: the kernel OOM-kills pytest, which runs inside the agent's systemd unit; `OOMPolicy=stop` (systemd default) then stops the agent, and `Restart=always` brings it back 100 ms later without the request.
  (26) **Guest-side caps on every test run** (visible, hidden, both arms, selfcheck). *Revised 2026-12-21 (Aadil), before any v2.2 run: the memory cap is a cgroup, not `prlimit --as`.* Each run gets a transient systemd scope (`systemd-run --scope`, cgroup v2) with **`MemoryMax=320M`, `MemorySwapMax=0`**, plus `prlimit --cpu=60 s --fsize=32 MiB` and wall 120 s (was 300 s, no other cap). The agent service gets **`OOMScoreAdjust=-1000`** and `OOMPolicy=continue` (drop-in written when a task node is built, `NODE_RECIPE` 4, also applied to the running agent); the test process resets the inherited score to 1000. A run that hits a cap is a failed verify reported as "resource limit exceeded (<which>)", and is never kept, whatever its counts; memory hits are read from the scope's `memory.events` (`oom_kill`). *Why:* the cap counts memory actually used (resident + tmpfs), which is what exhausts the guest, and the kernel kills inside the scope only, so the agent, the env and the rollout live on. Verified on one VM: a runaway allocation in the scope is killed at 320 MiB, agent `NRestarts=0`; a scope costs 50–110 ms. Size, from the 13 tasks' own tests (visible + hidden, buggy + reference, 2026-12-21; no model rollouts): scope peak ≤ 101 MiB, CPU ≤ 3.3 s and wall ≤ 3.3 s with three VMs busy (≤ 16 s each on an overloaded host); address-space peak 251 MiB for ≤ 94 MiB resident. Idle guest: 441 MiB available of 481. *Rejected:* `prlimit --as` (first draft of this item): it caps reservations, so a correct solution with many thread stacks or large sparse mappings would be flagged; not kept as a second cap either, since it adds only false positives to the cgroup cap; a bigger guest (an infinite loop fills any size); a new base image for the agent settings (would change the image all RQ1/RQ2 benchmarks used). *Cost:* ≈ 0.1 s per test run; needs systemd and cgroup v2 in the guest; a correct fix that really uses > 320 MiB or > 60 s CPU is rejected; commands run outside a scope (git, `py_compile`, the AST script) inherit the agent's −1000 score.
  (27) **If the agent is lost anyway** (connection dropped or timed out while a candidate is applied, tested, or checkpointed; or any other 500 after which a trivial command also fails): the attempt counts as a failed verify, the env is destroyed, a new one is spawned from the last good node (the task node, or a checkpoint taken after each kept edit), "candidate crashed sandbox" goes into the state card's history, and the rollout continues with its remaining budget. Tokens already spent stay counted. Losing the agent during hidden-test grading is "not resolved". *Why:* the crash is the candidate's behaviour; dropping the run would remove exactly the model's worst attempts and bias the resolved rate upward. *Rejected:* excluding or rerunning the run (that bias; reruns with the same seed can crash again); replaying kept edits onto the task node (a second code path; checkpoints are what ForkVM provides). *Cost:* one checkpoint per kept edit that does not finish the task; a real infrastructure fault inside that window would be charged to the candidate. Errors outside the window (spawn, LLM, orchestrator down) still fail the run as infrastructure.
  (28) **Same semantics in tree search:** the crashed branch creates no child, its parent's history gets the same line, and the search continues; the other children of that expansion are unaffected. Both arms record `crashes` and `limit_hits` per run. *Why:* the arms must differ only in search (25). *Rejected:* keeping the crashed state as a zero-value child (a frontier slot for a dead state). *Cost:* none beyond the lost spawn.
- **ADR-016 (2026-12-20, M7/M9; decided by Aadil). Round 5 calibration: harness v2.1 on the frozen 10, IR-1 and IR-4, seeds 0 and 1, B ∈ {100k, 200k}; ADR-013 keep/stop rule on the seed-mean IR-4.** *Status: decided; run in session 17.*
  *What:* tag `harness-v2.1` (ADR-015 + amendments 1–2); `qwen2.5-coder:7b` via Ollama (ADR-015 (2)); S_max 60 LLM requests per trajectory, T_max 900 s, per-phase temperatures (ADR-015 (11)); tasks frozen (ADR-013 (5)). Rounds `r5-b100k-s0`, `r5-b100k-s1`, `r5-b200k-s0`, `r5-b200k-s1` (`calib run --harness v2`, the default). *Rule:* a budget is kept iff its IR-4 resolved count, averaged over seeds 0 and 1, is ≥ 2/10; if the top budget (200k) is < 2/10, RQ3 is not started. If kept: `configs/rq3.toml` gets the kept budgets, `harness = "v2"`, `steps = 60`; RQ3 seeds {0, 1, 2}, methods IR-1/IR-4/IR-8/TS; "pilot" label (ADR-013 (7)).
  *Why:* rounds 1–4 measured v1; v2.1 changes the agent for every method alike, so B must be recalibrated before RQ3. Two seeds halve the single-seed noise seen in round 4 (tz-partition-all ✅ at 200k, ✗ at 400k). *Cost:* 80 method runs (≈ 3–4 h at the dev-set rates); IR-1 at 200k is likely capped by S_max (60 requests ≈ 50–60k tokens with v2), so the 200k IR-1 column mostly measures S_max, not B.
  *Amendment 1 to ADR-016 (2026-12-20, 16:5x UTC, decided by Aadil; committed while round 5 runs, before its remaining results are in). **Upper bound on the keep rule.***
  *What:* a budget is kept iff its IR-4 resolved count, averaged over seeds 0 and 1, is **between 2/10 and 7/10 inclusive**. If **every** tested budget (100k, 200k) is **above 7/10**, add **B/2 = 50k** as a candidate and calibrate it the same way (IR-1 and IR-4, seeds 0 and 1, round names `r5-b50k-s0|s1`) and apply this rule to it before RQ3. The stop rule (top budget < 2/10) is unchanged. Tasks and harness (`harness-v2.1`) are unchanged.
  *Why:* the M7 calibration target was IR-4 resolving 20–60 % (2–6/10, HANDOFF "Calibration procedure"), so that methods can be told apart; ADR-013 (3) and ADR-016 wrote only the lower bound because rounds 1–4 were at the floor. A budget where IR-4 is near 10/10 leaves no headroom for TS − IR differences (ceiling effect), just as < 2/10 leaves none at the floor. 7/10 is one task above the old target, a tolerance for the two-seed mean.
  *Disclosure (results already seen when this was decided):* round 5 had finished **r5-b100k-s0 IR-1: 5/10** (ct-lru-get, ct-ttl-expire, mi-chunked-strict, tl-tz-offset, tl-unicode-escape) and **r5-b100k-s0 IR-4: 5/5** on its first five tasks (ct-lru-get, ct-ttl-expire, mi-chunked-strict, mi-windowed-step, sc-bisect-key); nothing at seed 1 or at 200k. The bound was motivated by that IR-4 trend, so the choice of budget axis is partly data-informed, like ADR-013's (its "Consequences").
  *Rejected:* keeping the lower bound only (risks a ceiling-bound RQ3); bound 6/10 exactly (a two-seed mean of 6.5 would drop a budget on noise); changing tasks to make them harder (frozen). *Cost:* possibly one more calibration budget (≈ 40 method runs, ≈ 1–1.5 h) before RQ3.
  *Amendment 2 to ADR-016 (2026-12-21, decided by Aadil; committed before any v2.2 calibration run).* Round 5 is **rerun in full with `harness-v2.2`** (all 80 cells: IR-1/IR-4, seeds 0/1, B 100k/200k; rounds `r5v22-b100k-s0|s1`, `r5v22-b200k-s0|s1`) and the rule of amendment 1 is applied to it; if needed, 50k is `r5v22-b50k-s0|s1`. The v2.1 table is provisional. *Why:* under v2.1 a candidate that exhausted its guest lost the whole run, and whether those runs count as failed or are excluded flips the rule at 200k (7.0/10 vs 7.4/10). *Disclosure:* the v2.1 results were known when v2.2 was designed; v2.2 changes only what happens after a crash or a capped test run, not prompts, phases or tasks. *Rejected:* rerunning only the crashed cells (mixes harness versions). *Cost:* ≈ 2.5–3.5 h.
- **ADR-017 (2026-12-20, M7/M9; decided by Aadil). Ollama context 32 768 → 8 192 tokens; nothing else about the model server changes.** *Status: decided; committed before the server is touched. Verification and equivalence check in HANDOFF "ADR-017 context reduction".*
  *What:* `OLLAMA_CONTEXT_LENGTH` = **8192** (default in `~/patchpilot/scripts/ollama.sh` and in RUNBOOK §1). Ollama is restarted cleanly (stop the server, start it again, one warm-up request). Unchanged: model `qwen2.5-coder:7b` (Q4_K_M, same blob), KV cache type **f16** (the type every ForkVM round ran with: `OLLAMA_KV_CACHE_TYPE` unset, log `K (f16)`, `V (f16)`; ForkVM starts Ollama with the RUNBOOK command, not with `ollama.sh`, whose `q8_0` default ForkVM never used), flash attention as before (`auto`, resolved to enabled), `OLLAMA_NUM_PARALLEL=1`, `OLLAMA_KEEP_ALIVE=30m`, mmap load (`load_mode = mmap`).
  *Why:* harness v2's constant-size state card (ADR-015 (3)) made 32k unnecessary. Measured over all 2 160 round-5 requests finished before this ADR (r5-b100k-s0/s1, r5-b200k-s0, part of r5-b200k-s1): **max prompt 2 087 tokens, max prompt + reply 3 023 tokens** (an `edit` request with its 1 500-token cap), below the ~6k threshold set for choosing 8 192 over 16 384. At 32k the f16 KV cache is 1 792 MiB, and only 28/29 layers fit in the 8 GiB GPU (`/api/ps` size_vram 6.26 GB < size 6.84 GB; 434.56 MiB of weights and 64 MiB of KV on the CPU). llama-server RSS reached 7.3–8.6 GiB of the 10 GiB WSL VM during round 5, which is the out-of-memory risk for IR-8 (eight sandboxes). A smaller KV cache should put every layer on the GPU and shrink the host side.
  *Equivalence check (fixed before running):* rerun three round-5 cells that ran on the post-restart 32k server (r5-b100k-s1, seed 1, B = 100k): IR-1 ct-lru-get, IR-4 ct-ttl-expire, IR-4 tz-partition-all. Compare resolved status and tokens. *(Amended 2026-12-21, before the check: the same three cells, but the 32k side is their v2.2 run, `r5v22-b100k-s1`, so that only the context length differs.)* Same resolved status = equivalent; token or step differences are recorded as drift, not treated as failure. A changed resolved status is reported, and RQ3 does not start until Aadil decides.
  *Also measured, not changed here:* llama-server's host prompt cache (`prompt cache is enabled, size limit: 8192 MiB`, log) is a likely source of the large RSS. Changing it is a separate decision.
  *Rejected:* 16 384 (still 2× the measured need after a 2.7× margin); q8_0 KV (changes numerics; out of scope); a larger model or GPU offload changes. *Cost:* a request over 8 192 tokens would be truncated by Ollama; v2's longest request is 3 023, and the harness already caps replies per phase. If a future prompt grows past ~6k, this ADR must be revisited.
  *Amendment 1 to ADR-017 (2026-12-21, decided by Aadil; committed before the context change, the IR-8 smoke and RQ3). Memory monitoring and a between-cells restart.* Observed: llama-server RSS keeps growing while it serves (7.3 → 7.7 → 8.1 GiB in round 5; a fresh server after a WSL restart was back at 7.7 GiB within 34 min), leaving 1.5–1.9 GiB MemAvailable with IR-4.
  (2) **Log memory every minute** during the IR-8 smoke, calibration and RQ3: llama-server RSS, MemAvailable, swap used (`memory.csv` in the grid's results directory; `<round>-memory.csv` for `calib run`). *Why:* shows whether 8k stops the growth and dates any OOM. *Cost:* one `/proc` read a minute.
  (3) **Restart Ollama between cells when llama-server RSS > 6.5 GiB** (`FORKVM_LLAMA_RSS_GIB`), never inside a cell (`python/agent/memguard.py`). The new server gets the old one's exact command line and environment; the runner checks that model digest and context length are unchanged and writes one line per restart to the status file. If the restart fails, the runner stops and can be resumed. *Why:* cells are independent and every request carries its own full prompt and seed, so a restart carries no information from one cell to the next and favours no method. It does clear the server's prompt cache, and same-seed runs are not bit-reproducible with or without restarts (v2.1, IR-1 ct-lru-get, seed 1: resolved in 35 requests at 100k, unresolved after 60 at 200k), so a restarted run may differ in its tokens from an unrestarted one; that is run-to-run noise, not bias. Wall time is measured inside the cell, so the reload is not charged to it. *Rejected:* restarting on a timer or before every cell (≈ 10–70 s each, mostly for nothing); limiting the server's prompt cache (`--cache-ram`: changes server settings mid-study, not exposed by Ollama); a mid-cell restart (would fail requests in flight). *Cost:* RSS can still pass 6.5 GiB inside a long cell; the limit only bounds what a cell starts with.
  (4) **No cell starts with MemAvailable < 2 GiB** (`FORKVM_MIN_AVAIL_GIB`). The guard first tries one restart (even below 6.5 GiB RSS), then waits up to 5 min, then stops the runner; rerunning the same command resumes. *Why:* an OOM kill mid-cell loses the cell and may take the orchestrator or Ollama with it; the restart-first step keeps an overnight run from ending when a restart would have freed the memory. *Rejected:* waiting forever (hides a stuck night); starting anyway and relying on swap (distorts wall times). *Cost:* a run may stop early on a busy host. The same check guards `calib run`.
  *Status 2026-12-21, after the equivalence check (HANDOFF "ADR-017 context reduction"):* one resolved status changed (IR-1 ct-lru-get). Aadil was shown it with the options and then ordered the 50k calibration and the RQ3 launch, gated only on the cache-token test: read as **8k accepted for RQ3**. 50k joins the grid as the third budget (SPEC §5: ≥ 3) if it meets ADR-016's rule; it is calibrated at 8k (rounds `r5v22-b50k-s0|s1`), while 100k and 200k were calibrated at 32k.
- **ADR-018 (2026-12-27, M9; decided by Aadil). Tree search keeps expanding until solved or a budget/time/depth cap (`ts.persist`); the 90 TS cells are rerun once as a post-hoc follow-up with a frozen plan.** *Status: decided 2026-12-27 (option B, with option A as a log-based sensitivity analysis); code and plan frozen as tag `harness-v2.3` before the first follow-up cell; validated on the dev set (3/3) and a mock unsolved search (runs to B).*
  *Mechanism found* (post-hoc diagnosis, `results/wsl2-nested/RQ3_ANALYSIS.md` §6): ADR-012 (2) retires a node from the frontier once it has had k_max = 6 proposals. Since ADR-015 (25) a proposal whose edit does not gain on the visible tests creates no child. On a task with one failing visible test (7 of 10) every kept child is a candidate, and candidates are never expanded. The frontier then holds only the root, and the search ends after 3 expansions / 6 proposals with stop reason `frontier`, whatever B is: in RQ3, 90/90 TS cells, 7–27 % of B on average. An IR trajectory under the same keep rule retries from its current state until a full visible pass, B/N, S_max or T_max. So the arms differed in a stop rule as well as in search, which ADR-015 (25) meant to rule out.
  *What changes, only with `persist = true`:* (1) **No retirement at k_max.** A node stays in the frontier after its widening has saturated; `widen()` is unchanged, so expansions of a saturated node send one proposal each; which node is expanded stays ADR-012's priority. (2) Otherwise a node leaves the frontier as before: candidate, depth cap (`depth + 2 > S_max`), or frontier cap F. (3) **The search stops at the first candidate**, after the expansion that produced it, with stop reason `solved`; otherwise on `budget`, `tmax`, or an empty frontier. Selection, values, the gain rule, dedup, crash handling, widening schedule and all parameters are unchanged. IR-N code is not touched. (4) *Logging for the sensitivity analysis:* every `child` and `candidate` record carries `path_requests` (requests on its path from the task node, failed attempts at every ancestor included, counted up to the request that produced it), and the result carries `selected_path_requests`. This adds fields only; it changes no decision.
  *Limits compared before the run (Aadil's step 1):* B is per whole run for both (IR: B/N per rollout); T_max = 900 s is one clock per whole run for both. The request cap S_max = 60 differs: an IR rollout counts every request, failed attempts included; TS counts the requests on the kept path, so retries from one node are bounded only by B and T_max. **Reading of SPEC §5 "same cap on environment steps" (decided):** S_max bounds the length of every trajectory, and in TS a trajectory is a kept path. A retry from a node is a new sibling attempt from that state, comparable to another IR rollout started from the same state, not a longer trajectory; IR-N likewise gets N × S_max requests in total. The 60-request cap therefore stays on each kept path.
  *Rejected:* (A) count failed attempts into the path (each root-to-leaf path ≤ 60 requests, failed attempts included): it restores the early stop on the 7 tasks with one failing visible test (with no gaining edit TS ends after ~60 requests, one IR-1 trajectory, while IR-4/IR-8 spend their budget), i.e. the mechanism this ADR removes. It is kept as a **sensitivity analysis** computed from the same logs, not a separate run. (B') a total request cap of N × 60: no IR counterpart for a single search. (C) going back to children for no-gain edits: reopens the acceptance-rule difference (25) removed. (D) raising k_max: moves the cap, and its value would be chosen by looking at results. (E) continuing after the first candidate: spends budget on equal-value candidates, which an IR trajectory does not do.
  *Cost of B (stated so the report does not hide it):* against **IR-1**, whose single trajectory stops at 60 requests, TS gets more attempts from the same state; RQ3's IR-1 stopped on S_max in 0 / 6 / 9 of 30 cells at 50k / 100k / 200k. So TS − IR-1 is reported normally at 50k only after confirming from the logs that S_max never stopped IR-1 there, and is labelled **confounded in favour of TS** at 100k and 200k. IR-4 and IR-8 are unaffected (their per-rollout budget, ≤ 50k, runs out before 60 requests; S_max stopped none of their RQ3 cells). Also: saturated nodes are expanded one proposal at a time (less parallelism than IR-N's concurrent rollouts), so T_max may bind at 200k; time-limited cells are reported.
  *Frozen plan (no further search changes or reruns after this run, whatever the result):*
  1. **Cells:** all 90 TS cells (10 tasks × {50k, 100k, 200k} × seeds {0, 1, 2}), not only the unsolved ones; same seeds, budgets, tasks, S_max 60, T_max 900 s, `parallel` 4, harness v2 at tag `harness-v2.3`, same model (`qwen2.5-coder:7b` Q4_K_M), same Ollama server settings (8k context, f16 KV, one slot; RUNBOOK §1), memory guard (ADR-017 amendment 1). Config `configs/rq3-ts-persist.toml`, output `results/wsl2-nested-ts-persist/rq3/` (separate from RQ3), run by `scripts/rq3_autosave.sh` (no analysis until all 90 cells exist; raw snapshots pushed every 2 h).
  2. **Label:** "post-hoc follow-up, not pre-registered" on every table and figure. The original RQ3 (`RQ3_ANALYSIS.md` §1–3) stays the pre-registered result.
  3. **Analysis** (`python -m agent.rq3_followup`, committed with this tag, before any follow-up cell): TS-persist vs the original RQ3 IR-N cells, paired per (task, seed), per budget; per-task mean over seeds; 95 % percentile bootstrap resampling tasks, 10 000 resamples (as `analyze.paired`; the module reproduces RQ3's `paired.csv` exactly). **Main comparisons: TS-persist − IR-4 and TS-persist − IR-8 at all three budgets.** TS-persist − IR-1: at 50k if S_max stopped no IR-1 cell there (checked and printed), labelled confounded at 100k and 200k. Original TS rows shown beside them. A CI that includes 0 is reported as "no difference detected". No multiplicity correction (as RQ3).
  4. **Per cell:** stop reason, tokens and share of B, requests, depth (requests on the deepest path), tree level, selected candidate's `path_requests`, time-limited flag. **Per method:** requests per cell and time-limited cells (IR-N and original TS from RQ3, TS-persist from the follow-up).
  5. **Sensitivity A:** a TS-persist cell counts as solved only if it is resolved and its selected candidate's `path_requests` ≤ 60. *Exact* for searches that never went past one tree level (the A-run would have been the same run's prefix, cut at 60 requests); *approximate* for searches that went deeper (an A-run would have retired over-cap nodes and searched elsewhere). Reported with the count of exact and approximate cells, and the same paired comparisons.
- **ADR-019 (2026-12-27, M9 → RQ3a; draft for Aadil, nothing implemented or run). RQ3a: model-independent cost and fidelity of branching real agent states, by replaying recorded RQ3 traces and branching 4 ways with three mechanisms.** *Status: draft on branch `rq3a-adr`; to be decided by Aadil after the ADR-018 follow-up finishes. No code, VM or test is run for it before that.*
  *Question.* At the states a real coding agent actually reaches, what does it cost to branch into 4 copies, and are the copies faithful, for (a) cold boot + replay, (b) a full-snapshot fork, (c) a ForkVM fork? "Model-independent": no LLM is called; the agent's replies come from RQ3 logs, so cost and fidelity depend only on the recorded actions and the branching mechanism. This is the systems question behind RQ3 (what branching costs), separate from whether tree search finds more fixes.
  *Traces (frozen selection rule, applied to `results/wsl2-nested/rq3/raw` at `ee65b92`).* An IR rollout of any method, budget and seed qualifies if every one of its LLM replies is stored in full (the logs keep 2 000 characters; 1 021 of 1 170 rollouts qualify) and it has ≥ 30 requests (41 rollouts, 5 tasks). Per task, take the rollout with ≥ 1 kept edit if one exists, else the longest; ties: fewest attempts, then file name, then rollout index. Result (checked 2026-12-27 from the logs): tz-merge-with (IR-4 200k s0 r2, 32 requests, 1 kept edit), ct-lru-get (IR-4 200k s1 r2, 31, 1 kept), mi-windowed-step (IR-1 200k s1, 60, 0 kept), sc-bisect-key (IR-1 100k s0, 60, 0 kept), tl-unicode-escape (IR-4 200k s0 r2, 36, 0 kept). *Limitation, stated up front:* in 3 traces every edit was reverted, so their work-tree source returns to the task state after each attempt; their state still differs from a fresh env in byte-compiled files, test caches, git index and the guest's memory. That is why a sentinel process is added (below).
  *Replay.* Step k = the state after the k-th LLM request of the trace and the environment actions that followed it (the reproduce run belongs to step 1). Replay feeds the recorded replies, in order and with the recorded seeds, to the harness-v2.2 code through a `RecordedLLM` (no endpoint), so the harness issues the same environment actions (test runs, AST script, file writes, reverts). Pass 1 (`agent.trace_export`, Python, on one ForkVM env) records those actions as a flat script (`exec` argv and timeouts, file writes, reads) and checks that every attempt's recorded outcome and visible counts are reproduced; a trace that fails this check is replaced by the next by the rule above, and the replacement is reported. Harness bookkeeping that does not change the env (checkpoints after kept edits, LLM calls) is not in the script. Pass 2 (`forkvm-bench rq3a`, Rust, in process per ADR-008) executes the script and branches. **Sentinel:** at replay start a small guest process is started that holds a 1 MiB buffer filled from `/dev/urandom` and a counter, increments the counter once per replayed step (via a FIFO), and answers a probe with (PID, counter, SHA-256 of the buffer). It stands for live agent state that a replay cannot rebuild (a REPL, a server, a warmed cache).
  *Branch points.* Steps 1, 5, 10, 20, 30 and the trace's last step (at most 6 per trace; 30 traces-points in total). At each point the parent is branched **4 ways** with each mechanism; the parent keeps running afterwards (it is the reference).
  *Mechanisms.* (a) **cold boot + replay:** 4 fresh microVMs from the task image (cold boot, no snapshot), each replays steps 1..k from the script, run concurrently (orchestrator limit 8 VMs). (b) **full-snapshot fork:** pause the parent, Firecracker `Full` snapshot, resume; per child a full copy of the memory file (`cp --reflink=never`, the `fc-naive-full-copy` baseline) and a reflink copy of the disk, File-backed load. (c) **ForkVM fork:** `Env::checkpoint` (Diff layer, ADR-004 order) + 4 × `Node::spawn` with the default backend policy (§4.5), i.e. what the orchestrator does for `POST /envs/{id}/fork`.
  *Measures per (trace, point, mechanism).* **Latency:** from the branch call until all 4 children answer a command (agent `Ping` after PostFork), split into parent stall (time the parent is paused) and per-child ready time; for (a) boot and replay time separately. **Bytes written:** allocated blocks (`st_blocks`) of every file the branch creates on the data fs (memory files, layers, disk copies), as SPEC §4. **Memory:** per-child PSS of the Firecracker process after ready (`smaps_rollup`, SPEC §4) and the drop in host `MemAvailable` with parent + 4 children alive. **Fidelity, per child against the parent at the branch point:** (1) *files:* SHA-256 over the work tree (tracked and untracked files, plus `git status --porcelain` and the index hash) and over the harness's `/tmp` files: equal or not; (2) *live process:* sentinel alive, same PID, same counter, same buffer hash; process list (comm, argv) equal or not; (3) *next step:* replay step k+1 in the parent and in every child and compare the harness observation (test summary, edit error text) and the resulting file hash; at a trace's last step, the probe is one visible-test run. Expected by design (not results): (a) cannot reproduce the sentinel's PID and buffer; (b) and (c) should match on all three. Each mismatch is reported with its diff, not only counted. Clone identity (§6) is recorded: whether the children's `boot_id` and RNG state differ from the parent's.
  *Repetitions and statistics* (ARCHITECTURE §10 method where affordable): (b) and (c): 3 warm-up + 30 measured repetitions per (trace, point), interleaved round-robin, each from a parent re-spawned at that point (a fixed node). (a): 5 repetitions per (trace, point) (each repetition replays up to 60 steps 4 times; **deviation from §10's ≥ 30, stated for cost**). Report medians with 95 % bootstrap CIs per (trace, point, mechanism); mechanisms are compared by the ratio of medians, called different only if the CI excludes 1 (two full runs for (b) vs (c), as §10; one run for (a), stated). Fidelity is reported as counts of matching children per check, with every mismatch listed. Host label `wsl2-nested` on every figure.
  *Outputs.* `results/<host>/rq3a-<run>.csv` (one row per child per repetition) + `.meta.json` (traces, rule, commit, Firecracker version), figures via `scripts/plot.py`: latency vs step per mechanism, bytes written vs step, memory per child, fidelity table.
  *Tests before any measurement* (done = tested, ×3): `RecordedLLM` returns recorded replies and fails loudly on a request that does not match the log; trace export on a toy trace reproduces its recorded outcomes; the sentinel probe; `forkvm-bench rq3a` on a toy action script with all three mechanisms on microVMs (`FORKVM_KVM_TESTS=1`); a planted mismatch (a child whose file was changed) is reported.
  *Why this design.* It measures branching where agents actually are (states produced by real edits, test runs and reverts), not synthetic dirty-page patterns (RQ1/RQ2), and it separates branching cost from model quality, which RQ3 showed is noisy and task-limited. Cold boot + replay is the method a system without VM snapshots must use; full-snapshot fork is the naive snapshot clone; ForkVM is the proposed mechanism.
  *Rejected.* Using live LLM calls during replay (model noise; not model-independent). Synthetic traces (would not answer "real agent states"). TS traces (≤ 19 requests in RQ3, no step 20/30). Comparing against Docker/CRIU (not runnable on this host, A11; listed as not runnable as in `baselines`). More than 4-way branching (RQ1 already sweeps fan-out).
  *Cost.* New code: `RecordedLLM` + `agent.trace_export` (Python), `forkvm-bench rq3a` (Rust), tests. Runtime: dominated by (a): replaying step k costs about the trace's environment time up to k (RQ3 logs: rollout wall time minus LLM time, ≈ 1–5 min for a full trace); estimate ≈ 5 traces × 6 points × 5 repetitions × (≤ 5 min) ≈ 4–12 h for (a), < 1 h for (b) and (c), to be refined by a pilot on one trace before the full run.
  *Threats.* Traces come from one 7B model's rollouts and only 5 tasks; 3 of 5 traces revert every edit, so file divergence is small; nested virtualization inflates fault and boot costs (labelled, SPEC §7); the sentinel is a proxy for live state, not a real agent tool.
