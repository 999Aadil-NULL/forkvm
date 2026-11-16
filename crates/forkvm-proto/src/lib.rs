//! Host ↔ guest-agent wire protocol (ARCHITECTURE §7). This crate is the
//! authoritative definition; the table in ARCHITECTURE mirrors it.
//!
//! Transport: the host connects to the env's vsock Unix socket, writes
//! [`connect_line`], reads one line starting with `OK `, then exchanges
//! frames. **One connection per request** (D9): the client sends one
//! [`Request`]; the agent answers with zero or more non-terminal [`Reply`]
//! frames and exactly one terminal frame, then closes.
//!
//! Frame = `u32` big-endian payload length + UTF-8 JSON payload.

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};

/// AF_VSOCK port the agent listens on.
pub const AGENT_PORT: u32 = 5252;
/// Largest accepted frame payload.
pub const MAX_FRAME: usize = 16 * 1024 * 1024;
/// Largest chunk of file or process output carried in one frame (pre-base64).
pub const MAX_CHUNK: usize = 1024 * 1024;

/// The line the host writes to Firecracker's vsock Unix socket to reach the agent.
pub fn connect_line() -> String {
    format!("CONNECT {AGENT_PORT}\n")
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Ping,
    /// Run `argv` (no shell) in a new process group.
    Exec {
        argv: Vec<String>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        /// 0 = no timeout. On expiry the agent SIGKILLs the process group.
        #[serde(default)]
        timeout_ms: u64,
        #[serde(default)]
        stdin_b64: Option<String>,
    },
    /// Read up to `len` bytes (capped at [`MAX_CHUNK`]) from `offset`.
    ReadFile {
        path: String,
        offset: u64,
        len: u64,
    },
    /// Create/truncate (or append to) `path` with the given bytes and mode.
    WriteFile {
        path: String,
        mode: u32,
        data_b64: String,
        #[serde(default)]
        append: bool,
    },
    /// Sent by the host after every restore, and to the parent after every
    /// checkpoint: set the wall clock, mix in entropy, record the env id.
    PostFork {
        env_id: String,
        realtime_ns: u64,
        entropy_b64: String,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    Stdout,
    Stderr,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Reply {
    Pong {
        agent_version: String,
        boot_id: String,
        env_id: Option<String>,
    },
    /// Non-terminal: a chunk of process output.
    Output {
        stream: Stream,
        data_b64: String,
    },
    Exit {
        code: Option<i32>,
        signal: Option<i32>,
        timed_out: bool,
        duration_ms: u64,
    },
    File {
        data_b64: String,
        eof: bool,
    },
    Ok,
    Error {
        kind: String,
        message: String,
    },
}

impl Reply {
    /// Every reply except `Output` ends the exchange.
    pub fn is_terminal(&self) -> bool {
        !matches!(self, Reply::Output { .. })
    }
}

pub fn write_frame<W: Write, T: Serialize>(w: &mut W, msg: &T) -> io::Result<()> {
    let body = serde_json::to_vec(msg).map_err(io::Error::other)?;
    if body.len() > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "frame too large"));
    }
    w.write_all(&(body.len() as u32).to_be_bytes())?;
    w.write_all(&body)?;
    w.flush()
}

/// Read one frame. `Ok(None)` on a clean EOF at a frame boundary.
pub fn read_frame<R: Read, T: DeserializeOwned>(r: &mut R) -> io::Result<Option<T>> {
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match r.read(&mut len[got..])? {
            0 if got == 0 => return Ok(None),
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => got += n,
        }
    }
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("frame of {len} bytes exceeds MAX_FRAME")));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body).map(Some).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding.
pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    out
}

pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let val = |c: u8| B64.iter().position(|&x| x == c).map(|p| p as u32);
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for (i, chunk) in bytes.chunks(4).enumerate() {
        let last = i == bytes.len() / 4 - 1;
        let pad = chunk.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let mut n = 0u32;
        for &c in &chunk[..4 - pad] {
            n = n << 6 | val(c)?;
        }
        n <<= 6 * pad as u32;
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_known_vectors_and_roundtrip() {
        for (plain, enc) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            assert_eq!(b64_encode(plain.as_bytes()), enc);
            assert_eq!(b64_decode(enc).unwrap(), plain.as_bytes());
        }
        let data: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        assert_eq!(b64_decode(&b64_encode(&data)).unwrap(), data);
        assert!(b64_decode("Zg=").is_none());
        assert!(b64_decode("Z===").is_none());
        assert!(b64_decode("Zg==Zm9v").is_none());
        assert!(b64_decode("Zm9!").is_none());
    }

    #[test]
    fn frames_roundtrip_and_json_shape_is_stable() {
        let req = Request::Exec {
            argv: vec!["sh".into(), "-c".into(), "echo hi".into()],
            cwd: Some("/root".into()),
            env: BTreeMap::new(),
            timeout_ms: 500,
            stdin_b64: None,
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &req).unwrap();
        write_frame(&mut buf, &Request::Ping).unwrap();
        let mut r = buf.as_slice();
        assert_eq!(read_frame::<_, Request>(&mut r).unwrap(), Some(req));
        assert_eq!(read_frame::<_, Request>(&mut r).unwrap(), Some(Request::Ping));
        assert_eq!(read_frame::<_, Request>(&mut r).unwrap(), None);

        // The Python SDK and other tools rely on these exact shapes.
        assert_eq!(serde_json::to_string(&Request::Ping).unwrap(), r#"{"op":"ping"}"#);
        assert_eq!(serde_json::to_string(&Reply::Ok).unwrap(), r#"{"type":"ok"}"#);
        let min: Request = serde_json::from_str(r#"{"op":"exec","argv":["true"]}"#).unwrap();
        assert!(matches!(min, Request::Exec { timeout_ms: 0, cwd: None, .. }));
    }

    #[test]
    fn truncated_and_oversized_frames_are_errors() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &Reply::Ok).unwrap();
        let mut cut = &buf[..buf.len() - 1];
        assert!(read_frame::<_, Reply>(&mut cut).is_err());
        let mut half_len = &buf[..2];
        assert!(read_frame::<_, Reply>(&mut half_len).is_err());
        let mut huge: &[u8] = &u32::MAX.to_be_bytes();
        assert!(read_frame::<_, Reply>(&mut huge).is_err());
    }

    #[test]
    fn only_output_is_non_terminal() {
        assert!(!Reply::Output { stream: Stream::Stdout, data_b64: String::new() }.is_terminal());
        assert!(Reply::Exit { code: Some(0), signal: None, timed_out: false, duration_ms: 1 }.is_terminal());
        assert!(Reply::Error { kind: "x".into(), message: "y".into() }.is_terminal());
    }
}
