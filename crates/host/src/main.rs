//! `rdm`: the host process (engine, catalog, scheduler and GUI).
// Release builds on Windows are GUI apps: no console window behind the main window.
// Logs then go to `%LOCALAPPDATA%\rdm\rdm.log` (see `log_target`).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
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

/// Where logs go: stderr, or `rdm.log` in the state folder when there is no
/// console (Windows release builds) or `RDM_LOG_FILE=1` is set. The file is
/// rewritten on each start.
fn log_target(state_dir: &std::path::Path) -> Option<std::fs::File> {
    let want = cfg!(all(windows, not(debug_assertions)))
        || std::env::var_os("RDM_LOG_FILE").is_some_and(|v| v == "1");
    if !want {
        return None;
    }
    std::fs::File::create(state_dir.join("rdm.log")).ok()
}

fn main() -> anyhow::Result<()> {
    let a = args()?;
    let state_dir = a.state_dir.unwrap_or_else(rdm_platform::paths::data_dir);
    std::fs::create_dir_all(&state_dir)
        .with_context(|| format!("creating {}", state_dir.display()))?;
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "info,wgpu=warn,naga=warn,eframe=warn".into());
    match log_target(&state_dir) {
        Some(f) => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(f))
            .init(),
        None => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .init(),
    }
    let db = state_dir.join("catalog.db");
    let catalog = Arc::new(
        rdm_catalog::Catalog::open(&db).with_context(|| format!("opening {}", db.display()))?,
    );

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("rdm-host")
        .build()?;
    let awake = Arc::new(Awake::default());
    let host = {
        let _g = rt.enter();
        let aw = awake.clone();
        Host::start(
            catalog,
            HostConfig {
                // A headless host has nobody to cancel a countdown: no power actions.
                power: (!a.headless)
                    .then(|| -> rdm_host::PowerFn { Arc::new(move |w| aw.around(|| power(w))) }),
                ..HostConfig::new(
                    rdm_platform::paths::download_dir(),
                    rdm_core::download::Policy::default(),
                )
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

    rt.spawn(keep_awake(host.clone(), awake));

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

/// Settings key: hold off automatic sleep while downloading (on by default).
const KEEP_AWAKE_KEY: &str = "downloads.keep_awake";

/// The sleep hold, taken while downloads run.
#[derive(Default)]
struct Awake {
    hold: std::sync::Mutex<Option<rdm_platform::power::AwakeHold>>,
    want: std::sync::atomic::AtomicBool,
}

impl Awake {
    fn set(&self, want: bool) {
        self.want.store(want, std::sync::atomic::Ordering::SeqCst);
        if let Ok(mut h) = self.hold.lock() {
            match (want, h.is_some()) {
                (true, false) => *h = Some(rdm_platform::power::AwakeHold::acquire("Downloading")),
                (false, true) => *h = None,
                _ => {}
            }
        }
    }

    /// Run a power action without our own hold in the way, then restore it.
    fn around<R>(&self, f: impl FnOnce() -> R) -> R {
        if let Ok(mut h) = self.hold.lock() {
            *h = None;
        }
        let r = f();
        self.set(self.want.load(std::sync::atomic::Ordering::SeqCst));
        r
    }
}

/// Hold the sleep inhibitor while anything downloads.
async fn keep_awake(host: Arc<Host>, awake: Arc<Awake>) {
    let mut act = host.activity();
    loop {
        let busy = *act.borrow_and_update();
        let on = host
            .catalog()
            .setting::<bool>(KEEP_AWAKE_KEY)
            .ok()
            .flatten()
            .unwrap_or(true);
        let aw = awake.clone();
        let _ = tokio::task::spawn_blocking(move || aw.set(busy && on)).await;
        if act.changed().await.is_err() {
            return;
        }
    }
}

/// Carry out a power action with the OS tools.
fn power(a: rdm_ipc::api::WhenDone) -> std::io::Result<()> {
    use rdm_ipc::api::WhenDone;
    use rdm_platform::power::{PowerAction, run};
    match a {
        WhenDone::Exit => Ok(()),
        WhenDone::Sleep => run(PowerAction::Sleep),
        WhenDone::Hibernate => run(PowerAction::Hibernate),
        WhenDone::Shutdown => run(PowerAction::Shutdown { force: false }),
        WhenDone::ForceShutdown => run(PowerAction::Shutdown { force: true }),
    }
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
