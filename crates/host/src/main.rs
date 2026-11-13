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
    /// Start this queue on launch (`-s`, `/s`).
    start_queue: Option<String>,
    /// Debug: draw title bars inside the windows (`windows`, `gnome`, `macos`).
    titlebar: Option<rdm_gui::TitleStyle>,
}

fn args() -> anyhow::Result<Args> {
    let mut a = Args {
        headless: false,
        state_dir: None,
        start_queue: None,
        titlebar: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        match x.as_str() {
            "--headless" => a.headless = true,
            "--state-dir" => {
                a.state_dir = Some(it.next().context("--state-dir needs a path")?.into())
            }
            "-s" | "/s" | "--start-queue" => a.start_queue = Some("main".into()),
            x if x.starts_with("--start-queue=") => {
                a.start_queue = Some(x["--start-queue=".len()..].to_string())
            }
            x if x.starts_with("--titlebar") => {
                let style = x.strip_prefix("--titlebar=").unwrap_or("windows");
                a.titlebar = Some(
                    rdm_gui::TitleStyle::from_key(style)
                        .context("--titlebar takes windows, gnome or macos")?,
                );
            }
            "-h" | "--help" => {
                println!(
                    "usage: rdm [--headless] [--state-dir DIR] [-s | --start-queue[=NAME]] \
                     [--titlebar[=windows|gnome|macos]]"
                );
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

    if let Some(name) = &a.start_queue {
        let q = host
            .catalog()
            .queue_by_name(name)?
            .with_context(|| format!("no queue named {name:?}"))?;
        rt.block_on(host.handle(rdm_ipc::api::Request::StartQueue { id: q.id }))
            .map_err(|e| anyhow::anyhow!("{e}"))?;
    }

    if a.headless {
        rt.block_on(async {
            quit_signal(&host).await;
            host.shutdown().await;
        });
        return Ok(());
    }

    // Ctrl-C / SIGTERM / a client's Quit: pause everything (commits the journal),
    // which also tells the GUI to close.
    let h2 = host.clone();
    rt.spawn(async move {
        quit_signal(&h2).await;
        h2.shutdown().await;
    });
    let client = LocalClient::connect(host.clone(), rt.handle());
    let r = rdm_gui::run(
        Box::new(client),
        rdm_gui::GuiOptions {
            fake_titlebar: a.titlebar,
        },
    );
    rt.block_on(host.shutdown());
    r.map_err(|e| anyhow::anyhow!("{e}"))
}

/// Ctrl-C, SIGTERM (logout, `kill`), or a client's `host.quit`.
async fn quit_signal(host: &Host) {
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term => {}
        _ = host.quit_requested() => {}
    }
}
