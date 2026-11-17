//! Firecracker control for ForkVM: envs, nodes, checkpoint, spawn, fork.
//!
//! Each function's doc comment gives the exact Firecracker API sequence
//! (checked against the v1.18.0 swagger and docs). The lifecycle is
//! specified in `ARCHITECTURE.md` §3.
//!
//! Conventions (binding, D2): every Firecracker process runs with
//! `cwd = <data>/envs/<env_id>/` and every path sent to its API is relative
//! to that directory (`rootfs.ext4`, `v.sock`, `uffd.sock`,
//! `../../nodes/<node_id>/vmstate`, `../../layers/<layer_id>.mem`).

pub mod agent_client;
mod env;
pub mod fc_api;
mod node;
pub mod recover;
pub mod util;

pub use agent_client::ExecResult;
pub use env::{Env, SpawnTimings};
pub use forkvm_pager::LayerId;
pub use forkvm_pager::Resolver;
pub use node::{
    CheckpointOrder, CheckpointTimings, FlatLayer, FlattenPolicy, Flattener, MemBackend, Node, SnapshotMode,
    SpawnOptions, FAULT_TRACE_FILE,
};
pub use recover::{recover, recover_nodes, sync_data, Quarantined, Recovery};

use forkvm_pager::{layer::id_hex, Layer, LayerStore};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};

/// Guest CID used for every env (each Firecracker has its own vsock device,
/// so CIDs do not need to be unique across envs).
pub const GUEST_CID: u32 = 3;

#[derive(Clone, Debug)]
pub struct VmConfig {
    pub vcpus: u8,
    pub mem_mib: u32,
    /// Kernel command line; see MILESTONES M1 for the starting value.
    pub boot_args: String,
}

impl VmConfig {
    /// Kernel args from `docs/getting-started.md` at v1.18.0 plus `pci=off`
    /// (MMIO virtio transport; Firecracker runs without `--enable-pci`).
    pub const DEFAULT_BOOT_ARGS: &'static str = "console=ttyS0 reboot=k panic=1 pci=off";

    pub fn new(vcpus: u8, mem_mib: u32) -> Self {
        VmConfig { vcpus, mem_mib, boot_args: Self::DEFAULT_BOOT_ARGS.to_string() }
    }
}

/// Shared state handed to every operation.
pub struct Ctx {
    /// `$FORKVM_DATA`, a reflink-capable filesystem (D7).
    pub data: PathBuf,
    pub store: Mutex<LayerStore>,
    /// Path of the pinned `firecracker` binary.
    pub firecracker: PathBuf,
    /// Upper bound on concurrent `Node::spawn`s inside one `Env::fork`.
    pub max_parallel_spawns: usize,
    /// Template for the pager session of every Uffd-backed env (read-ahead,
    /// resolver, fault tracing). `kill_on_failure` is filled in per session.
    pub pager: forkvm_pager::SessionConfig,
    /// Send `PostFork` at the end of `Node::spawn` (default). Only experiments
    /// that observe a clone *before* the fix-ups turn this off; the spawn then
    /// waits for a `Ping` instead.
    pub post_fork_on_spawn: bool,
    /// Where `Env::checkpoint` ingests the layer (ADR-004). Only benchmarks
    /// change the default.
    pub checkpoint_order: CheckpointOrder,
    /// Snapshot type policy (D3 by default; `AlwaysFull` for scheme S-full).
    pub snapshot_mode: SnapshotMode,
    /// Extent scanner for diff ingest (D6; M6 task 4). From
    /// `FORKVM_EXTENT_SCANNER` (`seek` | `fiemap`) and `FORKVM_VERIFY_SCAN=1`.
    pub scan: forkvm_pager::ScanConfig,
    /// Fault injection for tests. All zero in production.
    pub inject: Injections,
}

/// Test-only fault injection (M6 task 3 acceptance).
#[derive(Debug, Default)]
pub struct Injections {
    /// The next this-many layer ingests in `Env::checkpoint` fail.
    pub fail_ingest: AtomicU32,
    /// Sleep this long at the start of every ingest attempt (widens the
    /// window in which a resumed parent runs before its node is committed).
    pub ingest_delay_ms: AtomicU32,
}

impl Ctx {
    pub fn new(data: PathBuf, firecracker: PathBuf) -> Self {
        Ctx {
            data,
            store: Mutex::new(LayerStore::new()),
            firecracker,
            max_parallel_spawns: 8,
            pager: forkvm_pager::SessionConfig::default(),
            post_fork_on_spawn: true,
            checkpoint_order: CheckpointOrder::default(),
            snapshot_mode: SnapshotMode::default(),
            scan: forkvm_pager::ScanConfig::default(),
            inject: Injections::default(),
        }
    }

    pub fn layer_mem_path(&self, id: &LayerId) -> PathBuf {
        self.data.join("layers").join(format!("{}.mem", id_hex(id)))
    }

    pub fn layer_idx_path(&self, id: &LayerId) -> PathBuf {
        self.data.join("layers").join(format!("{}.fvl", id_hex(id)))
    }

    pub(crate) fn lock_store(&self) -> io::Result<std::sync::MutexGuard<'_, LayerStore>> {
        self.store.lock().map_err(|_| io::Error::other("layer store mutex poisoned"))
    }

    /// Drop one pin on `id` and unlink the files of every layer that this
    /// reclaims (I5 cascade).
    pub(crate) fn unpin_layer(&self, id: &LayerId) -> io::Result<()> {
        let reclaimed: Vec<Arc<Layer>> = self.lock_store()?.unpin(id)?;
        for layer in reclaimed {
            forkvm_pager::store::remove_files(&layer)?;
        }
        Ok(())
    }

    /// `$FORKVM_DATA` (default `~/forkvm-data`), `$FORKVM_FIRECRACKER`
    /// (default: `firecracker` on `PATH`, then `~/.local/bin/firecracker`)
    /// `$FORKVM_MAX_PARALLEL_SPAWNS` (default 8), `$FORKVM_EXTENT_SCANNER`
    /// (`fiemap` default since ADR-009, or `seek`) and `$FORKVM_VERIFY_SCAN` (`1` = run both
    /// scanners on every ingest and fail on any difference).
    pub fn from_env() -> io::Result<Self> {
        let home = std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| io::Error::other("HOME is not set"))?;
        let data = std::env::var_os("FORKVM_DATA").map(PathBuf::from).unwrap_or_else(|| home.join("forkvm-data"));
        let fc = match std::env::var_os("FORKVM_FIRECRACKER") {
            Some(p) => PathBuf::from(p),
            None => std::env::var_os("PATH")
                .and_then(|path| std::env::split_paths(&path).map(|d| d.join("firecracker")).find(|p| p.is_file()))
                .unwrap_or_else(|| home.join(".local/bin/firecracker")),
        };
        if !fc.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("firecracker binary not found at {}", fc.display()),
            ));
        }
        let mut ctx = Ctx::new(data, fc);
        if let Some(n) = std::env::var("FORKVM_MAX_PARALLEL_SPAWNS").ok().and_then(|v| v.parse().ok()) {
            ctx.max_parallel_spawns = n;
        }
        ctx.scan.scanner = match std::env::var("FORKVM_EXTENT_SCANNER").as_deref() {
            Err(_) | Ok("") | Ok("fiemap") => forkvm_pager::ExtentScanner::Fiemap,
            Ok("seek") => forkvm_pager::ExtentScanner::Seek,
            Ok(other) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("FORKVM_EXTENT_SCANNER must be seek or fiemap, not {other:?}"),
                ))
            }
        };
        ctx.scan.verify = std::env::var("FORKVM_VERIFY_SCAN").as_deref() == Ok("1");
        Ok(ctx)
    }
}
