//! `rq3a` (ADR-019, pass 2): replay recorded RQ3 trajectories (action scripts
//! from `python -m agent.replay export`) and branch them 4 ways at fixed steps
//! with five mechanisms, measuring cost and fidelity.
//!
//! - `a2`: 4 × spawn from the task's saved base node, each child replays steps 1..t;
//! - `a3`: 4 × spawn from the base node, then the parent's repo directory and
//!   `/tmp` are copied in (tar in the parent → host → unpack in each child);
//! - `a`: 4 cold boots of the task image, each runs the task-node setup and replays 1..t;
//! - `b`: one Full snapshot of the parent (`SnapshotMode::AlwaysFull`) shared
//!   by all 4 children: File-backed load (`MAP_PRIVATE` over the one memory
//!   file, shared page cache) and reflinked disks, as RQ1's `full-file`
//!   (ADR-019 amendment 2; was a full memory copy per child);
//! - `c`: ForkVM fork (`Env::fork`: Diff checkpoint + 4 spawns, default backend).
//!
//! Every repetition starts from a parent spawned from a node saved at the
//! branch point (built once per trace by replaying the script on one env). A
//! **sentinel** guest process (1 MiB random buffer, a counter ticked once per
//! replayed step) stands for live agent state a replay cannot rebuild.
//!
//! Per child: latency (branch call → all 4 children answer a Ping; parent
//! stall; spawn / replay / archive / transfer / unpack), bytes written, PSS,
//! and fidelity against the parent: files (work tree, ignored files, `git
//! status`, index, `/tmp`), live process (sentinel alive / PID / counter /
//! buffer; process list), next step (step t+1, or one visible-test run at the
//! last step, in parent and child: observations and files after), clone
//! identity (`boot_id`, RNG output). Every mismatch is written with its detail
//! to `<csv stem>.mismatches.jsonl`.
//!
//! ```bash
//! sg kvm -c "target/release/forkvm-bench rq3a --host-label wsl2-nested --image tierA \
//!     --traces D1 --points 1,5 --variants a2,a3,a,b,c --warmup 1 --reps 2 --reps-a2 2 --reps-a 1 --plant --name rq3a-pilot"
//! ```

use crate::harness::{self, bench_ctx, ms, Csv, HostState, Opts};
use forkvm_proto::{b64_decode, b64_encode, Request};
use forkvm_vmm::{Ctx, Env, MemBackend, Node, SnapshotMode, VmConfig};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Children per branch (ADR-019).
pub const FANOUT: usize = 4;
pub const MECHANISMS: &[&str] = &["a2", "a3", "a", "b", "c"];
/// Guest size of the RQ3 envs (orchestrator default, `forkvm-orch --vcpus 2 --mem-mib 512`).
const VCPUS: u8 = 2;
const MEM_MIB: u32 = 512;
const SCRIPT_FORMAT: &str = "forkvm-rq3a-script/1";
/// Write chunk for archives (below the agent's 16 MiB frame limit after base64).
const WRITE_CHUNK: usize = 4 << 20;
/// Abort after this many failed repetitions in a row.
const MAX_CONSECUTIVE_ERRORS: u32 = 5;

/// The sentinel (ADR-019): holds a 1 MiB random buffer and a counter, ticked
/// once per replayed step through a FIFO; a probe answers "pid counter sha256(buffer)".
pub const SENTINEL_PY: &str = r#"import hashlib, os
os.chdir("/run/rq3a")
buf = bytearray(os.urandom(1 << 20))
n = 0
with open("pid.tmp", "w") as f:
    f.write(str(os.getpid()))
os.rename("pid.tmp", "pid")
while True:
    with open("in") as f:
        for line in f:
            c = line.strip()
            if c == "tick":
                n += 1
            elif c == "probe":
                with open("out", "w") as o:
                    o.write(f"{os.getpid()} {n} {hashlib.sha256(buf).hexdigest()}\n")
"#;
const SENTINEL_START: &str = "mkdir -p /run/rq3a && cd /run/rq3a && rm -f in out pid && mkfifo in out && \
     (setsid python3 /run/rq3a/sentinel.py > /dev/null 2>&1 < /dev/null &) && \
     for i in $(seq 100); do [ -s /run/rq3a/pid ] && exit 0; sleep 0.05; done; exit 1";
const SENTINEL_TICK: &str = "timeout 5 sh -c 'echo tick > /run/rq3a/in'";
const SENTINEL_PROBE: &str = "timeout 5 sh -c 'echo probe > /run/rq3a/in && cat /run/rq3a/out'";
const SENTINEL_KILL: &str = "kill -9 $(cat /run/rq3a/pid)";
/// Live process list: command lines of all user-space processes, sorted.
/// Processes that exit during the scan are skipped silently, and transient
/// systemd helpers named `(name)` (e.g. `(udev-worker)`, started by device
/// events after a restore) are left out.
const PROCS_CMD: &str = "for p in /proc/[0-9]*; do c=$( { tr '\\0' ' ' < $p/cmdline; } 2>/dev/null ); \
     case \"$c\" in ''|'('*) ;; *) echo \"$c\" ;; esac; done | LC_ALL=C sort";
/// Clone identity: boot_id and 16 bytes of RNG output (hashed).
const IDENT_CMD: &str = "cat /proc/sys/kernel/random/boot_id; head -c 16 /dev/urandom | sha256sum | cut -c1-16";
const COPY_DIR: &str = "/run/rq3a-copy";

/// File fidelity listing of `workdir`, by section. `git status` runs without
/// optional locks so the probe never rewrites the index.
pub fn files_cmd(workdir: &str) -> String {
    let w = shell_quote(workdir);
    format!(
        "cd {w} && export GIT_OPTIONAL_LOCKS=0 LC_ALL=C; \
         echo '## work'; git ls-files -z -co --exclude-standard | sort -z | xargs -0 -r sha256sum 2>&1; \
         echo '## ignored'; git ls-files -z -o -i --exclude-standard | sort -z | xargs -0 -r sha256sum 2>&1; \
         echo '## status'; git status --porcelain 2>&1; \
         echo '## index'; sha256sum .git/index 2>&1 | cut -d' ' -f1; \
         echo '## tmp'; find /tmp -xdev -type f -print0 2>/dev/null | sort -z | xargs -0 -r sha256sum 2>&1"
    )
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

// -- scripts -------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum Op {
    Exec {
        argv: Vec<String>,
        cwd: Option<String>,
        env: BTreeMap<String, String>,
        timeout_ms: u64,
        code: Option<i32>,
        timed_out: bool,
    },
    Write {
        path: String,
        mode: u32,
        data: Arc<Vec<u8>>,
    },
    Read {
        path: String,
        ok: bool,
        len: usize,
    },
}

#[derive(Clone, Debug)]
pub struct Script {
    pub trace: String,
    pub task: String,
    pub workdir: String,
    pub image: String,
    pub setup: Vec<Op>,
    /// `steps[k - 1]` = the actions of step k.
    pub steps: Vec<Vec<Op>>,
    /// One visible-test run: the next-step check at the last step.
    pub probe: Vec<Op>,
    pub points: Vec<usize>,
    pub reproduced: bool,
}

impl Script {
    /// The actions that follow branch point `t`: step t+1, or the probe at the last step.
    pub fn next_ops(&self, t: usize) -> &[Op] {
        if t < self.steps.len() {
            &self.steps[t]
        } else {
            &self.probe
        }
    }
}

fn bad(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.into())
}

fn parse_ops(v: &Value, blobs: &BTreeMap<String, Arc<Vec<u8>>>) -> io::Result<Vec<Op>> {
    let arr = v.as_array().ok_or_else(|| bad("ops: not an array"))?;
    arr.iter()
        .map(|o| {
            let s = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_string);
            match o.get("op").and_then(Value::as_str) {
                Some("exec") => Ok(Op::Exec {
                    argv: o
                        .get("argv")
                        .and_then(Value::as_array)
                        .ok_or_else(|| bad("exec without argv"))?
                        .iter()
                        .map(|a| a.as_str().map(str::to_string).ok_or_else(|| bad("argv entry")))
                        .collect::<io::Result<_>>()?,
                    cwd: s("cwd"),
                    env: o
                        .get("env")
                        .and_then(Value::as_object)
                        .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
                        .unwrap_or_default(),
                    timeout_ms: o.get("timeout_ms").and_then(Value::as_u64).unwrap_or(120_000),
                    code: o.get("code").and_then(Value::as_i64).map(|c| c as i32),
                    timed_out: o.get("timed_out").and_then(Value::as_bool).unwrap_or(false),
                }),
                Some("write") => {
                    let h = s("blob").ok_or_else(|| bad("write without blob"))?;
                    Ok(Op::Write {
                        path: s("path").ok_or_else(|| bad("write without path"))?,
                        mode: o.get("mode").and_then(Value::as_u64).unwrap_or(0o644) as u32,
                        data: blobs.get(&h).cloned().ok_or_else(|| bad(format!("missing blob {h}")))?,
                    })
                }
                Some("read") => Ok(Op::Read {
                    path: s("path").ok_or_else(|| bad("read without path"))?,
                    ok: o.get("ok").and_then(Value::as_bool).unwrap_or(true),
                    len: o.get("len").and_then(Value::as_u64).unwrap_or(0) as usize,
                }),
                other => Err(bad(format!("unknown op {other:?}"))),
            }
        })
        .collect()
}

pub fn parse_script(v: &Value) -> io::Result<Script> {
    if v.get("format").and_then(Value::as_str) != Some(SCRIPT_FORMAT) {
        return Err(bad(format!("not a {SCRIPT_FORMAT} script")));
    }
    let mut blobs = BTreeMap::new();
    for (h, b) in v.get("blobs").and_then(Value::as_object).ok_or_else(|| bad("no blobs"))? {
        let data = b64_decode(b.as_str().unwrap_or("")).ok_or_else(|| bad(format!("bad base64 in blob {h}")))?;
        blobs.insert(h.clone(), Arc::new(data));
    }
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string).ok_or_else(|| bad(format!("no {k}")));
    let steps = v
        .get("steps_ops")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("no steps_ops"))?
        .iter()
        .map(|st| parse_ops(st, &blobs))
        .collect::<io::Result<Vec<_>>>()?;
    let points: Vec<usize> = v
        .get("points")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("no points"))?
        .iter()
        .filter_map(|p| p.as_u64().map(|p| p as usize))
        .collect();
    if points.iter().any(|&p| p == 0 || p > steps.len()) {
        return Err(bad(format!("points {points:?} outside 1..={}", steps.len())));
    }
    Ok(Script {
        trace: s("trace")?,
        task: s("task")?,
        workdir: s("workdir")?,
        image: s("image")?,
        setup: parse_ops(v.get("setup").ok_or_else(|| bad("no setup"))?, &blobs)?,
        steps,
        probe: parse_ops(v.get("probe").ok_or_else(|| bad("no probe"))?, &blobs)?,
        points,
        reproduced: v.pointer("/verification/reproduced").and_then(Value::as_bool).unwrap_or(false),
    })
}

pub fn load_script(path: &Path) -> io::Result<Script> {
    let v: Value = serde_json::from_slice(&fs::read(path)?).map_err(|e| bad(format!("{}: {e}", path.display())))?;
    parse_script(&v)
}

// -- running actions ----------------------------------------------------------------------------

/// What an action showed, normalized for comparison between envs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Obs {
    Exec { code: Option<i32>, timed_out: bool, out: String },
    Write { ok: bool },
    Read { ok: bool, len: usize },
}

/// Replace run-dependent tokens (durations and other decimals, addresses)
/// before observations of two envs are compared.
pub fn normalize(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'0' && i + 2 < b.len() && b[i + 1] == b'x' && b[i + 2].is_ascii_hexdigit() {
            let mut j = i + 2;
            while j < b.len() && b[j].is_ascii_hexdigit() {
                j += 1;
            }
            out.push_str("0x#");
            i = j;
            continue;
        }
        if b[i].is_ascii_digit() {
            let mut j = i;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            if j + 1 < b.len() && b[j] == b'.' && b[j + 1].is_ascii_digit() {
                j += 1;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                out.push('#');
                i = j;
                continue;
            }
            out.push_str(&s[i..j]);
            i = j;
            continue;
        }
        let ch = s[i..].chars().next().unwrap_or('?');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn run_op(env: &Env, op: &Op) -> io::Result<Obs> {
    Ok(match op {
        Op::Exec { argv, cwd, env: vars, timeout_ms, .. } => {
            let r = env.exec_full(argv.clone(), cwd.clone(), vars.clone(), *timeout_ms, None)?;
            let mut out = String::from_utf8_lossy(&r.stdout).into_owned();
            out.push_str(&String::from_utf8_lossy(&r.stderr));
            Obs::Exec { code: r.code, timed_out: r.timed_out, out: normalize(&out) }
        }
        Op::Write { path, mode, data } => Obs::Write { ok: env.write_file(path, *mode, data).is_ok() },
        Op::Read { path, .. } => match env.read_file(path) {
            Ok(d) => Obs::Read { ok: true, len: d.len() },
            Err(_) => Obs::Read { ok: false, len: 0 },
        },
    })
}

/// Does `obs` agree with what pass 1 recorded for `op`?
pub fn agrees(op: &Op, obs: &Obs) -> bool {
    match (op, obs) {
        (Op::Exec { code, timed_out, .. }, Obs::Exec { code: c, timed_out: t, .. }) => code == c && timed_out == t,
        (Op::Write { .. }, Obs::Write { ok }) => *ok,
        (Op::Read { ok, len, .. }, Obs::Read { ok: o, len: l }) => ok == o && (!ok || len == l),
        _ => false,
    }
}

/// Run `ops`; returns the observations and how many disagree with pass 1.
pub fn run_ops(env: &Env, ops: &[Op]) -> io::Result<(Vec<Obs>, usize)> {
    let mut obs = Vec::with_capacity(ops.len());
    let mut bad = 0;
    for op in ops {
        let o = run_op(env, op)?;
        bad += usize::from(!agrees(op, &o));
        obs.push(o);
    }
    Ok((obs, bad))
}

fn sh_out(env: &Env, cmd: &str, timeout_ms: u64) -> io::Result<(Option<i32>, String)> {
    let r = env.exec(&["sh", "-c", cmd], timeout_ms)?;
    let mut s = String::from_utf8_lossy(&r.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&r.stderr));
    Ok((r.code, s))
}

pub fn start_sentinel(env: &Env) -> io::Result<()> {
    env.exec(&["mkdir", "-p", "/run/rq3a"], 10_000)?;
    env.write_file("/run/rq3a/sentinel.py", 0o644, SENTINEL_PY.as_bytes())?;
    harness::sh(env, SENTINEL_START, 30_000).map(|_| ())
}

fn tick(env: &Env) -> io::Result<()> {
    harness::sh(env, SENTINEL_TICK, 10_000).map(|_| ())
}

/// Replay steps `from..=to` (1-based) with a sentinel tick after each step.
/// Returns the number of actions that disagreed with pass 1.
pub fn replay(env: &Env, script: &Script, from: usize, to: usize) -> io::Result<usize> {
    let mut bad = 0;
    for k in from..=to {
        bad += run_ops(env, &script.steps[k - 1])?.1;
        tick(env)?;
    }
    Ok(bad)
}

// -- fidelity -------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sentinel {
    pub pid: String,
    pub counter: u64,
    pub digest: String,
}

#[derive(Clone, Debug, Default)]
pub struct Snap {
    pub sections: BTreeMap<String, Vec<String>>,
    pub sentinel: Option<Sentinel>,
    pub procs: Vec<String>,
    pub boot_id: String,
    pub rng: String,
}

pub fn parse_sections(out: &str) -> BTreeMap<String, Vec<String>> {
    let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut cur = String::new();
    for line in out.lines() {
        if let Some(name) = line.strip_prefix("## ") {
            cur = name.trim().to_string();
            m.entry(cur.clone()).or_default();
        } else if !cur.is_empty() {
            m.entry(cur.clone()).or_default().push(line.to_string());
        }
    }
    m
}

pub fn parse_sentinel(out: &str) -> Option<Sentinel> {
    let mut it = out.split_whitespace();
    let pid = it.next()?.to_string();
    let counter = it.next()?.parse().ok()?;
    let digest = it.next()?.to_string();
    (digest.len() == 64).then_some(Sentinel { pid, counter, digest })
}

fn files(env: &Env, workdir: &str) -> io::Result<BTreeMap<String, Vec<String>>> {
    Ok(parse_sections(&sh_out(env, &files_cmd(workdir), 120_000)?.1))
}

pub fn snap(env: &Env, workdir: &str) -> io::Result<Snap> {
    let sections = files(env, workdir)?;
    let (code, out) = sh_out(env, SENTINEL_PROBE, 15_000)?;
    let sentinel = if code == Some(0) { parse_sentinel(&out) } else { None };
    let procs = sh_out(env, PROCS_CMD, 30_000)?.1.lines().map(str::to_string).collect();
    let ident = sh_out(env, IDENT_CMD, 10_000)?.1;
    let mut l = ident.lines();
    Ok(Snap {
        sections,
        sentinel,
        procs,
        boot_id: l.next().unwrap_or("").to_string(),
        rng: l.next().unwrap_or("").to_string(),
    })
}

/// Lines of `a` and `b` as "hash  path" listings: paths that differ.
pub fn diff_listing(a: &[String], b: &[String]) -> String {
    let split = |l: &String| match l.split_once("  ") {
        Some((h, p)) => (p.to_string(), h.to_string()),
        None => (l.clone(), String::new()),
    };
    let ma: BTreeMap<String, String> = a.iter().map(split).collect();
    let mb: BTreeMap<String, String> = b.iter().map(split).collect();
    let mut out = vec![];
    for (p, h) in &ma {
        match mb.get(p) {
            None => out.push(format!("-{p}")),
            Some(h2) if h2 != h => out.push(format!("~{p}")),
            _ => {}
        }
    }
    for p in mb.keys().filter(|p| !ma.contains_key(*p)) {
        out.push(format!("+{p}"));
    }
    let n = out.len();
    out.truncate(20);
    if n > 20 {
        out.push(format!("... {} more", n - 20));
    }
    out.join(" ")
}

#[derive(Clone, Debug, Default)]
pub struct Fidelity {
    pub checks: BTreeMap<&'static str, bool>,
    /// (check, detail) for every mismatch.
    pub details: Vec<(String, String)>,
}

impl Fidelity {
    fn set(&mut self, k: &'static str, ok: bool, detail: impl FnOnce() -> String) {
        self.checks.insert(k, ok);
        if !ok {
            self.details.push((k.to_string(), detail()));
        }
    }
    pub fn get(&self, k: &str) -> Option<bool> {
        self.checks.get(k).copied()
    }
}

/// Columns of the fidelity checks, in CSV order.
pub const CHECKS: &[&str] = &[
    "work_eq",
    "ignored_eq",
    "status_eq",
    "index_eq",
    "tmp_eq",
    "sentinel_alive",
    "sentinel_pid_eq",
    "sentinel_counter_eq",
    "sentinel_buf_eq",
    "procs_eq",
    "boot_id_eq",
    "rng_eq",
    "next_obs_eq",
    "next_files_eq",
];

pub fn compare(parent: &Snap, child: &Snap) -> Fidelity {
    let mut f = Fidelity::default();
    let sec = |s: &Snap, k: &str| s.sections.get(k).cloned().unwrap_or_default();
    for (k, name) in [("work_eq", "work"), ("ignored_eq", "ignored"), ("tmp_eq", "tmp")] {
        let (a, b) = (sec(parent, name), sec(child, name));
        f.set(k, a == b, || diff_listing(&a, &b));
    }
    let (a, b) = (sec(parent, "status"), sec(child, "status"));
    f.set("status_eq", a == b, || format!("parent {a:?} child {b:?}"));
    let (a, b) = (sec(parent, "index"), sec(child, "index"));
    f.set("index_eq", a == b, || format!("parent {a:?} child {b:?}"));
    let ps = parent.sentinel.clone();
    let cs = child.sentinel.clone();
    f.set("sentinel_alive", cs.is_some(), || "no answer from the sentinel".into());
    let pair = |get: fn(&Sentinel) -> String| match (&ps, &cs) {
        (Some(p), Some(c)) => (get(p) == get(c), format!("parent {} child {}", get(p), get(c))),
        _ => (false, format!("parent {:?} child {:?}", ps.as_ref().map(get), cs.as_ref().map(get))),
    };
    for (k, g) in [
        ("sentinel_pid_eq", (|s: &Sentinel| s.pid.clone()) as fn(&Sentinel) -> String),
        ("sentinel_counter_eq", |s: &Sentinel| s.counter.to_string()),
        ("sentinel_buf_eq", |s: &Sentinel| s.digest.clone()),
    ] {
        let (ok, d) = pair(g);
        f.set(k, ok, || d);
    }
    f.set("procs_eq", parent.procs == child.procs, || {
        let only_p: Vec<&String> = parent.procs.iter().filter(|p| !child.procs.contains(p)).collect();
        let only_c: Vec<&String> = child.procs.iter().filter(|p| !parent.procs.contains(p)).collect();
        format!("only in parent {only_p:?}; only in child {only_c:?}")
    });
    f.set("boot_id_eq", parent.boot_id == child.boot_id, || {
        format!("parent {} child {}", parent.boot_id, child.boot_id)
    });
    f.set("rng_eq", parent.rng == child.rng, || format!("parent {} child {}", parent.rng, child.rng));
    f
}

/// Next-step check: the parent's and the child's observations of the same
/// actions, and their work trees afterwards.
pub fn compare_next(
    f: &mut Fidelity,
    p_obs: &[Obs],
    c_obs: &[Obs],
    p_files: &BTreeMap<String, Vec<String>>,
    c_files: &BTreeMap<String, Vec<String>>,
) {
    let first = p_obs.iter().zip(c_obs).position(|(a, b)| a != b);
    f.set("next_obs_eq", first.is_none() && p_obs.len() == c_obs.len(), || match first {
        Some(i) => {
            let cut = |o: &Obs| {
                let s = format!("{o:?}");
                s.chars().take(600).collect::<String>()
            };
            format!("action {}: parent {} | child {}", i + 1, cut(&p_obs[i]), cut(&c_obs[i]))
        }
        None => format!("{} vs {} actions", p_obs.len(), c_obs.len()),
    });
    let get = |m: &BTreeMap<String, Vec<String>>, k: &str| m.get(k).cloned().unwrap_or_default();
    let ok = get(p_files, "work") == get(c_files, "work") && get(p_files, "status") == get(c_files, "status");
    f.set("next_files_eq", ok, || diff_listing(&get(p_files, "work"), &get(c_files, "work")));
}

// -- host-side measures ---------------------------------------------------------------------------

fn allocated(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).map(|m| m.blocks() * 512).unwrap_or(0)
}

/// Exclusive bytes of a (reflinked) file on btrfs: what this file alone holds.
pub fn parse_btrfs_du(out: &str) -> Option<u64> {
    out.lines().nth(1)?.split_whitespace().nth(1)?.parse().ok()
}

fn exclusive_bytes(path: &Path) -> u64 {
    Command::new("btrfs")
        .args(["filesystem", "du", "-s", "--raw"])
        .arg(path)
        .output()
        .ok()
        .and_then(|o| parse_btrfs_du(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or(0)
}

// -- mechanisms -----------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
pub struct ChildTimes {
    pub ready: Duration,
    pub spawn: Duration,
    pub replay: Duration,
    pub archive: Duration,
    pub transfer: Duration,
    pub unpack: Duration,
    pub replay_mismatches: usize,
}

pub struct Branched {
    pub kids: Vec<Env>,
    pub times: Vec<ChildTimes>,
    pub stall: Duration,
    pub total: Duration,
    pub bytes: u64,
    nodes: Vec<Node>,
    files: Vec<PathBuf>,
}

impl Branched {
    pub fn cleanup(self, ctx: &Ctx) -> io::Result<()> {
        let mut first: Option<io::Error> = None;
        for k in self.kids {
            if let Err(e) = k.destroy(ctx) {
                first.get_or_insert(e);
            }
        }
        for n in self.nodes {
            if let Err(e) = n.drop_node(ctx) {
                first.get_or_insert(e);
            }
        }
        for f in self.files {
            let _ = fs::remove_file(f);
        }
        first.map_or(Ok(()), Err)
    }
}

/// Run `f` for each child in parallel; on any failure destroy the envs made.
fn parallel<F>(ctx: &Ctx, n: usize, f: F) -> io::Result<(Vec<Env>, Vec<ChildTimes>)>
where
    F: Fn(usize) -> io::Result<(Env, ChildTimes)> + Sync,
{
    let results: Vec<io::Result<(Env, ChildTimes)>> = std::thread::scope(|s| {
        let f = &f;
        let hs: Vec<_> = (0..n).map(|i| s.spawn(move || f(i))).collect();
        hs.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(io::Error::other("child thread panicked")))).collect()
    });
    let mut envs = vec![];
    let mut times = vec![];
    let mut err = None;
    for r in results {
        match r {
            Ok((e, t)) => {
                envs.push(e);
                times.push(t);
            }
            Err(e) => {
                err.get_or_insert(e);
            }
        }
    }
    if let Some(e) = err {
        for env in envs {
            let _ = env.destroy(ctx);
        }
        return Err(e);
    }
    Ok((envs, times))
}

/// Run the task-node setup on a cold-booted env (recorded build, pass 1).
pub fn run_setup(env: &Env, script: &Script) -> io::Result<usize> {
    Ok(run_ops(env, &script.setup)?.1)
}

pub struct Inputs<'a> {
    pub script: &'a Script,
    pub base: &'a Node,
    pub config: &'a VmConfig,
}

fn mech_a2(ctx: &Ctx, inp: &Inputs, t: usize) -> io::Result<Branched> {
    let t0 = Instant::now();
    let (kids, times) = parallel(ctx, FANOUT, |_| {
        let mut ct = ChildTimes::default();
        let ts = Instant::now();
        let env = inp.base.spawn(ctx, MemBackend::File)?;
        ct.spawn = ts.elapsed();
        let env = destroy_on_err(ctx, env, |e| replay_child_ref(e, inp.script, t, &mut ct))?;
        ct.ready = ts.elapsed();
        Ok((env, ct))
    })?;
    Ok(Branched { kids, times, stall: Duration::ZERO, total: t0.elapsed(), bytes: 0, nodes: vec![], files: vec![] })
}

fn replay_child_ref(env: &Env, script: &Script, t: usize, ct: &mut ChildTimes) -> io::Result<()> {
    start_sentinel(env)?;
    let tr = Instant::now();
    ct.replay_mismatches += replay(env, script, 1, t)?;
    ct.replay = tr.elapsed();
    env.ping().map(|_| ())
}

/// Run `f` on `env`; destroy it if `f` fails.
fn destroy_on_err(ctx: &Ctx, env: Env, f: impl FnOnce(&Env) -> io::Result<()>) -> io::Result<Env> {
    match f(&env) {
        Ok(()) => Ok(env),
        Err(e) => {
            let _ = env.destroy(ctx);
            Err(e)
        }
    }
}

fn mech_a(ctx: &Ctx, inp: &Inputs, t: usize) -> io::Result<Branched> {
    let t0 = Instant::now();
    let (kids, times) = parallel(ctx, FANOUT, |_| {
        let mut ct = ChildTimes::default();
        let ts = Instant::now();
        let env = Env::create(ctx, &inp.script.image, inp.config)?; // returns once the agent answers
        ct.spawn = ts.elapsed();
        let env = destroy_on_err(ctx, env, |e| {
            ct.replay_mismatches += run_setup(e, inp.script)?;
            replay_child_ref(e, inp.script, t, &mut ct)
        })?;
        ct.replay = ts.elapsed() - ct.spawn; // setup + replay
        ct.ready = ts.elapsed();
        Ok((env, ct))
    })?;
    Ok(Branched { kids, times, stall: Duration::ZERO, total: t0.elapsed(), bytes: 0, nodes: vec![], files: vec![] })
}

/// Write `data` to a guest file in chunks (append after the first).
fn write_chunked(env: &Env, path: &str, data: &[u8]) -> io::Result<()> {
    if data.is_empty() {
        return env.write_file(path, 0o600, data);
    }
    for (i, chunk) in data.chunks(WRITE_CHUNK).enumerate() {
        let req =
            Request::WriteFile { path: path.to_string(), mode: 0o600, data_b64: b64_encode(chunk), append: i > 0 };
        let replies = env.request(&req, Duration::from_secs(120))?;
        match replies.last() {
            Some(forkvm_proto::Reply::Ok) => {}
            other => return Err(io::Error::other(format!("write {path}: {other:?}"))),
        }
    }
    Ok(())
}

fn mech_a3(ctx: &Ctx, inp: &Inputs, parent: &Env, host_dir: &Path) -> io::Result<Branched> {
    let w = inp.script.workdir.trim_start_matches('/').to_string();
    let tar = format!("{COPY_DIR}/s.tar");
    let t0 = Instant::now();
    // children spawn while the parent archives
    let (kids_r, archive_r) = std::thread::scope(|s| {
        let spawned = s.spawn(|| {
            parallel(ctx, FANOUT, |_| {
                let ts = Instant::now();
                let env = inp.base.spawn(ctx, MemBackend::File)?;
                Ok((env, ChildTimes { spawn: ts.elapsed(), ..Default::default() }))
            })
        });
        let ta = Instant::now();
        let a = (|| {
            harness::sh(
                parent,
                &format!("mkdir -p {COPY_DIR} && tar -C / -cf {tar} {} tmp", shell_quote(&w)),
                300_000,
            )?;
            let archive = ta.elapsed();
            let tt = Instant::now();
            let data = parent.read_file(&tar)?;
            let read = tt.elapsed();
            harness::sh(parent, &format!("rm -f {tar}"), 30_000)?;
            Ok::<_, io::Error>((archive, read, data))
        })();
        let k = spawned.join().unwrap_or_else(|_| Err(io::Error::other("spawn thread panicked")));
        (k, a)
    });
    let (mut kids, mut times) = kids_r?;
    let (archive, read, data) = match archive_r {
        Ok(x) => x,
        Err(e) => {
            for k in kids {
                let _ = k.destroy(ctx);
            }
            return Err(e);
        }
    };
    let host_file = host_dir.join(format!("rq3a-copy-{}.tar", forkvm_vmm::util::new_id()?));
    fs::write(&host_file, &data)?;
    let bytes = allocated(&host_file);
    let unpack_cmd = format!(
        "rm -rf {} && find /tmp -xdev -mindepth 1 -delete; tar -C / -xpf {tar} && rm -f {tar}",
        shell_quote(&inp.script.workdir)
    );
    let results: Vec<io::Result<()>> = std::thread::scope(|s| {
        let hs: Vec<_> = kids
            .iter()
            .zip(times.iter_mut())
            .map(|(k, ct)| {
                let (data, unpack_cmd, tar) = (&data, &unpack_cmd, &tar);
                s.spawn(move || {
                    let tt = Instant::now();
                    harness::sh(k, &format!("mkdir -p {COPY_DIR}"), 30_000)?;
                    write_chunked(k, tar, data)?;
                    ct.transfer = read + tt.elapsed();
                    let tu = Instant::now();
                    harness::sh(k, unpack_cmd, 300_000)?;
                    ct.unpack = tu.elapsed();
                    ct.archive = archive;
                    k.ping()?;
                    Ok(())
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(io::Error::other("copy thread panicked")))).collect()
    });
    let total = t0.elapsed();
    for ct in &mut times {
        ct.ready = total;
    }
    if let Some(Err(e)) = results.into_iter().find(|r| r.is_err()) {
        for k in kids.drain(..) {
            let _ = k.destroy(ctx);
        }
        let _ = fs::remove_file(&host_file);
        return Err(e);
    }
    Ok(Branched { kids, times, stall: archive, total, bytes, nodes: vec![], files: vec![host_file] })
}

fn mech_b(ctx: &mut Ctx, parent: &mut Env) -> io::Result<Branched> {
    let t0 = Instant::now();
    ctx.snapshot_mode = SnapshotMode::AlwaysFull;
    let node = parent.checkpoint(ctx);
    ctx.snapshot_mode = SnapshotMode::Auto;
    let node = node?;
    let ctx: &Ctx = ctx;
    if node.flat_mem.is_none() {
        let _ = node.drop_node(ctx);
        return Err(io::Error::other("full checkpoint without a flat memory file"));
    }
    // ADR-019 amendment 2: the 4 children share the one Full snapshot (File
    // backend maps it MAP_PRIVATE; each child's disk is a reflink copy).
    let r = parallel(ctx, FANOUT, |_| {
        let ts = Instant::now();
        let env = node.spawn(ctx, MemBackend::File)?;
        let ct = ChildTimes { spawn: ts.elapsed(), ready: ts.elapsed(), ..Default::default() };
        Ok((env, ct))
    });
    let (kids, times) = match r {
        Ok(x) => x,
        Err(e) => {
            let _ = node.drop_node(ctx);
            return Err(e);
        }
    };
    for k in &kids {
        k.ping()?;
    }
    let total = t0.elapsed();
    let bytes = node.timings.bytes_written;
    let stall = node.timings.parent_stall;
    Ok(Branched { kids, times, stall, total, bytes, nodes: vec![node], files: vec![] })
}

fn mech_c(ctx: &Ctx, parent: &mut Env) -> io::Result<Branched> {
    let t0 = Instant::now();
    let (node, kids) = parent.fork(ctx, FANOUT)?;
    for k in &kids {
        k.ping()?;
    }
    let total = t0.elapsed();
    let times = kids
        .iter()
        .map(|k| {
            let s = k.timings.process_start + k.timings.snapshot_load + k.timings.first_reply;
            ChildTimes { spawn: s, ready: s, ..Default::default() }
        })
        .collect();
    let (stall, bytes) = (node.timings.parent_stall, node.timings.bytes_written);
    Ok(Branched { kids, times, stall, total, bytes, nodes: vec![node], files: vec![] })
}

pub fn branch(ctx: &mut Ctx, mech: &str, inp: &Inputs, parent: &mut Env, t: usize) -> io::Result<Branched> {
    let host_dir = ctx.data.join("layers");
    match mech {
        "a2" => mech_a2(ctx, inp, t),
        "a3" => mech_a3(ctx, inp, parent, &host_dir),
        "a" => mech_a(ctx, inp, t),
        "b" => mech_b(ctx, parent),
        "c" => mech_c(ctx, parent),
        other => Err(io::Error::other(format!("unknown mechanism {other}; known: {MECHANISMS:?}"))),
    }
}

// -- one repetition ------------------------------------------------------------------------------

/// Deliberate faults for the fidelity self-check: child 0 gets a changed
/// tracked file, child 1 a killed sentinel. Both must be detected.
pub fn plant(kids: &[Env], workdir: &str) -> io::Result<String> {
    let w = shell_quote(workdir);
    let f = harness::sh(&kids[0], &format!("cd {w} && git ls-files | grep '\\.py$' | head -1"), 30_000)?;
    if f.is_empty() {
        return Err(io::Error::other("no tracked .py file to plant a change in"));
    }
    harness::sh(&kids[0], &format!("cd {w} && echo '# rq3a planted change' >> {}", shell_quote(&f)), 30_000)?;
    // (a3) children have no sentinel: nothing to kill there, the check must still say "not alive".
    let _ = sh_out(&kids[1], SENTINEL_KILL, 10_000)?;
    Ok(f)
}

/// A next-step check's observations and the file listing after it.
type NextStep = (Vec<Obs>, BTreeMap<String, Vec<String>>);
/// Base node, (branch point, parent node) pairs, actions that disagreed with pass 1.
type Nodes = (Node, Vec<(usize, Node)>, usize);

pub struct ChildRow {
    pub times: ChildTimes,
    pub pss_kib: u64,
    pub rss_kib: u64,
    /// PSS / RSS again after the child has run the next step (lazy loading:
    /// a Uffd child holds only the pages it has touched).
    pub pss_after_kib: u64,
    pub rss_after_kib: u64,
    pub excl_bytes: u64,
    pub fid: Fidelity,
}

pub struct RepResult {
    pub stall: Duration,
    pub total: Duration,
    pub bytes: u64,
    pub mem_before_kib: u64,
    pub mem_drop_kib: i64,
    pub mem_drop_after_kib: i64,
    pub children: Vec<ChildRow>,
    pub planted_file: Option<String>,
}

/// One branch of a fresh parent spawned from `pnode`, measured and checked.
pub fn one_rep(
    ctx: &mut Ctx,
    mech: &str,
    inp: &Inputs,
    pnode: &Node,
    t: usize,
    do_plant: bool,
) -> io::Result<RepResult> {
    let mut parent = pnode.spawn(ctx, pnode.default_backend())?;
    let r = (|| {
        std::thread::sleep(Duration::from_millis(200));
        let mem_before = harness::mem_available_kib();
        let b = branch(ctx, mech, inp, &mut parent, t)?;
        let ctx: &Ctx = ctx;
        let inner = (|| {
            std::thread::sleep(Duration::from_millis(200));
            let mem_after = harness::mem_available_kib();
            let mem: Vec<(u64, u64)> =
                b.kids.iter().map(|k| (harness::smaps_kib(k.pid, "Pss:"), harness::smaps_kib(k.pid, "Rss:"))).collect();
            let planted_file = if do_plant { Some(plant(&b.kids, &inp.script.workdir)?) } else { None };
            let psnap = snap(&parent, &inp.script.workdir)?;
            let ksnaps: Vec<Snap> = b.kids.iter().map(|k| snap(k, &inp.script.workdir)).collect::<io::Result<_>>()?;
            // next step, in parent and children at once
            let ops = inp.script.next_ops(t);
            let mut envs: Vec<&Env> = vec![&parent];
            envs.extend(b.kids.iter());
            let outs: Vec<io::Result<NextStep>> = std::thread::scope(|s| {
                let hs: Vec<_> = envs
                    .iter()
                    .map(|e| {
                        let e: &Env = e;
                        s.spawn(move || {
                            let (obs, _) = run_ops(e, ops)?;
                            Ok((obs, files(e, &inp.script.workdir)?))
                        })
                    })
                    .collect();
                hs.into_iter()
                    .map(|h| h.join().unwrap_or_else(|_| Err(io::Error::other("next-step thread panicked"))))
                    .collect()
            });
            let mut outs = outs.into_iter().collect::<io::Result<Vec<_>>>()?;
            // second memory reading: parent and children have all run the next step
            std::thread::sleep(Duration::from_millis(200));
            let mem_after_next = harness::mem_available_kib();
            let mem_next: Vec<(u64, u64)> =
                b.kids.iter().map(|k| (harness::smaps_kib(k.pid, "Pss:"), harness::smaps_kib(k.pid, "Rss:"))).collect();
            let (p_obs, p_files) = outs.remove(0);
            let mut children = vec![];
            for (i, k) in b.kids.iter().enumerate() {
                let mut fid = compare(&psnap, &ksnaps[i]);
                compare_next(&mut fid, &p_obs, &outs[i].0, &p_files, &outs[i].1);
                let _ = k.exec(&["sync"], 60_000);
                let excl = exclusive_bytes(&k.dir.join("rootfs.ext4"));
                children.push(ChildRow {
                    times: b.times[i],
                    pss_kib: mem[i].0,
                    rss_kib: mem[i].1,
                    pss_after_kib: mem_next[i].0,
                    rss_after_kib: mem_next[i].1,
                    excl_bytes: excl,
                    fid,
                });
            }
            Ok::<_, io::Error>(RepResult {
                stall: b.stall,
                total: b.total,
                bytes: b.bytes,
                mem_before_kib: mem_before,
                mem_drop_kib: mem_before as i64 - mem_after as i64,
                mem_drop_after_kib: mem_before as i64 - mem_after_next as i64,
                children,
                planted_file,
            })
        })();
        let cleaned = b.cleanup(ctx);
        let res = inner?;
        cleaned?;
        Ok::<_, io::Error>(res)
    })();
    let destroyed = parent.destroy(ctx);
    let res = r?;
    destroyed?;
    Ok(res)
}

// -- the run --------------------------------------------------------------------------------------

const HEADER: &[&str] = &[
    "trace",
    "task",
    "point",
    "steps",
    "mechanism",
    "run",
    "rep",
    "warmup",
    "planted",
    "child",
    "status",
    "total_ms",
    "parent_stall_ms",
    "child_ready_ms",
    "spawn_ms",
    "replay_ms",
    "archive_ms",
    "transfer_ms",
    "unpack_ms",
    "replay_mismatches",
    "branch_bytes",
    "child_disk_excl_bytes",
    "pss_kib",
    "rss_kib",
    "mem_available_before_kib",
    "mem_drop_kib",
    "pss_after_kib",
    "rss_after_kib",
    "mem_drop_after_kib",
    "work_eq",
    "ignored_eq",
    "status_eq",
    "index_eq",
    "tmp_eq",
    "sentinel_alive",
    "sentinel_pid_eq",
    "sentinel_counter_eq",
    "sentinel_buf_eq",
    "procs_eq",
    "boot_id_eq",
    "rng_eq",
    "next_obs_eq",
    "next_files_eq",
    "load1",
    "error",
];

fn clean(s: &str) -> String {
    s.replace([',', '\n', '"', '\r'], " ").chars().take(300).collect()
}

/// Repetitions of `mech` (warm-up first): (b), (c), (a3) 3 + 30; (a2) 3 + 10;
/// (a) 3 measured, no warm-up (ADR-019).
pub fn rounds(mech: &str, opts: &Opts) -> (usize, usize) {
    match mech {
        "a2" => (opts.warmup, opts.reps_a2),
        "a" => (0, opts.reps_a),
        _ => (opts.warmup, opts.reps),
    }
}

/// Base node (cold boot + recorded setup + Full checkpoint) and one parent
/// node per branch point (one env replays the script, checkpointing at each point).
fn build_nodes(ctx: &Ctx, script: &Script, config: &VmConfig, points: &[usize]) -> io::Result<Nodes> {
    let mut cold = Env::create(ctx, &script.image, config)?;
    let r = (|| {
        let bad = run_setup(&cold, script)?;
        Ok::<_, io::Error>((cold.checkpoint(ctx)?, bad))
    })();
    cold.destroy(ctx)?;
    let (base, mut bad) = r?;
    let mut builder = base.spawn(ctx, MemBackend::File)?;
    let mut nodes = vec![];
    let r = (|| {
        start_sentinel(&builder)?;
        let mut done = 0;
        for &p in points {
            bad += replay(&builder, script, done + 1, p)?;
            done = p;
            nodes.push((p, builder.checkpoint(ctx)?));
        }
        Ok::<_, io::Error>(())
    })();
    builder.destroy(ctx)?;
    if let Err(e) = r {
        for (_, n) in nodes {
            let _ = n.drop_node(ctx);
        }
        let _ = base.drop_node(ctx);
        return Err(e);
    }
    Ok((base, nodes, bad))
}

pub fn run(opts: &Opts) -> io::Result<()> {
    let mut ctx = bench_ctx(opts)?;
    // Pass-1 scripts: $FORKVM_DATA/rq3a/traces (agent.replay's default) unless --scripts.
    let dir = match &opts.scripts {
        Some(d) => d.clone(),
        None => Ctx::from_env()?.data.join("rq3a").join("traces"),
    };
    let names = opts.traces.clone().ok_or_else(|| io::Error::other("--traces is required (e.g. D1,L1)"))?;
    let mechs: Vec<String> =
        opts.variants.clone().unwrap_or_else(|| MECHANISMS.iter().map(|s| s.to_string()).collect());
    for m in &mechs {
        if !MECHANISMS.contains(&m.as_str()) {
            return Err(io::Error::other(format!("unknown mechanism {m}; known: {MECHANISMS:?}")));
        }
    }
    let mut scripts = vec![];
    for n in &names {
        let s = load_script(&dir.join(format!("{n}.json")))?;
        if !s.reproduced {
            return Err(io::Error::other(format!(
                "trace {n} did not reproduce its recorded outcomes in pass 1; refusing"
            )));
        }
        if s.image != opts.image {
            return Err(io::Error::other(format!("trace {n} needs --image {} (got {})", s.image, opts.image)));
        }
        scripts.push(s);
    }
    let config = VmConfig::new(VCPUS, MEM_MIB);
    let name = opts.name.clone().unwrap_or_else(|| "rq3a".into());
    let (csv_path, meta_path) = harness::out_paths(opts, &name);
    let mism_path = csv_path.with_extension("mismatches.jsonl");
    let meta = harness::metadata(
        &ctx,
        opts,
        json!({
            "subcommand": "rq3a", "adr": "ADR-019", "run": opts.run, "fanout": FANOUT,
            "mechanisms": mechs, "plant": opts.plant,
            "rounds": mechs.iter().map(|m| (m.clone(), json!(rounds(m, opts)))).collect::<serde_json::Map<_, _>>(),
            "guest": {"vcpus": VCPUS, "mem_mib": MEM_MIB},
            "traces": scripts.iter().map(|s| json!({"trace": s.trace, "task": s.task, "steps": s.steps.len(),
                "points": opts.points.clone().unwrap_or_else(|| s.points.clone()),
                "ops": s.steps.iter().map(Vec::len).sum::<usize>(), "setup_ops": s.setup.len()})).collect::<Vec<_>>(),
            "scripts_dir": dir,
            "latency": "branch call -> all 4 children answer Ping (after PostFork for spawns)",
            "bytes": "allocated blocks of files the branch creates on the data fs (layers/vmstate/index, full copies, (a3) host archive); child disk writes separately as btrfs exclusive bytes after sync",
            "memory": "PSS/RSS of each child's Firecracker process 200 ms after ready; MemAvailable drop with parent + children alive",
            "commands": {"files": files_cmd("<workdir>"), "procs": PROCS_CMD, "ident": IDENT_CMD,
                "sentinel": SENTINEL_PY, "sentinel_start": SENTINEL_START, "probe": SENTINEL_PROBE},
        }),
    );
    fs::create_dir_all(meta_path.parent().unwrap_or(&opts.out))?;
    fs::write(&meta_path, serde_json::to_vec_pretty(&meta).map_err(io::Error::other)?)?;
    let mut csv = Csv::create(csv_path, HEADER)?;
    let mut mism = fs::File::create(&mism_path)?;
    eprintln!("rq3a: {} trace(s), mechanisms {mechs:?} -> {}", scripts.len(), csv.path.display());
    let t_run = Instant::now();
    let mut consecutive = 0u32;
    for script in &scripts {
        let points = match &opts.points {
            Some(p) => {
                let bad: Vec<_> = p.iter().filter(|x| !script.points.contains(x)).collect();
                if !bad.is_empty() {
                    return Err(io::Error::other(format!(
                        "{}: points {bad:?} are not branch points {:?}",
                        script.trace, script.points
                    )));
                }
                p.clone()
            }
            None => script.points.clone(),
        };
        let tb = Instant::now();
        let (base, pnodes, setup_bad) = build_nodes(&ctx, script, &config, &points)?;
        eprintln!(
            "rq3a: {}: base node + {} parent nodes in {:.0} s ({} actions disagreed with pass 1)",
            script.trace,
            pnodes.len(),
            tb.elapsed().as_secs_f64(),
            setup_bad
        );
        writeln!(
            mism,
            "{}",
            json!({"trace": script.trace, "kind": "parent_replay", "disagreeing_actions": setup_bad})
        )?;
        let inp = Inputs { script, base: &base, config: &config };
        let r = (|| {
            for (t, pnode) in &pnodes {
                let max = mechs.iter().map(|m| rounds(m, opts).0 + rounds(m, opts).1).max().unwrap_or(0);
                let mut plan: Vec<(usize, String, bool)> = vec![];
                for rep in 0..max {
                    for m in &mechs {
                        let (w, n) = rounds(m, opts);
                        if rep < w + n {
                            plan.push((rep, m.clone(), false));
                        }
                    }
                }
                if opts.plant {
                    plan.extend(mechs.iter().map(|m| (usize::MAX, m.clone(), true)));
                }
                for (rep, m, planted) in plan {
                    let (w, _) = rounds(&m, opts);
                    let warm = !planted && rep < w;
                    let h = HostState::now();
                    let tr = Instant::now();
                    let res = one_rep(&mut ctx, &m, &inp, pnode, *t, planted);
                    let rep_s = if planted { "plant".to_string() } else { rep.to_string() };
                    let base_row = |child: String, status: &str| -> Vec<String> {
                        vec![
                            script.trace.clone(),
                            script.task.clone(),
                            t.to_string(),
                            script.steps.len().to_string(),
                            m.clone(),
                            opts.run.to_string(),
                            rep_s.clone(),
                            u8::from(warm).to_string(),
                            u8::from(planted).to_string(),
                            child,
                            status.to_string(),
                        ]
                    };
                    match res {
                        Ok(rr) => {
                            consecutive = 0;
                            for (i, c) in rr.children.iter().enumerate() {
                                let mut row = base_row(i.to_string(), "ok");
                                row.extend([
                                    ms(rr.total),
                                    ms(rr.stall),
                                    ms(c.times.ready),
                                    ms(c.times.spawn),
                                    ms(c.times.replay),
                                    ms(c.times.archive),
                                    ms(c.times.transfer),
                                    ms(c.times.unpack),
                                    c.times.replay_mismatches.to_string(),
                                    rr.bytes.to_string(),
                                    c.excl_bytes.to_string(),
                                    c.pss_kib.to_string(),
                                    c.rss_kib.to_string(),
                                    rr.mem_before_kib.to_string(),
                                    rr.mem_drop_kib.to_string(),
                                    c.pss_after_kib.to_string(),
                                    c.rss_after_kib.to_string(),
                                    rr.mem_drop_after_kib.to_string(),
                                ]);
                                for k in CHECKS {
                                    row.push(c.fid.get(k).map_or(String::new(), |b| u8::from(b).to_string()));
                                }
                                row.push(format!("{:.2}", h.load1));
                                row.push(String::new());
                                csv.row(&row)?;
                                for (check, detail) in &c.fid.details {
                                    writeln!(
                                        mism,
                                        "{}",
                                        json!({"trace": script.trace, "point": t, "mechanism": m, "run": opts.run,
                                            "rep": rep_s, "planted": planted, "child": i, "check": check, "detail": detail})
                                    )?;
                                }
                            }
                            if planted {
                                writeln!(
                                    mism,
                                    "{}",
                                    json!({"trace": script.trace, "point": t, "mechanism": m, "kind": "planted",
                                        "changed_file_child0": rr.planted_file, "killed_sentinel_child": 1})
                                )?;
                                let c0 = rr.children[0].fid.get("work_eq");
                                let c1 = rr.children[1].fid.get("sentinel_alive");
                                if c0 != Some(false) || c1 != Some(false) {
                                    return Err(io::Error::other(format!(
                                        "{} t={t} {m}: planted faults not detected (child 0 work_eq {c0:?}, child 1 sentinel_alive {c1:?})",
                                        script.trace
                                    )));
                                }
                            }
                            eprintln!(
                                "rq3a: {} t={t} {m} rep {rep_s}: {:.0} ms ({:.1} s total) [{:.0} min]",
                                script.trace,
                                rr.total.as_secs_f64() * 1e3,
                                tr.elapsed().as_secs_f64(),
                                t_run.elapsed().as_secs_f64() / 60.0
                            );
                        }
                        Err(e) => {
                            consecutive += 1;
                            eprintln!("rq3a: {} t={t} {m} rep {rep_s}: ERROR {e}", script.trace);
                            let mut row = base_row(String::new(), "error");
                            row.extend(std::iter::repeat_n(String::new(), HEADER.len() - row.len() - 2));
                            row.push(format!("{:.2}", h.load1));
                            row.push(clean(&e.to_string()));
                            csv.row(&row)?;
                            if consecutive >= MAX_CONSECUTIVE_ERRORS {
                                return Err(io::Error::other(format!(
                                    "{consecutive} failed repetitions in a row; last: {e}"
                                )));
                            }
                        }
                    }
                }
            }
            Ok::<_, io::Error>(())
        })();
        for (_, n) in pnodes {
            let _ = n.drop_node(&ctx);
        }
        let _ = base.drop_node(&ctx);
        r?;
    }
    eprintln!("rq3a: done in {:.1} min -> {}", t_run.elapsed().as_secs_f64() / 60.0, csv.path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_hides_durations_and_addresses_only() {
        assert_eq!(normalize("3 passed in 0.53s at 0x7f12ab"), "3 passed in #s at 0x#");
        assert_eq!(normalize("1 failed, 12 passed"), "1 failed, 12 passed");
        assert_eq!(normalize("äö 1.5"), "äö #");
    }

    #[test]
    fn sections_sentinel_and_listing_diff() {
        let s = parse_sections("## work\naa  x.py\nbb  y.py\n## status\n M x.py\n## index\nff\n## tmp\n");
        assert_eq!(s["work"].len(), 2);
        assert_eq!(s["status"], vec![" M x.py".to_string()]);
        assert!(s["tmp"].is_empty());
        let a = vec!["aa  x.py".to_string(), "bb  y.py".to_string()];
        let b = vec!["aa  x.py".to_string(), "cc  y.py".to_string(), "dd  z.py".to_string()];
        assert_eq!(diff_listing(&a, &b), "~y.py +z.py");
        let ok = parse_sentinel(&format!("123 7 {}\n", "a".repeat(64))).unwrap();
        assert_eq!((ok.pid.as_str(), ok.counter), ("123", 7));
        assert!(parse_sentinel("").is_none() && parse_sentinel("1 2 short").is_none());
        assert_eq!(
            parse_btrfs_du("     Total   Exclusive  Set shared  Filename\n 510935040     1908736   509026304  f\n"),
            Some(1908736)
        );
    }

    fn snap_of(work: &[&str], sentinel: Option<Sentinel>) -> Snap {
        let mut sections = BTreeMap::new();
        sections.insert("work".to_string(), work.iter().map(|s| s.to_string()).collect());
        Snap {
            sections,
            sentinel,
            procs: vec!["python3 /run/rq3a/sentinel.py".into()],
            boot_id: "b".into(),
            rng: "r".into(),
        }
    }

    #[test]
    fn compare_reports_each_check_with_its_detail() {
        let s = Sentinel { pid: "9".into(), counter: 5, digest: "d".repeat(64) };
        let p = snap_of(&["aa  x.py"], Some(s.clone()));
        let same = compare(&p, &snap_of(&["aa  x.py"], Some(s.clone())));
        assert!(CHECKS[..12].iter().all(|k| same.get(k) == Some(true)), "{:?}", same.details);
        let mut c = snap_of(&["ab  x.py"], None);
        c.rng = "other".into();
        let f = compare(&p, &c);
        assert_eq!(f.get("work_eq"), Some(false));
        assert_eq!(f.get("sentinel_alive"), Some(false));
        assert_eq!(f.get("sentinel_pid_eq"), Some(false));
        assert_eq!(f.get("rng_eq"), Some(false));
        assert!(f.details.iter().any(|(k, d)| k == "work_eq" && d == "~x.py"));
        let mut f = same;
        let o = |out: &str| Obs::Exec { code: Some(1), timed_out: false, out: out.into() };
        let m = BTreeMap::new();
        compare_next(&mut f, &[o("1 failed")], &[o("2 failed")], &m, &m);
        assert_eq!(f.get("next_obs_eq"), Some(false));
        assert_eq!(f.get("next_files_eq"), Some(true));
    }

    pub fn toy_script() -> Value {
        let blob = |s: &str| (format!("h{}", s.len()), b64_encode(s.as_bytes()));
        let (h1, b1) = blob("x = 1\n");
        let (h2, b2) = blob("x = 22\n");
        json!({
            "format": SCRIPT_FORMAT, "trace": "toy", "task": "toy", "workdir": "/work/toy", "image": "tierA",
            "points": [1, 2],
            "verification": {"reproduced": true},
            "blobs": {h1.clone(): b1, h2.clone(): b2},
            "setup": [
                {"op": "exec", "argv": ["sh", "-c", "mkdir -p /work/toy && cd /work/toy && git init -q && git config user.email t@t && git config user.name t && echo 'print(1)' > m.py && git add -A && git commit -qm s && git tag task-start"], "cwd": null, "env": {}, "timeout_ms": 60000, "code": 0, "timed_out": false}
            ],
            "steps_ops": [
                [{"op": "write", "path": "/work/toy/a.py", "mode": 420, "blob": h1},
                 {"op": "exec", "argv": ["sh", "-c", "cd /work/toy && python3 a.py && echo ran in 0.01s"], "cwd": null, "env": {}, "timeout_ms": 60000, "code": 0, "timed_out": false}],
                [{"op": "write", "path": "/work/toy/a.py", "mode": 420, "blob": h2},
                 {"op": "read", "path": "/work/toy/a.py", "ok": true, "len": 7},
                 {"op": "exec", "argv": ["sh", "-c", "echo t > /tmp/toy.txt"], "cwd": null, "env": {}, "timeout_ms": 60000, "code": 0, "timed_out": false}]
            ],
            "probe": [{"op": "exec", "argv": ["sh", "-c", "cd /work/toy && git status --porcelain"], "cwd": null, "env": {}, "timeout_ms": 60000, "code": 0, "timed_out": false}]
        })
    }

    #[test]
    fn script_parses_with_blobs_and_points() {
        let s = parse_script(&toy_script()).unwrap();
        assert_eq!((s.steps.len(), s.points.clone(), s.setup.len(), s.probe.len()), (2, vec![1, 2], 1, 1));
        match &s.steps[1][0] {
            Op::Write { data, .. } => assert_eq!(data.as_slice(), b"x = 22\n"),
            o => panic!("{o:?}"),
        }
        assert!(matches!(s.next_ops(1)[0], Op::Write { .. }) && matches!(s.next_ops(2)[0], Op::Exec { .. }));
        let mut v = toy_script();
        v["points"] = json!([3]);
        assert!(parse_script(&v).is_err());
    }

    /// All five mechanisms on microVMs with a toy action script, plus the
    /// planted faults (ADR-019 tests before any measurement).
    /// `sg kvm -c "FORKVM_KVM_TESTS=1 cargo test -p forkvm-bench rq3a -- --nocapture"`
    #[test]
    fn kvm_toy_script_all_mechanisms_and_planted_faults() {
        if std::env::var("FORKVM_KVM_TESTS").as_deref() != Ok("1") {
            eprintln!("SKIP: set FORKVM_KVM_TESTS=1 to run KVM tests");
            return;
        }
        let data = PathBuf::from(
            std::env::var("FORKVM_DATA")
                .unwrap_or_else(|_| format!("{}/forkvm-data", std::env::var("HOME").unwrap_or_default())),
        )
        .join("bench-test-rq3a");
        let args: Vec<String> = ["--host-label", "test", "--image", "tierA", "--data"]
            .iter()
            .map(|s| s.to_string())
            .chain([data.display().to_string()])
            .collect();
        let opts = Opts::parse(&args).unwrap();
        let mut ctx = bench_ctx(&opts).unwrap();
        let script = parse_script(&toy_script()).unwrap();
        let config = VmConfig::new(VCPUS, MEM_MIB);
        let (base, pnodes, bad) = build_nodes(&ctx, &script, &config, &[1, 2]).unwrap();
        assert_eq!(bad, 0, "parent replay agrees with the recorded codes");
        let inp = Inputs { script: &script, base: &base, config: &config };
        for (t, pnode) in &pnodes {
            for m in MECHANISMS {
                let r = one_rep(&mut ctx, m, &inp, pnode, *t, false).unwrap_or_else(|e| panic!("{m} t={t}: {e}"));
                assert_eq!(r.children.len(), FANOUT);
                for (i, c) in r.children.iter().enumerate() {
                    let f = &c.fid;
                    let g = |k: &str| f.get(k).unwrap();
                    eprintln!("{m} t={t} child {i}: {:?} {:?}", f.checks, f.details);
                    assert!(
                        g("work_eq") && g("status_eq") && g("next_obs_eq") && g("next_files_eq"),
                        "{m} t={t}: {:?}",
                        f.details
                    );
                    match *m {
                        "b" | "c" => assert!(
                            g("sentinel_alive")
                                && g("sentinel_pid_eq")
                                && g("sentinel_counter_eq")
                                && g("sentinel_buf_eq")
                                && g("tmp_eq")
                                && g("procs_eq"),
                            "{m}: {:?}",
                            f.details
                        ),
                        "a3" => assert!(!g("sentinel_alive") && g("tmp_eq"), "{m}: {:?}", f.details),
                        _ => assert!(
                            g("sentinel_alive") && g("sentinel_counter_eq") && !g("sentinel_buf_eq"),
                            "{m}: {:?}",
                            f.details
                        ),
                    }
                }
                assert!(r.total > Duration::ZERO);
                if *m == "c" || *m == "b" {
                    assert!(r.bytes > 0 && r.stall > Duration::ZERO);
                }
                for c in &r.children {
                    assert!(c.pss_after_kib > 0 && c.rss_after_kib > 0, "{m}: PSS after the next step not read");
                }
                if *m == "b" {
                    // amendment 2: one shared Full snapshot, not a memory copy per child
                    let one = u64::from(pnode.config.mem_mib) << 20;
                    assert!(r.bytes <= one + one / 4, "b wrote {} bytes, more than one memory image", r.bytes);
                }
            }
            for m in MECHANISMS {
                let r = one_rep(&mut ctx, m, &inp, pnode, *t, true).unwrap();
                assert_eq!(r.children[0].fid.get("work_eq"), Some(false), "{m}: planted change not detected");
                assert_eq!(r.children[1].fid.get("sentinel_alive"), Some(false), "{m}: killed sentinel not detected");
                assert_eq!(r.children[2].fid.get("work_eq"), Some(true), "{m}: untouched child");
            }
        }
        for (_, n) in pnodes {
            n.drop_node(&ctx).unwrap();
        }
        base.drop_node(&ctx).unwrap();
    }
}
