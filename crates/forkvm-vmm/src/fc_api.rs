//! Minimal Firecracker API client: hand-rolled HTTP/1.1 over the API Unix
//! socket (one connection per call; no HTTP crate dependency).
//!
//! Non-2xx responses become `io::Error`s carrying Firecracker's
//! `fault_message`.

use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Generous: `snapshot/create` of a large guest writes the whole memory file.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);

pub struct FcApi {
    sock: PathBuf,
}

impl FcApi {
    pub fn new(sock: impl Into<PathBuf>) -> Self {
        FcApi { sock: sock.into() }
    }

    pub fn socket_path(&self) -> &Path {
        &self.sock
    }

    /// Poll until the API socket accepts connections, or `timeout` elapses.
    pub fn wait_ready(&self, timeout: Duration) -> io::Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            match UnixStream::connect(&self.sock) {
                Ok(_) => return Ok(()),
                Err(e) if Instant::now() >= deadline => {
                    return Err(io::Error::new(
                        e.kind(),
                        format!("firecracker API socket {}: {e}", self.sock.display()),
                    ))
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    /// One HTTP request; returns the response body (may be empty).
    pub fn call(&self, method: &str, path: &str, body: Option<&Value>) -> io::Result<String> {
        let mut s = UnixStream::connect(&self.sock)?;
        s.set_read_timeout(Some(CALL_TIMEOUT))?;
        s.set_write_timeout(Some(CALL_TIMEOUT))?;
        let payload = body.map(|b| b.to_string()).unwrap_or_default();
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nAccept: application/json\r\n");
        if body.is_some() {
            req.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", payload.len()));
        }
        req.push_str("\r\n");
        req.push_str(&payload);
        s.write_all(req.as_bytes())?;

        let mut r = BufReader::new(s);
        let mut status_line = String::new();
        r.read_line(&mut status_line)?;
        let status: u16 = status_line.split_whitespace().nth(1).and_then(|c| c.parse().ok()).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, format!("bad status line {status_line:?} for {method} {path}"))
        })?;
        let mut content_len = 0usize;
        loop {
            let mut line = String::new();
            if r.read_line(&mut line)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                if k.eq_ignore_ascii_case("content-length") {
                    content_len = v
                        .trim()
                        .parse()
                        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad Content-Length"))?;
                }
            }
        }
        let mut buf = vec![0u8; content_len];
        r.read_exact(&mut buf)?;
        let text = String::from_utf8_lossy(&buf).into_owned();
        if (200..300).contains(&status) {
            Ok(text)
        } else {
            let fault = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.get("fault_message").and_then(|m| m.as_str()).map(str::to_string))
                .unwrap_or(text);
            Err(io::Error::other(format!("firecracker {method} {path} -> HTTP {status}: {fault}")))
        }
    }

    fn put(&self, path: &str, body: Value) -> io::Result<()> {
        self.call("PUT", path, Some(&body)).map(drop)
    }

    fn patch(&self, path: &str, body: Value) -> io::Result<()> {
        self.call("PATCH", path, Some(&body)).map(drop)
    }

    pub fn put_machine_config(&self, vcpus: u8, mem_mib: u32, track_dirty_pages: bool) -> io::Result<()> {
        self.put(
            "/machine-config",
            json!({"vcpu_count": vcpus, "mem_size_mib": mem_mib, "smt": false, "track_dirty_pages": track_dirty_pages}),
        )
    }

    pub fn put_boot_source(&self, kernel_image_path: &str, boot_args: &str) -> io::Result<()> {
        self.put("/boot-source", json!({"kernel_image_path": kernel_image_path, "boot_args": boot_args}))
    }

    pub fn put_drive(
        &self,
        drive_id: &str,
        path_on_host: &str,
        is_root_device: bool,
        is_read_only: bool,
    ) -> io::Result<()> {
        self.put(
            &format!("/drives/{drive_id}"),
            json!({"drive_id": drive_id, "path_on_host": path_on_host, "is_root_device": is_root_device, "is_read_only": is_read_only}),
        )
    }

    pub fn put_vsock(&self, guest_cid: u32, uds_path: &str) -> io::Result<()> {
        self.put("/vsock", json!({"guest_cid": guest_cid, "uds_path": uds_path}))
    }

    pub fn instance_start(&self) -> io::Result<()> {
        self.put("/actions", json!({"action_type": "InstanceStart"}))
    }

    pub fn pause(&self) -> io::Result<()> {
        self.patch("/vm", json!({"state": "Paused"}))
    }

    pub fn resume(&self) -> io::Result<()> {
        self.patch("/vm", json!({"state": "Resumed"}))
    }

    /// `snapshot_type` is `"Full"` or `"Diff"`.
    pub fn snapshot_create(&self, snapshot_type: &str, snapshot_path: &str, mem_file_path: &str) -> io::Result<()> {
        self.put(
            "/snapshot/create",
            json!({"snapshot_type": snapshot_type, "snapshot_path": snapshot_path, "mem_file_path": mem_file_path,
                   "sync_snapshot_files": false}),
        )
    }

    /// `backend_type` is `"File"` or `"Uffd"`.
    pub fn snapshot_load(
        &self,
        snapshot_path: &str,
        backend_type: &str,
        backend_path: &str,
        resume_vm: bool,
    ) -> io::Result<()> {
        self.put(
            "/snapshot/load",
            json!({"snapshot_path": snapshot_path,
                   "mem_backend": {"backend_type": backend_type, "backend_path": backend_path},
                   "track_dirty_pages": true, "clock_realtime": true, "resume_vm": resume_vm}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// Serve one canned response per connection and return the raw requests.
    fn fake_server(responses: Vec<&'static str>) -> (PathBuf, std::thread::JoinHandle<Vec<String>>) {
        let dir = std::env::temp_dir().join(format!(
            "forkvm-fcapi-{}-{}",
            std::process::id(),
            crate::util::new_id().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("api.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let h = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for resp in responses {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).unwrap();
                seen.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                s.write_all(resp.as_bytes()).unwrap();
            }
            let _ = std::fs::remove_dir_all(&dir);
            seen
        });
        (sock, h)
    }

    #[test]
    fn success_and_fault_message() {
        let (sock, h) = fake_server(vec![
            "HTTP/1.1 204 No Content\r\nServer: Firecracker API\r\nConnection: keep-alive\r\n\r\n",
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: 34\r\n\r\n{\"fault_message\":\"bad vcpu count\"}",
        ]);
        let api = FcApi::new(&sock);
        api.put_machine_config(2, 512, true).unwrap();
        let e = api.pause().unwrap_err().to_string();
        assert!(e.contains("HTTP 400") && e.contains("bad vcpu count"), "{e}");
        let seen = h.join().unwrap();
        assert!(seen[0].starts_with("PUT /machine-config HTTP/1.1\r\n"));
        assert!(seen[0].contains("\"track_dirty_pages\":true"));
        assert!(seen[1].starts_with("PATCH /vm HTTP/1.1\r\n") && seen[1].ends_with("{\"state\":\"Paused\"}"));
    }
}
