//! The page server (ARCHITECTURE §4.6): one session per Uffd-backed env.
//!
//! A session owns the userfaultfd of one Firecracker process and installs
//! guest pages on demand from a layer [`Chain`], using an [`OwnerTable`] (or a
//! chain walk) to find the owning layer.

use crate::bitmap::Bitmap;
use crate::chain::{Chain, OwnerTable};
use crate::layer::PAGE_SIZE;
use crate::uffd::{Event, Uffd};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

const PAGE: u64 = PAGE_SIZE as u64;

/// One guest memory region as described by Firecracker's handshake:
/// host virtual range `[base, base+size)` holds guest memory starting at byte
/// `offset` of the memory file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub base: u64,
    pub size: u64,
    pub offset: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolver {
    /// O(depth) chain walk per fault (RQ2 scheme S-walk).
    Walk,
    /// O(1) owner-table lookup (RQ2 scheme S-table).
    Table,
}

#[derive(Clone, Debug)]
pub struct SessionConfig {
    /// Max pages installed per fault (>= 1).
    pub readahead_pages: u64,
    /// Record the order in which pages were first demanded.
    pub record_trace: bool,
    pub resolver: Resolver,
    /// Process to SIGKILL if the session fails (the Firecracker pid), so a VM
    /// is never left hanging on an unserved fault.
    pub kill_on_failure: Option<i32>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        SessionConfig { readahead_pages: 16, record_trace: false, resolver: Resolver::Table, kill_on_failure: None }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub faults: u64,
    pub pages_installed: u64,
    pub zero_pages: u64,
    pub prefetched_pages: u64,
    pub remove_events: u64,
    /// Total time spent servicing faults (event read to copy returned).
    pub fault_ns: u64,
    /// Fault service times, log2 buckets of microseconds: bucket 0 holds
    /// < 2 µs, bucket i holds [2^i, 2^(i+1)) µs, the last bucket everything
    /// above (SPEC §4 fault service time p50/p99).
    pub fault_hist: [u64; FAULT_HIST_BUCKETS],
}

/// Number of buckets in `Stats::fault_hist` (last one: ≥ 2^23 µs ≈ 8.4 s).
pub const FAULT_HIST_BUCKETS: usize = 24;

impl Stats {
    fn record_fault(&mut self, ns: u64) {
        self.fault_ns += ns;
        let us = ns / 1000;
        let b = if us < 2 { 0 } else { (63 - us.leading_zeros()) as usize };
        self.fault_hist[b.min(FAULT_HIST_BUCKETS - 1)] += 1;
    }

    /// Upper bound in µs of the bucket holding the `q`-quantile (0 < q ≤ 1)
    /// of fault service times; `None` without faults. Resolution is a
    /// factor of 2, so report it as "≤ value".
    pub fn fault_quantile_us(&self, q: f64) -> Option<u64> {
        let total: u64 = self.fault_hist.iter().sum();
        if total == 0 {
            return None;
        }
        let want = ((total as f64) * q).ceil().max(1.0) as u64;
        let mut seen = 0;
        for (i, n) in self.fault_hist.iter().enumerate() {
            seen += n;
            if seen >= want {
                return Some(1u64 << (i + 1));
            }
        }
        Some(1u64 << FAULT_HIST_BUCKETS)
    }
}

struct State {
    populated: Bitmap,
    removed: Bitmap,
    trace: Vec<u64>,
    stats: Stats,
}

struct Inner {
    uffd: Uffd,
    regions: Vec<Region>,
    chain: Chain,
    table: Option<Arc<OwnerTable>>,
    cfg: SessionConfig,
    // One lock for all installs: it orders REMOVE events against prefetch so a
    // late prefetch can never resurrect old content in a removed range.
    state: Mutex<State>,
    /// Set by [`Session::abort`]: the serving thread must end as *failed*.
    aborted: std::sync::atomic::AtomicBool,
    /// Set by [`Session::expect_exit`] (the owner is about to kill the
    /// faulting process) and by stop: from then on, "the process is gone"
    /// (ESRCH from an install) ends serving and prefetch quietly.
    exiting: std::sync::atomic::AtomicBool,
    /// pidfd of `cfg.kill_on_failure`, opened when the session starts, so the
    /// failure kill can never hit a different process that reused the pid.
    kill_fd: Option<OwnedFd>,
}

/// An install failed because the target process's address space is gone
/// (the process exited or was killed).
fn process_gone(e: &io::Error) -> bool {
    e.raw_os_error() == Some(libc::ESRCH)
}

/// `pidfd_open(2)`; `None` if the process is already gone or the call fails.
fn pidfd_open(pid: i32) -> Option<OwnedFd> {
    // SAFETY: plain syscall; returns a new fd or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    // SAFETY: a non-negative return is a fresh fd we own.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

impl Inner {
    fn owner(&self, pfn: u64) -> u16 {
        match (&self.table, self.cfg.resolver) {
            (Some(t), Resolver::Table) => t.owner(pfn),
            _ => self.chain.resolve_walk(pfn),
        }
    }

    /// Region containing guest page `pfn`, if any.
    fn region_of_pfn(&self, pfn: u64) -> Option<&Region> {
        let off = pfn * PAGE;
        self.regions.iter().find(|r| off >= r.offset && off < r.offset + r.size)
    }

    fn addr_to_pfn(&self, addr: u64) -> Option<u64> {
        let r = self.regions.iter().find(|r| addr >= r.base && addr < r.base + r.size)?;
        Some((r.offset + (addr - r.base)) / PAGE)
    }

    /// Install up to `max` pages starting at `pfn`. Stops at the first page
    /// that is populated, removed, outside the region, or owned by a different
    /// layer. Returns pages installed. Caller holds the state lock.
    fn install_run(&self, st: &mut State, pfn: u64, max: u64) -> io::Result<u64> {
        let Some(region) = self.region_of_pfn(pfn) else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("pfn {pfn} outside guest memory")));
        };
        let dst = region.base + (pfn * PAGE - region.offset);
        let region_end_pfn = (region.offset + region.size) / PAGE;

        if st.removed.get(pfn) {
            self.uffd.zeropage(dst, PAGE, PAGE)?;
            st.populated.set(pfn);
            st.stats.zero_pages += 1;
            return Ok(1);
        }

        let owner = self.owner(pfn);
        let mut n = 1u64;
        while n < max {
            let next = pfn + n;
            if next >= region_end_pfn || st.populated.get(next) || st.removed.get(next) || self.owner(next) != owner {
                break;
            }
            n += 1;
        }
        // Identity placement: a run of pfns in one layer is contiguous in its mapping.
        let src = self.chain.layers()[owner as usize].page_ptr(pfn);
        self.uffd.copy(dst, src, n * PAGE, PAGE)?;
        st.populated.set_range(pfn, pfn + n);
        st.stats.pages_installed += n;
        Ok(n)
    }

    fn handle(&self, ev: Event) -> io::Result<()> {
        match ev {
            Event::Fault { addr } => {
                let t0 = Instant::now();
                let pfn = self.addr_to_pfn(addr).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("fault at {addr:#x} outside registered regions"),
                    )
                })?;
                let mut st = self.state.lock().unwrap();
                st.stats.faults += 1;
                if self.cfg.record_trace {
                    st.trace.push(pfn);
                }
                if st.populated.get(pfn) && !st.removed.get(pfn) {
                    // Raced with prefetch: the page was installed between the
                    // event being queued and us taking the lock, and that
                    // install already woke the faulting thread. Re-issue the
                    // copy anyway: EEXIST is a no-op, and if our bitmap were
                    // ever wrong this installs the page instead of hanging.
                    let region = self.region_of_pfn(pfn).expect("pfn came from a region");
                    let dst = region.base + (pfn * PAGE - region.offset);
                    let src = self.chain.layers()[self.owner(pfn) as usize].page_ptr(pfn);
                    self.uffd.copy(dst, src, PAGE, PAGE)?;
                } else {
                    // Includes pages in a removed range, which install_run
                    // serves as zero pages even if they were populated before.
                    self.install_run(&mut st, pfn, self.cfg.readahead_pages.max(1))?;
                }
                st.stats.record_fault(t0.elapsed().as_nanos() as u64);
            }
            Event::Remove { start, end } => {
                let mut st = self.state.lock().unwrap();
                st.stats.remove_events += 1;
                let (Some(first), Some(last)) = (self.addr_to_pfn(start), self.addr_to_pfn(end - 1)) else {
                    return Ok(());
                };
                st.removed.set_range(first, last + 1);
            }
            Event::Other(_) => {}
        }
        Ok(())
    }

    fn serve(&self, shutdown: &OwnedFd) -> io::Result<()> {
        let mut fds = [
            libc::pollfd { fd: self.uffd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: shutdown.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        loop {
            // SAFETY: fds is a valid array of two pollfd structs.
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
            if rc < 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(e);
            }
            if fds[1].revents != 0 {
                if self.aborted.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(io::Error::other("pager session aborted"));
                }
                return Ok(()); // stop requested
            }
            if fds[0].revents & (libc::POLLERR | libc::POLLHUP) != 0 {
                return Ok(()); // the faulting process is gone
            }
            while let Some(ev) = self.uffd.read_event()? {
                match self.handle(ev) {
                    Ok(()) => {}
                    // The owner killed the process while this fault was in
                    // flight: a deliberate end, not a failure.
                    Err(e) if process_gone(&e) && self.exiting.load(std::sync::atomic::Ordering::SeqCst) => {
                        return Ok(());
                    }
                    Err(e) => return Err(e),
                }
            }
        }
    }
}

/// Prefetch handle for a session (see [`Session::prefetcher`]).
pub struct Prefetcher {
    inner: Arc<Inner>,
}

impl Prefetcher {
    /// Install the given pages ahead of demand, each with the session's
    /// read-ahead window. Pages already populated or removed are skipped.
    /// Returns the pages installed. Stops early, quietly, once the session is
    /// stopping (`expect_exit`/stop) — at the next page, or when an install
    /// finds the process gone.
    pub fn prefetch(&self, pfns: &[u64]) -> io::Result<u64> {
        let exiting = || self.inner.exiting.load(std::sync::atomic::Ordering::SeqCst);
        let mut installed = 0;
        for &pfn in pfns {
            if exiting() {
                break;
            }
            let mut st = self.inner.state.lock().unwrap();
            if pfn >= self.inner.chain.mem_pages() || st.populated.get(pfn) || st.removed.get(pfn) {
                continue;
            }
            let n = match self.inner.install_run(&mut st, pfn, self.inner.cfg.readahead_pages.max(1)) {
                Ok(n) => n,
                Err(e) if process_gone(&e) && exiting() => break,
                Err(e) => return Err(e),
            };
            st.stats.prefetched_pages += n;
            installed += n;
        }
        Ok(installed)
    }
}

/// A running pager session. Dropping it stops the serving thread.
pub struct Session {
    inner: Arc<Inner>,
    thread: Option<JoinHandle<io::Result<()>>>,
    shutdown_tx: Option<OwnedFd>,
}

impl Session {
    /// Start serving `uffd` for `regions` from `chain`.
    ///
    /// `table` must be the owner table of exactly this chain when
    /// `cfg.resolver == Resolver::Table`; pass `None` to have it built here.
    pub fn start(
        uffd: Uffd,
        regions: Vec<Region>,
        chain: Chain,
        table: Option<Arc<OwnerTable>>,
        cfg: SessionConfig,
    ) -> io::Result<Session> {
        let total: u64 = regions.iter().map(|r| r.size).sum();
        if total != chain.mem_pages() * PAGE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("regions cover {total} bytes but the chain describes {} bytes", chain.mem_pages() * PAGE),
            ));
        }
        for r in &regions {
            if r.base % PAGE != 0 || r.size % PAGE != 0 || r.offset % PAGE != 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "region not page aligned"));
            }
        }
        let table = match (cfg.resolver, table) {
            (Resolver::Table, Some(t)) => {
                assert_eq!(t.len(), chain.mem_pages(), "owner table does not match the chain");
                Some(t)
            }
            (Resolver::Table, None) => Some(Arc::new(chain.owner_table())),
            (Resolver::Walk, _) => None,
        };
        let mut pipe = [0 as libc::c_int; 2];
        // SAFETY: pipe is a valid two-element array.
        if unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: both descriptors were just created and are owned here.
        let (rx, tx) = unsafe { (OwnedFd::from_raw_fd(pipe[0]), OwnedFd::from_raw_fd(pipe[1])) };

        let n = chain.mem_pages();
        let cfg_kill_pid = cfg.kill_on_failure;
        let inner = Arc::new(Inner {
            uffd,
            regions,
            chain,
            table,
            cfg,
            state: Mutex::new(State {
                populated: Bitmap::new(n),
                removed: Bitmap::new(n),
                trace: Vec::new(),
                stats: Stats::default(),
            }),
            aborted: std::sync::atomic::AtomicBool::new(false),
            exiting: std::sync::atomic::AtomicBool::new(false),
            kill_fd: cfg_kill_pid.and_then(pidfd_open),
        });
        let worker = inner.clone();
        let thread = std::thread::Builder::new().name("forkvm-pager".into()).spawn(move || {
            let res = worker.serve(&rx);
            if let Err(e) = &res {
                match (&worker.kill_fd, worker.cfg.kill_on_failure) {
                    // The process is already gone: nothing to kill, and its pid
                    // may belong to someone else by now.
                    (_, Some(pid)) if process_gone(e) => {
                        eprintln!("forkvm-pager: session failed ({e}); firecracker pid {pid} had already exited")
                    }
                    (Some(fd), Some(pid)) => {
                        eprintln!("forkvm-pager: session failed ({e}); killing firecracker pid {pid} (via pidfd)");
                        // SAFETY: pidfd_send_signal on our pidfd; it targets
                        // exactly the process opened at start, or fails with
                        // ESRCH if that process is gone. Never a reused pid.
                        unsafe {
                            libc::syscall(
                                libc::SYS_pidfd_send_signal,
                                fd.as_raw_fd(),
                                libc::SIGKILL,
                                std::ptr::null::<libc::siginfo_t>(),
                                0,
                            )
                        };
                    }
                    (None, Some(pid)) => {
                        eprintln!("forkvm-pager: session failed ({e}); pidfd for pid {pid} unavailable, not killing")
                    }
                    (_, None) => eprintln!("forkvm-pager: session failed ({e})"),
                }
            }
            res
        })?;
        Ok(Session { inner, thread: Some(thread), shutdown_tx: Some(tx) })
    }

    /// Install the given pages ahead of demand (working-set prefetch), each
    /// with the session's read-ahead window, mirroring how the recorded faults
    /// were served. Pages already populated or removed are skipped. Returns
    /// pages installed.
    pub fn prefetch(&self, pfns: &[u64]) -> io::Result<u64> {
        self.prefetcher().prefetch(pfns)
    }

    /// A handle that can prefetch from another thread while the session
    /// lives (and stops by itself once the session is stopping).
    pub fn prefetcher(&self) -> Prefetcher {
        Prefetcher { inner: self.inner.clone() }
    }

    /// The owner is about to kill the faulting process (e.g. `Env::destroy`):
    /// from now on, installs that fail because the process is gone end the
    /// session and any prefetch quietly instead of as failures.
    pub fn expect_exit(&self) {
        self.inner.exiting.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Pages in first-demand order (empty unless `record_trace`).
    pub fn trace(&self) -> Vec<u64> {
        self.inner.state.lock().unwrap().trace.clone()
    }

    pub fn stats(&self) -> Stats {
        self.inner.state.lock().unwrap().stats
    }

    /// True once the serving thread has exited (the faulting process went
    /// away, or the session failed).
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// Stop the serving thread and return its result.
    pub fn stop(mut self) -> io::Result<()> {
        self.stop_inner()
    }

    /// End the session as **failed**: the serving thread stops with an error
    /// and therefore takes the failure path, killing `cfg.kill_on_failure`
    /// (the Firecracker process) so the VM is not left hanging on a fault
    /// nobody will serve. For owners that can no longer serve a chain, and
    /// for testing the failure path. Returns the thread's error.
    pub fn abort(mut self) -> io::Error {
        self.inner.aborted.store(true, std::sync::atomic::Ordering::SeqCst);
        match self.stop_inner() {
            Err(e) => e,
            Ok(()) => io::Error::other("pager session had already stopped"),
        }
    }

    fn stop_inner(&mut self) -> io::Result<()> {
        self.inner.exiting.store(true, std::sync::atomic::Ordering::SeqCst);
        drop(self.shutdown_tx.take()); // closing the write end wakes poll()
        match self.thread.take() {
            Some(t) => t.join().unwrap_or_else(|_| Err(io::Error::other("pager thread panicked"))),
            None => Ok(()),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.stop_inner();
    }
}

#[cfg(test)]
mod hist_tests {
    use super::Stats;

    #[test]
    fn fault_histogram_buckets_and_quantiles() {
        let mut s = Stats::default();
        assert_eq!(s.fault_quantile_us(0.5), None);
        for ns in [500, 1_500, 3_000, 3_999, 50_000, 900_000_000_000] {
            s.record_fault(ns);
        }
        // <2 µs, <2 µs, [2,4), [2,4) (3.999 µs truncates to 3), [32,64), last bucket.
        assert_eq!(s.fault_hist[0], 2);
        assert_eq!(s.fault_hist[1], 2);
        assert_eq!(s.fault_hist[5], 1);
        assert_eq!(s.fault_hist[23], 1);
        assert_eq!(s.faults, 0, "record_fault does not count faults");
        assert_eq!(s.fault_quantile_us(0.5), Some(4)); // 3rd of 6 is in bucket 1
        assert_eq!(s.fault_quantile_us(0.34), Some(4));
        assert_eq!(s.fault_quantile_us(0.33), Some(2));
        assert_eq!(s.fault_quantile_us(0.99), Some(1 << 24));
    }
}
