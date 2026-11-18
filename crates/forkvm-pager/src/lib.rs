//! ForkVM layered guest memory.
//!
//! * [`layer`] — on-disk layer format and zero-copy ingest of Firecracker
//!   memory files.
//! * [`chain`] — resolving a page through a chain of layers (walk and O(1)
//!   owner table), and materialising a chain into a flat file.
//! * [`store`] — reference-counted layer garbage collection.
//! * [`uffd`], [`pager`] — the userfaultfd page server.
//! * [`fc`] — the Firecracker UFFD handshake.
//!
//! Design and invariants (I1–I5): `ARCHITECTURE.md` §4.

pub mod bitmap;
pub mod chain;
pub mod fc;
pub mod layer;
pub mod pager;
pub mod store;
pub mod uffd;

pub use chain::{Chain, OwnerTable};
pub use layer::{ExtentScanner, IngestStats, Layer, LayerId, ScanConfig, PAGE_SIZE};
pub use pager::{Prefetcher, Region, Resolver, Session, SessionConfig, Stats};
pub use store::LayerStore;
