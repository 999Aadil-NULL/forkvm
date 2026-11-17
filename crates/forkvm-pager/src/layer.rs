//! Layer format `FVL1` (ARCHITECTURE §4.2).
//!
//! A layer is a pair of files:
//! * `<id>.mem` — page data with **identity placement**: page `pfn` is at byte
//!   offset `pfn * PAGE_SIZE`. This is the memory file Firecracker wrote (a
//!   full snapshot, or a sparse diff snapshot), used in place.
//! * `<id>.fvl` — a 4096-byte header followed by a presence bitmap.

use crate::bitmap::Bitmap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const PAGE_SIZE: usize = 4096;
pub const HEADER_SIZE: usize = 4096;
pub const MAGIC: [u8; 8] = *b"FVMLAYR1";
pub const VERSION: u32 = 1;
pub const FLAG_FULL: u64 = 1;

pub type LayerId = [u8; 16];
pub const NO_PARENT: LayerId = [0u8; 16];

fn invalid<T>(msg: impl Into<String>) -> io::Result<T> {
    Err(io::Error::new(io::ErrorKind::InvalidData, msg.into()))
}

pub fn id_hex(id: &LayerId) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn id_from_hex(s: &str) -> Option<LayerId> {
    if s.len() != 32 {
        return None;
    }
    let mut id = [0u8; 16];
    for (i, b) in id.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(id)
}

/// Random non-zero layer id from the kernel RNG.
pub fn new_id() -> io::Result<LayerId> {
    let mut id = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut id)?;
    if id == NO_PARENT {
        id[0] = 1;
    }
    Ok(id)
}

fn fnv1a(seed: u64, data: &[u8]) -> u64 {
    let mut h = seed;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Read-only shared mapping of a layer's data file.
struct Mmap {
    ptr: *mut libc::c_void,
    len: usize,
}

// SAFETY: the mapping is PROT_READ and never remapped after construction.
unsafe impl Send for Mmap {}
unsafe impl Sync for Mmap {}

impl Mmap {
    fn map(file: &File, len: usize) -> io::Result<Mmap> {
        // SAFETY: fd is valid; a MAP_SHARED|PROT_READ mapping of a regular file
        // has no aliasing requirements on our side.
        let ptr =
            unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, file.as_raw_fd(), 0) };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Mmap { ptr, len })
    }
}

impl Drop for Mmap {
    fn drop(&mut self) {
        // SAFETY: ptr/len came from a successful mmap and are unmapped once.
        unsafe { libc::munmap(self.ptr, self.len) };
    }
}

/// Where the time of one sparse ingest went (M6 task 2, SPEC §4 breakdown).
#[derive(Clone, Copy, Debug, Default)]
pub struct IngestStats {
    /// Extent-map scan of the memory file.
    pub scan: Duration,
    /// Writing and fsyncing the `.fvl` index.
    pub index_write: Duration,
    /// Data extents found by the scan.
    pub extents: u64,
    /// Time of the second, checking scan (`ScanConfig::verify`), else 0.
    pub verify: Duration,
}

/// How the presence bitmap of a sparse diff is derived from its extent map
/// (D6). `Fiemap` is the default since ADR-009 (M6 task 4); `Seek` stays
/// selectable, e.g. for filesystems or hosts where FIEMAP is not verified.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExtentScanner {
    /// `lseek(SEEK_DATA/SEEK_HOLE)` loop (D6 before ADR-009). Slow on btrfs
    /// while the file's data is not yet written back (HANDOFF Z3).
    Seek,
    /// `FS_IOC_FIEMAP` without `FIEMAP_FLAG_SYNC`; delayed-allocation extents
    /// count as data, unwritten (preallocated) extents as holes (HANDOFF Z2).
    #[default]
    Fiemap,
}

/// Scanner choice for `Layer::ingest_sparse_with`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanConfig {
    pub scanner: ExtentScanner,
    /// Also run the other scanner and fail the ingest unless both give the
    /// same bitmap (adoption rule (i), debug mode).
    pub verify: bool,
}

impl ExtentScanner {
    fn other(self) -> ExtentScanner {
        match self {
            ExtentScanner::Seek => ExtentScanner::Fiemap,
            ExtentScanner::Fiemap => ExtentScanner::Seek,
        }
    }

    fn scan(self, mem: &File, mem_pages: u64) -> io::Result<(Bitmap, u64)> {
        match self {
            ExtentScanner::Seek => extent_bitmap(mem, mem_pages),
            ExtentScanner::Fiemap => fiemap_bitmap(mem, mem_pages),
        }
    }
}

const FS_IOC_FIEMAP: libc::c_ulong = 0xC020_660B;
const FIEMAP_EXTENT_LAST: u32 = 0x1;
const FIEMAP_EXTENT_NOT_ALIGNED: u32 = 0x100;
const FIEMAP_EXTENT_DATA_INLINE: u32 = 0x200;
const FIEMAP_EXTENT_DATA_TAIL: u32 = 0x400;
const FIEMAP_EXTENT_UNWRITTEN: u32 = 0x800;
const FIEMAP_BATCH: usize = 1024;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FiemapExtent {
    fe_logical: u64,
    fe_physical: u64,
    fe_length: u64,
    fe_reserved64: [u64; 2],
    fe_flags: u32,
    fe_reserved: [u32; 3],
}

#[repr(C)]
struct Fiemap {
    fm_start: u64,
    fm_length: u64,
    fm_flags: u32,
    fm_mapped_extents: u32,
    fm_extent_count: u32,
    fm_reserved: u32,
    fm_extents: [FiemapExtent; FIEMAP_BATCH],
}

/// Presence bitmap from `FS_IOC_FIEMAP`. Returns the bitmap and the number of
/// data extents. Refuses extents whose data is not block-mapped at page
/// granularity (inline, tail, not aligned) and unaligned boundaries (I2).
fn fiemap_bitmap(mem: &File, mem_pages: u64) -> io::Result<(Bitmap, u64)> {
    let size = mem_pages * PAGE_SIZE as u64;
    let page = PAGE_SIZE as u64;
    let mut bitmap = Bitmap::new(mem_pages);
    let mut extents = 0;
    let mut start = 0u64;
    let mut fm = Box::new(Fiemap {
        fm_start: 0,
        fm_length: 0,
        fm_flags: 0,
        fm_mapped_extents: 0,
        fm_extent_count: FIEMAP_BATCH as u32,
        fm_reserved: 0,
        fm_extents: [FiemapExtent::default(); FIEMAP_BATCH],
    });
    'calls: while start < size {
        fm.fm_start = start;
        fm.fm_length = size - start;
        fm.fm_flags = 0; // no FIEMAP_FLAG_SYNC: do not force writeback
        fm.fm_mapped_extents = 0;
        // SAFETY: `fm` is a valid fiemap header followed by FIEMAP_BATCH extent
        // slots, as fm_extent_count says; the fd is valid for the call.
        if unsafe { libc::ioctl(mem.as_raw_fd(), FS_IOC_FIEMAP, &mut *fm as *mut Fiemap) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let n = fm.fm_mapped_extents as usize;
        if n == 0 {
            break;
        }
        for e in &fm.fm_extents[..n.min(FIEMAP_BATCH)] {
            let flags = e.fe_flags;
            if flags & (FIEMAP_EXTENT_NOT_ALIGNED | FIEMAP_EXTENT_DATA_INLINE | FIEMAP_EXTENT_DATA_TAIL) != 0 {
                return invalid(format!(
                    "I2 violated: extent at {} has flags {flags:#x} (data not block-mapped)",
                    e.fe_logical
                ));
            }
            let end = (e.fe_logical + e.fe_length).min(size);
            if !e.fe_logical.is_multiple_of(page) || !end.is_multiple_of(page) {
                return invalid(format!("I2 violated: extent [{}, {end}) is not page aligned", e.fe_logical));
            }
            if flags & FIEMAP_EXTENT_UNWRITTEN == 0 && e.fe_logical < end {
                bitmap.set_range(e.fe_logical / page, end / page);
                extents += 1;
            }
            start = e.fe_logical + e.fe_length;
            if flags & FIEMAP_EXTENT_LAST != 0 {
                break 'calls;
            }
        }
    }
    Ok((bitmap, extents))
}

pub struct Layer {
    id: LayerId,
    parent: Option<LayerId>,
    mem_pages: u64,
    present_pages: u64,
    /// `None` for a FULL layer (every page present).
    bitmap: Option<Bitmap>,
    map: Mmap,
    mem_path: PathBuf,
    idx_path: PathBuf,
}

impl std::fmt::Debug for Layer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Layer")
            .field("id", &id_hex(&self.id))
            .field("parent", &self.parent.as_ref().map(id_hex))
            .field("mem_pages", &self.mem_pages)
            .field("present_pages", &self.present_pages)
            .finish()
    }
}

impl Layer {
    pub fn id(&self) -> LayerId {
        self.id
    }
    pub fn parent(&self) -> Option<LayerId> {
        self.parent
    }
    pub fn mem_pages(&self) -> u64 {
        self.mem_pages
    }
    pub fn present_pages(&self) -> u64 {
        self.present_pages
    }
    pub fn is_full(&self) -> bool {
        self.bitmap.is_none()
    }
    pub fn mem_path(&self) -> &Path {
        &self.mem_path
    }
    pub fn idx_path(&self) -> &Path {
        &self.idx_path
    }

    #[inline]
    pub fn contains(&self, pfn: u64) -> bool {
        match &self.bitmap {
            None => pfn < self.mem_pages,
            Some(b) => b.get(pfn),
        }
    }

    /// Present pfns in ascending order (all pfns for a FULL layer).
    pub fn present_iter(&self) -> Box<dyn Iterator<Item = u64> + '_> {
        match &self.bitmap {
            None => Box::new(0..self.mem_pages),
            Some(b) => Box::new(b.iter_ones()),
        }
    }

    /// Address of page `pfn` in the read-only mapping. The caller must only
    /// use it for pages where `contains(pfn)` holds (holes read as zero).
    #[inline]
    pub fn page_ptr(&self, pfn: u64) -> *const u8 {
        assert!(pfn < self.mem_pages);
        // SAFETY: pfn < mem_pages and the mapping is mem_pages * PAGE_SIZE long (I3).
        unsafe { (self.map.ptr as *const u8).add(pfn as usize * PAGE_SIZE) }
    }

    pub fn page(&self, pfn: u64) -> &[u8] {
        debug_assert!(self.contains(pfn));
        // SAFETY: see page_ptr; the mapping lives as long as &self.
        unsafe { std::slice::from_raw_parts(self.page_ptr(pfn), PAGE_SIZE) }
    }

    // ---- construction ------------------------------------------------------

    /// Register a **full** Firecracker memory file as a base layer.
    pub fn ingest_full(mem_path: &Path, idx_path: &Path, id: LayerId) -> io::Result<Layer> {
        let mem = File::open(mem_path)?;
        let size = mem.metadata()?.len();
        if size == 0 || size % PAGE_SIZE as u64 != 0 {
            return invalid(format!("memory file size {size} is not a positive multiple of {PAGE_SIZE}"));
        }
        let mem_pages = size / PAGE_SIZE as u64;
        write_index(idx_path, id, None, mem_pages, mem_pages, None)?;
        Self::assemble(id, None, mem_pages, mem_pages, None, mem, mem_path, idx_path)
    }

    /// Register a **sparse diff** memory file as a layer on top of `parent`
    /// without copying page data (D6). Presence comes from the file's extent
    /// map: a data extent means Firecracker wrote those pages.
    pub fn ingest_sparse(
        mem_path: &Path,
        idx_path: &Path,
        id: LayerId,
        parent: LayerId,
        mem_pages: u64,
    ) -> io::Result<Layer> {
        Ok(Self::ingest_sparse_with_stats(mem_path, idx_path, id, parent, mem_pages)?.0)
    }

    /// [`Layer::ingest_sparse`], also reporting where the time went.
    pub fn ingest_sparse_with_stats(
        mem_path: &Path,
        idx_path: &Path,
        id: LayerId,
        parent: LayerId,
        mem_pages: u64,
    ) -> io::Result<(Layer, IngestStats)> {
        Self::ingest_sparse_with(mem_path, idx_path, id, parent, mem_pages, ScanConfig::default())
    }

    /// [`Layer::ingest_sparse_with_stats`] with an explicit extent scanner.
    /// With `scan.verify` the other scanner runs too and the ingest fails
    /// unless both bitmaps are equal.
    pub fn ingest_sparse_with(
        mem_path: &Path,
        idx_path: &Path,
        id: LayerId,
        parent: LayerId,
        mem_pages: u64,
        scan: ScanConfig,
    ) -> io::Result<(Layer, IngestStats)> {
        let mem = File::open(mem_path)?;
        let size = mem.metadata()?.len();
        // I3
        if size != mem_pages * PAGE_SIZE as u64 {
            return invalid(format!("I3 violated: file size {size}, expected {}", mem_pages * PAGE_SIZE as u64));
        }
        // I1: filesystem must allocate in PAGE_SIZE units, else a data extent
        // could cover pages that were never written and shadow the parent.
        // SAFETY: zeroed statfs is a valid out-parameter; fd is valid.
        let mut sfs: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatfs(mem.as_raw_fd(), &mut sfs) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if sfs.f_bsize as usize != PAGE_SIZE {
            return invalid(format!("I1 violated: filesystem block size {} != {PAGE_SIZE}", sfs.f_bsize));
        }
        let mut stats = IngestStats::default();
        let t = Instant::now();
        let (bitmap, extents) = scan.scanner.scan(&mem, mem_pages)?;
        stats.scan = t.elapsed();
        stats.extents = extents;
        if scan.verify {
            let t = Instant::now();
            let other = scan.scanner.other();
            let (check, _) = other.scan(&mem, mem_pages)?;
            stats.verify = t.elapsed();
            if check != bitmap {
                let first = (0..mem_pages).find(|&p| check.get(p) != bitmap.get(p)).unwrap_or(0);
                return invalid(format!(
                    "extent scanners disagree on {}: {:?} {} pages, {other:?} {} pages, first difference at pfn {first}",
                    mem_path.display(),
                    scan.scanner,
                    bitmap.count_ones(),
                    check.count_ones()
                ));
            }
        }
        let present = bitmap.count_ones();
        let t = Instant::now();
        write_index(idx_path, id, Some(parent), mem_pages, present, Some(&bitmap))?;
        stats.index_write = t.elapsed();
        let layer = Self::assemble(id, Some(parent), mem_pages, present, Some(bitmap), mem, mem_path, idx_path)?;
        Ok((layer, stats))
    }

    /// Build a layer from explicit pages. Used by tests, tools and compaction.
    /// Writes the data file sparsely at identity offsets and an explicit bitmap.
    pub fn create_from_pages<'a>(
        mem_path: &Path,
        idx_path: &Path,
        id: LayerId,
        parent: Option<LayerId>,
        mem_pages: u64,
        pages: impl IntoIterator<Item = (u64, &'a [u8])>,
    ) -> io::Result<Layer> {
        let mem = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(mem_path)?;
        mem.set_len(mem_pages * PAGE_SIZE as u64)?;
        let mut bitmap = Bitmap::new(mem_pages);
        for (pfn, data) in pages {
            if pfn >= mem_pages || data.len() != PAGE_SIZE {
                return invalid(format!("bad page: pfn {pfn}, len {}", data.len()));
            }
            mem.write_all_at(data, pfn * PAGE_SIZE as u64)?;
            bitmap.set(pfn);
        }
        let present = bitmap.count_ones();
        let (full_flag, bm) = if parent.is_none() {
            if present != mem_pages {
                return invalid("a base layer must contain every page");
            }
            (true, None)
        } else {
            (false, Some(bitmap))
        };
        write_index(idx_path, id, parent, mem_pages, present, bm.as_ref())?;
        debug_assert_eq!(full_flag, bm.is_none());
        Self::assemble(id, parent, mem_pages, present, bm, mem, mem_path, idx_path)
    }

    /// Open an existing layer from its index and data files.
    pub fn open(idx_path: &Path, mem_path: &Path) -> io::Result<Layer> {
        let mut raw = Vec::new();
        File::open(idx_path)?.read_to_end(&mut raw)?;
        if raw.len() < HEADER_SIZE {
            return invalid("index shorter than header");
        }
        let h = &raw[..HEADER_SIZE];
        if h[0..8] != MAGIC {
            return invalid("bad magic");
        }
        let u32_at = |o: usize| u32::from_le_bytes(h[o..o + 4].try_into().unwrap());
        let u64_at = |o: usize| u64::from_le_bytes(h[o..o + 8].try_into().unwrap());
        if u32_at(8) != VERSION {
            return invalid(format!("unsupported version {}", u32_at(8)));
        }
        if u32_at(12) as usize != PAGE_SIZE {
            return invalid("unsupported page size");
        }
        let mem_pages = u64_at(16);
        let present = u64_at(24);
        let id: LayerId = h[32..48].try_into().unwrap();
        let parent_raw: LayerId = h[48..64].try_into().unwrap();
        let flags = u64_at(64);
        let bitmap_len = u64_at(72) as usize;
        let stored_sum = u64_at(80);
        if raw.len() != HEADER_SIZE + bitmap_len {
            return invalid("index length does not match header");
        }
        if checksum(h, &raw[HEADER_SIZE..]) != stored_sum {
            return invalid("checksum mismatch");
        }
        let full = flags & FLAG_FULL != 0;
        let parent = if parent_raw == NO_PARENT { None } else { Some(parent_raw) };
        let bitmap = if full {
            None
        } else {
            match Bitmap::from_bytes(mem_pages, &raw[HEADER_SIZE..]) {
                Some(b) if b.count_ones() == present => Some(b),
                _ => return invalid("bitmap inconsistent with header"),
            }
        };
        if full != parent.is_none() {
            return invalid("exactly the base layer must be FULL");
        }
        let mem = File::open(mem_path)?;
        if mem.metadata()?.len() != mem_pages * PAGE_SIZE as u64 {
            return invalid("I3 violated: data file size does not match header");
        }
        Self::assemble(id, parent, mem_pages, present, bitmap, mem, mem_path, idx_path)
    }

    #[allow(clippy::too_many_arguments)]
    fn assemble(
        id: LayerId,
        parent: Option<LayerId>,
        mem_pages: u64,
        present_pages: u64,
        bitmap: Option<Bitmap>,
        mem: File,
        mem_path: &Path,
        idx_path: &Path,
    ) -> io::Result<Layer> {
        let map = Mmap::map(&mem, mem_pages as usize * PAGE_SIZE)?;
        Ok(Layer {
            id,
            parent,
            mem_pages,
            present_pages,
            bitmap,
            map,
            mem_path: mem_path.to_path_buf(),
            idx_path: idx_path.to_path_buf(),
        })
    }
}

fn checksum(header: &[u8], bitmap: &[u8]) -> u64 {
    let mut h = header.to_vec();
    h[80..88].fill(0);
    fnv1a(fnv1a(0xcbf2_9ce4_8422_2325, &h), bitmap)
}

fn write_index(
    idx_path: &Path,
    id: LayerId,
    parent: Option<LayerId>,
    mem_pages: u64,
    present: u64,
    bitmap: Option<&Bitmap>,
) -> io::Result<()> {
    let bm_bytes = bitmap.map(|b| b.to_bytes()).unwrap_or_default();
    let mut h = vec![0u8; HEADER_SIZE];
    h[0..8].copy_from_slice(&MAGIC);
    h[8..12].copy_from_slice(&VERSION.to_le_bytes());
    h[12..16].copy_from_slice(&(PAGE_SIZE as u32).to_le_bytes());
    h[16..24].copy_from_slice(&mem_pages.to_le_bytes());
    h[24..32].copy_from_slice(&present.to_le_bytes());
    h[32..48].copy_from_slice(&id);
    h[48..64].copy_from_slice(&parent.unwrap_or(NO_PARENT));
    let flags = if bitmap.is_none() { FLAG_FULL } else { 0 };
    h[64..72].copy_from_slice(&flags.to_le_bytes());
    h[72..80].copy_from_slice(&(bm_bytes.len() as u64).to_le_bytes());
    let sum = checksum(&h, &bm_bytes);
    h[80..88].copy_from_slice(&sum.to_le_bytes());
    // Write to a temp name then rename, so a crash never leaves a torn index.
    let tmp = idx_path.with_extension("fvl.tmp");
    let mut f = File::create(&tmp)?;
    f.write_all(&h)?;
    f.write_all(&bm_bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, idx_path)
}

/// Presence bitmap from the extent map of a sparse file.
/// Returns the bitmap and the number of data extents found.
fn extent_bitmap(mem: &File, mem_pages: u64) -> io::Result<(Bitmap, u64)> {
    let size = (mem_pages * PAGE_SIZE as u64) as i64;
    let fd = mem.as_raw_fd();
    let mut bitmap = Bitmap::new(mem_pages);
    let mut pos: i64 = 0;
    let mut extents = 0;
    while pos < size {
        // SAFETY: plain lseek on a valid fd.
        let data = unsafe { libc::lseek(fd, pos, libc::SEEK_DATA) };
        if data < 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::ENXIO) {
                break; // no more data
            }
            return Err(e);
        }
        // SAFETY: as above.
        let hole = unsafe { libc::lseek(fd, data, libc::SEEK_HOLE) };
        if hole < 0 {
            return Err(io::Error::last_os_error());
        }
        let hole = hole.min(size);
        // I2: extents must be page aligned.
        if data % PAGE_SIZE as i64 != 0 || hole % PAGE_SIZE as i64 != 0 {
            return invalid(format!("I2 violated: extent [{data}, {hole}) is not page aligned"));
        }
        bitmap.set_range(data as u64 / PAGE_SIZE as u64, hole as u64 / PAGE_SIZE as u64);
        extents += 1;
        pos = hole;
    }
    Ok((bitmap, extents))
}
