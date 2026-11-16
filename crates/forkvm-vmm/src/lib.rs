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

use forkvm_pager::{LayerId, LayerStore, OwnerTable, Session};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

/// Shared state handed to every operation.
pub struct Ctx {
    /// `$FORKVM_DATA`, a reflink-capable filesystem (D7).
    pub data: PathBuf,
    pub store: Mutex<LayerStore>,
    /// Path of the pinned `firecracker` binary.
    pub firecracker: PathBuf,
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
    /// populated and never faults again.
    pub session: Option<Session>,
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
    pub fn create(_ctx: &Ctx, _image: &str, _config: &VmConfig) -> io::Result<Env> {
        todo!("M1")
    }

    /// Run one agent request (`forkvm_proto::Request`) over a fresh vsock
    /// connection and collect replies until the terminal one.
    pub fn request(&self, _req: &forkvm_proto::Request, _timeout: Duration) -> io::Result<Vec<forkvm_proto::Reply>> {
        todo!("M1")
    }

    /// Checkpoint into a new node (ARCHITECTURE §3.2). Sequence:
    /// 1. `PATCH /vm {"state": "Paused"}`
    /// 2. `PUT /snapshot/create {"snapshot_type": "Full" if chain_top is None else "Diff",
    ///    "snapshot_path": "../../nodes/<nid>/vmstate", "mem_file_path": "../../layers/<lid>.mem",
    ///    "sync_snapshot_files": false}`
    /// 3. reflink `rootfs.ext4` → `nodes/<nid>/rootfs.ext4` (ioctl `FICLONE`)
    /// 4. `Layer::ingest_full` (Full) or `Layer::ingest_sparse(.., parent = chain_top)` (Diff);
    ///    `store.insert` (the insert pin belongs to the new node)
    /// 5. `PATCH /vm {"state": "Resumed"}`; set `self.chain_top = Some(lid)`
    /// 6. agent `PostFork` to the parent (its vsock connections were reset)
    ///
    /// Precondition (D4): no `request` in flight on this env.
    pub fn checkpoint(&mut self, _ctx: &Ctx) -> io::Result<Node> {
        todo!("M2 (Full), M4 (Diff)")
    }

    /// `checkpoint` + `n × Node::spawn`, spawns in parallel.
    pub fn fork(&mut self, _ctx: &Ctx, _n: usize) -> io::Result<(Node, Vec<Env>)> {
        todo!("M3")
    }

    /// SIGKILL the Firecracker process, stop the pager session, remove the env
    /// dir, and release the env's pin on its spawn node's top layer (I6),
    /// unlinking any layers that reclaims.
    pub fn destroy(self, _ctx: &Ctx) -> io::Result<()> {
        todo!("M1")
    }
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
