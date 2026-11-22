//! Orchestrator state: env table, node tree, image base nodes, per-env
//! mutex (D4), live-env semaphore, flattener wiring (D5), startup recovery.
//!
//! Every VMM call blocks, so it runs inside `spawn_blocking`.

use crate::error::ApiError;
use forkvm_vmm::{
    CheckpointTimings, Ctx, Env, ExecResult, FlattenPolicy, Flattener, MemBackend, Node, Quarantined, SpawnTimings,
    VmConfig,
};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Used when an exec request names no `timeout_ms`, so a stuck command cannot
/// hold an env's mutex forever. `timeout_ms: 0` still means "no timeout".
pub const DEFAULT_EXEC_TIMEOUT_MS: u64 = 120_000;
/// Size cap of one file route request (ADR-011); below `MAX_FRAME`.
pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
/// Marker file in a node dir naming the image whose base node it is (D3).
const IMAGE_BASE_MARKER: &str = "image_base";

pub struct OrchConfig {
    pub max_live_envs: usize,
    pub vm: VmConfig,
    pub flatten: FlattenPolicy,
    /// Seconds between background syncs of the data dir (`syncfs` +
    /// `synced.json`, ADR-010); 0 disables them (benchmarks).
    pub sync_interval_s: u64,
}

impl Default for OrchConfig {
    fn default() -> Self {
        OrchConfig {
            max_live_envs: 16,
            vm: VmConfig::new(2, 512),
            flatten: FlattenPolicy::default(),
            sync_interval_s: 30,
        }
    }
}

struct EnvSlot {
    pid: u32,
    /// Node the env currently descends from (for `/tree`).
    node: Mutex<Option<String>>,
    /// The per-env mutex (D4). `None` once the env is being destroyed.
    env: Arc<tokio::sync::Mutex<Option<Env>>>,
    /// One slot of `max_live_envs`, released when the env is gone.
    _permit: OwnedSemaphorePermit,
}

struct NodeSlot {
    node: Arc<RwLock<Node>>,
    /// `Some(image)` for an image's base node; such nodes cannot be deleted.
    image_base: Option<String>,
}

#[derive(Default, Clone, Copy, Serialize)]
struct Latency {
    count: u64,
    mean_ms: f64,
    last_ms: f64,
    max_ms: f64,
}

#[derive(Default)]
struct Stats {
    counters: BTreeMap<&'static str, u64>,
    latency: BTreeMap<&'static str, Latency>,
}

impl Stats {
    fn count(&mut self, key: &'static str) {
        *self.counters.entry(key).or_default() += 1;
    }

    fn time(&mut self, key: &'static str, d: Duration) {
        let ms = d.as_secs_f64() * 1000.0;
        let l = self.latency.entry(key).or_default();
        l.mean_ms = (l.mean_ms * l.count as f64 + ms) / (l.count + 1) as f64;
        l.count += 1;
        l.last_ms = ms;
        l.max_ms = l.max_ms.max(ms);
    }

    fn checkpoint(&mut self, t: &CheckpointTimings) {
        self.time("checkpoint.pause", t.pause);
        self.time("checkpoint.snapshot_write", t.snapshot_write);
        self.time("checkpoint.disk_reflink", t.disk_reflink);
        self.time("checkpoint.layer_ingest", t.layer_ingest);
        self.time("checkpoint.scan", t.scan);
        self.time("checkpoint.index_write", t.index_write);
        self.time("checkpoint.table_build", t.table_build);
        self.time("checkpoint.total", t.checkpoint_total);
        self.time("checkpoint.resume", t.resume);
        self.time("checkpoint.parent_stall", t.parent_stall);
        self.time("checkpoint.parent_post_fork", t.parent_post_fork);
    }

    fn spawn(&mut self, t: &SpawnTimings) {
        self.time("spawn.process_start", t.process_start);
        self.time("spawn.snapshot_load", t.snapshot_load);
        self.time("spawn.first_reply", t.first_reply);
    }
}

pub struct Orch {
    ctx: Arc<Ctx>,
    cfg: OrchConfig,
    envs: Mutex<HashMap<String, Arc<EnvSlot>>>,
    nodes: Mutex<HashMap<String, Arc<NodeSlot>>>,
    /// image name → id of its base node.
    image_bases: Mutex<HashMap<String, String>>,
    /// Serialises the one-time cold boot of each image.
    image_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    live: Arc<Semaphore>,
    flattener: Flattener,
    stats: Mutex<Stats>,
    /// Committed nodes the startup recovery did not serve (§3.5). Nothing of
    /// them is deleted; an operator must resolve them.
    quarantined: Vec<Quarantined>,
    /// Exclusive `flock` on `<data>/orch.lock`, held for the process's life.
    _lock: fs::File,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f).await.map_err(|e| ApiError::internal(format!("blocking task failed: {e}")))
}

/// Image names become path components; keep them boring.
fn valid_image_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// SIGKILL every firecracker process whose cwd is under `envs_dir` (left by a
/// previous orchestrator) and wait until they are gone.
fn kill_stray_firecrackers(envs_dir: &Path) -> io::Result<usize> {
    let mut pids = Vec::new();
    for entry in fs::read_dir("/proc")?.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else { continue };
        let Ok(cwd) = fs::read_link(entry.path().join("cwd")) else { continue };
        let Ok(exe) = fs::read_link(entry.path().join("exe")) else { continue };
        let is_fc = exe.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("firecracker"));
        if is_fc && cwd.starts_with(envs_dir) {
            // SAFETY: plain kill(2) on a pid we just read from /proc.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            pids.push(pid);
        }
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while pids.iter().any(|pid| Path::new(&format!("/proc/{pid}")).exists()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(pids.len())
}

/// Take the exclusive lock that makes one process the owner of a data dir
/// (an orchestrator, or `discard-quarantined`). Fails at once if another
/// process holds it. Released when the process exits, however it exits.
pub fn lock_data_dir(data: &Path) -> io::Result<fs::File> {
    use std::os::fd::AsRawFd;
    let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(data.join("orch.lock"))?;
    // SAFETY: flock(2) on a valid fd.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let e = io::Error::last_os_error();
        return Err(io::Error::new(e.kind(), format!("{} is in use by another orchestrator ({e})", data.display())));
    }
    Ok(f)
}

/// `forkvm-orch discard-quarantined`: run the startup recovery on `ctx.data`
/// (under the data-dir lock) and delete the node dirs of every quarantined
/// node (ADR-010). Their layers are reclaimed by the next orchestrator start,
/// once nothing is quarantined. Returns the discarded nodes.
pub fn discard_quarantined(ctx: &Ctx) -> io::Result<Vec<Quarantined>> {
    let _lock = lock_data_dir(&ctx.data)?;
    let envs_dir = ctx.data.join("envs");
    fs::create_dir_all(&envs_dir)?;
    let killed = kill_stray_firecrackers(&envs_dir.canonicalize()?)?;
    if killed > 0 {
        eprintln!("forkvm-orch: killed {killed} stray firecracker(s)");
    }
    for entry in fs::read_dir(&envs_dir)?.flatten() {
        fs::remove_dir_all(entry.path())?;
    }
    let recovery = forkvm_vmm::recover(ctx)?;
    let mut discarded = Vec::new();
    for q in recovery.quarantined {
        let dir = ctx.data.join("nodes").join(&q.id);
        match fs::remove_dir_all(&dir) {
            Ok(()) => discarded.push(q),
            Err(e) => eprintln!("forkvm-orch: could not delete {}: {e}", dir.display()),
        }
    }
    Ok(discarded)
}

fn check_guest_path(path: &str) -> Result<(), ApiError> {
    if !path.starts_with('/') || path.contains('\0') {
        return Err(ApiError::bad_request(format!("path must be absolute: {path:?}")));
    }
    Ok(())
}

/// Map a file-route failure to a status. The agent reports guest I/O errors
/// as text (`agent error (io): … (os error N)`), so the errno is matched in
/// the message: ENOENT → 404, EISDIR/ENOTDIR → 400, the cap → 413.
fn file_error(path: &str, e: io::Error) -> ApiError {
    let msg = e.to_string();
    if e.kind() == io::ErrorKind::FileTooLarge {
        ApiError::too_large(msg)
    } else if msg.contains("(os error 2)") {
        ApiError::not_found(format!("no such file in the guest: {path}"))
    } else if msg.contains("(os error 21)") || msg.contains("(os error 20)") {
        ApiError::bad_request(msg)
    } else {
        ApiError::internal(msg)
    }
}

/// I8: an env whose earlier checkpoint failed after `snapshot/create` can
/// still exec but must not be checkpointed or forked; that is a conflict with
/// the env's state (HTTP 409), not a server error.
fn checked_chain(env: &mut Env) -> Result<&mut Env, ApiError> {
    if env.chain_broken() {
        return Err(ApiError::conflict(format!(
            "env {} cannot be checkpointed or forked: an earlier checkpoint failed after snapshot/create (I8); destroy it",
            env.id
        )));
    }
    Ok(env)
}

/// Spawn `n` envs from `node` in parallel (bounded by `ctx.max_parallel_spawns`).
/// All or nothing: on a failure the envs already started are destroyed.
fn spawn_many(ctx: &Ctx, node: &Node, n: usize) -> io::Result<Vec<Env>> {
    let backend: MemBackend = node.default_backend();
    let mut envs = Vec::with_capacity(n);
    let mut first_err = None;
    let mut left = n;
    while left > 0 && first_err.is_none() {
        let batch = left.min(ctx.max_parallel_spawns.max(1));
        left -= batch;
        let results: Vec<io::Result<Env>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..batch).map(|_| s.spawn(|| node.spawn(ctx, backend))).collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|_| Err(io::Error::other("spawn thread panicked"))))
                .collect()
        });
        for r in results {
            match r {
                Ok(env) => envs.push(env),
                Err(e) => first_err = first_err.or(Some(e)),
            }
        }
    }
    match first_err {
        None => Ok(envs),
        Some(e) => {
            for env in envs {
                let _ = env.destroy(ctx);
            }
            Err(e)
        }
    }
}

impl Orch {
    /// Blocking startup (ARCHITECTURE §3.5): kill stray Firecracker
    /// processes, clear `envs/`, then `forkvm_vmm::recover` (serve committed
    /// nodes, delete uncommitted leftovers, quarantine what cannot be
    /// vouched for, reclaim unreferenced layers only if nothing was
    /// quarantined).
    pub fn start(ctx: Ctx, cfg: OrchConfig) -> io::Result<Arc<Orch>> {
        for d in ["images", "layers", "nodes", "envs"] {
            fs::create_dir_all(ctx.data.join(d))?;
        }
        let data_lock = lock_data_dir(&ctx.data)?;
        let envs_dir = ctx.data.join("envs").canonicalize()?;
        let killed = kill_stray_firecrackers(&envs_dir)?;
        let mut removed = 0;
        for entry in fs::read_dir(&envs_dir)?.flatten() {
            fs::remove_dir_all(entry.path())?;
            removed += 1;
        }
        let recovery = forkvm_vmm::recover(&ctx)?;
        let quarantined = recovery.quarantined;
        let mut nodes = HashMap::new();
        let mut image_bases = HashMap::new();
        for node in recovery.nodes {
            let image_base =
                fs::read_to_string(node.dir(&ctx).join(IMAGE_BASE_MARKER)).ok().map(|s| s.trim().to_string());
            if let Some(image) = &image_base {
                image_bases.insert(image.clone(), node.id.clone());
            }
            nodes.insert(node.id.clone(), Arc::new(NodeSlot { node: Arc::new(RwLock::new(node)), image_base }));
        }
        eprintln!(
            "forkvm-orch: startup: killed {killed} stray firecracker(s), removed {removed} stale env dir(s), recovered {} node(s), {} layer(s); deleted {} uncommitted leftover(s); quarantined {} node(s); reclaimed {} layer(s){}",
            nodes.len(),
            ctx.store.lock().map(|s| s.len()).unwrap_or(0),
            recovery.deleted.len(),
            quarantined.len(),
            recovery.reclaimed_layers,
            if recovery.reclaim_skipped { " (reclaim skipped: quarantined nodes)" } else { "" }
        );
        let ctx = Arc::new(ctx);
        let flattener = Flattener::start(ctx.clone(), cfg.flatten)?;
        Ok(Arc::new(Orch {
            live: Arc::new(Semaphore::new(cfg.max_live_envs)),
            ctx,
            cfg,
            envs: Mutex::new(HashMap::new()),
            nodes: Mutex::new(nodes),
            image_bases: Mutex::new(image_bases),
            image_locks: Mutex::new(HashMap::new()),
            flattener,
            stats: Mutex::new(Stats::default()),
            quarantined,
            _lock: data_lock,
        }))
    }

    fn permits(&self, n: usize) -> Result<Vec<OwnedSemaphorePermit>, ApiError> {
        (0..n)
            .map(|_| self.live.clone().try_acquire_owned())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| ApiError::too_many(format!("max_live_envs ({}) reached", self.cfg.max_live_envs)))
    }

    fn env_slot(&self, id: &str) -> Result<Arc<EnvSlot>, ApiError> {
        lock(&self.envs).get(id).cloned().ok_or_else(|| ApiError::not_found(format!("no env {id}")))
    }

    fn node_slot(&self, id: &str) -> Result<Arc<NodeSlot>, ApiError> {
        lock(&self.nodes).get(id).cloned().ok_or_else(|| ApiError::not_found(format!("no node {id}")))
    }

    fn register_env(&self, env: Env, permit: OwnedSemaphorePermit) -> String {
        let id = env.id.clone();
        lock(&self.stats).spawn(&env.timings);
        let slot = EnvSlot {
            pid: env.pid,
            node: Mutex::new(env.node.clone()),
            env: Arc::new(tokio::sync::Mutex::new(Some(env))),
            _permit: permit,
        };
        lock(&self.envs).insert(id.clone(), Arc::new(slot));
        id
    }

    /// Add a node to the tree and hand it to the flattener if the policy
    /// (fanout or depth, D5) already asks for it.
    fn register_node(&self, node: Node, image_base: Option<String>) -> Arc<NodeSlot> {
        lock(&self.stats).checkpoint(&node.timings);
        let id = node.id.clone();
        let slot = Arc::new(NodeSlot { node: Arc::new(RwLock::new(node)), image_base });
        lock(&self.nodes).insert(id, slot.clone());
        self.maybe_flatten(&slot);
        slot
    }

    fn maybe_flatten(&self, slot: &NodeSlot) {
        if self.flattener.maybe_submit(&slot.node) {
            lock(&self.stats).count("flatten_submitted");
        }
    }

    /// The image's base node (D3), cold-booting and checkpointing the image
    /// the first time it is used.
    async fn image_base(&self, image: &str) -> Result<Arc<NodeSlot>, ApiError> {
        if !valid_image_name(image) {
            return Err(ApiError::bad_request(format!("invalid image name {image:?}")));
        }
        let image_lock = lock(&self.image_locks).entry(image.to_string()).or_default().clone();
        let _guard = image_lock.lock().await;
        let known = lock(&self.image_bases).get(image).cloned();
        if let Some(id) = known {
            if let Ok(slot) = self.node_slot(&id) {
                return Ok(slot);
            }
        }
        if !self.ctx.data.join("images").join(image).join("rootfs.ext4").is_file() {
            return Err(ApiError::not_found(format!("no image {image}")));
        }
        let (ctx, vm, name) = (self.ctx.clone(), self.cfg.vm.clone(), image.to_string());
        let node = blocking(move || {
            let mut env = Env::create(&ctx, &name, &vm)?;
            let node = env.checkpoint(&ctx);
            let destroyed = env.destroy(&ctx);
            let node = node?;
            destroyed?;
            fs::write(node.dir(&ctx).join(IMAGE_BASE_MARKER), &name)?;
            Ok::<_, io::Error>(node)
        })
        .await??;
        lock(&self.stats).count("image_cold_boots");
        lock(&self.image_bases).insert(image.to_string(), node.id.clone());
        let slot = self.register_node(node, Some(image.to_string()));
        // Host-crash guard (§3.5): an image base node is long-lived, so make
        // it (and every other node so far) durable now.
        self.sync_nodes().await;
        Ok(slot)
    }

    pub async fn create_env(&self, image: &str) -> Result<String, ApiError> {
        let mut permits = self.permits(1)?;
        let base = self.image_base(image).await?;
        let mut ids = self.spawn_from(&base, &mut permits, 1).await?;
        lock(&self.stats).count("envs_created");
        Ok(ids.remove(0))
    }

    async fn spawn_from(
        &self,
        slot: &Arc<NodeSlot>,
        permits: &mut Vec<OwnedSemaphorePermit>,
        n: usize,
    ) -> Result<Vec<String>, ApiError> {
        let (ctx, node) = (self.ctx.clone(), slot.node.clone());
        let envs = blocking(move || {
            let node = node.read().map_err(|_| io::Error::other("node lock poisoned"))?;
            spawn_many(&ctx, &node, n)
        })
        .await??;
        let ids = envs.into_iter().zip(permits.drain(..)).map(|(env, permit)| self.register_env(env, permit)).collect();
        self.maybe_flatten(slot);
        Ok(ids)
    }

    pub async fn spawn(&self, node_id: &str, n: usize) -> Result<Vec<String>, ApiError> {
        let slot = self.node_slot(node_id)?;
        let mut permits = self.permits(n)?;
        let t = Instant::now();
        let ids = self.spawn_from(&slot, &mut permits, n).await?;
        let mut stats = lock(&self.stats);
        stats.count("spawns");
        stats.time("spawn.total", t.elapsed());
        Ok(ids)
    }

    /// Exec waits for the env's mutex (D4: exec and fork are serialised).
    pub async fn exec(
        &self,
        id: &str,
        argv: Vec<String>,
        cwd: Option<String>,
        env: BTreeMap<String, String>,
        timeout_ms: Option<u64>,
    ) -> Result<ExecResult, ApiError> {
        if argv.is_empty() {
            return Err(ApiError::bad_request("argv must not be empty".into()));
        }
        let slot = self.env_slot(id)?;
        let guard = slot.env.clone().lock_owned().await;
        let gone = format!("env {id} was destroyed");
        let t = Instant::now();
        let result = blocking(move || match guard.as_ref() {
            Some(e) => {
                e.exec_full(argv, cwd, env, timeout_ms.unwrap_or(DEFAULT_EXEC_TIMEOUT_MS), None).map_err(ApiError::from)
            }
            None => Err(ApiError::not_found(gone)),
        })
        .await??;
        let mut stats = lock(&self.stats);
        stats.count("execs");
        stats.time("exec.total", t.elapsed());
        Ok(result)
    }

    /// `GET /envs/{id}/files` (ADR-011): waits for the env mutex like exec.
    pub async fn read_file(&self, id: &str, path: String) -> Result<Vec<u8>, ApiError> {
        check_guest_path(&path)?;
        let slot = self.env_slot(id)?;
        let guard = slot.env.clone().lock_owned().await;
        let gone = format!("env {id} was destroyed");
        let data = blocking(move || match guard.as_ref() {
            Some(e) => e.read_file_limited(&path, MAX_FILE_BYTES).map_err(|e| file_error(&path, e)),
            None => Err(ApiError::not_found(gone)),
        })
        .await??;
        lock(&self.stats).count("file_reads");
        Ok(data)
    }

    /// `PUT /envs/{id}/files` (ADR-011): create/truncate with `mode`.
    pub async fn write_file(&self, id: &str, path: String, mode: u32, data: Vec<u8>) -> Result<(), ApiError> {
        check_guest_path(&path)?;
        if data.len() > MAX_FILE_BYTES {
            return Err(ApiError::too_large(format!("{} bytes exceeds the {MAX_FILE_BYTES}-byte cap", data.len())));
        }
        let slot = self.env_slot(id)?;
        let guard = slot.env.clone().lock_owned().await;
        let gone = format!("env {id} was destroyed");
        blocking(move || match guard.as_ref() {
            Some(e) => e.write_file(&path, mode, &data).map_err(|e| file_error(&path, e)),
            None => Err(ApiError::not_found(gone)),
        })
        .await??;
        lock(&self.stats).count("file_writes");
        Ok(())
    }

    /// `--prewarm` (ADR-011): make sure each image has a base node before the
    /// listener opens. Images with a recovered base node cost nothing.
    pub async fn prewarm(&self, images: &[String]) -> Result<(), ApiError> {
        for image in images {
            self.image_base(image).await?;
        }
        Ok(())
    }

    /// The env's mutex for a snapshot operation. D4: a snapshot resets the
    /// env's vsock connections, so it is rejected (409) while an exec runs.
    fn lock_for_snapshot(
        &self,
        id: &str,
        slot: &EnvSlot,
    ) -> Result<tokio::sync::OwnedMutexGuard<Option<Env>>, ApiError> {
        slot.env.clone().try_lock_owned().map_err(|_| {
            lock(&self.stats).count("snapshot_conflicts");
            ApiError::conflict(format!("env {id} is busy (an exec, fork or checkpoint is in progress)"))
        })
    }

    pub async fn checkpoint(&self, id: &str) -> Result<String, ApiError> {
        let slot = self.env_slot(id)?;
        let mut guard = self.lock_for_snapshot(id, &slot)?;
        let (ctx, gone) = (self.ctx.clone(), format!("env {id} was destroyed"));
        let node = blocking(move || match guard.as_mut() {
            Some(env) => checked_chain(env)?.checkpoint(&ctx).map_err(ApiError::from),
            None => Err(ApiError::not_found(gone)),
        })
        .await??;
        *lock(&slot.node) = Some(node.id.clone());
        lock(&self.stats).count("checkpoints");
        let node_id = node.id.clone();
        self.register_node(node, None);
        Ok(node_id)
    }

    pub async fn fork(&self, id: &str, n: usize, keep_parent: bool) -> Result<(String, Vec<String>), ApiError> {
        let slot = self.env_slot(id)?;
        let mut guard = self.lock_for_snapshot(id, &slot)?;
        let permits = self.permits(n)?;
        let (ctx, gone) = (self.ctx.clone(), format!("env {id} was destroyed"));
        let t = Instant::now();
        let (guard, forked) = blocking(move || {
            let r = match guard.as_mut() {
                Some(env) => checked_chain(env).and_then(|env| env.fork(&ctx, n).map_err(ApiError::from)),
                None => Err(ApiError::not_found(gone)),
            };
            (guard, r)
        })
        .await?;
        let (node, children) = forked?;
        let node_id = node.id.clone();
        *lock(&slot.node) = Some(node_id.clone());
        let child_ids: Vec<String> =
            children.into_iter().zip(permits).map(|(env, permit)| self.register_env(env, permit)).collect();
        {
            let mut stats = lock(&self.stats);
            stats.count("forks");
            stats.time("fork.total", t.elapsed());
        }
        self.register_node(node, None);
        if keep_parent {
            drop(guard);
        } else {
            lock(&self.envs).remove(id);
            self.destroy_locked(guard).await?;
        }
        Ok((node_id, child_ids))
    }

    async fn destroy_locked(&self, mut guard: tokio::sync::OwnedMutexGuard<Option<Env>>) -> Result<(), ApiError> {
        let ctx = self.ctx.clone();
        blocking(move || match guard.take() {
            Some(env) => env.destroy(&ctx),
            None => Ok(()),
        })
        .await??;
        lock(&self.stats).count("envs_destroyed");
        Ok(())
    }

    /// Destroy an env. If it is busy (an exec is running), its Firecracker
    /// process is killed first so the operation in flight fails fast.
    pub async fn delete_env(&self, id: &str) -> Result<(), ApiError> {
        let slot = lock(&self.envs).remove(id).ok_or_else(|| ApiError::not_found(format!("no env {id}")))?;
        let guard = match slot.env.clone().try_lock_owned() {
            Ok(g) => g,
            Err(_) => {
                // SAFETY: plain kill(2). The pid is our own unreaped child, so
                // it cannot have been reused.
                unsafe { libc::kill(slot.pid as libc::pid_t, libc::SIGKILL) };
                slot.env.clone().lock_owned().await
            }
        };
        self.destroy_locked(guard).await
    }

    pub async fn delete_node(&self, id: &str) -> Result<(), ApiError> {
        let slot = {
            let mut nodes = lock(&self.nodes);
            match nodes.get(id) {
                None => return Err(ApiError::not_found(format!("no node {id}"))),
                Some(s) if s.image_base.is_some() => {
                    return Err(ApiError::conflict(format!(
                        "node {id} is the base node of image {:?}",
                        s.image_base.as_deref().unwrap_or("")
                    )))
                }
                Some(_) => nodes.remove(id).ok_or_else(|| ApiError::internal("node vanished".into()))?,
            }
        };
        let ctx = self.ctx.clone();
        blocking(move || {
            // Spawns in flight and the flattener hold short-lived references;
            // wait for them, then take the node by value.
            let mut slot = slot;
            let deadline = Instant::now() + Duration::from_secs(120);
            let node_arc = loop {
                match Arc::try_unwrap(slot) {
                    Ok(s) => break s.node,
                    Err(s) if Instant::now() < deadline => {
                        slot = s;
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => return Err(io::Error::other("node is still in use")),
                }
            };
            let mut node_arc = node_arc;
            let node = loop {
                match Arc::try_unwrap(node_arc) {
                    Ok(lock) => break lock.into_inner().map_err(|_| io::Error::other("node lock poisoned"))?,
                    Err(a) if Instant::now() < deadline => {
                        node_arc = a;
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => return Err(io::Error::other("node is still in use")),
                }
            };
            node.drop_node(&ctx)
        })
        .await??;
        lock(&self.stats).count("nodes_dropped");
        Ok(())
    }

    pub fn tree(&self) -> serde_json::Value {
        let envs: Vec<(String, Option<String>, u32)> =
            lock(&self.envs).iter().map(|(id, s)| (id.clone(), lock(&s.node).clone(), s.pid)).collect();
        let slots: Vec<Arc<NodeSlot>> = lock(&self.nodes).values().cloned().collect();
        let mut nodes: Vec<serde_json::Value> = slots
            .iter()
            .filter_map(|s| {
                let n = s.node.read().ok()?;
                let mut live: Vec<&String> = envs
                    .iter()
                    .filter(|(_, node, _)| node.as_deref() == Some(n.id.as_str()))
                    .map(|(id, _, _)| id)
                    .collect();
                live.sort();
                Some(serde_json::json!({
                    "id": n.id,
                    "parent": n.parent,
                    "depth": n.depth,
                    "backend": if n.flat_mem.is_some() { "file" } else { "uffd" },
                    "image_base": s.image_base,
                    "spawns": n.spawns.load(std::sync::atomic::Ordering::Relaxed),
                    "envs": live,
                }))
            })
            .collect();
        nodes.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        let mut env_list: Vec<serde_json::Value> =
            envs.iter().map(|(id, node, pid)| serde_json::json!({"id": id, "node": node, "pid": pid})).collect();
        env_list.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        serde_json::json!({"nodes": nodes, "envs": env_list})
    }

    pub fn stats(&self) -> serde_json::Value {
        let stats = lock(&self.stats);
        serde_json::json!({
            "live_envs": lock(&self.envs).len(),
            "max_live_envs": self.cfg.max_live_envs,
            "nodes": lock(&self.nodes).len(),
            "layers": self.ctx.store.lock().map(|s| s.len()).unwrap_or(0),
            "quarantined_nodes": self.quarantined.len(),
            "quarantined": self.quarantined.iter().map(|q| serde_json::json!({"id": q.id, "reason": q.reason})).collect::<Vec<_>>(),
            "counters": stats.counters,
            "latency_ms": stats.latency,
        })
    }

    /// Destroy every live env (graceful shutdown), then make every node
    /// durable (`syncfs` + `synced.json`, §3.5). Nodes stay on disk.
    pub async fn shutdown(&self) {
        let ids: Vec<String> = lock(&self.envs).keys().cloned().collect();
        for id in ids {
            if let Err(e) = self.delete_env(&id).await {
                eprintln!("forkvm-orch: shutdown: env {id}: {}", e.message);
            }
        }
        self.sync_nodes().await;
    }

    /// `forkvm_vmm::sync_data` for every node in the table. Failures are
    /// reported, not fatal: the only cost is that those nodes would be
    /// quarantined after a host crash.
    pub async fn sync_nodes(&self) {
        // Read every node's top layer *before* the syncfs (ADR-010): a flatten
        // racing with this sync is then recorded with the old top, so after a
        // host crash the node is quarantined rather than served.
        let slots: Vec<Arc<NodeSlot>> = lock(&self.nodes).values().cloned().collect();
        let nodes: Vec<(String, forkvm_vmm::LayerId)> =
            slots.iter().filter_map(|slot| slot.node.read().ok().map(|n| (n.id.clone(), n.top_layer))).collect();
        let ctx = self.ctx.clone();
        match blocking(move || forkvm_vmm::sync_data(&ctx, &nodes)).await {
            Ok(Ok(())) => lock(&self.stats).count("data_syncs"),
            Ok(Err(e)) => eprintln!("forkvm-orch: sync of the data dir failed: {e}"),
            Err(e) => eprintln!("forkvm-orch: sync of the data dir failed: {}", e.message),
        }
    }
}
