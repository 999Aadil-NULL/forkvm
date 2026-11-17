//! `Node`: an immutable machine state (D1) — vmstate file, memory chain top,
//! disk image — and spawning envs from it (ARCHITECTURE §3.3).

use crate::env::{Env, SpawnTimings};
use crate::{util, Ctx, VmConfig};
use forkvm_pager::layer::id_hex;
use forkvm_pager::{Layer, LayerId, OwnerTable};
use std::fs;
use std::io;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the pager waits for Firecracker to connect to `uffd.sock`.
const UFFD_ACCEPT_TIMEOUT: Duration = Duration::from_secs(10);

/// How a node's memory is provided to a spawned env (D5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemBackend {
    /// A flat full memory file exists: `mem_backend {backend_type: "File"}`.
    File,
    /// Serve through the layer chain with a pager session.
    Uffd,
}

/// Snapshot type policy of `Env::checkpoint` (ADR-008: the harness pins it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SnapshotMode {
    /// D3: Full for the first checkpoint of a cold-booted env, Diff after.
    #[default]
    Auto,
    /// Full at every checkpoint (scheme S-full). Benchmarks only.
    AlwaysFull,
}

/// Per-spawn choices for `Node::spawn_with` (ADR-006, ADR-008).
#[derive(Clone, Copy, Debug)]
pub struct SpawnOptions {
    /// Record the session's first-touch fault order (Uffd only), to be
    /// harvested with `Env::take_fault_trace`.
    pub record_trace: bool,
    /// Override `ctx.pager.resolver` for this spawn (schemes S-walk/S-table).
    pub resolver: Option<forkvm_pager::Resolver>,
    /// Prefetch the node's recorded fault trace, if it has one (S-table+pf).
    pub prefetch: bool,
}

impl Default for SpawnOptions {
    fn default() -> Self {
        SpawnOptions { record_trace: false, resolver: None, prefetch: true }
    }
}

/// File holding a node's fault trace: little-endian u64 pfns (ADR-006).
pub const FAULT_TRACE_FILE: &str = "fault.trace";

/// Where `Env::checkpoint` ingests the new layer (ADR-004).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckpointOrder {
    /// ARCHITECTURE §3.2: resume the parent, then ingest (default).
    #[default]
    ResumeFirst,
    /// Ingest while the parent is paused: the pre-ADR-004 pause window. For
    /// the `ckpt-stall` benchmark's comparison only.
    IngestInPause,
}

/// Where the time of one `Env::checkpoint` went (SPEC §4 breakdown).
#[derive(Clone, Copy, Debug, Default)]
pub struct CheckpointTimings {
    pub pause: Duration,
    pub snapshot_write: Duration,
    pub disk_reflink: Duration,
    /// Whole ingest step: scan + index write + owner-table build + store insert.
    pub layer_ingest: Duration,
    /// Extent-map scan of the new memory file (0 for a Full checkpoint).
    pub scan: Duration,
    /// Writing and fsyncing the layer index.
    pub index_write: Duration,
    /// Second, checking extent scan (`Ctx::scan.verify`), else 0.
    pub scan_verify: Duration,
    /// Building the new chain's owner table from the parent's.
    pub table_build: Duration,
    pub resume: Duration,
    /// Pause request sent → resume returned ("parent stall").
    pub parent_stall: Duration,
    pub parent_post_fork: Duration,
    /// Allocated bytes (`st_blocks * 512`) of the files this checkpoint created.
    pub bytes_written: u64,
    /// Pages present in the new layer.
    pub layer_pages: u64,
    /// Data extents in the new memory file (0 for a Full checkpoint).
    pub extents: u64,
    /// `Env::checkpoint` called → `node.json` written (the node is committed).
    pub checkpoint_total: Duration,
}

/// An immutable machine state (D1).
pub struct Node {
    pub id: String,
    /// Top of this node's memory chain. The node holds one pin on it.
    pub top_layer: LayerId,
    /// Cached owner table for the chain ending at `top_layer`. A child node's
    /// table is `parent.table.child(new_layer, depth)`.
    pub table: Arc<OwnerTable>,
    /// `Some` when a flat full memory file exists for this node: the Full
    /// snapshot of a base node (D3), or the flattener's output (D5). Spawns
    /// then use the File backend.
    pub flat_mem: Option<PathBuf>,
    pub parent: Option<String>,
    pub config: VmConfig,
    /// Page-fault order recorded by a session spawned from this node, used to
    /// prefetch for later spawns (scheme S-table+pf).
    pub fault_trace: Option<Arc<Vec<u64>>>,
    /// Number of layers in the chain ending at `top_layer` (base node = 1).
    pub depth: u16,
    pub timings: CheckpointTimings,
    /// How many envs have been spawned from this node (flatten policy, D5).
    pub spawns: AtomicU32,
}

impl Node {
    pub fn dir(&self, ctx: &Ctx) -> PathBuf {
        ctx.data.join("nodes").join(&self.id)
    }

    /// D5 policy: File when a flat memory file exists, otherwise the chain.
    pub fn default_backend(&self) -> MemBackend {
        if self.flat_mem.is_some() {
            MemBackend::File
        } else {
            MemBackend::Uffd
        }
    }

    /// Persist the node's metadata next to its vmstate (`node.json`), so an
    /// orchestrator can rebuild the tree after a restart (M5).
    pub(crate) fn write_json(&self, ctx: &Ctx) -> io::Result<()> {
        let v = serde_json::json!({
            "id": self.id,
            "top_layer": id_hex(&self.top_layer),
            "parent": self.parent,
            "depth": self.depth,
            "flat_mem": self.flat_mem.as_ref().map(|p| rel_to_env_dir(ctx, p)),
            "config": {"vcpus": self.config.vcpus, "mem_mib": self.config.mem_mib, "boot_args": self.config.boot_args},
            // Host-crash guard (ARCHITECTURE §3.5): recovery serves a node
            // from another boot only if synced.json lists it.
            "boot_id": crate::recover::boot_id()?,
        });
        let dir = self.dir(ctx);
        let tmp = dir.join("node.json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(&v).map_err(io::Error::other)?)?;
        fs::rename(tmp, dir.join("node.json"))
    }

    /// Start a new env from this node (ARCHITECTURE §3.3). Sequence:
    /// 1. `mkdir envs/<eid>`; reflink `nodes/<nid>/rootfs.ext4` → `envs/<eid>/rootfs.ext4`
    /// 2. Uffd backend only: bind `envs/<eid>/uffd.sock`; on a helper thread call
    ///    `forkvm_pager::fc::serve_firecracker(&listener, 10 s, store.chain(top_layer), Some(table), cfg)`
    /// 3. spawn `firecracker --api-sock api.sock` with cwd = env dir
    /// 4. `PUT /snapshot/load {"snapshot_path": "../../nodes/<nid>/vmstate",
    ///    "mem_backend": {"backend_type": "File", "backend_path": "<flat mem, relative>"}
    ///                 | {"backend_type": "Uffd", "backend_path": "uffd.sock"},
    ///    "track_dirty_pages": true, "clock_realtime": true, "resume_vm": true}`
    /// 5. join the helper thread to obtain the `Session`; optionally `session.prefetch(trace)`;
    ///    `store.pin(top_layer)` on behalf of the env (I6)
    /// 6. agent `PostFork {env_id, realtime_ns: now, entropy: 32 random bytes}`
    pub fn spawn(&self, ctx: &Ctx, backend: MemBackend) -> io::Result<Env> {
        self.spawn_with(ctx, backend, &SpawnOptions::default())
    }

    /// `spawn` with per-spawn trace recording, resolver and prefetch choices.
    pub fn spawn_with(&self, ctx: &Ctx, backend: MemBackend, opts: &SpawnOptions) -> io::Result<Env> {
        let id = util::new_id()?;
        let dir = ctx.data.join("envs").join(&id);
        fs::create_dir_all(&dir)?;
        let t_start = Instant::now();
        let mut env =
            match Env::spawn_process(ctx, id, dir.clone(), self.dir(ctx).join("rootfs.ext4"), self.config.clone()) {
                Ok(env) => env,
                Err(e) => {
                    let _ = fs::remove_dir_all(&dir);
                    return Err(e);
                }
            };
        match self.load_into(ctx, &mut env, backend, opts, t_start) {
            Ok(()) => {
                self.spawns.fetch_add(1, Ordering::Relaxed);
                Ok(env)
            }
            Err(e) => {
                let log = env.log_tail(20);
                let id = env.id.clone();
                let _ = env.destroy(ctx);
                Err(io::Error::new(
                    e.kind(),
                    format!("spawn of env {id} from node {} failed: {e}\n--- fc.log tail ---\n{log}", self.id),
                ))
            }
        }
    }

    fn load_into(
        &self,
        ctx: &Ctx,
        env: &mut Env,
        backend: MemBackend,
        opts: &SpawnOptions,
        t_start: Instant,
    ) -> io::Result<()> {
        let api = env.api();
        api.wait_ready(Duration::from_secs(5))?;
        let mut timings = SpawnTimings { process_start: t_start.elapsed(), ..Default::default() };
        let vmstate = format!("../../nodes/{}/vmstate", self.id);

        // I6: the env pins its spawn node's top layer for its whole life, and
        // separately pins its current chain top (the same layer for now).
        // Taken before the load so the chain cannot be reclaimed under us;
        // `Env::destroy` releases whatever the env records.
        {
            let mut store = ctx.lock_store()?;
            store.pin(&self.top_layer)?;
            env.spawn_pin = Some(self.top_layer);
            store.pin(&self.top_layer)?;
            env.chain_top = Some(self.top_layer);
        }
        env.node = Some(self.id.clone());
        env.table = Some(self.table.clone());
        env.depth = self.depth;

        let t = Instant::now();
        match backend {
            MemBackend::File => {
                let flat = self.flat_mem.as_ref().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("node {} has no flat memory file; use the Uffd backend", self.id),
                    )
                })?;
                api.snapshot_load(&vmstate, "File", &rel_to_env_dir(ctx, flat), true)?;
            }
            MemBackend::Uffd => {
                let listener = UnixListener::bind(env.dir.join("uffd.sock"))?;
                let chain = ctx.lock_store()?.chain(&self.top_layer)?;
                let table = self.table.clone();
                let mut cfg = ctx.pager.clone();
                cfg.record_trace |= opts.record_trace;
                if let Some(r) = opts.resolver {
                    cfg.resolver = r;
                }
                let helper = std::thread::Builder::new().name("forkvm-uffd-accept".into()).spawn(move || {
                    forkvm_pager::fc::serve_firecracker(&listener, UFFD_ACCEPT_TIMEOUT, chain, Some(table), cfg)
                })?;
                // Firecracker connects to uffd.sock during this call; with
                // resume_vm the guest may fault before it returns, and the
                // session started by the helper thread serves those faults.
                // On failure the helper ends by itself (accept timeout, or
                // its session stops when the Firecracker process is killed).
                api.snapshot_load(&vmstate, "Uffd", "uffd.sock", true)?;
                let session = helper.join().map_err(|_| io::Error::other("uffd accept thread panicked"))??;
                if let Some(trace) = self.fault_trace.as_ref().filter(|_| opts.prefetch) {
                    session.prefetch(trace)?;
                }
                env.session = Some(session);
            }
        }
        timings.snapshot_load = t.elapsed();

        let t = Instant::now();
        if ctx.post_fork_on_spawn {
            env.post_fork()?;
        } else {
            env.ping()?;
        }
        timings.first_reply = t.elapsed();
        env.timings = timings;
        Ok(())
    }

    /// Store `trace` as this node's fault trace (ADR-006): in memory, and in
    /// `nodes/<nid>/fault.trace` (temp + rename; optional, not part of I7).
    /// Later Uffd spawns prefetch it unless `SpawnOptions::prefetch` is off.
    pub fn set_fault_trace(&mut self, ctx: &Ctx, trace: Vec<u64>) -> io::Result<()> {
        let bytes: Vec<u8> = trace.iter().flat_map(|p| p.to_le_bytes()).collect();
        let path = self.dir(ctx).join(FAULT_TRACE_FILE);
        let tmp = path.with_extension("trace.tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(tmp, path)?;
        self.fault_trace = Some(Arc::new(trace));
        Ok(())
    }

    /// D5 policy check: flatten when the node has been spawned from at least
    /// `policy.fanout` times or its chain is deeper than `policy.depth`.
    pub fn needs_flatten(&self, policy: &FlattenPolicy) -> bool {
        self.flat_mem.is_none() && (self.spawns.load(Ordering::Relaxed) >= policy.fanout || self.depth > policy.depth)
    }

    /// First half of flattening (slow, O(guest memory), needs only `&self`
    /// so spawns from the node can continue): materialise the chain into a
    /// new flat memory file and register it as a new base layer. The returned
    /// layer is in the store with one pin, which [`Node::adopt_flat`] hands
    /// to the node.
    pub fn prepare_flat(&self, ctx: &Ctx) -> io::Result<FlatLayer> {
        let chain = ctx.lock_store()?.chain(&self.top_layer)?;
        let id = forkvm_pager::layer::new_id()?;
        let (mem, idx) = (ctx.layer_mem_path(&id), ctx.layer_idx_path(&id));
        let tmp = mem.with_extension("mem.tmp");
        let built = (|| {
            chain.materialize(&tmp)?;
            fs::rename(&tmp, &mem)?;
            let layer = Arc::new(Layer::ingest_full(&mem, &idx, id)?);
            ctx.lock_store()?.insert(layer)
        })();
        if let Err(e) = built {
            for f in [&tmp, &mem, &idx] {
                let _ = fs::remove_file(f);
            }
            return Err(e);
        }
        Ok(FlatLayer { id, mem, source_top: self.top_layer, mem_pages: chain.mem_pages() })
    }

    /// Second half (fast): the node becomes a base for its subtree. Its top
    /// layer is replaced by the flat layer, later spawns use the File
    /// backend, and the node's pin on the old chain is released (the old
    /// layers stay while envs or other nodes still pin them, I5/I6).
    pub fn adopt_flat(&mut self, ctx: &Ctx, flat: FlatLayer) -> io::Result<()> {
        if flat.source_top != self.top_layer {
            ctx.unpin_layer(&flat.id)?;
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "flat layer was prepared from a different chain top",
            ));
        }
        let old = std::mem::replace(&mut self.top_layer, flat.id);
        self.table = Arc::new(OwnerTable::base(flat.mem_pages));
        self.depth = 1;
        self.flat_mem = Some(flat.mem);
        self.fault_trace = None;
        // ADR-006: a flattened node spawns File-backed and needs no trace.
        match fs::remove_file(self.dir(ctx).join(FAULT_TRACE_FILE)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        self.write_json(ctx)?;
        ctx.unpin_layer(&old)
    }

    /// `prepare_flat` + `adopt_flat` in one call.
    pub fn flatten(&mut self, ctx: &Ctx) -> io::Result<()> {
        let flat = self.prepare_flat(ctx)?;
        self.adopt_flat(ctx, flat)
    }

    /// Remove `node.json` first (un-commit, I7), then unpin `top_layer` and
    /// unlink the files of every reclaimed layer
    /// (`forkvm_pager::store::remove_files`), then remove `nodes/<nid>/`. A
    /// crash after the first step leaves an uncommitted node dir, which
    /// recovery deletes together with its now unreferenced layers (§3.5).
    pub fn drop_node(self, ctx: &Ctx) -> io::Result<()> {
        match fs::remove_file(self.dir(ctx).join("node.json")) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        ctx.unpin_layer(&self.top_layer)?;
        match fs::remove_dir_all(self.dir(ctx)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            r => r,
        }
    }
}

/// When the flattener materialises a node (ARCHITECTURE §4.5).
#[derive(Clone, Copy, Debug)]
pub struct FlattenPolicy {
    /// Flatten once the node has been spawned from this many times.
    pub fanout: u32,
    /// Flatten once the node's chain is deeper than this.
    pub depth: u16,
}

impl Default for FlattenPolicy {
    fn default() -> Self {
        FlattenPolicy { fanout: 8, depth: 16 }
    }
}

/// Output of [`Node::prepare_flat`]: a new FULL base layer holding the
/// node's resolved memory.
#[derive(Debug)]
pub struct FlatLayer {
    id: LayerId,
    mem: PathBuf,
    source_top: LayerId,
    mem_pages: u64,
}

/// Background flattener (D5): a worker thread that materialises submitted
/// nodes without blocking spawns from them (read lock while materialising,
/// write lock only to swap the node's top layer).
pub struct Flattener {
    tx: Option<std::sync::mpsc::Sender<Arc<std::sync::RwLock<Node>>>>,
    worker: Option<std::thread::JoinHandle<()>>,
    pub policy: FlattenPolicy,
}

impl Flattener {
    pub fn start(ctx: Arc<Ctx>, policy: FlattenPolicy) -> io::Result<Flattener> {
        let (tx, rx) = std::sync::mpsc::channel::<Arc<std::sync::RwLock<Node>>>();
        let worker = std::thread::Builder::new().name("forkvm-flattener".into()).spawn(move || {
            for node in rx {
                let prepared = match node.read() {
                    Ok(n) if n.flat_mem.is_none() => n.prepare_flat(&ctx),
                    _ => continue,
                };
                let done = prepared.and_then(|flat| match node.write() {
                    Ok(mut n) => n.adopt_flat(&ctx, flat),
                    Err(_) => Err(io::Error::other("node lock poisoned")),
                });
                if let Err(e) = done {
                    eprintln!("forkvm-flattener: {e}");
                }
            }
        })?;
        Ok(Flattener { tx: Some(tx), worker: Some(worker), policy })
    }

    /// Queue `node` if the policy says so. Returns whether it was queued.
    pub fn maybe_submit(&self, node: &Arc<std::sync::RwLock<Node>>) -> bool {
        let wanted = node.read().map(|n| n.needs_flatten(&self.policy)).unwrap_or(false);
        wanted && self.tx.as_ref().is_some_and(|tx| tx.send(node.clone()).is_ok())
    }

    /// Finish queued work and stop the worker.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        drop(self.tx.take());
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

impl Drop for Flattener {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Path of a file under `$FORKVM_DATA` as seen from an env dir (D2), e.g.
/// `../../layers/<id>.mem`. Paths outside the data dir are returned as is.
pub(crate) fn rel_to_env_dir(ctx: &Ctx, path: &Path) -> String {
    match path.strip_prefix(&ctx.data) {
        Ok(rel) => format!("../../{}", rel.display()),
        Err(_) => path.display().to_string(),
    }
}

/// Allocated bytes of a file (`st_blocks * 512`), 0 if it does not exist.
pub(crate) fn allocated_bytes(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).map(|m| m.blocks() * 512).unwrap_or(0)
}

/// Used by `Env::checkpoint`: register the memory file Firecracker just wrote
/// as a layer (D6) and return it with the owner table of the new chain. Fills
/// the `scan`, `index_write`, `table_build` and `extents` fields of `tm`.
pub(crate) fn ingest_layer(
    ctx: &Ctx,
    id: LayerId,
    parent: Option<(LayerId, &OwnerTable, u16)>,
    mem_pages: u64,
    tm: &mut CheckpointTimings,
) -> io::Result<(Arc<Layer>, Arc<OwnerTable>)> {
    let (mem, idx) = (ctx.layer_mem_path(&id), ctx.layer_idx_path(&id));
    match parent {
        None => {
            let t = Instant::now();
            let layer = Layer::ingest_full(&mem, &idx, id)?;
            tm.index_write = t.elapsed();
            if layer.mem_pages() != mem_pages {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("full snapshot holds {} pages, expected {mem_pages}", layer.mem_pages()),
                ));
            }
            Ok((Arc::new(layer), Arc::new(OwnerTable::base(mem_pages))))
        }
        Some((pid, ptable, depth)) => {
            let (layer, st) = Layer::ingest_sparse_with(&mem, &idx, id, pid, mem_pages, ctx.scan)?;
            tm.scan = st.scan;
            tm.scan_verify = st.verify;
            tm.index_write = st.index_write;
            tm.extents = st.extents;
            // The new layer sits at chain index `depth` (old chain length).
            let t = Instant::now();
            let table = ptable.child(&layer, depth);
            tm.table_build = t.elapsed();
            Ok((Arc::new(layer), Arc::new(table)))
        }
    }
}
