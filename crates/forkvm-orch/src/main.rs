//! `forkvm-orch --data ~/forkvm-data --listen 127.0.0.1:7878`

use forkvm_orch::{router, Orch, OrchConfig};
use forkvm_vmm::Ctx;
use std::io;
use std::path::PathBuf;

const USAGE: &str = "usage: forkvm-orch [--data DIR] [--listen ADDR:PORT] [--max-live-envs N] [--vcpus N] [--mem-mib N]
                   [--flatten-fanout N] [--flatten-depth N] [--firecracker PATH]
defaults: --data $FORKVM_DATA or ~/forkvm-data, --listen 127.0.0.1:7878, --max-live-envs 16, --vcpus 2, --mem-mib 512,
          --flatten-fanout 8, --flatten-depth 16";

fn bad(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("{msg}\n{USAGE}"))
}

fn parse<T: std::str::FromStr>(flag: &str, value: &str) -> io::Result<T> {
    value.parse().map_err(|_| bad(format!("bad value {value:?} for {flag}")))
}

fn main() -> io::Result<()> {
    let mut ctx = Ctx::from_env()?;
    let mut cfg = OrchConfig::default();
    let mut listen = "127.0.0.1:7878".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        if flag == "--help" || flag == "-h" {
            println!("{USAGE}");
            return Ok(());
        }
        let value = args.next().ok_or_else(|| bad(format!("{flag} needs a value")))?;
        match flag.as_str() {
            "--data" => ctx.data = PathBuf::from(value),
            "--listen" => listen = value,
            "--firecracker" => ctx.firecracker = PathBuf::from(value),
            "--max-live-envs" => cfg.max_live_envs = parse(&flag, &value)?,
            "--vcpus" => cfg.vm.vcpus = parse(&flag, &value)?,
            "--mem-mib" => cfg.vm.mem_mib = parse(&flag, &value)?,
            "--flatten-fanout" => cfg.flatten.fanout = parse(&flag, &value)?,
            "--flatten-depth" => cfg.flatten.depth = parse(&flag, &value)?,
            _ => return Err(bad(format!("unknown flag {flag}"))),
        }
    }

    let orch = Orch::start(ctx, cfg)?;
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::bind(&listen).await?;
        eprintln!("forkvm-orch: listening on http://{}", listener.local_addr()?);
        let app = router(orch.clone());
        axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()).await?;
        eprintln!("forkvm-orch: shutting down, destroying live envs");
        orch.shutdown().await;
        Ok(())
    })
}

async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let mut term = match signal(SignalKind::terminate()) {
        Ok(s) => s,
        Err(_) => return std::future::pending().await,
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}
