//! `rdm`: the host process (engine, catalog, scheduler and GUI).
//!
//! `rdm [--headless] [--state-dir DIR]`. The IPC server, tray and single-instance
//! forwarding come later.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use rdm_host::{Host, HostConfig, LocalClient};

struct Args {
    headless: bool,
    state_dir: Option<PathBuf>,
}

fn args() -> anyhow::Result<Args> {
    let mut a = Args {
        headless: false,
        state_dir: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        match x.as_str() {
            "--headless" => a.headless = true,
            "--state-dir" => {
                a.state_dir = Some(it.next().context("--state-dir needs a path")?.into())
            }
            "-h" | "--help" => {
                println!("usage: rdm [--headless] [--state-dir DIR]");
                std::process::exit(0);
            }
            other => anyhow::bail!("unknown argument {other:?} (try --help)"),
        }
    }
    Ok(a)
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,wgpu=warn,naga=warn,eframe=warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let a = args()?;
    let state_dir = a.state_dir.unwrap_or_else(rdm_platform::paths::data_dir);
    std::fs::create_dir_all(&state_dir)
        .with_context(|| format!("creating {}", state_dir.display()))?;
    let db = state_dir.join("catalog.db");
    let catalog = Arc::new(
        rdm_catalog::Catalog::open(&db).with_context(|| format!("opening {}", db.display()))?,
    );

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("rdm-host")
        .build()?;
    let host = {
        let _g = rt.enter();
        Host::start(
            catalog,
            HostConfig {
                default_dir: rdm_platform::paths::download_dir(),
                policy: rdm_core::download::Policy::default(),
            },
        )
    };

    if a.headless {
        rt.block_on(async {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = host.quit_requested() => {}
            }
            host.shutdown().await;
        });
        return Ok(());
    }

    let client = LocalClient::connect(host.clone(), rt.handle());
    let r = rdm_gui::run(Box::new(client));
    rt.block_on(host.shutdown());
    r.map_err(|e| anyhow::anyhow!("{e}"))
}
