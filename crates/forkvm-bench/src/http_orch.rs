//! A real `forkvm-orch` process for the `via=http` series (ARCHITECTURE
//! §10, ADR-008): same machine, its own data root (`<bench root>/http-orch`,
//! images linked), `--sync-interval-s 0`, default policy. A minimal HTTP/1.1
//! client (one connection per request) talks to it.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub struct OrchProc {
    child: Child,
    addr: SocketAddr,
}

fn free_port() -> io::Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

impl OrchProc {
    /// Start `forkvm-orch` (next to this executable) on a fresh data root
    /// under `bench_root`, serving guests of `mem_mib`, with room for
    /// `max_live_envs` live envs (the caller's largest fork + its parent).
    pub fn start(bench_root: &Path, main_images: &Path, mem_mib: u32, max_live_envs: usize) -> io::Result<OrchProc> {
        let bin = std::env::current_exe()?
            .parent()
            .map(|d| d.join("forkvm-orch"))
            .ok_or_else(|| io::Error::other("no executable dir"))?;
        if !bin.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} not found; build it with `cargo build --release -p forkvm-orch`", bin.display()),
            ));
        }
        let data = bench_root.join("http-orch");
        if data.exists() {
            std::fs::remove_dir_all(&data)?;
        }
        std::fs::create_dir_all(&data)?;
        std::os::unix::fs::symlink(main_images, data.join("images"))?;
        let port = free_port()?;
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().map_err(io::Error::other)?;
        let log = std::fs::File::create(bench_root.join("http-orch.log"))?;
        let child = Command::new(bin)
            .args(["--data"])
            .arg(&data)
            .args(["--listen", &addr.to_string(), "--sync-interval-s", "0", "--mem-mib", &mem_mib.to_string()])
            .args(["--max-live-envs", &max_live_envs.to_string()])
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?;
        let mut o = OrchProc { child, addr };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if o.request("GET", "/stats", None).is_ok() {
                return Ok(o);
            }
            if let Some(st) = o.child.try_wait()? {
                return Err(io::Error::other(format!("forkvm-orch exited with {st} (see http-orch.log)")));
            }
            if Instant::now() > deadline {
                return Err(io::Error::other("forkvm-orch did not come up"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// One request; errors unless the status is 2xx. Returns the JSON body.
    pub fn request(&self, method: &str, path: &str, body: Option<&serde_json::Value>) -> io::Result<serde_json::Value> {
        let mut s = TcpStream::connect(self.addr)?;
        s.set_read_timeout(Some(Duration::from_secs(600)))?;
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
        if !body.is_empty() {
            req.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
        }
        req.push_str("\r\n");
        s.write_all(req.as_bytes())?;
        s.write_all(body.as_bytes())?;
        let mut raw = String::new();
        s.read_to_string(&mut raw)?;
        let status: u16 = raw.split_whitespace().nth(1).and_then(|v| v.parse().ok()).unwrap_or(0);
        let payload = raw.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
        let v: serde_json::Value = serde_json::from_str(payload).unwrap_or(serde_json::Value::Null);
        if !(200..300).contains(&status) {
            return Err(io::Error::other(format!("{method} {path} -> {status}: {v}")));
        }
        Ok(v)
    }

    /// SIGTERM (graceful: destroys envs) and wait.
    pub fn stop(mut self) -> io::Result<()> {
        // SAFETY: plain kill(2) on our own unreaped child.
        unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) };
        self.child.wait()?;
        Ok(())
    }
}

impl Drop for OrchProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
