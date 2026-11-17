//! Rebuild the layer store and the node table from `$FORKVM_DATA` after a
//! restart (M5). Envs are ephemeral and are not recovered.
//!
//! Sources of truth on disk: `layers/<id>.fvl` + `.mem` (layer index and
//! data) and `nodes/<nid>/node.json` (written by `Env::checkpoint`).

use crate::{Ctx, Node, VmConfig};
use forkvm_pager::layer::{id_from_hex, id_hex};
use forkvm_pager::{Layer, LayerId};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicU32;
use std::sync::Arc;

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// Parse `nodes/<nid>/node.json` into a `Node` whose chain is already in the
/// store. Does not pin anything.
fn load_node(ctx: &Ctx, dir: &Path) -> io::Result<Node> {
    let v: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("node.json"))?).map_err(|e| invalid(e.to_string()))?;
    let field = |k: &str| v.get(k).ok_or_else(|| invalid(format!("node.json: missing {k}")));
    let id = field("id")?.as_str().ok_or_else(|| invalid("node.json: id".into()))?.to_string();
    if Some(id.as_str()) != dir.file_name().and_then(|n| n.to_str()) {
        return Err(invalid(format!("node.json id {id} does not match its directory")));
    }
    let top_layer: LayerId =
        field("top_layer")?.as_str().and_then(id_from_hex).ok_or_else(|| invalid("node.json: top_layer".into()))?;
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
            return Err(invalid(format!("node {id}: {f} is missing")));
        }
    }
    if let Some(flat) = &flat_mem {
        if !flat.is_file() {
            return Err(invalid(format!("node {id}: flat memory file {} is missing", flat.display())));
        }
    }
    let chain = ctx.lock_store()?.chain(&top_layer)?;
    Ok(Node {
        id,
        top_layer,
        table: Arc::new(chain.owner_table()),
        flat_mem,
        parent: v["parent"].as_str().map(str::to_string),
        config,
        fault_trace: None,
        depth: chain.depth() as u16,
        timings: Default::default(),
        spawns: AtomicU32::new(0),
    })
}

/// Load every layer and node found under `ctx.data` into `ctx.store` (which
/// must be empty) and return the nodes. Afterwards each node holds its one
/// pin on its top layer, exactly as after `Env::checkpoint`; layers that no
/// node reaches (left by envs that died with the previous process) are
/// reclaimed and their files removed. Unreadable layers and nodes are
/// reported on stderr and skipped, never deleted.
pub fn recover_nodes(ctx: &Ctx) -> io::Result<Vec<Node>> {
    if !ctx.lock_store()?.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "recover_nodes needs an empty layer store"));
    }
    let layers_dir = ctx.data.join("layers");
    fs::create_dir_all(&layers_dir)?;
    fs::create_dir_all(ctx.data.join("nodes"))?;

    // 1. Open every layer that has both files.
    let mut pending: HashMap<LayerId, Layer> = HashMap::new();
    for entry in fs::read_dir(&layers_dir)?.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".tmp") {
            // Unfinished index or flatten output of the previous process.
            let _ = fs::remove_file(&path);
            continue;
        }
        let Some(hex) = name.strip_suffix(".fvl") else { continue };
        match Layer::open(&path, &layers_dir.join(format!("{hex}.mem"))) {
            Ok(layer) if id_hex(&layer.id()) == hex => {
                pending.insert(layer.id(), layer);
            }
            Ok(_) => eprintln!("forkvm: layer index {name} holds a different id; skipped"),
            Err(e) => eprintln!("forkvm: cannot open layer {name}: {e}; skipped"),
        }
    }

    // 2. Insert parents before children. `insert` gives each layer one pin,
    //    which step 4 drops again.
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

    // 3. Nodes: each takes its pin on its top layer.
    let mut nodes = Vec::new();
    for entry in fs::read_dir(ctx.data.join("nodes"))?.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        match load_node(ctx, &dir) {
            Ok(node) => {
                ctx.lock_store()?.pin(&node.top_layer)?;
                nodes.push(node);
            }
            Err(e) => eprintln!("forkvm: cannot recover node in {}: {e}; skipped", dir.display()),
        }
    }

    // 4. Drop the insert pins. What is left unpinned and childless is garbage.
    for id in inserted {
        if ctx.lock_store()?.contains(&id) {
            ctx.unpin_layer(&id)?;
        }
    }
    Ok(nodes)
}
