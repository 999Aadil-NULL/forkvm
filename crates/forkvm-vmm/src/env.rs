//! `Env`: a live Firecracker process (D1). Cold boot, agent requests,
//! checkpoint, fork, destroy.

use crate::agent_client::{self, ExecResult};
use crate::fc_api::FcApi;
use crate::node::{self, CheckpointOrder, CheckpointTimings, SnapshotMode};
use crate::util;
use crate::{Ctx, Node, VmConfig, GUEST_CID};
use forkvm_pager::{LayerId, OwnerTable, Session, PAGE_SIZE};
use forkvm_proto::{b64_decode, b64_encode, Reply, Request, MAX_CHUNK};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Upper bound for a cold boot to reach a successful agent `Ping`.
pub const BOOT_TIMEOUT: Duration = Duration::from_secs(60);

/// Where the time of one `Node::spawn` went (SPEC §4 breakdown).
#[derive(Clone, Copy, Debug, Default)]
pub struct SpawnTimings {
    /// mkdir + disk reflink + process start + API socket ready.
    pub process_start: Duration,
    /// `PUT /snapshot/load` (includes resume).
    pub snapshot_load: Duration,
    /// Load returned → agent answered `PostFork` (first reply over vsock).
    pub first_reply: Duration,
}

/// A live Firecracker process.
pub struct Env {
    pub id: String,
    pub pid: u32,
    pub dir: PathBuf,
    /// Node this env was spawned from; `None` for a cold-booted env that has
    /// never been checkpointed.
    pub node: Option<String>,
    /// Layer its *next* diff snapshot will sit on. Starts as the spawning
    /// node's top layer and advances at every checkpoint (the snapshot resets
    /// the dirty log, so later diffs are relative to the newest node).
    pub chain_top: Option<LayerId>,
    /// Pager session for a Uffd-backed env. It keeps serving from the chain
    /// the env was *spawned* from for the env's whole life; that stays correct
    /// after checkpoints because any page the env has written is already
    /// populated and never faults again (I6).
    pub session: Option<Session>,
    /// Timings of the spawn that created this env (zero for a cold boot).
    pub timings: SpawnTimings,
    /// The Firecracker child process. `None` once killed and reaped.
    process: Option<Child>,
    pub(crate) config: VmConfig,
    /// Owner table of the chain ending at `chain_top`.
    pub(crate) table: Option<Arc<OwnerTable>>,
    /// Number of layers in the chain ending at `chain_top` (0 = none yet).
    pub(crate) depth: u16,
    /// I6: the spawn node's top layer, pinned for the env's whole life so its
    /// pager session's chain stays valid. Separate from the pin the env holds
    /// on `chain_top`, which moves at every checkpoint.
    pub(crate) spawn_pin: Option<LayerId>,
    /// I8: set when a checkpoint failed after `snapshot/create` was sent.
    chain_broken: bool,
}

impl Env {
    /// Cold boot (ARCHITECTURE §3.1). API sequence, all on `api.sock`:
    /// 1. `PUT /machine-config {"vcpu_count", "mem_size_mib", "smt": false, "track_dirty_pages": true}`
    /// 2. `PUT /boot-source {"kernel_image_path": "../../images/<image>/vmlinux", "boot_args"}`
    /// 3. `PUT /drives/rootfs {"drive_id": "rootfs", "path_on_host": "rootfs.ext4", "is_root_device": true, "is_read_only": false}`
    /// 4. `PUT /vsock {"guest_cid": 3, "uds_path": "v.sock"}`
    /// 5. `PUT /actions {"action_type": "InstanceStart"}`
    ///
    /// Then wait for an agent `Ping` (retry policy: ARCHITECTURE §7).
    pub fn create(ctx: &Ctx, image: &str, config: &VmConfig) -> io::Result<Env> {
        let image_dir = ctx.data.join("images").join(image);
        for f in ["vmlinux", "rootfs.ext4"] {
            if !image_dir.join(f).is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("image file {} missing", image_dir.join(f).display()),
                ));
            }
        }
        let id = util::new_id()?;
        let dir = ctx.data.join("envs").join(&id);
        fs::create_dir_all(&dir)?;
        let mut env = Env::spawn_process(ctx, id, dir, image_dir.join("rootfs.ext4"), config.clone())?;

        // D2: every path is relative to the env dir (the process cwd).
        let api = env.api();
        let r = (|| {
            api.wait_ready(Duration::from_secs(5))?;
            api.put_machine_config(config.vcpus, config.mem_mib, true)?;
            api.put_boot_source(&format!("../../images/{image}/vmlinux"), &config.boot_args)?;
            api.put_drive("rootfs", "rootfs.ext4", true, false)?;
            api.put_vsock(GUEST_CID, "v.sock")?;
            api.instance_start()?;
            env.wait_agent(BOOT_TIMEOUT)
        })();
        if let Err(e) = r {
            let log = env.log_tail(30);
            let _ = env.kill();
            return Err(io::Error::new(
                e.kind(),
                format!("env {} failed to boot: {e}\n--- fc.log tail ---\n{log}", env.id),
            ));
        }
        Ok(env)
    }

    /// Make the env dir's disk (reflink of `rootfs_src`) and start
    /// `firecracker --api-sock api.sock` with cwd = env dir. Serial console
    /// and Firecracker's own log go to `fc.log`.
    pub(crate) fn spawn_process(
        ctx: &Ctx,
        id: String,
        dir: PathBuf,
        rootfs_src: PathBuf,
        config: VmConfig,
    ) -> io::Result<Env> {
        util::reflink(&rootfs_src, &dir.join("rootfs.ext4"))?;
        let log = File::create(dir.join("fc.log"))?;
        let child = Command::new(&ctx.firecracker)
            .args(["--api-sock", "api.sock"])
            .current_dir(&dir)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("spawn {}: {e}", ctx.firecracker.display())))?;
        Ok(Env {
            id,
            pid: child.id(),
            dir,
            node: None,
            chain_top: None,
            session: None,
            timings: SpawnTimings::default(),
            process: Some(child),
            config,
            table: None,
            depth: 0,
            spawn_pin: None,
            chain_broken: false,
        })
    }

    pub fn api(&self) -> FcApi {
        FcApi::new(self.dir.join("api.sock"))
    }

    pub fn vsock_path(&self) -> PathBuf {
        self.dir.join("v.sock")
    }

    /// Poll the agent with `Ping` until it answers or `timeout` elapses.
    /// Fails early if the Firecracker process exits.
    pub fn wait_agent(&mut self, timeout: Duration) -> io::Result<Reply> {
        let deadline = Instant::now() + timeout;
        loop {
            match agent_client::request(
                &self.vsock_path(),
                &Request::Ping,
                Duration::ZERO,
                Some(agent_client::DEFAULT_TIMEOUT),
            ) {
                Ok(mut r) => return expect_terminal(r.pop()),
                Err(e) => {
                    if let Some(status) = self.process.as_mut().and_then(|c| c.try_wait().ok().flatten()) {
                        return Err(io::Error::other(format!(
                            "firecracker exited ({status}) before the agent answered"
                        )));
                    }
                    if Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!("agent did not answer Ping within {timeout:?}: {e}"),
                        ));
                    }
                    std::thread::sleep(agent_client::RETRY_EVERY);
                }
            }
        }
    }

    /// Run one agent request (`forkvm_proto::Request`) over a fresh vsock
    /// connection and collect replies until the terminal one. `timeout`
    /// bounds the exchange after connecting; see
    /// [`agent_client::timeout_for`] for the ARCHITECTURE §7 defaults.
    pub fn request(&self, req: &forkvm_proto::Request, timeout: Duration) -> io::Result<Vec<forkvm_proto::Reply>> {
        agent_client::request(&self.vsock_path(), req, agent_client::CONNECT_BUDGET, Some(timeout))
    }

    fn request_default(&self, req: &Request) -> io::Result<Vec<Reply>> {
        agent_client::request(&self.vsock_path(), req, agent_client::CONNECT_BUDGET, agent_client::timeout_for(req))
    }

    fn request_one(&self, req: &Request) -> io::Result<Reply> {
        expect_terminal(self.request_default(req)?.pop())
    }

    pub fn ping(&self) -> io::Result<Reply> {
        self.request_one(&Request::Ping)
    }

    /// `Exec` with no extra environment and no stdin. `timeout_ms == 0` = none.
    pub fn exec(&self, argv: &[&str], timeout_ms: u64) -> io::Result<ExecResult> {
        self.exec_full(argv.iter().map(|s| s.to_string()).collect(), None, BTreeMap::new(), timeout_ms, None)
    }

    pub fn exec_full(
        &self,
        argv: Vec<String>,
        cwd: Option<String>,
        env: BTreeMap<String, String>,
        timeout_ms: u64,
        stdin: Option<&[u8]>,
    ) -> io::Result<ExecResult> {
        let req = Request::Exec { argv, cwd, env, timeout_ms, stdin_b64: stdin.map(b64_encode) };
        agent_client::collect_exec(self.request_default(&req)?)
    }

    pub fn write_file(&self, path: &str, mode: u32, data: &[u8]) -> io::Result<()> {
        let req = Request::WriteFile { path: path.to_string(), mode, data_b64: b64_encode(data), append: false };
        expect_ok(self.request_one(&req)?)
    }

    /// Read a whole file in `MAX_CHUNK` pieces.
    pub fn read_file(&self, path: &str) -> io::Result<Vec<u8>> {
        self.read_file_limited(path, usize::MAX)
    }

    /// As [`Env::read_file`], but fails with `ErrorKind::FileTooLarge` as soon
    /// as more than `limit` bytes have been read (ADR-011 size cap).
    pub fn read_file_limited(&self, path: &str, limit: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let req = Request::ReadFile { path: path.to_string(), offset: out.len() as u64, len: MAX_CHUNK as u64 };
            match self.request_one(&req)? {
                Reply::File { data_b64, eof } => {
                    let chunk = b64_decode(&data_b64)
                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad base64 in File"))?;
                    let empty = chunk.is_empty();
                    out.extend(chunk);
                    if out.len() > limit {
                        return Err(io::Error::new(
                            io::ErrorKind::FileTooLarge,
                            format!("{path} is larger than {limit} bytes"),
                        ));
                    }
                    if eof || empty {
                        return Ok(out);
                    }
                }
                other => return Err(unexpected(other)),
            }
        }
    }

    /// `PostFork {env_id, realtime_ns: now, entropy: 32 random bytes}` (§6).
    pub fn post_fork(&self) -> io::Result<()> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
        let req = Request::PostFork {
            env_id: self.id.clone(),
            realtime_ns: now.as_nanos() as u64,
            entropy_b64: b64_encode(&util::random_bytes(32)?),
        };
        expect_ok(self.request_one(&req)?)
    }

    /// Last `n` lines of `fc.log` (serial console + Firecracker log).
    pub fn log_tail(&self, n: usize) -> String {
        let mut s = String::new();
        if let Ok(mut f) = File::open(self.dir.join("fc.log")) {
            let _ = f.read_to_string(&mut s);
        }
        let lines: Vec<&str> = s.lines().collect();
        lines[lines.len().saturating_sub(n)..].join("\n")
    }

    /// Checkpoint into a new node (ARCHITECTURE §3.2, order per ADR-004).
    /// Sequence (`ctx.checkpoint_order == ResumeFirst`, the default):
    /// 1. `PATCH /vm {"state": "Paused"}`
    /// 2. `PUT /snapshot/create {"snapshot_type": "Full" if chain_top is None else "Diff",
    ///    "snapshot_path": "../../nodes/<nid>/vmstate", "mem_file_path": "../../layers/<lid>.mem",
    ///    "sync_snapshot_files": false}`
    /// 3. reflink `rootfs.ext4` → `nodes/<nid>/rootfs.ext4` (ioctl `FICLONE`)
    /// 4. `PATCH /vm {"state": "Resumed"}` (end of the parent stall)
    /// 5. agent `PostFork` to the parent (its vsock connections were reset, F6)
    /// 6. `Layer::ingest_full` (Full) or `Layer::ingest_sparse(.., parent = chain_top)` (Diff),
    ///    retried once on failure; `store.insert` (pin of the new node) + `store.pin` (env's new chain top)
    /// 7. write `nodes/<nid>/node.json`: the node is committed (I7)
    ///
    /// `IngestInPause` (benchmarks only) runs step 6 between 3 and 4, which is
    /// the pause window of the pre-ADR-004 order.
    ///
    /// The env is `&mut` from step 1 to step 7, so nothing else runs on it
    /// until the node is committed (D4). A failure after step 2 was sent marks
    /// the env `chain_broken` (I8): its dirty log may have been reset without
    /// a layer recording those pages.
    ///
    /// Precondition (D4): no `request` in flight on this env.
    ///
    /// `ctx.snapshot_mode == AlwaysFull` (benchmarks only) makes every
    /// checkpoint Full: the new node is a flat base of depth 1.
    pub fn checkpoint(&mut self, ctx: &Ctx) -> io::Result<Node> {
        if self.chain_broken {
            return Err(chain_broken_error(&self.id));
        }
        let t_call = Instant::now();
        let nid = util::new_id()?;
        let lid = forkvm_pager::layer::new_id()?;
        let node_dir = ctx.data.join("nodes").join(&nid);
        let (mem_path, idx_path) = (ctx.layer_mem_path(&lid), ctx.layer_idx_path(&lid));
        let mut prog = Progress::default();
        match self.checkpoint_steps(ctx, &nid, lid, t_call, &mut prog) {
            Ok(node) => {
                // Committed. The env's chain-top pin moves to the new layer;
                // nothing below may undo the node any more.
                let old = self.chain_top.replace(lid);
                self.table = Some(node.table.clone());
                self.depth = node.depth;
                self.node = Some(nid);
                if let Some(old) = old {
                    if let Err(e) = ctx.unpin_layer(&old) {
                        debug_assert!(false, "unpin of the old chain top failed: {e}");
                        eprintln!("forkvm: env {}: unpin of old chain top failed: {e}", self.id);
                    }
                }
                Ok(node)
            }
            Err(e) => {
                // Undo: pins (which reclaim the layer files), then any files left.
                for _ in 0..prog.pins {
                    let _ = ctx.unpin_layer(&lid);
                }
                let _ = fs::remove_file(&mem_path);
                let _ = fs::remove_file(&idx_path);
                let _ = fs::remove_dir_all(&node_dir);
                if prog.snapshot_sent {
                    // I8
                    self.chain_broken = true;
                    return Err(io::Error::new(
                        e.kind(),
                        format!(
                            "checkpoint of env {} failed after snapshot/create; the env keeps running but can no longer be checkpointed or forked (I8): {e}",
                            self.id
                        ),
                    ));
                }
                Err(e)
            }
        }
    }

    /// Steps 1–7 of `checkpoint`. Records in `prog` what the caller must undo
    /// on failure. Does not change the env's chain state.
    fn checkpoint_steps(
        &mut self,
        ctx: &Ctx,
        nid: &str,
        lid: LayerId,
        t_call: Instant,
        prog: &mut Progress,
    ) -> io::Result<Node> {
        let node_dir = ctx.data.join("nodes").join(nid);
        fs::create_dir_all(&node_dir)?;
        fs::create_dir_all(ctx.data.join("layers"))?;
        let (mem_path, idx_path) = (ctx.layer_mem_path(&lid), ctx.layer_idx_path(&lid));
        let mem_pages = self.config.mem_mib as u64 * 1024 * 1024 / PAGE_SIZE as u64;
        // D3: the first checkpoint of a cold-booted env is Full (base layer).
        let parent = self.chain_top;
        let parent_table = match parent {
            Some(_) => {
                Some(self.table.clone().ok_or_else(|| io::Error::other("env has a chain top but no owner table"))?)
            }
            None => None,
        };
        let depth = self.depth;
        // D3: the first checkpoint of a cold-booted env is Full; the harness
        // can force Full for every checkpoint (scheme S-full, ADR-008). A
        // Full layer is a new base: no parent layer, flat memory file.
        let full = parent.is_none() || ctx.snapshot_mode == SnapshotMode::AlwaysFull;
        let order = ctx.checkpoint_order;
        let api = self.api();
        let mut tm = CheckpointTimings::default();
        let ingest = |tm: &mut CheckpointTimings, prog: &mut Progress| {
            let p = if full { None } else { parent.zip(parent_table.as_deref()).map(|(pid, t)| (pid, t, depth)) };
            ingest_with_retry(ctx, lid, p, mem_pages, tm, prog)
        };

        let t_stall = Instant::now();
        api.pause()?;
        tm.pause = t_stall.elapsed();
        // Everything between pause and resume; the env is resumed whether or
        // not this succeeds.
        let paused = (|| {
            let t = Instant::now();
            prog.snapshot_sent = true;
            api.snapshot_create(
                if full { "Full" } else { "Diff" },
                &format!("../../nodes/{nid}/vmstate"),
                &node::rel_to_env_dir(ctx, &mem_path),
            )?;
            tm.snapshot_write = t.elapsed();
            // The snapshot call drained and fsynced the block device, and the
            // VM is still paused: disk and memory describe the same instant.
            let t = Instant::now();
            util::reflink(&self.dir.join("rootfs.ext4"), &node_dir.join("rootfs.ext4"))?;
            tm.disk_reflink = t.elapsed();
            match order {
                CheckpointOrder::IngestInPause => ingest(&mut tm, prog).map(Some),
                CheckpointOrder::ResumeFirst => Ok(None),
            }
        })();
        let t = Instant::now();
        let resumed = api.resume();
        tm.resume = t.elapsed();
        tm.parent_stall = t_stall.elapsed();
        let early = paused?;
        resumed?;

        // The snapshot reset the vsock device (F6); PostFork also refreshes
        // the parent's clock and entropy.
        let t = Instant::now();
        let posted = self.post_fork();
        tm.parent_post_fork = t.elapsed();
        posted.map_err(|e| {
            io::Error::new(e.kind(), format!("PostFork to env {} after checkpoint failed: {e}", self.id))
        })?;

        // ADR-004: the node's files are complete and Firecracker no longer
        // touches the memory file (HANDOFF Z1), so ingest runs with the
        // parent resumed. The env stays exclusively borrowed until commit.
        let table = match early {
            Some(table) => table,
            None => ingest(&mut tm, prog)?,
        };
        tm.bytes_written = node::allocated_bytes(&mem_path)
            + node::allocated_bytes(&idx_path)
            + node::allocated_bytes(&node_dir.join("vmstate"));
        let mut node = Node {
            id: nid.to_string(),
            top_layer: lid,
            table,
            // A Full snapshot's memory file is itself a flat file (D5).
            flat_mem: full.then(|| mem_path.clone()),
            parent: self.node.clone(),
            config: self.config.clone(),
            fault_trace: None,
            depth: if full { 1 } else { depth + 1 },
            timings: tm,
            spawns: AtomicU32::new(0),
        };
        // I7: node.json is written last; it is the commit record.
        node.write_json(ctx)?;
        node.timings.checkpoint_total = t_call.elapsed();
        Ok(node)
    }

    /// The fault trace recorded by this env's pager session (first-touch
    /// order of pfns), if it was spawned with `SpawnOptions::record_trace`.
    /// The harness harvests it from a donor env and stores it on the node
    /// the env was spawned from (`Node::set_fault_trace`, ADR-006).
    pub fn take_fault_trace(&self) -> Option<Vec<u64>> {
        self.session.as_ref().map(|s| s.trace()).filter(|t| !t.is_empty())
    }

    /// True once a checkpoint failed after `snapshot/create` was sent (I8).
    /// The env still runs and execs; `checkpoint` and `fork` refuse.
    pub fn chain_broken(&self) -> bool {
        self.chain_broken
    }

    /// `checkpoint` + `n × Node::spawn`, spawns in parallel (bounded by
    /// `ctx.max_parallel_spawns`). Children use the node's default backend
    /// (D5). On a spawn failure the children already started are destroyed
    /// and the node is dropped.
    pub fn fork(&mut self, ctx: &Ctx, n: usize) -> io::Result<(Node, Vec<Env>)> {
        let node = self.checkpoint(ctx)?;
        let backend = node.default_backend();
        let slots = Semaphore::new(ctx.max_parallel_spawns.max(1));
        let results: Vec<io::Result<Env>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..n)
                .map(|_| {
                    s.spawn(|| {
                        let _slot = slots.acquire();
                        node.spawn(ctx, backend)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|_| Err(io::Error::other("spawn thread panicked"))))
                .collect()
        });
        let mut envs = Vec::with_capacity(n);
        let mut first_err = None;
        for r in results {
            match r {
                Ok(env) => envs.push(env),
                Err(e) => first_err = first_err.or(Some(e)),
            }
        }
        if let Some(e) = first_err {
            for env in envs {
                let _ = env.destroy(ctx);
            }
            let _ = node.drop_node(ctx);
            return Err(e);
        }
        Ok((node, envs))
    }

    /// True once the Firecracker process has exited (reaps it if so).
    pub fn has_exited(&mut self) -> bool {
        match self.process.as_mut() {
            Some(child) => !matches!(child.try_wait(), Ok(None)),
            None => true,
        }
    }

    /// SIGKILL and reap the Firecracker process. Idempotent.
    fn kill(&mut self) -> io::Result<()> {
        if let Some(mut child) = self.process.take() {
            // ESRCH-like errors (already exited) are fine; wait() reaps either way.
            let _ = child.kill();
            child.wait()?;
        }
        Ok(())
    }

    /// SIGKILL the Firecracker process, stop the pager session, remove the env
    /// dir, and release the env's pin on its spawn node's top layer (I6),
    /// unlinking any layers that reclaims.
    pub fn destroy(mut self, ctx: &Ctx) -> io::Result<()> {
        // Did Firecracker exit on its own before we kill it? That is never
        // expected; say so with the evidence (exit status, log tail) before
        // the env dir and its fc.log are removed.
        let early_exit = self.process.as_mut().and_then(|c| c.try_wait().ok().flatten());
        if let Some(status) = early_exit {
            eprintln!(
                "forkvm: env {} (firecracker pid {}) had already exited ({status}) before destroy; fc.log tail:\n{}",
                self.id,
                self.pid,
                self.log_tail(30)
            );
        }
        // Tell the pager first: a fault or prefetch in flight when the
        // process dies is then a deliberate end, not a session failure.
        if let Some(session) = &self.session {
            session.expect_exit();
        }
        self.kill()?;
        let stopped = match self.session.take() {
            Some(session) => session.stop(),
            None => Ok(()),
        };
        if let Err(e) = &stopped {
            eprintln!(
                "forkvm: env {} (firecracker pid {}): pager session ended with error: {e} (process had exited before destroy: {})",
                self.id,
                self.pid,
                early_exit.is_some()
            );
        }
        // Release the env's pins: its chain top, and its spawn node's top (I6).
        for id in [self.chain_top.take(), self.spawn_pin.take()].into_iter().flatten() {
            ctx.unpin_layer(&id)?;
        }
        remove_dir(&self.dir)?;
        stopped
    }
}

impl Drop for Env {
    /// Safety net for envs that are dropped without `destroy` (e.g. a
    /// panicking test): never leave a Firecracker process behind. The env dir
    /// is kept for debugging.
    fn drop(&mut self) {
        let _ = self.kill();
    }
}

/// What a failed `checkpoint` must undo.
#[derive(Default)]
struct Progress {
    /// `snapshot/create` was sent: the dirty log may be reset (I8).
    snapshot_sent: bool,
    /// Pins taken on the new layer (the node's, then the env's).
    pins: u32,
}

fn chain_broken_error(env: &str) -> io::Error {
    io::Error::other(format!(
        "env {env} cannot be checkpointed or forked: an earlier checkpoint failed after snapshot/create, so its memory chain is incomplete (I8)"
    ))
}

/// Step 6 of `Env::checkpoint`: ingest the new memory file and insert the
/// layer into the store with the node's and the env's pins. One retry on the
/// intact memory file (ARCHITECTURE §3.2, I8).
fn ingest_with_retry(
    ctx: &Ctx,
    lid: LayerId,
    parent: Option<(LayerId, &OwnerTable, u16)>,
    mem_pages: u64,
    tm: &mut CheckpointTimings,
    prog: &mut Progress,
) -> io::Result<Arc<OwnerTable>> {
    let once = |tm: &mut CheckpointTimings| -> io::Result<(Arc<forkvm_pager::Layer>, Arc<OwnerTable>)> {
        let delay = ctx.inject.ingest_delay_ms.load(Ordering::Relaxed);
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay as u64));
        }
        let fail = ctx.inject.fail_ingest.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
        if fail.is_ok() {
            return Err(io::Error::other("injected ingest failure (Ctx::inject.fail_ingest)"));
        }
        node::ingest_layer(ctx, lid, parent, mem_pages, tm)
    };
    let t = Instant::now();
    let (layer, table) = match once(tm) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("forkvm: ingest of layer {} failed ({e}); retrying once", forkvm_pager::layer::id_hex(&lid));
            once(tm)?
        }
    };
    tm.layer_pages = layer.present_pages();
    let mut store = ctx.lock_store()?;
    store.insert(layer)?; // this pin belongs to the new node
    prog.pins = 1;
    store.pin(&lid)?; // and this one to the env (its new chain top)
    prog.pins = 2;
    tm.layer_ingest = t.elapsed();
    Ok(table)
}

fn remove_dir(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

fn expect_terminal(r: Option<Reply>) -> io::Result<Reply> {
    let r = r.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no reply"))?;
    match agent_client::reply_error(&r) {
        Some(e) => Err(e),
        None => Ok(r),
    }
}

fn expect_ok(r: Reply) -> io::Result<()> {
    match r {
        Reply::Ok => Ok(()),
        other => Err(unexpected(other)),
    }
}

fn unexpected(r: Reply) -> io::Error {
    agent_client::reply_error(&r)
        .unwrap_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("unexpected agent reply {r:?}")))
}

/// Minimal counting semaphore (bounds parallel spawns in `Env::fork`).
struct Semaphore {
    free: Mutex<usize>,
    cv: Condvar,
}

struct SemaphoreSlot<'a>(&'a Semaphore);

impl Semaphore {
    fn new(n: usize) -> Self {
        Semaphore { free: Mutex::new(n), cv: Condvar::new() }
    }

    fn acquire(&self) -> SemaphoreSlot<'_> {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        while *free == 0 {
            free = self.cv.wait(free).unwrap_or_else(|e| e.into_inner());
        }
        *free -= 1;
        SemaphoreSlot(self)
    }
}

impl Drop for SemaphoreSlot<'_> {
    fn drop(&mut self) {
        *self.0.free.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.0.cv.notify_one();
    }
}
