//! Host side of the agent protocol (ARCHITECTURE §7, D9): connect to the
//! env's `v.sock`, `CONNECT 5252\n`, expect `OK `, send one request, read
//! frames until the terminal reply.

use forkvm_proto::{b64_decode, connect_line, read_frame, write_frame, Reply, Request, Stream};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

/// Per-attempt connect + handshake timeout.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// Pause between connect attempts.
pub const RETRY_EVERY: Duration = Duration::from_millis(20);
/// Total connect budget after a restore.
pub const CONNECT_BUDGET: Duration = Duration::from_secs(5);
/// Reply timeout for everything except `Exec`.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
/// Added to an `Exec`'s own `timeout_ms`.
pub const EXEC_GRACE: Duration = Duration::from_secs(2);

/// Host-side timeout for a request (ARCHITECTURE §7). `None` = unbounded
/// (`Exec` with `timeout_ms == 0`).
pub fn timeout_for(req: &Request) -> Option<Duration> {
    match req {
        Request::Exec { timeout_ms: 0, .. } => None,
        Request::Exec { timeout_ms, .. } => Some(Duration::from_millis(*timeout_ms) + EXEC_GRACE),
        _ => Some(DEFAULT_TIMEOUT),
    }
}

/// One connect + vsock handshake attempt.
pub fn connect_once(vsock_uds: &Path) -> io::Result<UnixStream> {
    let mut s = UnixStream::connect(vsock_uds)?;
    s.set_read_timeout(Some(CONNECT_TIMEOUT))?;
    s.set_write_timeout(Some(CONNECT_TIMEOUT))?;
    s.write_all(connect_line().as_bytes())?;
    // Read the reply line byte by byte so no frame bytes are consumed.
    let mut line = Vec::with_capacity(32);
    let mut b = [0u8; 1];
    loop {
        match s.read(&mut b)? {
            0 => {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "vsock: closed during CONNECT (agent not listening yet?)",
                ))
            }
            _ if b[0] == b'\n' => break,
            _ if line.len() >= 128 => {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "vsock: CONNECT reply too long"))
            }
            _ => line.push(b[0]),
        }
    }
    if !line.starts_with(b"OK ") {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("vsock: unexpected CONNECT reply {:?}", String::from_utf8_lossy(&line)),
        ));
    }
    Ok(s)
}

/// Connect with retry every [`RETRY_EVERY`] until `budget` is spent.
pub fn connect(vsock_uds: &Path, budget: Duration) -> io::Result<UnixStream> {
    let deadline = Instant::now() + budget;
    loop {
        match connect_once(vsock_uds) {
            Ok(s) => return Ok(s),
            Err(e) if Instant::now() + RETRY_EVERY >= deadline => return Err(e),
            Err(_) => std::thread::sleep(RETRY_EVERY),
        }
    }
}

/// Send `req` on a fresh connection and collect replies through the
/// terminal one. `timeout` bounds the whole exchange after connecting.
pub fn request(
    vsock_uds: &Path,
    req: &Request,
    connect_budget: Duration,
    timeout: Option<Duration>,
) -> io::Result<Vec<Reply>> {
    let mut s = connect(vsock_uds, connect_budget)?;
    let deadline = timeout.map(|t| Instant::now() + t);
    s.set_write_timeout(timeout)?;
    write_frame(&mut s, req)?;
    let mut replies = Vec::new();
    loop {
        let remaining = match deadline {
            Some(d) => {
                let r = d.saturating_duration_since(Instant::now());
                if r.is_zero() {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "agent request timed out"));
                }
                Some(r)
            }
            None => None,
        };
        s.set_read_timeout(remaining)?;
        match read_frame::<_, Reply>(&mut s) {
            Ok(Some(r)) => {
                let done = r.is_terminal();
                replies.push(r);
                if done {
                    return Ok(replies);
                }
            }
            Ok(None) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "agent closed the connection before a terminal reply",
                ))
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "agent request timed out"))
            }
            Err(e) => return Err(e),
        }
    }
}

/// Result of an `Exec`, with output streams reassembled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecResult {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    pub duration_ms: u64,
}

/// Turn an agent `Error` reply into an `io::Error`.
pub fn reply_error(r: &Reply) -> Option<io::Error> {
    match r {
        Reply::Error { kind, message } => Some(io::Error::other(format!("agent error ({kind}): {message}"))),
        _ => None,
    }
}

pub fn collect_exec(replies: Vec<Reply>) -> io::Result<ExecResult> {
    let mut out = ExecResult {
        code: None,
        signal: None,
        stdout: Vec::new(),
        stderr: Vec::new(),
        timed_out: false,
        duration_ms: 0,
    };
    for r in replies {
        match r {
            Reply::Output { stream, data_b64 } => {
                let data = b64_decode(&data_b64)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad base64 in Output"))?;
                match stream {
                    Stream::Stdout => out.stdout.extend(data),
                    Stream::Stderr => out.stderr.extend(data),
                }
            }
            Reply::Exit { code, signal, timed_out, duration_ms } => {
                out.code = code;
                out.signal = signal;
                out.timed_out = timed_out;
                out.duration_ms = duration_ms;
                return Ok(out);
            }
            other => {
                return Err(reply_error(&other).unwrap_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, format!("unexpected reply to Exec: {other:?}"))
                }))
            }
        }
    }
    Err(io::Error::new(io::ErrorKind::InvalidData, "Exec ended without Exit"))
}
