//! Chain resolution (ARCHITECTURE §4.3).
//!
//! Invariant I4: the content of page `pfn` is the content in the topmost layer
//! whose bitmap contains `pfn`; the base layer is FULL, so every page resolves.

use crate::layer::{id_hex, Layer, LayerId, PAGE_SIZE};
use std::fs::OpenOptions;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::Arc;

fn invalid<T>(msg: impl Into<String>) -> io::Result<T> {
    Err(io::Error::new(io::ErrorKind::InvalidData, msg.into()))
}

/// Layers ordered **base first, top last**.
#[derive(Clone, Debug)]
pub struct Chain {
    layers: Vec<Arc<Layer>>,
}

impl Chain {
    pub fn new(layers: Vec<Arc<Layer>>) -> io::Result<Chain> {
        let Some(base) = layers.first() else {
            return invalid("empty chain");
        };
        if !base.is_full() || base.parent().is_some() {
            return invalid("I4 violated: base layer must be FULL and parentless");
        }
        if layers.len() > u16::MAX as usize {
            return invalid("chain too deep for the owner table; flatten first");
        }
        for w in layers.windows(2) {
            if w[1].parent() != Some(w[0].id()) {
                return invalid(format!("layer {} does not have parent {}", id_hex(&w[1].id()), id_hex(&w[0].id())));
            }
            if w[1].mem_pages() != base.mem_pages() {
                return invalid("layers disagree on guest memory size");
            }
        }
        Ok(Chain { layers })
    }

    /// Open a chain from a directory of `<hex id>.fvl` / `<hex id>.mem` files
    /// by following parent links from `top`.
    pub fn open(dir: &Path, top: LayerId) -> io::Result<Chain> {
        let mut layers = Vec::new();
        let mut cur = Some(top);
        while let Some(id) = cur {
            let hex = id_hex(&id);
            let layer = Layer::open(&dir.join(format!("{hex}.fvl")), &dir.join(format!("{hex}.mem")))?;
            if layer.id() != id {
                return invalid(format!("index {hex}.fvl holds a different layer id"));
            }
            cur = layer.parent();
            layers.push(Arc::new(layer));
        }
        layers.reverse();
        Chain::new(layers)
    }

    /// Chain for a child of this chain's top.
    pub fn push(&self, layer: Arc<Layer>) -> io::Result<Chain> {
        let mut layers = self.layers.clone();
        layers.push(layer);
        Chain::new(layers)
    }

    pub fn depth(&self) -> usize {
        self.layers.len()
    }
    pub fn mem_pages(&self) -> u64 {
        self.layers[0].mem_pages()
    }
    pub fn layers(&self) -> &[Arc<Layer>] {
        &self.layers
    }
    pub fn top(&self) -> &Arc<Layer> {
        self.layers.last().expect("chain is never empty")
    }

    /// O(depth) resolver: index of the topmost layer containing `pfn`.
    #[inline]
    pub fn resolve_walk(&self, pfn: u64) -> u16 {
        for (i, l) in self.layers.iter().enumerate().rev() {
            if l.contains(pfn) {
                return i as u16;
            }
        }
        unreachable!("I4: base layer is FULL");
    }

    /// Build the owner table from scratch. O(sum of present pages).
    pub fn owner_table(&self) -> OwnerTable {
        let mut t = OwnerTable::base(self.mem_pages());
        for (i, l) in self.layers.iter().enumerate().skip(1) {
            t.overlay(l, i as u16);
        }
        t
    }

    /// Write the fully resolved guest memory to `out` (a flat memory file
    /// usable with Firecracker's File backend, and as a new base layer).
    pub fn materialize(&self, out: &Path) -> io::Result<()> {
        let table = self.owner_table();
        let f = OpenOptions::new().write(true).create(true).truncate(true).open(out)?;
        f.set_len(self.mem_pages() * PAGE_SIZE as u64)?;
        let n = self.mem_pages();
        let mut pfn = 0u64;
        while pfn < n {
            // Coalesce a run of pages owned by the same layer into one write.
            let owner = table.owner(pfn);
            let mut end = pfn + 1;
            while end < n && table.owner(end) == owner && end - pfn < 1024 {
                end += 1;
            }
            let layer = &self.layers[owner as usize];
            // SAFETY: [pfn, end) < mem_pages and all those pages are present in
            // `layer` (they are owned by it), so the range is inside its mapping.
            let src = unsafe { std::slice::from_raw_parts(layer.page_ptr(pfn), (end - pfn) as usize * PAGE_SIZE) };
            f.write_all_at(src, pfn * PAGE_SIZE as u64)?;
            pfn = end;
        }
        f.sync_all()
    }
}

/// Flattened index: for every guest page, the chain index of its owning layer.
/// Lookup is O(1) at any depth. 2 bytes per page (512 KiB per GiB of guest).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerTable {
    owners: Vec<u16>,
}

impl OwnerTable {
    /// Table for a chain consisting of only the base layer.
    pub fn base(mem_pages: u64) -> OwnerTable {
        OwnerTable { owners: vec![0; mem_pages as usize] }
    }

    /// Record that `layer` sits at chain index `idx` on top of this table.
    pub fn overlay(&mut self, layer: &Layer, idx: u16) {
        assert_eq!(layer.mem_pages() as usize, self.owners.len());
        for pfn in layer.present_iter() {
            self.owners[pfn as usize] = idx;
        }
    }

    /// Child table = copy of the parent's table + overlay of the new layer.
    /// This is the per-fork cost of scheme S-table.
    pub fn child(&self, layer: &Layer, idx: u16) -> OwnerTable {
        let mut t = self.clone();
        t.overlay(layer, idx);
        t
    }

    #[inline]
    pub fn owner(&self, pfn: u64) -> u16 {
        self.owners[pfn as usize]
    }

    pub fn len(&self) -> u64 {
        self.owners.len() as u64
    }

    pub fn is_empty(&self) -> bool {
        self.owners.is_empty()
    }
}
