//! Recovery after a crash (ARCHITECTURE §3.5, ADR-007; M6 task 5). No KVM:
//! every case builds synthetic layers and node dirs that look exactly like
//! what the code leaves on disk at one crash point, runs `recover`, and
//! checks what is served, what is deleted, and what is kept.

use forkvm_pager::layer::{id_hex, new_id};
use forkvm_pager::{Layer, LayerId, PAGE_SIZE};
use forkvm_vmm::recover::{boot_id, recover, sync_data, SYNCED_FILE};
use forkvm_vmm::Ctx;
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const PAGES: u64 = 16;

fn test_dir(name: &str) -> PathBuf {
    let root = std::env::var_os("FORKVM_TEST_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = root.join(format!("forkvm-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    for d in ["layers", "nodes", "envs"] {
        fs::create_dir_all(dir.join(d)).unwrap();
    }
    dir
}

fn ctx(data: &Path) -> Ctx {
    Ctx::new(data.to_path_buf(), PathBuf::from("/nonexistent/firecracker"))
}

fn paths(data: &Path, id: &LayerId) -> (PathBuf, PathBuf) {
    let hex = id_hex(id);
    (data.join("layers").join(format!("{hex}.mem")), data.join("layers").join(format!("{hex}.fvl")))
}

fn full_layer(data: &Path, fill: u8) -> LayerId {
    let id = new_id().unwrap();
    let (mem, idx) = paths(data, &id);
    fs::write(&mem, vec![fill; PAGES as usize * PAGE_SIZE]).unwrap();
    Layer::ingest_full(&mem, &idx, id).unwrap();
    id
}

fn diff_layer(data: &Path, parent: LayerId, pfns: &[u64], fill: u8) -> LayerId {
    let id = new_id().unwrap();
    let (mem, idx) = paths(data, &id);
    let page = vec![fill; PAGE_SIZE];
    Layer::create_from_pages(&mem, &idx, id, Some(parent), PAGES, pfns.iter().map(|&p| (p, page.as_slice()))).unwrap();
    id
}

/// How the node's `boot_id` field is written.
#[derive(Clone, Copy)]
enum Boot<'a> {
    This,
    Other(&'a str),
    Unrecorded,
}

/// A node dir with every file a checkpoint writes. `commit` writes
/// `node.json` (the commit record, I7).
fn node_dir(
    data: &Path,
    id: &str,
    top: &LayerId,
    parent: Option<&str>,
    flat: Option<&LayerId>,
    boot: Boot,
    commit: bool,
) {
    let dir = data.join("nodes").join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("vmstate"), b"state").unwrap();
    fs::write(dir.join("rootfs.ext4"), b"disk").unwrap();
    if !commit {
        return;
    }
    let mut v = serde_json::json!({
        "id": id, "top_layer": id_hex(top), "parent": parent, "depth": 0,
        "flat_mem": flat.map(|l| format!("../../layers/{}.mem", id_hex(l))),
        "config": {"vcpus": 2, "mem_mib": 1, "boot_args": "console=ttyS0"},
    });
    match boot {
        Boot::This => v["boot_id"] = boot_id().unwrap().into(),
        Boot::Other(b) => v["boot_id"] = b.into(),
        Boot::Unrecorded => {}
    }
    fs::write(dir.join("node.json"), serde_json::to_vec(&v).unwrap()).unwrap();
}

fn layer_exists(data: &Path, id: &LayerId) -> bool {
    let (mem, idx) = paths(data, id);
    assert_eq!(mem.exists(), idx.exists(), "layer {} is half there", id_hex(id));
    mem.exists()
}

fn ls(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()
}

fn served(r: &forkvm_vmm::recover::Recovery) -> Vec<String> {
    let mut v: Vec<String> = r.nodes.iter().map(|n| n.id.clone()).collect();
    v.sort();
    v
}

/// The base every case shares: a FULL base layer and its committed node.
fn with_base(data: &Path) -> LayerId {
    let base = full_layer(data, 1);
    node_dir(data, "nbase", &base, None, Some(&base), Boot::This, true);
    base
}

/// (a) Crash in a checkpoint after `snapshot/create` wrote vmstate, before
/// the memory file was complete enough to index: a node dir with vmstate
/// (and maybe rootfs) only, and a memory file without an index.
#[test]
fn crash_a_node_dir_without_node_json_is_deleted() {
    let data = test_dir("crash-a");
    with_base(&data);
    node_dir(&data, "nhalf", &new_id().unwrap(), Some("nbase"), None, Boot::This, false);
    fs::remove_file(data.join("nodes/nhalf/rootfs.ext4")).unwrap();
    let c = ctx(&data);
    let r = recover(&c).unwrap();
    assert_eq!(served(&r), ["nbase"]);
    assert!(r.quarantined.is_empty());
    assert!(!data.join("nodes/nhalf").exists());
    assert_eq!(r.deleted, ["nodes/nhalf"]);
    fs::remove_dir_all(&data).unwrap();
}

/// (b) Crash after Firecracker wrote `<lid>.mem`, before its index existed.
#[test]
fn crash_b_memory_file_without_index_is_deleted() {
    let data = test_dir("crash-b");
    let base = with_base(&data);
    let lid = new_id().unwrap();
    let (mem, idx) = paths(&data, &lid);
    fs::write(&mem, vec![7u8; PAGES as usize * PAGE_SIZE]).unwrap();
    fs::write(idx.with_extension("fvl.tmp"), b"half an index").unwrap();
    node_dir(&data, "nhalf", &lid, Some("nbase"), None, Boot::This, false);
    let c = ctx(&data);
    let r = recover(&c).unwrap();
    assert_eq!(served(&r), ["nbase"]);
    assert!(!mem.exists() && !idx.exists() && !idx.with_extension("fvl.tmp").exists());
    assert!(!data.join("nodes/nhalf").exists());
    assert_eq!(ls(&data.join("layers")), paths_names(&base));
    assert_eq!(c.store.lock().unwrap().len(), 1);
    fs::remove_dir_all(&data).unwrap();
}

fn paths_names(id: &LayerId) -> BTreeSet<String> {
    let hex = id_hex(id);
    [format!("{hex}.mem"), format!("{hex}.fvl")].into_iter().collect()
}

/// (c) Crash after ingest (layer index written) but before `node.json`: the
/// layer is complete but no node references it.
#[test]
fn crash_c_indexed_layer_without_node_json_is_reclaimed() {
    let data = test_dir("crash-c");
    let base = with_base(&data);
    let lid = diff_layer(&data, base, &[1, 2], 5);
    node_dir(&data, "nhalf", &lid, Some("nbase"), None, Boot::This, false);
    let c = ctx(&data);
    let r = recover(&c).unwrap();
    assert_eq!(served(&r), ["nbase"]);
    assert!(!data.join("nodes/nhalf").exists());
    assert!(!layer_exists(&data, &lid), "uncommitted layer survived");
    assert!(layer_exists(&data, &base));
    assert_eq!(r.reclaimed_layers, 1);
    let store = c.store.lock().unwrap();
    assert_eq!((store.len(), store.pins(&base), store.children(&base)), (1, Some(1), Some(0)));
    drop(store);
    fs::remove_dir_all(&data).unwrap();
}

/// (d) A complete tree, plus garbage left by envs that died with the
/// previous process: nodes are served with their chains, owner tables and
/// pins; the garbage is reclaimed.
#[test]
fn crash_d_complete_nodes_are_served_and_orphans_reclaimed() {
    let data = test_dir("crash-d");
    let base = with_base(&data);
    let d1 = diff_layer(&data, base, &[2, 3], 2);
    let d2 = diff_layer(&data, d1, &[3, 9], 3);
    node_dir(&data, "ndeep", &d2, Some("nbase"), None, Boot::This, true);
    // Garbage: an env's chain-top layers (no node), and an unrelated base.
    let orphan1 = diff_layer(&data, base, &[5], 7);
    let orphan2 = diff_layer(&data, orphan1, &[6], 8);
    let lonely_base = full_layer(&data, 9);

    let c = ctx(&data);
    let r = recover(&c).unwrap();
    assert_eq!(served(&r), ["nbase", "ndeep"]);
    assert!(r.quarantined.is_empty() && r.deleted.is_empty() && !r.reclaim_skipped);
    assert_eq!(r.reclaimed_layers, 3);
    let nbase = r.nodes.iter().find(|n| n.id == "nbase").unwrap();
    let ndeep = r.nodes.iter().find(|n| n.id == "ndeep").unwrap();
    assert_eq!((nbase.depth, nbase.top_layer, nbase.parent.as_deref()), (1, base, None));
    assert_eq!(nbase.flat_mem.as_deref(), Some(paths(&data, &base).0.as_path()));
    assert_eq!((ndeep.depth, ndeep.top_layer, ndeep.parent.as_deref()), (3, d2, Some("nbase")));
    assert!(ndeep.flat_mem.is_none());
    assert_eq!((ndeep.config.vcpus, ndeep.config.mem_mib), (2, 1));
    let owners: Vec<u16> = (0..PAGES).map(|p| ndeep.table.owner(p)).collect();
    assert_eq!((owners[0], owners[2], owners[3], owners[9]), (0, 1, 2, 2));
    {
        let store = c.store.lock().unwrap();
        assert_eq!(store.len(), 3, "only base, d1, d2 survive");
        assert_eq!((store.pins(&base), store.pins(&d1), store.pins(&d2)), (Some(1), Some(0), Some(1)));
        assert_eq!((store.children(&base), store.children(&d1)), (Some(1), Some(1)));
    }
    for gone in [orphan1, orphan2, lonely_base] {
        assert!(!layer_exists(&data, &gone), "unreferenced layer {} was not reclaimed", id_hex(&gone));
    }
    // Dropping the recovered nodes reclaims everything, as in a live system.
    for n in r.nodes {
        n.drop_node(&c).unwrap();
    }
    assert!(c.store.lock().unwrap().is_empty());
    assert!(ls(&data.join("layers")).is_empty());
    assert!(ls(&data.join("nodes")).is_empty());
    fs::remove_dir_all(&data).unwrap();
}

/// (e) Flattening interrupted. `prepare_flat` materialises into
/// `<new>.mem.tmp`, renames it, indexes it; `adopt_flat` rewrites
/// `node.json` to point at it, then unpins the old chain.
#[test]
fn crash_e_flatten_before_and_after_the_node_json_rewrite() {
    // Before the rewrite: the flat layer is complete but unreferenced, and a
    // second materialisation was still in its temp file.
    let data = test_dir("crash-e1");
    let base = with_base(&data);
    let d1 = diff_layer(&data, base, &[4], 4);
    node_dir(&data, "nmid", &d1, Some("nbase"), None, Boot::This, true);
    let flat = full_layer(&data, 4);
    let tmp = data.join("layers/0123456789abcdef0123456789abcdef.mem.tmp");
    fs::write(&tmp, b"partial").unwrap();
    let c = ctx(&data);
    let r = recover(&c).unwrap();
    assert_eq!(served(&r), ["nbase", "nmid"]);
    let nmid = r.nodes.iter().find(|n| n.id == "nmid").unwrap();
    assert_eq!((nmid.top_layer, nmid.depth, nmid.flat_mem.is_none()), (d1, 2, true));
    assert!(!layer_exists(&data, &flat) && !tmp.exists());
    assert!(layer_exists(&data, &d1) && layer_exists(&data, &base));
    fs::remove_dir_all(&data).unwrap();

    // After the rewrite, before the old chain was unpinned: node.json names
    // the flat layer; the old diff is no longer referenced.
    let data = test_dir("crash-e2");
    let base = with_base(&data);
    let d1 = diff_layer(&data, base, &[4], 4);
    let flat = full_layer(&data, 4);
    node_dir(&data, "nmid", &flat, Some("nbase"), Some(&flat), Boot::This, true);
    let c = ctx(&data);
    let r = recover(&c).unwrap();
    assert_eq!(served(&r), ["nbase", "nmid"]);
    let nmid = r.nodes.iter().find(|n| n.id == "nmid").unwrap();
    assert_eq!((nmid.top_layer, nmid.depth), (flat, 1));
    assert_eq!(nmid.flat_mem.as_deref(), Some(paths(&data, &flat).0.as_path()));
    assert!(!layer_exists(&data, &d1), "old chain survived");
    assert!(layer_exists(&data, &flat) && layer_exists(&data, &base));
    fs::remove_dir_all(&data).unwrap();
}

/// (f) `drop(node)` interrupted after it removed `node.json` (the
/// un-commit), before it unlinked layers or removed the dir.
#[test]
fn crash_f_drop_after_node_json_removal() {
    let data = test_dir("crash-f");
    let base = with_base(&data);
    let d1 = diff_layer(&data, base, &[1], 1);
    node_dir(&data, "ndropped", &d1, Some("nbase"), None, Boot::This, false);
    let c = ctx(&data);
    let r = recover(&c).unwrap();
    assert_eq!(served(&r), ["nbase"]);
    assert!(!data.join("nodes/ndropped").exists());
    assert!(!layer_exists(&data, &d1));
    fs::remove_dir_all(&data).unwrap();

    // The live path: drop_node removes node.json before anything else, so
    // a failure (or crash) after that point leaves exactly the state above.
    // Force the layer unlink to fail with a read-only layers/ dir.
    // SAFETY: plain getuid(2).
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("crash_f: running as root, read-only directory check skipped");
        fs::remove_dir_all(&data).ok();
        return;
    }
    let data = test_dir("crash-f-live");
    let base = with_base(&data);
    let d1 = diff_layer(&data, base, &[1], 1);
    node_dir(&data, "nlive", &d1, Some("nbase"), None, Boot::This, true);
    let c = ctx(&data);
    let r = recover(&c).unwrap();
    let nlive = r.nodes.into_iter().find(|n| n.id == "nlive").unwrap();
    let layers = data.join("layers");
    fs::set_permissions(&layers, fs::Permissions::from_mode(0o555)).unwrap();
    let dropped = nlive.drop_node(&c);
    fs::set_permissions(&layers, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(dropped.is_err(), "drop_node should fail to unlink the layer");
    assert!(!data.join("nodes/nlive/node.json").exists(), "node.json must be removed first (I7)");
    assert!(data.join("nodes/nlive").exists() && layer_exists(&data, &d1));
    // A restart finishes the drop.
    let c2 = ctx(&data);
    let r2 = recover(&c2).unwrap();
    assert_eq!(served(&r2), ["nbase"]);
    assert!(!data.join("nodes/nlive").exists() && !layer_exists(&data, &d1));
    fs::remove_dir_all(&data).unwrap();
}

/// (g) An unreadable `node.json` next to a healthy node: the healthy node is
/// served, the other quarantined with its files intact, and nothing is
/// reclaimed (its layers cannot be told from garbage).
#[test]
fn crash_g_corrupt_node_json_quarantines_and_skips_reclaim() {
    let data = test_dir("crash-g");
    let base = with_base(&data);
    let d1 = diff_layer(&data, base, &[1], 1);
    node_dir(&data, "nbad", &d1, Some("nbase"), None, Boot::This, true);
    fs::write(data.join("nodes/nbad/node.json"), b"{\"id\": \"nbad\", \"top_la").unwrap();
    let orphan = diff_layer(&data, base, &[2], 2);
    // Also a committed node whose layer is missing.
    node_dir(&data, "nlost", &new_id().unwrap(), Some("nbase"), None, Boot::This, true);
    let c = ctx(&data);
    let r = recover(&c).unwrap();
    assert_eq!(served(&r), ["nbase"]);
    let mut q: Vec<&str> = r.quarantined.iter().map(|q| q.id.as_str()).collect();
    q.sort();
    assert_eq!(q, ["nbad", "nlost"]);
    assert!(r.reclaim_skipped && r.reclaimed_layers == 0);
    for l in [base, d1, orphan] {
        assert!(layer_exists(&data, &l), "layer {} was deleted despite a quarantined node", id_hex(&l));
    }
    assert!(data.join("nodes/nbad/node.json").exists() && data.join("nodes/nlost/node.json").exists());
    assert_eq!(c.store.lock().unwrap().len(), 3, "every layer stays loaded (pinned)");
    fs::remove_dir_all(&data).unwrap();
}

/// (h) Host-crash guard: a node written in another boot is served only if
/// `synced.json` lists it; a node with no recorded boot (written before the
/// field existed) counts as another boot.
#[test]
fn crash_h_foreign_boot_needs_synced_json() {
    let data = test_dir("crash-h");
    let base = with_base(&data);
    let d1 = diff_layer(&data, base, &[1], 1);
    let d2 = diff_layer(&data, base, &[2], 2);
    let d3 = diff_layer(&data, base, &[3], 3);
    node_dir(&data, "nsynced", &d1, Some("nbase"), None, Boot::Other("old-boot"), true);
    node_dir(&data, "nunsynced", &d2, Some("nbase"), None, Boot::Other("old-boot"), true);
    node_dir(&data, "nlegacy", &d3, Some("nbase"), None, Boot::Unrecorded, true);
    fs::write(
        data.join(SYNCED_FILE),
        serde_json::to_vec(&serde_json::json!({"boot_id": "old-boot",
            "nodes": {"nsynced": id_hex(&d1), "nbase": id_hex(&base)}}))
        .unwrap(),
    )
    .unwrap();
    let c = ctx(&data);
    let r = recover(&c).unwrap();
    assert_eq!(served(&r), ["nbase", "nsynced"]);
    let mut q: Vec<&str> = r.quarantined.iter().map(|q| q.id.as_str()).collect();
    q.sort();
    assert_eq!(q, ["nlegacy", "nunsynced"]);
    assert!(r.quarantined.iter().all(|q| q.reason.contains(SYNCED_FILE)), "{:?}", r.quarantined);
    assert!(r.reclaim_skipped);
    for l in [base, d1, d2, d3] {
        assert!(layer_exists(&data, &l));
    }
    fs::remove_dir_all(&data).unwrap();

    // sync_data records the given nodes for the current boot.
    let data = test_dir("crash-h-sync");
    let c = ctx(&data);
    let (ta, tb) = (new_id().unwrap(), new_id().unwrap());
    sync_data(&c, &[("nb".to_string(), tb), ("na".to_string(), ta)]).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&fs::read(data.join(SYNCED_FILE)).unwrap()).unwrap();
    assert_eq!(v["boot_id"], boot_id().unwrap());
    assert_eq!(v["nodes"], serde_json::json!({"na": id_hex(&ta), "nb": id_hex(&tb)}));
    assert!(!data.join(format!("{SYNCED_FILE}.tmp")).exists());
    fs::remove_dir_all(&data).unwrap();
}

/// (i) ADR-010: sync, then flatten, then a host crash. `synced.json` records
/// the node with its pre-flatten top layer; `node.json` names the new flat
/// layer, whose data may never have reached the disk. The node must be
/// quarantined, not served, and nothing reclaimed. The same node with a
/// matching record is served.
#[test]
fn crash_i_flatten_after_sync_then_host_crash() {
    let data = test_dir("crash-i");
    let base = full_layer(&data, 1);
    node_dir(&data, "nbase", &base, None, Some(&base), Boot::Other("old-boot"), true);
    let d1 = diff_layer(&data, base, &[4], 4);
    // Synced while nmid still pointed at d1.
    let synced = serde_json::json!({"boot_id": "old-boot",
        "nodes": {"nbase": id_hex(&base), "nmid": id_hex(&d1)}});
    fs::write(data.join(SYNCED_FILE), serde_json::to_vec(&synced).unwrap()).unwrap();
    // Then flattened (node.json rewritten to the flat layer) in the same,
    // now crashed, boot.
    let flat = full_layer(&data, 4);
    node_dir(&data, "nmid", &flat, Some("nbase"), Some(&flat), Boot::Other("old-boot"), true);
    let c = ctx(&data);
    let r = recover(&c).unwrap();
    assert_eq!(served(&r), ["nbase"]);
    assert_eq!(r.quarantined.len(), 1);
    assert_eq!(r.quarantined[0].id, "nmid");
    assert!(r.quarantined[0].reason.contains(&id_hex(&d1)), "{:?}", r.quarantined);
    assert!(r.reclaim_skipped);
    for l in [base, d1, flat] {
        assert!(layer_exists(&data, &l));
    }
    fs::remove_dir_all(&data).unwrap();

    // Control: had the sync happened after the flatten, the node is served.
    let data = test_dir("crash-i-ok");
    let base = full_layer(&data, 1);
    node_dir(&data, "nbase", &base, None, Some(&base), Boot::Other("old-boot"), true);
    let flat = full_layer(&data, 4);
    node_dir(&data, "nmid", &flat, Some("nbase"), Some(&flat), Boot::Other("old-boot"), true);
    let synced = serde_json::json!({"boot_id": "old-boot",
        "nodes": {"nbase": id_hex(&base), "nmid": id_hex(&flat)}});
    fs::write(data.join(SYNCED_FILE), serde_json::to_vec(&synced).unwrap()).unwrap();
    let r = recover(&ctx(&data)).unwrap();
    assert_eq!(served(&r), ["nbase", "nmid"]);
    fs::remove_dir_all(&data).unwrap();
}

/// (j) ADR-010: an I/O error while checking whether a node is committed (here
/// EACCES on an unreadable node dir) quarantines the node and deletes
/// nothing, where `Path::exists()` would have read "absent" and deleted it.
#[test]
fn crash_j_check_error_quarantines_never_deletes() {
    // SAFETY: plain geteuid(2).
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("crash_j: running as root, permission-based error injection skipped");
        return;
    }
    let data = test_dir("crash-j");
    let base = with_base(&data);
    let d1 = diff_layer(&data, base, &[1], 1);
    node_dir(&data, "nlocked", &d1, Some("nbase"), None, Boot::This, true);
    let locked = data.join("nodes/nlocked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let r = recover(&ctx(&data));
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    let r = r.unwrap();
    assert_eq!(served(&r), ["nbase"]);
    assert_eq!(r.quarantined.len(), 1, "{:?}", r.quarantined);
    assert_eq!(r.quarantined[0].id, "nlocked");
    assert!(r.deleted.is_empty(), "{:?}", r.deleted);
    assert!(r.reclaim_skipped);
    assert!(locked.join("node.json").exists() && layer_exists(&data, &d1));
    fs::remove_dir_all(&data).unwrap();
}

/// ADR-006: a node's `fault.trace` is loaded back by recovery; a malformed
/// one is ignored (the trace is an optimisation and never quarantines).
#[test]
fn fault_trace_is_recovered_and_malformed_ones_ignored() {
    let data = test_dir("trace");
    let base = with_base(&data);
    let d1 = diff_layer(&data, base, &[1], 1);
    node_dir(&data, "ntrace", &d1, Some("nbase"), None, Boot::This, true);
    let pfns: Vec<u64> = vec![3, 1, 4, 15, 9];
    let bytes: Vec<u8> = pfns.iter().flat_map(|p| p.to_le_bytes()).collect();
    fs::write(data.join("nodes/ntrace").join(forkvm_vmm::FAULT_TRACE_FILE), bytes).unwrap();
    fs::write(data.join("nodes/nbase").join(forkvm_vmm::FAULT_TRACE_FILE), b"odd").unwrap();
    let r = recover(&ctx(&data)).unwrap();
    assert_eq!(served(&r), ["nbase", "ntrace"]);
    let nt = r.nodes.iter().find(|n| n.id == "ntrace").unwrap();
    assert_eq!(nt.fault_trace.as_deref(), Some(&pfns));
    assert!(r.nodes.iter().find(|n| n.id == "nbase").unwrap().fault_trace.is_none());
    fs::remove_dir_all(&data).unwrap();
}
