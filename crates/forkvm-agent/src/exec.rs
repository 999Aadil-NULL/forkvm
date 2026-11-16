//! `Exec`: run a command in a new process group, stream its output as
//! `Output` frames, enforce the timeout by killing the group.
//!
//! Single-threaded `poll` over stdout, stderr and a pidfd, so no reader
//! threads outlive the request. The request ends shortly after the direct
//! child exits even if a background process it started still holds the
//! pipes open (`DRAIN_AFTER_EXIT`); such processes keep running (the M2
//! tests rely on that) but lose their stdout/stderr pipe.

use crate::sys;
use forkvm_proto::{b64_encode, write_frame, Reply, Stream};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const READ_CHUNK: usize = 64 * 1024;
const DRAIN_AFTER_EXIT: Duration = Duration::from_millis(50);

pub fn run(
    argv: &[String],
    cwd: Option<&str>,
    env: &BTreeMap<String, String>,
    timeout_ms: u64,
    stdin: Option<Vec<u8>>,
    conn: &mut File,
) -> io::Result<Reply> {
    let (prog, args) = argv.split_first().ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "empty argv"))?;
    let mut cmd = Command::new(prog);
    cmd.args(args).envs(env).process_group(0).stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() });
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let start = Instant::now();
    let mut child = cmd.spawn()?;
    let pid = child.id();

    if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
        // A thread, so a child that does not read stdin cannot block us.
        std::thread::spawn(move || {
            let _ = pipe.write_all(&data);
        });
    }

    let pidfd = sys::pidfd_open(pid)?;
    let mut pipes: Vec<(Stream, Option<Box<dyn ReadFd>>)> = Vec::new();
    if let Some(p) = child.stdout.take() {
        sys::set_nonblocking(p.as_raw_fd())?;
        pipes.push((Stream::Stdout, Some(Box::new(p))));
    }
    if let Some(p) = child.stderr.take() {
        sys::set_nonblocking(p.as_raw_fd())?;
        pipes.push((Stream::Stderr, Some(Box::new(p))));
    }

    let deadline = (timeout_ms > 0).then(|| start + Duration::from_millis(timeout_ms));
    let mut timed_out = false;
    let mut exited_at: Option<Instant> = None;
    let mut buf = vec![0u8; READ_CHUNK];

    loop {
        let now = Instant::now();
        if let Some(t) = exited_at {
            if pipes.iter().all(|(_, p)| p.is_none()) || now >= t + DRAIN_AFTER_EXIT {
                break;
            }
        } else if let Some(d) = deadline {
            if !timed_out && now >= d {
                sys::kill_group(pid);
                timed_out = true;
            }
        }
        let wait_until = match exited_at {
            Some(t) => Some(t + DRAIN_AFTER_EXIT),
            None if !timed_out => deadline,
            None => None,
        };
        let timeout =
            wait_until.map_or(-1, |w| w.saturating_duration_since(now).as_millis().min(i32::MAX as u128) as i32);

        let mut fds = vec![pidfd.as_raw_fd()];
        let mut idx = Vec::new();
        for (i, (_, p)) in pipes.iter().enumerate() {
            if let Some(p) = p {
                fds.push(p.raw());
                idx.push(i);
            }
        }
        let rev = sys::poll(&fds, timeout)?;
        if rev[0] != 0 && exited_at.is_none() {
            exited_at = Some(Instant::now());
        }
        for (k, &i) in idx.iter().enumerate() {
            if rev[k + 1] == 0 {
                continue;
            }
            let (stream, slot) = &mut pipes[i];
            let Some(pipe) = slot.as_mut() else { continue };
            match pipe.read(&mut buf) {
                Ok(0) => *slot = None,
                Ok(n) => {
                    let frame = Reply::Output { stream: *stream, data_b64: b64_encode(&buf[..n]) };
                    if let Err(e) = write_frame(conn, &frame) {
                        // The host is gone: nobody will collect the result.
                        sys::kill_group(pid);
                        let _ = child.wait();
                        return Err(e);
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted => {}
                Err(_) => *slot = None,
            }
        }
    }

    let status = child.wait()?;
    Ok(Reply::Exit {
        code: status.code(),
        signal: status.signal(),
        timed_out,
        duration_ms: start.elapsed().as_millis() as u64,
    })
}

/// A readable pipe with a raw fd (ChildStdout / ChildStderr).
trait ReadFd: Read {
    fn raw(&self) -> i32;
}

impl<T: Read + AsRawFd> ReadFd for T {
    fn raw(&self) -> i32 {
        self.as_raw_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forkvm_proto::{b64_decode, read_frame};
    use std::io::{Seek, SeekFrom};

    fn run_collect(argv: &[&str], timeout_ms: u64, stdin: Option<&[u8]>) -> (Vec<u8>, Vec<u8>, Reply, Duration) {
        let mut conn = tempfile();
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        let t = Instant::now();
        let exit = run(&argv, None, &BTreeMap::new(), timeout_ms, stdin.map(|s| s.to_vec()), &mut conn).unwrap();
        let took = t.elapsed();
        conn.seek(SeekFrom::Start(0)).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        while let Some(r) = read_frame::<_, Reply>(&mut conn).unwrap() {
            match r {
                Reply::Output { stream: Stream::Stdout, data_b64 } => out.extend(b64_decode(&data_b64).unwrap()),
                Reply::Output { stream: Stream::Stderr, data_b64 } => err.extend(b64_decode(&data_b64).unwrap()),
                other => panic!("unexpected frame {other:?}"),
            }
        }
        (out, err, exit, took)
    }

    fn tempfile() -> File {
        let p = std::env::temp_dir().join(format!(
            "forkvm-agent-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&p).unwrap();
        std::fs::remove_file(&p).unwrap();
        f
    }

    #[test]
    fn separates_streams_and_reports_exit_code() {
        let (out, err, exit, _) = run_collect(&["sh", "-c", "echo hi; echo err >&2; exit 3"], 0, None);
        assert_eq!(out, b"hi\n");
        assert_eq!(err, b"err\n");
        assert!(matches!(exit, Reply::Exit { code: Some(3), signal: None, timed_out: false, .. }));
    }

    #[test]
    fn timeout_kills_the_whole_group() {
        let (_, _, exit, took) = run_collect(&["sh", "-c", "sleep 30 & sleep 31; echo never"], 300, None);
        assert!(matches!(exit, Reply::Exit { timed_out: true, signal: Some(9), .. }), "{exit:?}");
        assert!(took < Duration::from_secs(3), "{took:?}");
    }

    #[test]
    fn background_job_does_not_hold_the_request_open() {
        let (out, _, exit, took) = run_collect(&["sh", "-c", "echo start; sleep 5 & exit 0"], 0, None);
        assert_eq!(out, b"start\n");
        assert!(matches!(exit, Reply::Exit { code: Some(0), .. }));
        assert!(took < Duration::from_secs(2), "{took:?}");
    }

    #[test]
    fn stdin_and_large_output() {
        let input: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let (out, _, exit, _) = run_collect(&["cat"], 0, Some(&input));
        assert_eq!(out, input);
        assert!(matches!(exit, Reply::Exit { code: Some(0), .. }));
    }
}
