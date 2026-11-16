#![allow(dead_code)]
//! Shared test helpers: deterministic RNG, temp dirs, recognisable page content.

use forkvm_pager::layer::{Layer, LayerId, PAGE_SIZE};
use forkvm_pager::Chain;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    pub fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            v.swap(i, self.below(i as u64 + 1) as usize);
        }
    }
}

/// Fresh directory under `$FORKVM_TEST_DIR` (default: the system temp dir).
/// The filesystem must have 4 KiB blocks and support sparse files.
pub fn test_dir(name: &str) -> PathBuf {
    let root = std::env::var_os("FORKVM_TEST_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = root.join(format!("forkvm-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub const ZERO_TAG: u64 = u64::MAX;

/// Page content for `(tag, pfn)`. `ZERO_TAG` yields an all-zero page, to
/// check that an explicitly written zero page still shadows its parent.
pub fn page(tag: u64, pfn: u64) -> Vec<u8> {
    if tag == ZERO_TAG {
        return vec![0u8; PAGE_SIZE];
    }
    let word = (tag << 40 | pfn).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..PAGE_SIZE / 8).flat_map(|i| (word ^ i as u64).to_le_bytes()).collect()
}

pub fn id(n: u8) -> LayerId {
    let mut i = [0u8; 16];
    i[0] = n;
    i[15] = 0xf0;
    i
}

pub fn paths(dir: &Path, id: &LayerId) -> (PathBuf, PathBuf) {
    let hex = forkvm_pager::layer::id_hex(id);
    (dir.join(format!("{hex}.mem")), dir.join(format!("{hex}.fvl")))
}

pub fn make_layer(
    dir: &Path,
    lid: LayerId,
    parent: Option<LayerId>,
    mem_pages: u64,
    pages: &[(u64, u64)],
) -> Arc<Layer> {
    let (mem, idx) = paths(dir, &lid);
    let data: Vec<(u64, Vec<u8>)> = pages.iter().map(|&(pfn, tag)| (pfn, page(tag, pfn))).collect();
    Arc::new(
        Layer::create_from_pages(&mem, &idx, lid, parent, mem_pages, data.iter().map(|(p, d)| (*p, d.as_slice())))
            .unwrap(),
    )
}

/// A random chain of `depth` layers plus the model: the tag owning each page.
pub fn random_chain(dir: &Path, mem_pages: u64, depth: u8, seed: u64) -> (Chain, Vec<u64>) {
    let mut rng = Rng(seed);
    let mut model: Vec<u64> = vec![0; mem_pages as usize];
    let base_pages: Vec<(u64, u64)> = (0..mem_pages).map(|p| (p, 0)).collect();
    let mut chain = Chain::new(vec![make_layer(dir, id(1), None, mem_pages, &base_pages)]).unwrap();
    for d in 1..depth {
        let tag = d as u64;
        let mut pages = Vec::new();
        for pfn in 0..mem_pages {
            if rng.below(100) < 15 {
                // Occasionally write an all-zero page.
                let t = if rng.below(10) == 0 { ZERO_TAG } else { tag };
                pages.push((pfn, t));
                model[pfn as usize] = t;
            }
        }
        let layer = make_layer(dir, id(d + 1), Some(id(d)), mem_pages, &pages);
        chain = chain.push(layer).unwrap();
    }
    (chain, model)
}
