//! Rebuild the layer store and the node table from `$FORKVM_DATA` after a
//! restart (M5; crash rules of ARCHITECTURE §3.5, ADR-007). Envs are
//! ephemeral and are not recovered.
//!
//! Sources of truth on disk: `layers/<id>.fvl` + `.mem` (layer index and
//! data), `nodes/<nid>/node.json` (the node's commit record, I7) and
//! `synced.json` (node id → top layer id known to be durable across a host
//! crash, ADR-010).

use crate::{Ctx, Node, VmConfig};
use forkvm_pager::layer::{id_from_hex, id_hex};
use forkvm_pager::{Layer, LayerId};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU32;
use std::sync::Arc;

/// Name of the durability record in the data dir (ARCHITECTURE §3.5).
pub const SYNCED_FILE: &str = "synced.json";

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// This host boot's id (`/proc/sys/kernel/random/boot_id`), recorded in
/// every `node.json`.
pub fn boot_id() -> io::Result<String> {
    Ok(fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim().to_string())
}

/// A committed node that recovery did not serve (ARCHITECTURE §3.5 step 4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quarantined {
    /// Node directory name.
    pub id: String,
    pub reason: String,
}

/// What `recover` found and did.
#[derive(Default)]
pub struct Recovery {
    /// Nodes served, each holding its one pin on its top layer.
    pub nodes: Vec<Node>,
    /// Committed nodes not served; nothing of them was deleted.
    pub quarantined: Vec<Quarantined>,
    /// Uncommitted leftovers deleted in step 3 (paths relative to the data dir).
    pub deleted: Vec<String>,
    /// Layers reclaimed in step 4 (0 when the reclaim was skipped).
    pub reclaimed_layers: usize,
    /// Step 4 was skipped because something was quarantined.
    pub reclaim_skipped: bool,
}

/// Parse `nodes/<nid>/node.json` into a `Node` whose chain is already in the
/// store. Does not pin anything. Errors carry the quarantine reason.
fn load_node(ctx: &Ctx, dir: &Path, boot: &str, synced: &HashMap<String, String>) -> io::Result<Node> {
    let v: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("node.json"))?).map_err(|e| invalid(format!("node.json: {e}")))?;
    let field = |k: &str| v.get(k).ok_or_else(|| invalid(format!("node.json: missing {k}")));
    let id = field("id")?.as_str().ok_or_else(|| invalid("node.json: id".into()))?.to_string();
    if Some(id.as_str()) != dir.file_name().and_then(|n| n.to_str()) {
        return Err(invalid(format!("node.json id {id} does not match its directory")));
    }
    let top_hex = field("top_layer")?.as_str().ok_or_else(|| invalid("node.json: top_layer".into()))?;
    let top_layer: LayerId = id_from_hex(top_hex).ok_or_else(|| invalid("node.json: top_layer".into()))?;
    // Host-crash guard (§3.5, ADR-010): a node written in another boot is
    // served only if synced.json records it *with this top layer*; a node
    // flattened after its last sync points at a flat layer that may not
    // have reached the disk.
    let node_boot = v.get("boot_id").and_then(|b| b.as_str());
    if node_boot != Some(boot) && synced.get(&id).map(String::as_str) != Some(top_hex) {
        let why = match synced.get(&id) {
            Some(t) => format!("{SYNCED_FILE} records top layer {t}, node.json names {top_hex}"),
            None => format!("not listed in {SYNCED_FILE}"),
        };
        return Err(invalid(format!(
            "written in boot {} and {why}; its files may be incomplete after a host crash",
            node_boot.unwrap_or("<unrecorded>")
        )));
    }
    let cfg = field("config")?;
    let config = VmConfig {
        vcpus: cfg["vcpus"].as_u64().ok_or_else(|| invalid("node.json: config.vcpus".into()))? as u8,
        mem_mib: cfg["mem_mib"].as_u64().ok_or_else(|| invalid("node.json: config.mem_mib".into()))? as u32,
        boot_args: cfg["boot_args"].as_str().unwrap_or_default().to_string(),
    };
    let flat_mem = v["flat_mem"].as_str().map(|p| match p.strip_prefix("../../") {
        Some(rel) => ctx.data.join(rel),
        None => p.into(),
    });
    for f in ["vmstate", "rootfs.ext4"] {
        if !dir.join(f).is_file() {
            return Err(invalid(format!("{f} is missing")));
        }
    }
    if let Some(flat) = &flat_mem {
        if !flat.is_file() {
            return Err(invalid(format!("flat memory file {} is missing", flat.display())));
        }
    }
    let chain = ctx.lock_store()?.chain(&top_layer).map_err(|e| invalid(format!("memory chain: {e}")))?;
    Ok(Node {
        id,
        top_layer,
        table: Arc::new(chain.owner_table()),
        flat_mem,
        parent: v["parent"].as_str().map(str::to_string),
        config,
        fault_trace: load_fault_trace(dir),
        depth: chain.depth() as u16,
        timings: Default::default(),
        spawns: AtomicU32::new(0),
    })
}

/// `synced.json` as node id → top layer hex. A missing, unreadable or
/// old-format (id list without top layers) file reads as empty, which can
/// only cause quarantine, never a wrong node being served.
/// `nodes/<nid>/fault.trace` if present and well-formed (ADR-006). The
/// trace is an optimisation, so a problem only loses it, it never quarantines.
fn load_fault_trace(dir: &Path) -> Option<Arc<Vec<u64>>> {
    let raw = match fs::read(dir.join(crate::FAULT_TRACE_FILE)) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
        Err(e) => {
            eprintln!("forkvm: {}: cannot read fault trace ({e}); ignored", dir.display());
            return None;
        }
    };
    if raw.is_empty() || raw.len() % 8 != 0 {
        eprintln!("forkvm: {}: fault trace has {} bytes; ignored", dir.display(), raw.len());
        return None;
    }
    let (chunks, _) = raw.as_chunks::<8>();
    Some(Arc::new(chunks.iter().map(|c| u64::from_le_bytes(*c)).collect()))
}

fn read_synced(data: &Path) -> HashMap<String, String> {
    let Ok(raw) = fs::read(data.join(SYNCED_FILE)) else { return HashMap::new() };
    match serde_json::from_slice::<serde_json::Value>(&raw) {
        Ok(v) => match v["nodes"].as_object() {
            Some(m) => m.iter().filter_map(|(id, t)| Some((id.clone(), t.as_str()?.to_string()))).collect(),
            None => {
                eprintln!("forkvm: {SYNCED_FILE} has no node → top layer map; treating it as empty");
                HashMap::new()
            }
        },
        Err(e) => {
            eprintln!("forkvm: {SYNCED_FILE} is unreadable ({e}); treating it as empty");
            HashMap::new()
        }
    }
}

fn remove_any(path: &Path) -> io::Result<()> {
    let r = if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) };
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// Load every layer and committed node under `ctx.data` into `ctx.store`
/// (which must be empty), following ARCHITECTURE §3.5 steps 2–4. The caller
/// (the orchestrator) has already done step 1: no Firecracker runs under
/// `envs/` and `envs/` is empty.
///
/// Afterwards each served node holds its one pin on its top layer, exactly
/// as after `Env::checkpoint`.
pub fn recover(ctx: &Ctx) -> io::Result<Recovery> {
    if !ctx.lock_store()?.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "recover needs an empty layer store"));
    }
    let layers_dir = ctx.data.join("layers");
    let nodes_dir = ctx.data.join("nodes");
    fs::create_dir_all(&layers_dir)?;
    fs::create_dir_all(&nodes_dir)?;
    let mut out = Recovery::default();
    let boot = boot_id()?;
    let synced = read_synced(&ctx.data);

    // Step 3 (first half, before anything is loaded): uncommitted leftovers.
    // - layers/*.tmp: unfinished index or flatten output;
    // - layers/<id>.mem without <id>.fvl: the index is written (temp + fsync
    //   + rename) only after the memory file is complete, so such a file
    //   belongs to an interrupted checkpoint or flatten;
    // - nodes/<nid>/ without node.json: an interrupted checkpoint, or a drop
    //   that had already un-committed the node (I7).
    // Existence is checked with `try_exists`: only a definite "absent" lets
    // something be deleted; an error (EACCES, EIO, ...) keeps the file and,
    // for a node, quarantines it (ADR-010).
    let mut unknown_nodes: HashSet<String> = HashSet::new();
    for entry in fs::read_dir(&layers_dir)?.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let leftover = if name.ends_with(".tmp") {
            true
        } else if let Some(hex) = name.strip_suffix(".mem") {
            match layers_dir.join(format!("{hex}.fvl")).try_exists() {
                Ok(exists) => !exists,
                Err(e) => {
                    eprintln!("forkvm: cannot check the index of layers/{name} ({e}); kept");
                    false
                }
            }
        } else {
            false
        };
        if leftover {
            remove_any(&path)?;
            out.deleted.push(format!("layers/{name}"));
        }
    }
    for entry in fs::read_dir(&nodes_dir)?.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        match path.join("node.json").try_exists() {
            Ok(true) => {}
            Ok(false) => {
                remove_any(&path)?;
                out.deleted.push(format!("nodes/{name}"));
            }
            Err(e) => {
                eprintln!("forkvm: node {name} quarantined: cannot check node.json ({e})");
                out.quarantined.push(Quarantined { id: name.clone(), reason: format!("cannot check node.json: {e}") });
                unknown_nodes.insert(name);
            }
        }
    }

    // Step 2a: open every layer index. An index that cannot be opened is
    // reported and left alone; it is never reclaimed (it is not in the store).
    let mut pending: HashMap<LayerId, Layer> = HashMap::new();
    for entry in fs::read_dir(&layers_dir)?.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(hex) = name.strip_suffix(".fvl") else { continue };
        match Layer::open(&path, &layers_dir.join(format!("{hex}.mem"))) {
            Ok(layer) if id_hex(&layer.id()) == hex => {
                pending.insert(layer.id(), layer);
            }
            Ok(_) => eprintln!("forkvm: layer index {name} holds a different id; skipped"),
            Err(e) => eprintln!("forkvm: cannot open layer {name}: {e}; skipped"),
        }
    }
    // Insert parents before children. `insert` gives each layer one pin,
    // which step 4 drops again.
    let mut inserted: Vec<LayerId> = Vec::new();
    loop {
        let ready: Vec<LayerId> = {
            let store = ctx.lock_store()?;
            pending.iter().filter(|(_, l)| l.parent().is_none_or(|p| store.contains(&p))).map(|(id, _)| *id).collect()
        };
        if ready.is_empty() {
            break;
        }
        let mut store = ctx.lock_store()?;
        for id in ready {
            if let Some(layer) = pending.remove(&id) {
                store.insert(Arc::new(layer))?;
                inserted.push(id);
            }
        }
    }
    for id in pending.keys() {
        eprintln!("forkvm: layer {} has no parent in layers/; skipped", id_hex(id));
    }

    // Step 2b: every committed node is served or quarantined.
    let mut dirs: Vec<PathBuf> = fs::read_dir(&nodes_dir)?.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    for dir in dirs {
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if unknown_nodes.contains(&name) {
            continue;
        }
        match load_node(ctx, &dir, &boot, &synced) {
            Ok(node) => {
                ctx.lock_store()?.pin(&node.top_layer)?;
                out.nodes.push(node);
            }
            Err(e) => {
                eprintln!("forkvm: node {name} quarantined: {e}");
                out.quarantined.push(Quarantined { id: name, reason: e.to_string() });
            }
        }
    }

    // Step 4: drop the insert pins, which reclaims what no node reaches;
    // only if every committed node was loaded. Otherwise keep every layer
    // (pinned) for this start: a quarantined node's layers cannot be told
    // from garbage.
    if out.quarantined.is_empty() {
        let before = ctx.lock_store()?.len();
        for id in inserted {
            if ctx.lock_store()?.contains(&id) {
                ctx.unpin_layer(&id)?;
            }
        }
        out.reclaimed_layers = before - ctx.lock_store()?.len();
    } else {
        out.reclaim_skipped = true;
        eprintln!("forkvm: {} quarantined node(s); unreferenced layers are kept this start", out.quarantined.len());
    }
    Ok(out)
}

/// `recover`, returning only the served nodes (kept for callers that do not
/// report quarantine).
pub fn recover_nodes(ctx: &Ctx) -> io::Result<Vec<Node>> {
    Ok(recover(ctx)?.nodes)
}

/// Host-crash guard (ARCHITECTURE §3.5, ADR-010): `syncfs` the data dir's
/// filesystem, then record `nodes` (id, top layer) as durable in
/// `synced.json` (temp file, fsync, rename, directory fsync). The caller
/// must read each node's top layer *before* calling, so a flatten that races
/// with the sync is recorded with the old top and the node counts as
/// unsynced. Called by the orchestrator periodically, after creating an
/// image base node, and at clean shutdown.
pub fn sync_data(ctx: &Ctx, nodes: &[(String, LayerId)]) -> io::Result<()> {
    let dir = File::open(&ctx.data)?;
    // SAFETY: syncfs on a valid fd.
    if unsafe { libc::syncfs(dir.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let map: serde_json::Map<String, serde_json::Value> =
        nodes.iter().map(|(id, top)| (id.clone(), serde_json::Value::String(id_hex(top)))).collect();
    let v = serde_json::json!({"boot_id": boot_id()?, "nodes": map});
    let tmp = ctx.data.join(format!("{SYNCED_FILE}.tmp"));
    let mut f = File::create(&tmp)?;
    f.write_all(&serde_json::to_vec_pretty(&v).map_err(io::Error::other)?)?;
    f.sync_all()?;
    fs::rename(&tmp, ctx.data.join(SYNCED_FILE))?;
    dir.sync_all()
}
