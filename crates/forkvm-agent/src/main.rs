//! `forkvm-agent`: the in-guest side of the ForkVM wire protocol
//! (ARCHITECTURE §7, types in `forkvm-proto`).
//!
//! Blocking std + libc, no async runtime. Listens on `AF_VSOCK` port 5252,
//! one thread per connection, one request per connection (D9).
//! Built static: `cargo build -p forkvm-agent --release --target x86_64-unknown-linux-musl`.

mod exec;
mod sys;

use forkvm_proto::{b64_decode, b64_encode, read_frame, write_frame, Reply, Request, AGENT_PORT, MAX_CHUNK};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::time::Duration;

const ENV_ID_DIR: &str = "/run/forkvm";
const ENV_ID_FILE: &str = "/run/forkvm/env_id";

fn main() {
    let listener = loop {
        match sys::vsock_listen(AGENT_PORT) {
            Ok(l) => break l,
            Err(e) => {
                eprintln!("forkvm-agent: listen on vsock port {AGENT_PORT}: {e}; retrying");
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    };
    eprintln!("forkvm-agent {} listening on vsock port {AGENT_PORT}", env!("CARGO_PKG_VERSION"));
    loop {
        match sys::accept(&listener) {
            Ok(conn) => {
                std::thread::spawn(move || handle(conn));
            }
            Err(e) => {
                // The listening socket survives snapshot/restore (F6); transient
                // errors (ECONNABORTED, EINTR, EMFILE) must not kill the agent.
                eprintln!("forkvm-agent: accept: {e}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn handle(mut conn: File) {
    let reply = match read_frame::<_, Request>(&mut conn) {
        Ok(Some(req)) => serve(req, &mut conn),
        Ok(None) => return,
        Err(e) => Err(err("bad_request", e)),
    };
    let terminal = reply.unwrap_or_else(|e| e);
    // The host may already have gone away; nothing useful to do on error.
    let _ = write_frame(&mut conn, &terminal);
}

fn err(kind: &str, e: impl std::fmt::Display) -> Reply {
    Reply::Error { kind: kind.to_string(), message: e.to_string() }
}

/// Returns the terminal reply (`Ok`) or an `Error` reply (`Err`). Non-terminal
/// frames (exec output) are written to `conn` directly.
fn serve(req: Request, conn: &mut File) -> Result<Reply, Reply> {
    match req {
        Request::Ping => Ok(Reply::Pong {
            agent_version: env!("CARGO_PKG_VERSION").to_string(),
            boot_id: fs::read_to_string("/proc/sys/kernel/random/boot_id")
                .map(|s| s.trim().to_string())
                .unwrap_or_default(),
            env_id: fs::read_to_string(ENV_ID_FILE).ok().map(|s| s.trim().to_string()),
        }),
        Request::Exec { argv, cwd, env, timeout_ms, stdin_b64 } => {
            let stdin = match stdin_b64 {
                Some(s) => Some(b64_decode(&s).ok_or_else(|| err("bad_request", "stdin_b64 is not valid base64"))?),
                None => None,
            };
            exec::run(&argv, cwd.as_deref(), &env, timeout_ms, stdin, conn).map_err(|e| err("exec", e))
        }
        Request::ReadFile { path, offset, len } => read_file(&path, offset, len).map_err(|e| err("io", e)),
        Request::WriteFile { path, mode, data_b64, append } => {
            let data = b64_decode(&data_b64).ok_or_else(|| err("bad_request", "data_b64 is not valid base64"))?;
            write_file(&path, mode, &data, append).map_err(|e| err("io", e))?;
            Ok(Reply::Ok)
        }
        Request::PostFork { env_id, realtime_ns, entropy_b64 } => {
            let entropy =
                b64_decode(&entropy_b64).ok_or_else(|| err("bad_request", "entropy_b64 is not valid base64"))?;
            post_fork(&env_id, realtime_ns, &entropy).map_err(|e| err("io", e))?;
            Ok(Reply::Ok)
        }
    }
}

fn read_file(path: &str, offset: u64, len: u64) -> io::Result<Reply> {
    let mut f = File::open(path)?;
    let size = f.metadata()?.len();
    let want = len.min(MAX_CHUNK as u64) as usize;
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; want];
    let mut got = 0;
    while got < want {
        match f.read(&mut buf[got..])? {
            0 => break,
            n => got += n,
        }
    }
    buf.truncate(got);
    // `eof` = nothing remains after this chunk. Files whose size is not
    // known up front (procfs) report size 0; for those, a short read is EOF.
    let eof = if size > 0 { offset + got as u64 >= size } else { got < want };
    Ok(Reply::File { data_b64: b64_encode(&buf), eof })
}

fn write_file(path: &str, mode: u32, data: &[u8], append: bool) -> io::Result<()> {
    // mode 0 would create an unreadable file; treat it as "default".
    let mode = if mode == 0 { 0o644 } else { mode };
    let mut f = OpenOptions::new().write(true).create(true).append(append).truncate(!append).mode(mode).open(path)?;
    f.write_all(data)?;
    f.set_permissions(fs::Permissions::from_mode(mode))?;
    f.sync_data()
}

/// ARCHITECTURE §6: set the wall clock, mix in entropy, record the env id.
fn post_fork(env_id: &str, realtime_ns: u64, entropy: &[u8]) -> io::Result<()> {
    sys::set_realtime(realtime_ns)?;
    sys::add_entropy(entropy)?;
    fs::create_dir_all(ENV_ID_DIR)?;
    let tmp = format!("{ENV_ID_FILE}.tmp");
    fs::write(&tmp, env_id)?;
    fs::rename(tmp, ENV_ID_FILE)
}
