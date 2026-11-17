//! Diagnosis for a zero page seen in M6 task 3's test (HANDOFF Z5): a guest
//! process stamps every page of a 16 MiB buffer in a loop; periodically it is
//! SIGSTOPped and its buffer is read through /proc/<pid>/mem. Any page whose
//! stamp is not the current or previous iteration is reported, with the
//! pager session's counters.
//!
//! ```bash
//! sg kvm -c "cargo run --release -p forkvm-vmm --example probe_m6_zero -- <mode> <rounds>"
//! ```
//! mode: `file-plain`, `uffd-plain` (no checkpoint), `uffd-resume-first`,
//! `uffd-ingest-in-pause`, `file-resume-first` (one checkpoint per round).

use forkvm_vmm::{CheckpointOrder, Ctx, Env, MemBackend, VmConfig};
use std::time::Duration;

const WRITER: &str = r#"import ctypes, os, struct
size = 16 << 20
buf = bytearray(size)
addr = ctypes.addressof((ctypes.c_char * size).from_buffer(buf))
with open("/dev/shm/addr.tmp", "w") as f:
    f.write(f"{addr} {size}")
os.replace("/dev/shm/addr.tmp", "/dev/shm/addr")
n = 0
errs = []
while True:
    # Verify the previous iteration's stamps before overwriting them.
    if n > 0:
        for off in range(0, size, 4096):
            v = struct.unpack_from("<Q", buf, off)[0]
            if v != n:
                errs.append((n, off // 4096, v))
        if errs:
            with open("/dev/shm/selfcheck", "w") as f:
                f.write(f"{len(errs)} wrong (iteration, page, value): {errs[-6:]}")
    n += 1
    for off in range(0, size, 4096):
        struct.pack_into("<Q", buf, off, n)
    with open("/dev/shm/ctr.tmp", "w") as f:
        f.write(str(n))
    os.replace("/dev/shm/ctr.tmp", "/dev/shm/ctr")
"#;

const CHECK: &str = r#"import sys
pid = int(sys.argv[1])
addr, size = map(int, open("/dev/shm/addr").read().split())
with open(f"/proc/{pid}/mem", "rb", buffering=0) as f:
    f.seek(addr)
    chunks = []
    got = 0
    while got < size:
        b = f.read(size - got)
        if not b:
            break
        chunks.append(b)
        got += len(b)
buf = b"".join(chunks)
with open(f"/proc/{pid}/mem", "rb", buffering=0) as f:
    f.seek(addr)
    buf2 = f.read(size)
st = [int.from_bytes(buf[i:i + 8], "little") for i in range(0, len(buf), 4096)]
st2 = [int.from_bytes(buf2[i:i + 8], "little") for i in range(0, len(buf2), 4096)]
hi = max(st)
bad = [(i, s, st2[i]) for i, s in enumerate(st) if s < hi - 1]
bad2 = sum(1 for s in st2 if s < hi - 1)
boundary = next((i for i, s in enumerate(st) if s != hi and i > 0 and st[i - 1] == hi), None)
own = open("/dev/shm/selfcheck").read().strip() if __import__("os").path.exists("/dev/shm/selfcheck") else "-"
maps = [l for l in open(f"/proc/{pid}/maps") if True]
region = [l.strip() for l in maps if int(l.split("-")[0], 16) <= addr < int(l.split("-")[1].split()[0], 16)]
print(f"len={len(buf)} reads={len(chunks)} hi={hi} bad={len(bad)} first_bad(idx,read1,read2)={bad[:8]} bad_in_read2={bad2} boundary={boundary} writer_selfcheck={own}")
"#;

fn sh(env: &Env, cmd: &str) -> String {
    let r = env.exec(&["sh", "-c", cmd], 60_000).expect("exec");
    assert_eq!(r.code, Some(0), "{cmd}: {}", String::from_utf8_lossy(&r.stderr));
    String::from_utf8_lossy(&r.stdout).trim().to_string()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).cloned().unwrap_or_else(|| "uffd-resume-first".into());
    let rounds: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(10);
    let mut ctx = Ctx::from_env().unwrap();
    ctx.checkpoint_order =
        if mode.ends_with("ingest-in-pause") { CheckpointOrder::IngestInPause } else { CheckpointOrder::ResumeFirst };
    let backend = if mode.starts_with("uffd") { MemBackend::Uffd } else { MemBackend::File };
    let checkpoints = !mode.ends_with("plain");

    let mut cold = Env::create(&ctx, "base", &VmConfig::new(2, 512)).unwrap();
    let base = cold.checkpoint(&ctx).unwrap();
    let mut env = if mode.starts_with("cold") {
        cold
    } else {
        cold.destroy(&ctx).unwrap();
        base.spawn(&ctx, backend).unwrap()
    };
    env.write_file("/root/w.py", 0o644, WRITER.as_bytes()).unwrap();
    env.write_file("/root/c.py", 0o644, CHECK.as_bytes()).unwrap();
    let pid = sh(&env, "nohup python3 /root/w.py >/dev/null 2>&1 & echo $!");
    std::thread::sleep(Duration::from_secs(1));
    let thp = sh(&env, "cat /sys/kernel/mm/transparent_hugepage/enabled; grep -E 'AnonHugePages|MemFree' /proc/meminfo | tr -s ' ' | tr '\\n' ' '");
    println!("mode={mode} backend={backend:?} checkpoints={checkpoints} writer pid {pid}; guest THP: {thp}");
    let mut nodes = vec![];
    let mut total_bad = 0;
    for round in 0..rounds {
        std::thread::sleep(Duration::from_millis(1500));
        sh(&env, &format!("kill -STOP {pid}; sleep 0.05"));
        let r = sh(&env, &format!("python3 /root/c.py {pid}"));
        let stats = env.session.as_ref().map(|s| format!("{:?}", s.stats())).unwrap_or_default();
        if !r.contains(" bad=0 ") {
            total_bad += 1;
        }
        println!("round {round}: {r} | session {stats}");
        if checkpoints {
            nodes.push(env.checkpoint(&ctx).unwrap());
        }
        sh(&env, &format!("kill -CONT {pid}"));
    }
    println!("rounds with bad pages: {total_bad} of {rounds}");
    env.destroy(&ctx).unwrap();
    for n in nodes.into_iter().rev() {
        n.drop_node(&ctx).unwrap();
    }
    base.drop_node(&ctx).unwrap();
}
