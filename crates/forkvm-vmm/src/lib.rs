//! Firecracker control for ForkVM: envs, nodes, checkpoint, spawn, fork.
//!
//! **Status: skeleton.** Types and signatures are final; bodies are `todo!()`.
//! Each function's doc comment gives the exact Firecracker API sequence
//! (checked against the v1.18.0 swagger and docs). Implement per
//! `MILESTONES.md` M1–M4; the lifecycle is specified in `ARCHITECTURE.md` §3.
//!
//! Conventions (binding, D2): every Firecracker process runs with
//! `cwd = <data>/envs/<env_id>/` and every path sent to its API is relative
//! to that directory (`rootfs.ext4`, `v.sock`, `uffd.sock`,
//! `../../nodes/<node_id>/vmstate`, `../../layers/<layer_id>.mem`).

pub mod agent_client;
mod env;
pub mod fc_api;
pub mod util;

pub use agent_client::ExecResult;
pub use env::Env;

use forkvm_pager::{LayerId, LayerStore, OwnerTable};
use std::io;
use std::path::PathBuf;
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
}

impl Ctx {
    pub fn new(data: PathBuf, firecracker: PathBuf) -> Self {
        Ctx { data, store: Mutex::new(LayerStore::new()), firecracker }
    }

    /// `$FORKVM_DATA` (default `~/forkvm-data`) and `$FORKVM_FIRECRACKER`
    /// (default: `firecracker` on `PATH`, then `~/.local/bin/firecracker`).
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
        Ok(Ctx::new(data, fc))
    }
}

/// How a node's memory is provided to a spawned env (D5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemBackend {
    /// A flat full memory file exists: `mem_backend {backend_type: "File"}`.
    File,
    /// Serve through the layer chain with a pager session.
    Uffd,
}

/// An immutable machine state (D1).
pub struct Node {
    pub id: String,
    /// Top of this node's memory chain. The node holds one pin on it.
    pub top_layer: LayerId,
    /// Cached owner table for the chain ending at `top_layer`. A child node's
    /// table is `parent.table.child(new_layer, depth)`.
    pub table: Arc<OwnerTable>,
    /// `Some` once the flattener has materialised the chain (then spawns use
    /// the File backend).
    pub flat_mem: Option<PathBuf>,
    pub parent: Option<String>,
    pub config: VmConfig,
    /// Page-fault order recorded by a session spawned from this node, used to
    /// prefetch for later spawns (scheme S-table+pf).
    pub fault_trace: Option<Arc<Vec<u64>>>,
}

impl Node {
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
    pub fn spawn(&self, _ctx: &Ctx, _backend: MemBackend) -> io::Result<Env> {
        todo!("M2 (File), M4 (Uffd)")
    }

    /// Unpin `top_layer`, unlink the files of every reclaimed layer
    /// (`forkvm_pager::store::remove_files`), remove `nodes/<nid>/`.
    pub fn drop_node(self, _ctx: &Ctx) -> io::Result<()> {
        todo!("M4")
    }
}
