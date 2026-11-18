//! `forkvm-orch --data ~/forkvm-data --listen 127.0.0.1:7878`

use forkvm_orch::{router, Orch, OrchConfig};
use forkvm_vmm::Ctx;
use std::io;
use std::path::PathBuf;

const USAGE: &str = "usage: forkvm-orch [--data DIR] [--listen ADDR:PORT] [--max-live-envs N] [--vcpus N] [--mem-mib N]
                   [--flatten-fanout N] [--flatten-depth N] [--sync-interval-s N] [--firecracker PATH]
       forkvm-orch discard-quarantined [--data DIR]
defaults: --data $FORKVM_DATA or ~/forkvm-data, --listen 127.0.0.1:7878, --max-live-envs 16, --vcpus 2, --mem-mib 512,
          --flatten-fanout 8, --flatten-depth 16, --sync-interval-s 30 (0 = no background sync)

discard-quarantined deletes every node the startup recovery would quarantine
(ARCHITECTURE §3.5, ADR-010). It refuses to run while an orchestrator owns
the data dir. There is no way to accept a quarantined node.";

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
    let mut args = std::env::args().skip(1).peekable();
    let discard = args.peek().map(String::as_str) == Some("discard-quarantined");
    if discard {
        args.next();
    }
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
            "--sync-interval-s" => cfg.sync_interval_s = parse(&flag, &value)?,
            _ => return Err(bad(format!("unknown flag {flag}"))),
        }
    }

    // Startup guard (data dir mounted, reflink works, images present).
    forkvm_vmm::util::check_data_dir(
        &ctx.data,
        if discard { forkvm_vmm::util::ImageCheck::None } else { forkvm_vmm::util::ImageCheck::Any },
    )?;
    if discard {
        let gone = forkvm_orch::state::discard_quarantined(&ctx)?;
        for q in &gone {
            println!("discarded node {}: {}", q.id, q.reason);
        }
        println!("{} quarantined node(s) discarded from {}", gone.len(), ctx.data.display());
        return Ok(());
    }

    let interval = cfg.sync_interval_s;
    let orch = Orch::start(ctx, cfg)?;
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::bind(&listen).await?;
        eprintln!("forkvm-orch: listening on http://{}", listener.local_addr()?);
        if interval > 0 {
            // ADR-010: bound what a host crash or `wsl --shutdown` can
            // quarantine to the last `interval` seconds of work.
            let o = orch.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(interval));
                tick.tick().await; // the first tick fires at once
                loop {
                    tick.tick().await;
                    o.sync_nodes().await;
                }
            });
        }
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
