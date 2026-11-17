//! Layer format, chain resolution and GC, checked against a naive model.

mod common;
use common::*;
use forkvm_pager::layer::{ExtentScanner, Layer, ScanConfig, PAGE_SIZE};
use forkvm_pager::store::remove_files;
use forkvm_pager::{Chain, LayerStore, OwnerTable};

const MEM_PAGES: u64 = 300; // deliberately not a multiple of 64

#[test]
fn walk_table_and_model_agree() {
    for seed in [1u64, 0xdead_beef, 42] {
        let dir = test_dir(&format!("model-{seed}"));
        let (chain, model) = random_chain(&dir, MEM_PAGES, 12, seed);
        assert_eq!(chain.depth(), 12);
        let table = chain.owner_table();
        for pfn in 0..MEM_PAGES {
            let w = chain.resolve_walk(pfn);
            assert_eq!(w, table.owner(pfn), "pfn {pfn}");
            assert_eq!(chain.layers()[w as usize].page(pfn), page(model[pfn as usize], pfn).as_slice(), "pfn {pfn}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn incremental_table_equals_table_from_scratch() {
    let dir = test_dir("incremental");
    let (chain, _) = random_chain(&dir, MEM_PAGES, 9, 7);
    let mut t = OwnerTable::base(MEM_PAGES);
    for (i, l) in chain.layers().iter().enumerate().skip(1) {
        t = t.child(l, i as u16);
    }
    assert_eq!(t, chain.owner_table());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn materialize_matches_model_and_reopens() {
    let dir = test_dir("materialize");
    let (chain, model) = random_chain(&dir, MEM_PAGES, 8, 99);
    let out = dir.join("flat.mem");
    chain.materialize(&out).unwrap();
    let flat = std::fs::read(&out).unwrap();
    assert_eq!(flat.len(), MEM_PAGES as usize * PAGE_SIZE);
    for pfn in 0..MEM_PAGES as usize {
        assert_eq!(&flat[pfn * PAGE_SIZE..(pfn + 1) * PAGE_SIZE], page(model[pfn], pfn as u64).as_slice(), "pfn {pfn}");
    }
    // A flat file is a valid new base layer.
    let base = Layer::ingest_full(&out, &dir.join("flat.fvl"), id(200)).unwrap();
    assert!(base.is_full() && base.mem_pages() == MEM_PAGES);

    // Reopening from disk by following parent links gives the same chain.
    let reopened = Chain::open(&dir, chain.top().id()).unwrap();
    assert_eq!(reopened.depth(), chain.depth());
    for pfn in 0..MEM_PAGES {
        assert_eq!(reopened.resolve_walk(pfn), chain.resolve_walk(pfn));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// D6: presence derived from the sparse file's extent map must equal the set
/// of pages actually written, including explicitly written all-zero pages.
#[test]
fn sparse_ingest_recovers_exactly_the_written_pages() {
    let dir = test_dir("ingest");
    let (chain, _) = random_chain(&dir, MEM_PAGES, 6, 1234);
    for (i, l) in chain.layers().iter().enumerate().skip(1) {
        let idx2 = dir.join(format!("reingest-{i}.fvl"));
        let re = Layer::ingest_sparse(l.mem_path(), &idx2, l.id(), l.parent().unwrap(), MEM_PAGES).unwrap();
        let want: Vec<u64> = l.present_iter().collect();
        let got: Vec<u64> = re.present_iter().collect();
        assert!(!want.is_empty());
        assert_eq!(got, want, "layer {i}: extent map disagrees with pages written");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// M6 task 4: both extent scanners recover exactly the written pages
/// (including all-zero written pages, V3), on freshly written files (data
/// not yet written back) and after `fdatasync`, and agree with each other
/// (verify mode).
#[test]
fn seek_and_fiemap_scanners_recover_the_written_pages() {
    for scanner in [ExtentScanner::Seek, ExtentScanner::Fiemap] {
        for synced in [false, true] {
            let dir = test_dir(&format!("scan-{scanner:?}-{synced}"));
            let (chain, model) = random_chain(&dir, MEM_PAGES, 6, 4321);
            assert!(model.contains(&ZERO_TAG), "the chain must contain explicitly written zero pages");
            for (i, l) in chain.layers().iter().enumerate().skip(1) {
                if synced {
                    std::fs::File::open(l.mem_path()).unwrap().sync_all().unwrap();
                }
                let idx2 = dir.join(format!("rescan-{i}.fvl"));
                let cfg = ScanConfig { scanner, verify: true };
                let (re, st) =
                    Layer::ingest_sparse_with(l.mem_path(), &idx2, l.id(), l.parent().unwrap(), MEM_PAGES, cfg)
                        .unwrap();
                let want: Vec<u64> = l.present_iter().collect();
                let got: Vec<u64> = re.present_iter().collect();
                assert!(!want.is_empty());
                assert_eq!(
                    got, want,
                    "{scanner:?} (synced {synced}), layer {i}: extent map disagrees with pages written"
                );
                assert!(st.extents > 0);
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[test]
fn ingest_rejects_wrong_size_and_open_rejects_corruption() {
    let dir = test_dir("reject");
    let (chain, _) = random_chain(&dir, MEM_PAGES, 2, 5);
    let top = chain.top();
    // I3: declared guest size does not match the file.
    let err = Layer::ingest_sparse(top.mem_path(), &dir.join("x.fvl"), id(9), id(1), MEM_PAGES + 1).unwrap_err();
    assert!(err.to_string().contains("I3"), "{err}");
    // Checksum catches a flipped bitmap bit.
    let mut raw = std::fs::read(top.idx_path()).unwrap();
    let last = raw.len() - 8;
    raw[last] ^= 1;
    let bad = dir.join("bad.fvl");
    std::fs::write(&bad, raw).unwrap();
    let err = Layer::open(&bad, top.mem_path()).unwrap_err();
    assert!(err.to_string().contains("checksum"), "{err}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn chain_rejects_broken_parent_links() {
    let dir = test_dir("links");
    let all: Vec<(u64, u64)> = (0..MEM_PAGES).map(|p| (p, 0)).collect();
    let base = make_layer(&dir, id(1), None, MEM_PAGES, &all);
    let orphan = make_layer(&dir, id(3), Some(id(2)), MEM_PAGES, &[(1, 1)]);
    assert!(Chain::new(vec![base.clone(), orphan.clone()]).is_err());
    assert!(Chain::new(vec![orphan]).is_err(), "a diff layer cannot be a base");
    assert!(Chain::new(vec![]).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

/// I5 on the tree  B ← A ← {C ← E, D}.
#[test]
fn gc_reclaims_only_unpinned_childless_layers_and_cascades() {
    let dir = test_dir("gc");
    let all: Vec<(u64, u64)> = (0..MEM_PAGES).map(|p| (p, 0)).collect();
    let (b, a, c, d, e) = (id(1), id(2), id(3), id(4), id(5));
    let mut store = LayerStore::new();
    store.insert(make_layer(&dir, b, None, MEM_PAGES, &all)).unwrap();
    store.insert(make_layer(&dir, a, Some(b), MEM_PAGES, &[(1, 1)])).unwrap();
    store.insert(make_layer(&dir, c, Some(a), MEM_PAGES, &[(2, 2)])).unwrap();
    store.insert(make_layer(&dir, d, Some(a), MEM_PAGES, &[(3, 3)])).unwrap();
    store.insert(make_layer(&dir, e, Some(c), MEM_PAGES, &[(4, 4)])).unwrap();
    assert!(store.insert(make_layer(&dir, id(7), Some(id(99)), MEM_PAGES, &[(5, 5)])).is_err(), "unknown parent");
    assert_eq!(store.chain(&e).unwrap().depth(), 4);
    assert_eq!(store.children(&a), Some(2));

    // Interior layers with children survive losing their pins.
    assert!(store.unpin(&a).unwrap().is_empty());
    assert!(store.unpin(&b).unwrap().is_empty());
    assert_eq!(store.len(), 5);

    // A second pin (e.g. a live env) keeps a leaf alive.
    store.pin(&e).unwrap();
    assert!(store.unpin(&e).unwrap().is_empty());
    let r: Vec<_> = store.unpin(&e).unwrap().iter().map(|l| l.id()).collect();
    assert_eq!(r, vec![e], "C is still pinned, so the cascade stops at E");

    let r: Vec<_> = store.unpin(&c).unwrap().iter().map(|l| l.id()).collect();
    assert_eq!(r, vec![c], "A still has child D");

    let reclaimed = store.unpin(&d).unwrap();
    let r: Vec<_> = reclaimed.iter().map(|l| l.id()).collect();
    assert_eq!(r, vec![d, a, b], "cascade to the base");
    assert!(store.is_empty());
    assert!(store.unpin(&d).is_err());

    for l in &reclaimed {
        remove_files(l).unwrap();
        assert!(!l.mem_path().exists() && !l.idx_path().exists());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Defines correct behaviour for `LayerStore::compact_into_child` (M4 task 5).
#[test]
#[ignore = "M4 task 5: compaction is specified but not implemented"]
fn compaction_preserves_resolution() {
    let dir = test_dir("compact");
    let all: Vec<(u64, u64)> = (0..MEM_PAGES).map(|p| (p, 0)).collect();
    let (b, x, c) = (id(1), id(2), id(3));
    let mut store = LayerStore::new();
    store.insert(make_layer(&dir, b, None, MEM_PAGES, &all)).unwrap();
    store.insert(make_layer(&dir, x, Some(b), MEM_PAGES, &[(1, 1), (2, 1), (3, 1)])).unwrap();
    store.insert(make_layer(&dir, c, Some(x), MEM_PAGES, &[(2, 2), (9, 2)])).unwrap();
    let before = store.chain(&c).unwrap();
    let expect: Vec<Vec<u8>> =
        (0..MEM_PAGES).map(|p| before.layers()[before.resolve_walk(p) as usize].page(p).to_vec()).collect();
    drop(before);

    assert!(store.unpin(&x).unwrap().is_empty()); // x: pins 0, children 1
    let gone = store.compact_into_child(&x).unwrap();
    assert_eq!(gone.id(), x);

    let after = store.chain(&c).unwrap();
    assert_eq!(after.depth(), 2, "B ← C'");
    assert_eq!(after.top().present_pages(), 4, "pages 1, 2, 3, 9");
    for p in 0..MEM_PAGES {
        assert_eq!(after.layers()[after.resolve_walk(p) as usize].page(p), expect[p as usize].as_slice(), "pfn {p}");
    }
    assert_eq!(store.pins(&c), Some(1), "the child keeps its pins");
    std::fs::remove_dir_all(dir).unwrap();
}
