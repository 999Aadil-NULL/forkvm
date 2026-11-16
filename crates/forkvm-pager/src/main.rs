//! `forkvm-pagerd` — command-line access to the pager library, for manual M4
//! experiments before the orchestrator exists.
//!
//! ```text
//! forkvm-pagerd ingest-full  <layers_dir> <mem_file>
//! forkvm-pagerd ingest-diff  <layers_dir> <mem_file> <parent_hex_id>
//! forkvm-pagerd info         <layers_dir> <top_hex_id>
//! forkvm-pagerd materialize  <layers_dir> <top_hex_id> <out_file>
//! forkvm-pagerd serve        <layers_dir> <top_hex_id> <uffd_socket_path> [walk|table]
//! ```
//!
//! `ingest-*` **moves** `<mem_file>` to `<layers_dir>/<id>.mem` (same
//! filesystem required) and prints the new layer id. `serve` handles one
//! Firecracker process and exits when it does.

use forkvm_pager::fc::serve_firecracker;
use forkvm_pager::layer::{id_from_hex, id_hex, new_id, Layer};
use forkvm_pager::{Chain, Resolver, SessionConfig};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::time::Duration;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

fn paths(dir: &Path, hex: &str) -> (PathBuf, PathBuf) {
    (dir.join(format!("{hex}.fvl")), dir.join(format!("{hex}.mem")))
}

fn parse_id(s: &str) -> Res<[u8; 16]> {
    id_from_hex(s).ok_or_else(|| format!("'{s}' is not a 32-digit hex layer id").into())
}

fn run(args: &[String]) -> Res<()> {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["ingest-full", dir, mem] => {
            let id = new_id()?;
            let (idx, dst) = paths(Path::new(dir), &id_hex(&id));
            std::fs::rename(mem, &dst)?;
            let l = Layer::ingest_full(&dst, &idx, id)?;
            println!("{} pages={} full", id_hex(&id), l.mem_pages());
        }
        ["ingest-diff", dir, mem, parent] => {
            let dir = Path::new(dir);
            let parent = parse_id(parent)?;
            let base = Chain::open(dir, parent)?;
            let id = new_id()?;
            let (idx, dst) = paths(dir, &id_hex(&id));
            std::fs::rename(mem, &dst)?;
            let l = Layer::ingest_sparse(&dst, &idx, id, parent, base.mem_pages())?;
            println!("{} pages={} present={}", id_hex(&id), l.mem_pages(), l.present_pages());
        }
        ["info", dir, top] => {
            let chain = Chain::open(Path::new(dir), parse_id(top)?)?;
            println!("depth={} mem_pages={}", chain.depth(), chain.mem_pages());
            for (i, l) in chain.layers().iter().enumerate() {
                println!("  [{i}] {} present={}", id_hex(&l.id()), l.present_pages());
            }
        }
        ["materialize", dir, top, out] => {
            Chain::open(Path::new(dir), parse_id(top)?)?.materialize(Path::new(out))?;
        }
        ["serve", dir, top, sock, rest @ ..] => {
            let resolver = match rest {
                [] | ["table"] => Resolver::Table,
                ["walk"] => Resolver::Walk,
                _ => return Err("resolver must be 'walk' or 'table'".into()),
            };
            let chain = Chain::open(Path::new(dir), parse_id(top)?)?;
            let _ = std::fs::remove_file(sock);
            let listener = UnixListener::bind(sock)?;
            eprintln!("listening on {sock}; start the snapshot load now");
            let cfg = SessionConfig { resolver, record_trace: true, ..Default::default() };
            let session = serve_firecracker(&listener, Duration::from_secs(60), chain, None, cfg)?;
            while !session.is_finished() {
                std::thread::sleep(Duration::from_millis(200));
            }
            eprintln!("stats: {:?}", session.stats());
            session.stop()?;
        }
        _ => {
            eprintln!("usage: see the doc comment at the top of crates/forkvm-pager/src/main.rs");
            std::process::exit(2);
        }
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
