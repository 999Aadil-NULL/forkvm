//! End-to-end pager tests against a real userfaultfd, without Firecracker.
//!
//! The "guest memory" is anonymous memory in this process, registered with a
//! userfaultfd; touching it from the test thread raises faults that the pager
//! session serves from a layer chain.
//!
//! If userfaultfd is unavailable the tests print a notice and pass, unless
//! `FORKVM_REQUIRE_UFFD=1` is set (CI and milestone acceptance set it).

mod common;
use common::*;
use forkvm_pager::fc::{self, GuestRegionUffdMapping};
use forkvm_pager::layer::PAGE_SIZE;
use forkvm_pager::uffd::{Uffd, UFFD_FEATURE_EVENT_REMOVE};
use forkvm_pager::{Region, Resolver, Session, SessionConfig};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::Duration;

const MEM_PAGES: u64 = 512;
const SPLIT: u64 = 200; // guest memory is presented as two regions: [0,200) and [200,512)
const PAGE: u64 = PAGE_SIZE as u64;

fn try_uffd() -> Option<Uffd> {
    match Uffd::create(UFFD_FEATURE_EVENT_REMOVE) {
        Ok(u) => Some(u),
        Err(e) => {
            if std::env::var("FORKVM_REQUIRE_UFFD").as_deref() == Ok("1") {
                panic!("userfaultfd is required but unavailable: {e}");
            }
            eprintln!("SKIP: userfaultfd unavailable ({e}); set FORKVM_REQUIRE_UFFD=1 to make this fatal");
            None
        }
    }
}

struct Anon {
    ptr: *mut u8,
    len: usize,
}

impl Anon {
    fn new(pages: u64) -> Anon {
        let len = (pages * PAGE) as usize;
        // SAFETY: fresh anonymous private mapping.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        assert_ne!(ptr, libc::MAP_FAILED);
        Anon { ptr: ptr.cast(), len }
    }
    fn base(&self) -> u64 {
        self.ptr as u64
    }
}

impl Drop for Anon {
    fn drop(&mut self) {
        // SAFETY: unmapping our own mapping once.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

/// Fake guest memory: two host regions backing guest pages [0,SPLIT) and [SPLIT,MEM_PAGES).
struct Guest {
    lo: Anon,
    hi: Anon,
}

impl Guest {
    fn new() -> Guest {
        Guest { lo: Anon::new(SPLIT), hi: Anon::new(MEM_PAGES - SPLIT) }
    }
    fn regions(&self) -> Vec<Region> {
        vec![
            Region { base: self.lo.base(), size: SPLIT * PAGE, offset: 0 },
            Region { base: self.hi.base(), size: (MEM_PAGES - SPLIT) * PAGE, offset: SPLIT * PAGE },
        ]
    }
    fn register(&self, uffd: &Uffd) {
        for r in self.regions() {
            uffd.register(r.base, r.size).unwrap();
        }
    }
    fn addr(&self, pfn: u64) -> *mut u8 {
        if pfn < SPLIT {
            (self.lo.base() + pfn * PAGE) as *mut u8
        } else {
            (self.hi.base() + (pfn - SPLIT) * PAGE) as *mut u8
        }
    }
    /// Read a whole guest page (faults if not yet populated).
    fn read(&self, pfn: u64) -> Vec<u8> {
        // SAFETY: addr(pfn) points at one mapped page of our own memory.
        unsafe { std::slice::from_raw_parts(self.addr(pfn), PAGE_SIZE).to_vec() }
    }
}

fn check_all(guest: &Guest, model: &[u64], seed: u64) {
    let mut order: Vec<u64> = (0..MEM_PAGES).collect();
    Rng(seed).shuffle(&mut order);
    for pfn in order {
        assert_eq!(guest.read(pfn), page(model[pfn as usize], pfn), "pfn {pfn}");
    }
}

#[test]
fn serves_every_page_from_the_right_layer_with_readahead_remove_and_prefetch() {
    let Some(uffd) = try_uffd() else { return };
    let dir = test_dir("uffd");
    let (chain, model) = random_chain(&dir, MEM_PAGES, 4, 2024);

    // --- session 1: owner table, read-ahead 8, trace recording ---------------
    let guest = Guest::new();
    guest.register(&uffd);
    let cfg =
        SessionConfig { readahead_pages: 8, record_trace: true, resolver: Resolver::Table, kill_on_failure: None };
    let s1 = Session::start(uffd, guest.regions(), chain.clone(), None, cfg).unwrap();
    check_all(&guest, &model, 11);
    let st = s1.stats();
    assert_eq!(st.pages_installed, MEM_PAGES, "every page installed exactly once");
    assert!(st.faults < MEM_PAGES, "read-ahead should serve several pages per fault (faults = {})", st.faults);
    assert!(st.faults > 0 && st.fault_ns > 0);
    // Reading again raises no faults.
    check_all(&guest, &model, 12);
    assert_eq!(s1.stats().faults, st.faults);

    // Guest writes are private to the guest: the layers are untouched.
    // SAFETY: writing one byte into our own mapped page.
    unsafe { *guest.addr(5) = 0xAB };
    assert_eq!(chain.layers()[chain.resolve_walk(5) as usize].page(5), page(model[5], 5).as_slice());

    // --- UFFD_EVENT_REMOVE: removed pages come back as zeros -----------------
    let (first, n) = (SPLIT + 10, 4u64);
    // SAFETY: madvise on a sub-range of our own mapping.
    let rc = unsafe { libc::madvise(guest.addr(first).cast(), (n * PAGE) as usize, libc::MADV_DONTNEED) };
    assert_eq!(rc, 0);
    for pfn in first..first + n {
        assert_eq!(guest.read(pfn), vec![0u8; PAGE_SIZE], "removed pfn {pfn} must read as zero");
    }
    assert_eq!(guest.read(first + n), page(model[(first + n) as usize], first + n), "neighbour is untouched");
    let st = s1.stats();
    assert_eq!(st.remove_events, 1);
    assert_eq!(st.zero_pages, n);

    let trace = s1.trace();
    assert!(!trace.is_empty());
    s1.stop().unwrap();

    // --- session 2: chain walk + prefetch from session 1's trace -------------
    let uffd2 = Uffd::create(UFFD_FEATURE_EVENT_REMOVE).unwrap();
    let guest2 = Guest::new();
    guest2.register(&uffd2);
    let cfg =
        SessionConfig { readahead_pages: 8, record_trace: false, resolver: Resolver::Walk, kill_on_failure: None };
    let s2 = Session::start(uffd2, guest2.regions(), chain.clone(), None, cfg).unwrap();
    let installed = s2.prefetch(&trace).unwrap();
    assert_eq!(installed, MEM_PAGES, "replaying the trace with the same read-ahead covers the working set");
    check_all(&guest2, &model, 13);
    let st2 = s2.stats();
    assert_eq!(st2.faults, 0, "a fully prefetched guest takes no faults");
    assert_eq!(st2.prefetched_pages, MEM_PAGES);
    s2.stop().unwrap();

    std::fs::remove_dir_all(dir).unwrap();
}

/// The path Firecracker uses: connect to a Unix socket, send the region list
/// as JSON with the userfaultfd attached, then fault.
#[test]
fn firecracker_handshake_starts_a_working_session() {
    let Some(uffd) = try_uffd() else { return };
    let dir = test_dir("handshake");
    let (chain, model) = random_chain(&dir, MEM_PAGES, 3, 77);

    let guest = Guest::new();
    guest.register(&uffd);
    let mappings: Vec<GuestRegionUffdMapping> = guest
        .regions()
        .iter()
        .map(|r| GuestRegionUffdMapping {
            base_host_virt_addr: r.base,
            size: r.size,
            offset: r.offset,
            page_size: PAGE,
            page_size_kib: PAGE,
        })
        .collect();

    let sock = dir.join("uffd.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    // The "VMM" side: connect and send, as Firecracker does during snapshot load.
    let client = UnixStream::connect(&sock).unwrap();
    fc::send_handshake(&client, &mappings, uffd.as_raw_fd()).unwrap();

    // The peer here is this test process; point the failure-kill at a pid that
    // cannot exist so a failing session cannot kill the test runner.
    let cfg = SessionConfig { kill_on_failure: Some(i32::MAX), ..Default::default() };
    let session = fc::serve_firecracker(&listener, Duration::from_secs(5), chain, None, cfg).unwrap();
    check_all(&guest, &model, 3);
    assert_eq!(session.stats().pages_installed, MEM_PAGES);
    assert_eq!(fc::peer_pid(&client).unwrap(), std::process::id() as i32);
    session.stop().unwrap();
    drop(uffd);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn handshake_errors_are_reported_not_hung() {
    let dir = test_dir("handshake-err");
    let sock = dir.join("uffd.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let (chain, _) = random_chain(&dir, 64, 2, 1);

    // Nobody connects: times out.
    let err = fc::serve_firecracker(&listener, Duration::from_millis(100), chain.clone(), None, Default::default())
        .err()
        .expect("must time out");
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);

    // Peer connects and closes without sending anything.
    drop(UnixStream::connect(&sock).unwrap());
    assert!(fc::serve_firecracker(&listener, Duration::from_secs(2), chain.clone(), None, Default::default()).is_err());

    // Region sizes that do not add up to the chain's guest size are rejected.
    let client = UnixStream::connect(&sock).unwrap();
    let bogus = [GuestRegionUffdMapping {
        base_host_virt_addr: 0x1000,
        size: PAGE,
        offset: 0,
        page_size: PAGE,
        page_size_kib: PAGE,
    }];
    fc::send_handshake(&client, &bogus, listener.as_raw_fd()).unwrap();
    let cfg = SessionConfig { kill_on_failure: Some(i32::MAX), ..Default::default() };
    let err = fc::serve_firecracker(&listener, Duration::from_secs(2), chain, None, cfg).err().expect("size mismatch");
    assert!(err.to_string().contains("regions cover"), "{err}");
    std::fs::remove_dir_all(dir).unwrap();
}
