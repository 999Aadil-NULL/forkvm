//! Minimal raw userfaultfd bindings (no bindgen dependency).
//!
//! Layouts and ioctl numbers are from `linux/userfaultfd.h` (x86_64).

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

const UFFD_API: u64 = 0xAA;
const UFFDIO_API: libc::c_ulong = 0xc018_aa3f;
const UFFDIO_REGISTER: libc::c_ulong = 0xc020_aa00;
const UFFDIO_COPY: libc::c_ulong = 0xc028_aa03;
const UFFDIO_ZEROPAGE: libc::c_ulong = 0xc020_aa04;
const USERFAULTFD_IOC_NEW: libc::c_ulong = 0x0000_aa00;

const UFFDIO_REGISTER_MODE_MISSING: u64 = 1;
const UFFD_USER_MODE_ONLY: libc::c_int = 1;

pub const UFFD_FEATURE_EVENT_REMOVE: u64 = 1 << 3;

const UFFD_EVENT_PAGEFAULT: u8 = 0x12;
const UFFD_EVENT_REMOVE: u8 = 0x15;

#[repr(C)]
struct UffdioApi {
    api: u64,
    features: u64,
    ioctls: u64,
}

#[repr(C)]
struct UffdioRegister {
    start: u64,
    len: u64,
    mode: u64,
    ioctls: u64,
}

#[repr(C)]
struct UffdioCopy {
    dst: u64,
    src: u64,
    len: u64,
    mode: u64,
    copy: i64,
}

#[repr(C)]
struct UffdioZeropage {
    start: u64,
    len: u64,
    mode: u64,
    zeropage: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Missing-page fault at this (not necessarily aligned) address.
    Fault { addr: u64 },
    /// Range removed with `MADV_DONTNEED`/`MADV_REMOVE` (balloon). Later faults
    /// in `[start, end)` must be served as zero pages.
    Remove { start: u64, end: u64 },
    /// An event this pager does not act on.
    Other(u8),
}

pub struct Uffd {
    fd: OwnedFd,
}

impl AsRawFd for Uffd {
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

impl Uffd {
    /// Wrap a descriptor received from Firecracker (API handshake and
    /// registration already done by Firecracker).
    pub fn from_owned(fd: OwnedFd) -> Uffd {
        Uffd { fd }
    }

    /// Create a new userfaultfd for the calling process and negotiate the API.
    /// Tries `/dev/userfaultfd` first (kernel >= 6.1), then the syscall.
    /// Only used by tests and tools; in production Firecracker creates it.
    pub fn create(features: u64) -> io::Result<Uffd> {
        let flags = libc::O_CLOEXEC | libc::O_NONBLOCK;
        let mut raw: libc::c_int = -1;
        // SAFETY: open/ioctl/close on descriptors we own; path is NUL terminated.
        unsafe {
            let dev = libc::open(c"/dev/userfaultfd".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC);
            if dev >= 0 {
                raw = libc::ioctl(dev, USERFAULTFD_IOC_NEW, flags);
                libc::close(dev);
            }
            if raw < 0 {
                raw = libc::syscall(libc::SYS_userfaultfd, flags | UFFD_USER_MODE_ONLY) as libc::c_int;
            }
            if raw < 0 {
                raw = libc::syscall(libc::SYS_userfaultfd, flags) as libc::c_int;
            }
        }
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: raw is a fresh descriptor we own.
        let uffd = Uffd { fd: unsafe { OwnedFd::from_raw_fd(raw) } };
        let mut api = UffdioApi { api: UFFD_API, features, ioctls: 0 };
        // SAFETY: api is a valid, correctly sized in/out struct.
        if unsafe { libc::ioctl(uffd.as_raw_fd(), UFFDIO_API, &mut api) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(uffd)
    }

    /// Register `[start, start+len)` for missing-page faults.
    pub fn register(&self, start: u64, len: u64) -> io::Result<()> {
        let mut reg = UffdioRegister { start, len, mode: UFFDIO_REGISTER_MODE_MISSING, ioctls: 0 };
        // SAFETY: reg is a valid in/out struct for this ioctl.
        if unsafe { libc::ioctl(self.as_raw_fd(), UFFDIO_REGISTER, &mut reg) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Install `len` bytes from `src` at `dst` and wake the faulting thread.
    ///
    /// Returns the number of bytes handled. Pages that are already populated
    /// (`EEXIST`) count as handled: someone else installed them, which is
    /// success for a pager. `len` and `dst` must be page aligned.
    pub fn copy(&self, dst: u64, src: *const u8, len: u64, page_size: u64) -> io::Result<u64> {
        let mut done = 0u64;
        while done < len {
            let mut c = UffdioCopy { dst: dst + done, src: src as u64 + done, len: len - done, mode: 0, copy: 0 };
            // SAFETY: c is valid; the kernel validates dst/src ranges itself and
            // reports EFAULT rather than faulting us.
            let rc = unsafe { libc::ioctl(self.as_raw_fd(), UFFDIO_COPY, &mut c) };
            if rc == 0 {
                done += c.copy as u64;
                continue;
            }
            let err = io::Error::last_os_error();
            if c.copy > 0 {
                done += c.copy as u64; // partial progress, retry the rest
                continue;
            }
            match err.raw_os_error() {
                Some(libc::EEXIST) => done += page_size, // already populated
                Some(libc::EAGAIN) => continue,          // mm changing under us
                _ => return Err(err),
            }
        }
        Ok(done)
    }

    /// Install zero pages over `[start, start+len)`.
    pub fn zeropage(&self, start: u64, len: u64, page_size: u64) -> io::Result<()> {
        let mut done = 0u64;
        while done < len {
            let mut z = UffdioZeropage { start: start + done, len: len - done, mode: 0, zeropage: 0 };
            // SAFETY: z is a valid in/out struct for this ioctl.
            let rc = unsafe { libc::ioctl(self.as_raw_fd(), UFFDIO_ZEROPAGE, &mut z) };
            if rc == 0 {
                done += z.zeropage as u64;
                continue;
            }
            let err = io::Error::last_os_error();
            if z.zeropage > 0 {
                done += z.zeropage as u64;
                continue;
            }
            match err.raw_os_error() {
                Some(libc::EEXIST) => done += page_size,
                Some(libc::EAGAIN) => continue,
                _ => return Err(err),
            }
        }
        Ok(())
    }

    /// Read one event. `Ok(None)` means none is pending (non-blocking fd).
    pub fn read_event(&self) -> io::Result<Option<Event>> {
        let mut msg = [0u8; 32];
        // SAFETY: msg is a valid 32-byte buffer (sizeof(struct uffd_msg)).
        let n = unsafe { libc::read(self.as_raw_fd(), msg.as_mut_ptr().cast(), msg.len()) };
        if n < 0 {
            let e = io::Error::last_os_error();
            return match e.raw_os_error() {
                Some(libc::EAGAIN) => Ok(None),
                _ => Err(e),
            };
        }
        if n as usize != msg.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short uffd_msg read"));
        }
        let a = u64::from_le_bytes(msg[8..16].try_into().unwrap());
        let b = u64::from_le_bytes(msg[16..24].try_into().unwrap());
        Ok(Some(match msg[0] {
            // pagefault: { flags @8, address @16 }
            UFFD_EVENT_PAGEFAULT => Event::Fault { addr: b },
            // remove: { start @8, end @16 }
            UFFD_EVENT_REMOVE => Event::Remove { start: a, end: b },
            other => Event::Other(other),
        }))
    }
}
