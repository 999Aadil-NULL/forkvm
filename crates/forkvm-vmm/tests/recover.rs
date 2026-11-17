//! `recover_nodes`: rebuild the layer store and nodes from disk (no KVM).

use forkvm_pager::layer::{id_hex, new_id};
use forkvm_pager::{Layer, LayerId, PAGE_SIZE};
use forkvm_vmm::{recover_nodes, Ctx};
use std::fs;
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

fn node_dir(data: &Path, id: &str, top: &LayerId, parent: Option<&str>, flat: Option<&LayerId>) {
    let dir = data.join("nodes").join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("vmstate"), b"state").unwrap();
    fs::write(dir.join("rootfs.ext4"), b"disk").unwrap();
    let v = serde_json::json!({
        "id": id, "top_layer": id_hex(top), "parent": parent, "depth": 0,
        "flat_mem": flat.map(|l| format!("../../layers/{}.mem", id_hex(l))),
        "config": {"vcpus": 2, "mem_mib": 1, "boot_args": "console=ttyS0"},
    });
    fs::write(dir.join("node.json"), serde_json::to_vec(&v).unwrap()).unwrap();
}

#[test]
fn recovers_nodes_and_reclaims_unreferenced_layers() {
    let data = test_dir("recover");
    let base = full_layer(&data, 1);
    let d1 = diff_layer(&data, base, &[2, 3], 2);
    let d2 = diff_layer(&data, d1, &[3, 9], 3);
    // Garbage: a diff chain no node references (left by envs that died).
    let orphan1 = diff_layer(&data, base, &[5], 7);
    let orphan2 = diff_layer(&data, orphan1, &[6], 8);
    // A second, unrelated base that no node references.
    let lonely_base = full_layer(&data, 9);
    fs::write(data.join("layers/half-written.mem.tmp"), b"x").unwrap();

    node_dir(&data, "nbase", &base, None, Some(&base));
    node_dir(&data, "ndeep", &d2, Some("nbase"), None);
    // Broken nodes must be skipped, not fatal and not deleted.
    node_dir(&data, "nmissing", &new_id().unwrap(), None, None);
    fs::create_dir_all(data.join("nodes/nojson")).unwrap();

    let ctx = Ctx::new(data.clone(), PathBuf::from("/nonexistent/firecracker"));
    let mut nodes = recover_nodes(&ctx).expect("recover");
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(nodes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), ["nbase", "ndeep"]);

    let (nbase, ndeep) = (&nodes[0], &nodes[1]);
    assert_eq!((nbase.depth, nbase.top_layer, nbase.parent.as_deref()), (1, base, None));
    assert_eq!(nbase.flat_mem.as_deref(), Some(paths(&data, &base).0.as_path()));
    assert_eq!((ndeep.depth, ndeep.top_layer, ndeep.parent.as_deref()), (3, d2, Some("nbase")));
    assert!(ndeep.flat_mem.is_none());
    assert_eq!((ndeep.config.vcpus, ndeep.config.mem_mib), (2, 1));
    // Owner table rebuilt for the chain base <- d1 <- d2.
    let owners: Vec<u16> = (0..PAGES).map(|p| ndeep.table.owner(p)).collect();
    assert_eq!(owners[2], 1);
    assert_eq!(owners[3], 2);
    assert_eq!(owners[9], 2);
    assert_eq!(owners[0], 0);

    {
        let store = ctx.store.lock().unwrap();
        assert_eq!(store.len(), 3, "only base, d1, d2 survive");
        // Exactly the pins a running system would hold: one per node top.
        assert_eq!((store.pins(&base), store.pins(&d1), store.pins(&d2)), (Some(1), Some(0), Some(1)));
        assert_eq!((store.children(&base), store.children(&d1)), (Some(1), Some(1)));
    }
    for gone in [orphan1, orphan2, lonely_base] {
        let (mem, idx) = paths(&data, &gone);
        assert!(!mem.exists() && !idx.exists(), "unreferenced layer {} was not reclaimed", id_hex(&gone));
    }
    assert!(!data.join("layers/half-written.mem.tmp").exists());
    assert!(data.join("nodes/nmissing/node.json").exists() && data.join("nodes/nojson").exists());

    // Dropping the recovered nodes reclaims everything, as in a live system.
    for n in nodes {
        n.drop_node(&ctx).unwrap();
    }
    assert!(ctx.store.lock().unwrap().is_empty());
    assert_eq!(fs::read_dir(data.join("layers")).unwrap().count(), 0);
    let _ = fs::remove_dir_all(&data);
}
