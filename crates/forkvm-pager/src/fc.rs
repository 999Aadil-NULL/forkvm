//! Firecracker UFFD handshake (ARCHITECTURE §4.1).
//!
//! With `mem_backend.backend_type = "Uffd"`, Firecracker connects to the Unix
//! socket at `backend_path` and sends exactly one message: a JSON array of
//! region mappings, with the userfaultfd descriptor attached via `SCM_RIGHTS`.
//! Checked against Firecracker v1.18.0 (`src/vmm/src/persist.rs`,
//! `GuestRegionUffdMapping`).

use crate::chain::{Chain, OwnerTable};
use crate::layer::PAGE_SIZE;
use crate::pager::{Region, Session, SessionConfig};
use crate::uffd::Uffd;
use serde::{Deserialize, Serialize};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GuestRegionUffdMapping {
    pub base_host_virt_addr: u64,
    pub size: u64,
    pub offset: u64,
    /// Page size in bytes. Absent in older releases, which only sent
    /// `page_size_kib` (also in bytes, despite the name).
    #[serde(default)]
    pub page_size: u64,
    #[serde(default)]
    pub page_size_kib: u64,
}

impl GuestRegionUffdMapping {
    fn page_bytes(&self) -> u64 {
        if self.page_size != 0 {
            self.page_size
        } else {
            self.page_size_kib
        }
    }
}

fn invalid<T>(msg: impl Into<String>) -> io::Result<T> {
    Err(io::Error::new(io::ErrorKind::InvalidData, msg.into()))
}

/// Receive the mappings and the userfaultfd from a connected Firecracker.
pub fn recv_handshake(stream: &UnixStream) -> io::Result<(Vec<GuestRegionUffdMapping>, OwnedFd)> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut cmsg_buf = [0u8; 64];
    let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
    // SAFETY: zeroed msghdr is valid; the pointers set below outlive the call.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr().cast();
    msg.msg_controllen = cmsg_buf.len() as _;
    // SAFETY: msg describes valid buffers for the duration of the call.
    let n = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    if n == 0 {
        return invalid("peer closed before sending the handshake");
    }
    let mut fd: Option<OwnedFd> = None;
    // SAFETY: standard CMSG traversal over the control buffer the kernel filled.
    unsafe {
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while !c.is_null() {
            if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let raw = std::ptr::read_unaligned(libc::CMSG_DATA(c) as *const RawFd);
                fd = Some(OwnedFd::from_raw_fd(raw));
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
    }
    let Some(fd) = fd else {
        return invalid("handshake carried no file descriptor");
    };
    let mappings: Vec<GuestRegionUffdMapping> = serde_json::from_slice(&buf[..n as usize])
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("bad mappings JSON: {e}")))?;
    if mappings.is_empty() {
        return invalid("handshake listed no memory regions");
    }
    Ok((mappings, fd))
}

/// Send a handshake the way Firecracker does. Used by tests and by fake-VMM
/// benchmark drivers.
pub fn send_handshake(stream: &UnixStream, mappings: &[GuestRegionUffdMapping], fd: RawFd) -> io::Result<()> {
    let body = serde_json::to_vec(mappings).expect("mappings serialise");
    let mut iov = libc::iovec { iov_base: body.as_ptr() as *mut _, iov_len: body.len() };
    // SAFETY: CMSG_SPACE is a pure size computation.
    let space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
    let mut cmsg_buf = vec![0u8; space];
    // SAFETY: zeroed msghdr is valid; we fill it with pointers that outlive sendmsg.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
    // SAFETY: the control buffer is large enough for one fd (CMSG_SPACE above).
    unsafe {
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(c) as *mut RawFd, fd);
        if libc::sendmsg(stream.as_raw_fd(), &msg, 0) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Pid of the process on the other end of a Unix socket (`SO_PEERCRED`).
pub fn peer_pid(stream: &UnixStream) -> io::Result<i32> {
    // SAFETY: zeroed ucred is a valid out-parameter of the right size.
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: cred/len are valid for writes of the sizes given.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(cred.pid)
}

fn accept_timeout(listener: &UnixListener, timeout: Duration) -> io::Result<UnixStream> {
    let mut pfd = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: pfd is a valid pollfd.
    let rc = unsafe { libc::poll(&mut pfd, 1, timeout.as_millis().min(i32::MAX as u128) as i32) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    if rc == 0 {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "Firecracker did not connect to the UFFD socket"));
    }
    Ok(listener.accept()?.0)
}

/// Wait for Firecracker to connect to `listener`, take its userfaultfd, and
/// start a pager [`Session`] for `chain`. If the session later fails, the
/// connected Firecracker process is killed (unless `cfg.kill_on_failure` was
/// already set by the caller).
///
/// Call this on a helper thread **before** issuing `PUT /snapshot/load`, or
/// bind the listener first and call this right after issuing the load:
/// Firecracker connects during the load call.
pub fn serve_firecracker(
    listener: &UnixListener,
    timeout: Duration,
    chain: Chain,
    table: Option<Arc<OwnerTable>>,
    mut cfg: SessionConfig,
) -> io::Result<Session> {
    let stream = accept_timeout(listener, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    let (mappings, fd) = recv_handshake(&stream)?;
    let mut regions = Vec::with_capacity(mappings.len());
    for m in &mappings {
        if m.page_bytes() != PAGE_SIZE as u64 {
            return invalid(format!("unsupported guest page size {} (huge pages are not supported)", m.page_bytes()));
        }
        regions.push(Region { base: m.base_host_virt_addr, size: m.size, offset: m.offset });
    }
    if cfg.kill_on_failure.is_none() {
        cfg.kill_on_failure = Some(peer_pid(&stream)?);
    }
    Session::start(Uffd::from_owned(fd), regions, chain, table, cfg)
}
