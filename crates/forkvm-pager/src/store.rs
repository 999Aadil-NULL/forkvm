//! Layer store with reference-counted garbage collection (ARCHITECTURE §4.4).
//!
//! Invariant I5: a layer may be deleted iff `pins == 0 && children == 0`.
//! Deleting it decrements its parent's child count, which may cascade.
//!
//! The store is not internally synchronised; the orchestrator wraps it in a
//! `Mutex`.

use crate::chain::Chain;
use crate::layer::{id_hex, Layer, LayerId};
use std::collections::HashMap;
use std::io;
use std::sync::Arc;

struct Entry {
    layer: Arc<Layer>,
    children: u32,
    pins: u32,
}

#[derive(Default)]
pub struct LayerStore {
    entries: HashMap<LayerId, Entry>,
}

fn not_found(id: &LayerId) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("layer {} not in store", id_hex(id)))
}

impl LayerStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&self, id: &LayerId) -> bool {
        self.entries.contains_key(id)
    }

    pub fn get(&self, id: &LayerId) -> Option<Arc<Layer>> {
        self.entries.get(id).map(|e| e.layer.clone())
    }

    /// Add a layer. Its parent (if any) must already be in the store. The new
    /// layer starts with **one pin**, owned by the caller, so it cannot be
    /// reclaimed between insertion and first use.
    pub fn insert(&mut self, layer: Arc<Layer>) -> io::Result<()> {
        let id = layer.id();
        if self.entries.contains_key(&id) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("layer {} exists", id_hex(&id))));
        }
        if let Some(p) = layer.parent() {
            self.entries.get_mut(&p).ok_or_else(|| not_found(&p))?.children += 1;
        }
        self.entries.insert(id, Entry { layer, children: 0, pins: 1 });
        Ok(())
    }

    pub fn pin(&mut self, id: &LayerId) -> io::Result<()> {
        self.entries.get_mut(id).ok_or_else(|| not_found(id))?.pins += 1;
        Ok(())
    }

    /// Drop one pin. Returns the layers reclaimed as a result (possibly a
    /// cascade towards the base), already removed from the store. The caller
    /// unlinks their files once it has dropped any `Arc<Layer>` it still holds
    /// (see [`remove_files`]).
    pub fn unpin(&mut self, id: &LayerId) -> io::Result<Vec<Arc<Layer>>> {
        let e = self.entries.get_mut(id).ok_or_else(|| not_found(id))?;
        if e.pins == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "unpin of an unpinned layer"));
        }
        e.pins -= 1;
        let mut reclaimed = Vec::new();
        let mut cur = Some(*id);
        while let Some(c) = cur {
            let e = &self.entries[&c];
            // I5
            if e.pins != 0 || e.children != 0 {
                break;
            }
            let e = self.entries.remove(&c).expect("entry exists");
            cur = e.layer.parent();
            if let Some(p) = cur {
                let pe = self.entries.get_mut(&p).expect("parent of a stored layer is stored");
                debug_assert!(pe.children > 0);
                pe.children -= 1;
            }
            reclaimed.push(e.layer);
        }
        Ok(reclaimed)
    }

    /// Chain from the base up to `top`.
    pub fn chain(&self, top: &LayerId) -> io::Result<Chain> {
        let mut layers = Vec::new();
        let mut cur = Some(*top);
        while let Some(id) = cur {
            let e = self.entries.get(&id).ok_or_else(|| not_found(&id))?;
            cur = e.layer.parent();
            layers.push(e.layer.clone());
        }
        layers.reverse();
        Chain::new(layers)
    }

    pub fn pins(&self, id: &LayerId) -> Option<u32> {
        self.entries.get(id).map(|e| e.pins)
    }

    pub fn children(&self, id: &LayerId) -> Option<u32> {
        self.entries.get(id).map(|e| e.children)
    }

    /// Compaction (stretch, M4 task 5): merge layer `id` into its only child.
    ///
    /// Preconditions: `pins(id) == 0`, `children(id) == 1`, `id` is not a base.
    /// Effect: a **new** layer C' replaces the child C, with
    /// `present(C') = present(C) ∪ present(id)`, page content taken from C
    /// where C has the page and from `id` otherwise, and `parent(C') =
    /// parent(id)`. C' keeps C's pins and children; every grandchild's index
    /// must be rewritten to name C' as parent (or C' must reuse C's id, which
    /// is simpler: write new `.mem`/`.fvl` files under temp names and rename
    /// over C's files while no session maps them — sessions hold `Arc<Layer>`
    /// mappings of the old inode, which stay valid after rename).
    /// Use `Layer::create_from_pages`. Returns the reclaimed layer `id`.
    ///
    /// The ignored test `compaction_preserves_resolution` in
    /// `tests/chain_model.rs` defines correct behaviour.
    pub fn compact_into_child(&mut self, _id: &LayerId) -> io::Result<Arc<Layer>> {
        todo!("M4 task 5: see doc comment")
    }
}

/// Unlink a reclaimed layer's files.
/// Index first: a crash in between leaves a `.mem` without an index, which
/// recovery deletes as an uncommitted leftover (ADR-010); the other order
/// would leave an index whose data file is gone, which recovery can neither
/// open nor safely delete.
pub fn remove_files(layer: &Layer) -> io::Result<()> {
    std::fs::remove_file(layer.idx_path())?;
    std::fs::remove_file(layer.mem_path())
}
