//! `libre-download-manager`: the host process (engine, catalog, scheduler and GUI).
//!
//! `libre-download-manager [--headless | --minimized] [--state-dir DIR] [-s]`. One host per state
//! folder: a second launch shows the running one's window. Closing the window keeps
//! the host in the tray where there is one. `ldm-cli` starts
//! `libre-download-manager --headless --exit-when-idle` when no LDM runs.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]
// Release builds on Windows are GUI apps: no console window behind the main window.
// Logs then go to `%LOCALAPPDATA%\ldm\ldm.log` (see `log_target`).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use ldm_host::background::{self, Awake};
use ldm_host::desktop::{self, UiMsg};
use ldm_host::updates::{AfterUpdate, Installer, UpdateSource};
use ldm_host::{Host, HostConfig, LocalClient, instance};
use ldm_ipc::api::{AppReq, QueueReq, Reply, Request};

struct Args {
    headless: bool,
    /// Quit when nothing runs and no client is connected (a host `ldm-cli`
    /// started). Implies `headless`.
    exit_when_idle: bool,
    /// Start in the tray without a window (autostart).
    minimized: bool,
    state_dir: Option<PathBuf>,
    /// Start this queue on launch (`-s`, `/s`).
    start_queue: Option<String>,
    /// Debug: draw title bars inside the windows (`windows`, `gnome`, `macos`).
    titlebar: Option<ldm_gui::TitleStyle>,
    /// A step for the installer instead of starting LDM.
    installer: Option<InstallerStep>,
    /// An address given on the command line (`libre-download-manager <url>`, the desktop file's %U):
    /// opens Add URL with it.
    url: Option<String>,
}

#[derive(Clone, Copy)]
enum InstallerStep {
    /// Close a running LDM (before its files are replaced).
    Quit,
    /// Close it, and take back what LDM set up outside its folders: starting
    /// at sign-in and the browser registrations. Downloads and data stay.
    Uninstall,
}

fn args() -> anyhow::Result<Args> {
    let mut a = Args {
        headless: false,
        exit_when_idle: false,
        minimized: false,
        state_dir: None,
        start_queue: None,
        titlebar: None,
        installer: None,
        url: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        match x.as_str() {
            "--headless" => a.headless = true,
            "--exit-when-idle" => {
                a.headless = true;
                a.exit_when_idle = true;
            }
            "--minimized" => a.minimized = true,
            "--quit" => a.installer = Some(InstallerStep::Quit),
            "--uninstall" => a.installer = Some(InstallerStep::Uninstall),
            "--state-dir" => {
                a.state_dir = Some(it.next().context("--state-dir needs a path")?.into());
            }
            "-s" | "/s" | "--start-queue" => a.start_queue = Some(ldm_model::MAIN_QUEUE.into()),
            x if x.starts_with("--start-queue=") => {
                a.start_queue = Some(x["--start-queue=".len()..].to_string());
            }
            x if x.starts_with("--titlebar") => {
                let style = x.strip_prefix("--titlebar=").unwrap_or("windows");
                a.titlebar = Some(
                    ldm_gui::TitleStyle::from_key(style)
                        .context("--titlebar takes windows, gnome or macos")?,
                );
            }
            "-h" | "--help" => {
                println!(
                    "usage: libre-download-manager [--headless [--exit-when-idle] | --minimized] [--state-dir DIR] [-s | --start-queue[=NAME]] \
                     [--titlebar[=windows|gnome|macos]] [ADDRESS]\n       \
                     libre-download-manager --quit | --uninstall [--state-dir DIR]   (for the installer)"
                );
                std::process::exit(0);
            }
            x if !x.starts_with('-') && url::Url::parse(x).is_ok() => a.url = Some(x.to_string()),
            other => anyhow::bail!("unknown argument {other:?} (try --help)"),
        }
    }
    Ok(a)
}

/// Where logs go: stderr in a terminal, else `ldm.log` in the state folder (started
/// from the app menu, the tray at login, or a Windows release build), or when
/// `LDM_LOG_FILE=1` is set. The file is rewritten on each start.
fn log_target(state_dir: &Path) -> Option<std::fs::File> {
    use std::io::IsTerminal;
    let want = cfg!(all(windows, not(debug_assertions)))
        || !std::io::stderr().is_terminal()
        || std::env::var_os("LDM_LOG_FILE").is_some_and(|v| v == "1");
    if !want {
        return None;
    }
    std::fs::File::create(state_dir.join("ldm.log")).ok()
}

fn main() -> anyhow::Result<()> {
    let a = args()?;
    let state_dir = a
        .state_dir
        .clone()
        .unwrap_or_else(ldm_platform::paths::data_dir);
    if let Some(step) = a.installer {
        return installer_step(step, &state_dir);
    }
    std::fs::create_dir_all(&state_dir)
        .with_context(|| format!("creating {}", state_dir.display()))?;
    match run(&a, &state_dir)? {
        Some(program) => start_new_version(&program, &[]),
        None => Ok(()),
    }
}

/// Run LDM until it quits. When it does, nothing of it is left in this process.
/// Returns the program to start then: the new version, after an update.
fn run(a: &Args, state_dir: &Path) -> anyhow::Result<Option<PathBuf>> {
    // One host per state folder: a second launch hands over to the running one.
    let _lock = match instance::claim(state_dir)
        .with_context(|| format!("locking {}", state_dir.display()))?
    {
        instance::Claim::Host(lock) => lock,
        instance::Claim::Taken => return forward(a, state_dir).map(|()| None),
    };
    let log_file = init_logging(state_dir);
    let db = state_dir.join("catalog.db");
    let catalog = Arc::new(
        ldm_catalog::Catalog::open(&db).with_context(|| format!("opening {}", db.display()))?,
    );
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("ldm-host")
        .build()?;
    let awake = Arc::new(Awake::default());
    let cfg = host_config(a, state_dir, log_file, &awake);
    let host = rt
        .block_on(Host::start(catalog, cfg))
        .context("starting the catalog thread")?;
    if let Some(name) = &a.start_queue {
        rt.block_on(start_queue_named(&host, name))?;
    }
    let clients = instance::Clients::default();
    background::spawn(rt.handle(), &host, state_dir, awake, &clients);
    if a.exit_when_idle {
        rt.spawn(instance::quit_when_idle(
            host.clone(),
            clients.clone(),
            std::time::Duration::from_secs(IDLE_GRACE_SECS),
        ));
    }

    if a.headless {
        rt.block_on(quit_when_asked(&host, &clients));
        return Ok(None);
    }
    let (h2, c2) = (host.clone(), clients.clone());
    rt.spawn(async move {
        quit_when_asked(&h2, &c2).await;
        #[cfg(target_os = "linux")]
        end_without_window(&h2).await;
    });
    let result = run_desktop(a, &rt, &host);
    clients.close();
    rt.block_on(host.shutdown());
    result.map(|()| host.start_next())
}

/// Wait for Ctrl-C, SIGTERM or a client's Quit. Then take no new clients (they
/// start or find the next host instead) and pause everything (commits the
/// journal), which also tells the window to close.
async fn quit_when_asked(host: &Host, clients: &instance::Clients) {
    quit_signal(host).await;
    clients.close();
    host.shutdown().await;
}

/// How long the window has to close before LDM ends without it.
#[cfg(target_os = "linux")]
const WINDOW_CLOSE_SECS: u64 = 3;

/// End LDM, or become the new version, while the window is still open.
///
/// On Wayland the desktop doesn't draw a window that nobody can see, for example
/// one on another workspace, and eframe only closes a window while drawing it. By
/// now everything is paused and saved, so there is nothing left to wait for. The
/// new version starts in the tray, not in front of what the user looks at.
#[cfg(target_os = "linux")]
async fn end_without_window(host: &Host) {
    tokio::time::sleep(std::time::Duration::from_secs(WINDOW_CLOSE_SECS)).await;
    if !host.window_open() {
        return;
    }
    tracing::info!("the window can't close now, so LDM ends without it");
    let started = host
        .start_next()
        .map_or(Ok(()), |p| start_new_version(&p, &["--minimized"]));
    if let Err(e) = &started {
        tracing::error!("{e:#}");
    }
    std::process::exit(i32::from(started.is_err()));
}

/// Become the new version. It keeps this process, so whatever started LDM (the
/// session, a terminal) still knows it.
#[cfg(unix)]
fn start_new_version(program: &Path, args: &[&str]) -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt;
    let e = std::process::Command::new(program).args(args).exec();
    Err(e).with_context(|| format!("starting {}", program.display()))
}

/// Start the new version. (The Windows installer does this by itself.)
#[cfg(not(unix))]
fn start_new_version(program: &Path, args: &[&str]) -> anyhow::Result<()> {
    std::process::Command::new(program)
        .args(args)
        .spawn()
        .map(|_| ())
        .with_context(|| format!("starting {}", program.display()))
}

/// How long the installer waits for a running LDM to pause and quit.
const INSTALLER_WAIT_SECS: u64 = 30;

/// `--quit` and `--uninstall`: never start LDM, never create its folder.
/// Uninstalling does every step even when one fails (the installer goes on
/// anyway, so a step skipped here would stay undone), then reports the first
/// failure.
fn installer_step(step: InstallerStep, state_dir: &Path) -> anyhow::Result<()> {
    let mut result = Ok(());
    if state_dir.is_dir() {
        let wait = std::time::Duration::from_secs(INSTALLER_WAIT_SECS);
        result = instance::stop_running(state_dir, wait)
            .map(|_| ())
            .context("closing the running LDM");
    }
    if let InstallerStep::Uninstall = step {
        let off = std::env::current_exe()
            .context("finding LDM")
            .and_then(|exe| {
                ldm_platform::autostart::set(false, &exe).context("turning off starting at sign-in")
            });
        ldm_host::browsers::unregister_all(&state_dir.join("browser"));
        result = result.and(off);
    }
    result
}

/// Logs to stderr or to `ldm.log` (see [`log_target`]); returns the log file.
fn init_logging(state_dir: &Path) -> Option<PathBuf> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "info,wgpu=warn,naga=warn,eframe=warn".into());
    let log = log_target(state_dir);
    let log_file = log.is_some().then(|| state_dir.join("ldm.log"));
    match log {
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
    log_file
}

fn host_config(
    a: &Args,
    state_dir: &Path,
    log_file: Option<PathBuf>,
    awake: &Arc<Awake>,
) -> HostConfig {
    let aw = awake.clone();
    HostConfig {
        // A headless host has nobody to cancel a countdown: no power actions.
        power: (!a.headless).then(|| -> ldm_host::PowerFn { Arc::new(move |w| aw.power(w)) }),
        interactive: !a.headless,
        browser: ldm_host::browsers::BrowserPaths::find(state_dir.join("browser")),
        // "When this batch finishes".
        group: (!a.headless).then(|| -> ldm_host::GroupFn { Arc::new(group_action) }),
        state_dir: Some(state_dir.to_path_buf()),
        log_file,
        updates: update_source(a),
        installer: installer(a, state_dir),
        ..HostConfig::new(
            ldm_platform::paths::download_dir(),
            ldm_core::download::Policy::default(),
        )
    }
}

/// The public half of the release signing key (see docs/RELEASING.md).
const UPDATE_KEY: &str = include_str!("../../../packaging/update-key.pub");
/// The newest release's update information.
const UPDATE_URL: &str =
    "https://github.com/TheRealKaamy/libre-download-manager/releases/latest/download/update.json";

/// Where to look for updates. Only with a window (not headless, not started
/// by ldm-cli), only once a release key is built in, and never in a build
/// made with `LDM_UPDATES=off` (distro packages: their package manager
/// updates LDM).
fn update_source(a: &Args) -> Option<UpdateSource> {
    let has_key = UPDATE_KEY.lines().filter(|l| !l.trim().is_empty()).count() >= 2;
    if a.headless || !has_key || option_env!("LDM_UPDATES") == Some("off") {
        return None;
    }
    Some(UpdateSource {
        url: UPDATE_URL.parse().ok()?,
        public_key: UPDATE_KEY.into(),
        current: env!("CARGO_PKG_VERSION").into(),
        poll: std::time::Duration::from_mins(10),
    })
}

/// How this copy installs an update, if it was installed in a way LDM knows. The
/// new version starts without arguments, so a copy with its own `--state-dir`
/// isn't replaced.
fn installer(a: &Args, state_dir: &Path) -> Option<Installer> {
    if a.state_dir.is_some() {
        return None;
    }
    let here = ldm_platform::update::Installation::find(&std::env::current_exe().ok()?)?;
    let log = state_dir.join("update.log");
    Some(Installer {
        package: here.package().into(),
        install: Arc::new(move |package| here.install(package, &log).map_err(|e| e.to_string())),
    })
}

async fn start_queue_named(host: &Arc<Host>, name: &str) -> anyhow::Result<()> {
    let n = name.to_string();
    let q = host
        .db()
        .call(move |c| c.queue_by_name(&n))
        .await?
        .with_context(|| format!("no queue named {name:?}"))?;
    host.handle(QueueReq::Start { id: q.id })
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(())
}

/// How long a host started by `ldm-cli` waits, idle and with no client, before
/// it quits. Commands run one after another reuse it.
const IDLE_GRACE_SECS: u64 = 5;

/// The tray, the clipboard watch, and GUI sessions: closing the main window
/// ends one; with a tray the host keeps running until something asks for a
/// window again.
fn run_desktop(a: &Args, rt: &tokio::runtime::Runtime, host: &Arc<Host>) -> anyhow::Result<()> {
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    rt.spawn(desktop::relay(host.clone(), ui_tx));
    // Copying a link to a file offers to download it.
    ldm_host::clip::watch(host.clone(), rt.handle());
    let tray = rt.block_on(desktop::start_tray(host.clone()));
    let updated = rt.block_on(host.after_update());
    let result = gui_sessions(a, rt, host, &ui_rx, tray.is_some(), updated.as_ref());
    // Before the process ends, or Windows keeps showing a dead icon next to the
    // one of the next start.
    if let Some(t) = tray {
        rt.block_on(t.shutdown());
    }
    result
}

/// Run one GUI session after another until LDM quits.
fn gui_sessions(
    a: &Args,
    rt: &tokio::runtime::Runtime,
    host: &Arc<Host>,
    ui_rx: &std::sync::mpsc::Receiver<UiMsg>,
    has_tray: bool,
    updated: Option<&AfterUpdate>,
) -> anyhow::Result<()> {
    let mut news = updated.map(AfterUpdate::notice);
    // Updated from the tray: back to the tray.
    let minimized = a.minimized || updated.is_some_and(|u| u.installed && !u.window);
    let mut next = if minimized && a.url.is_none() && has_tray {
        if let Some((_, text)) = news.take() {
            rt.block_on(ldm_platform::notify::show("LDM", &text)).ok();
        }
        ui_rx.recv().unwrap_or(UiMsg::Quit)
    } else {
        UiMsg::Show {
            add_url: a.url.clone(),
            batch: false,
            quit: false,
            copied: Vec::new(),
        }
    };
    let mut told_tray = false;
    while let UiMsg::Show {
        add_url,
        batch,
        quit,
        copied,
    } = next
    {
        host.set_window_open(true);
        let client = LocalClient::connect(host.clone(), rt.handle());
        let r = ldm_gui::run(
            Box::new(client),
            &ldm_gui::GuiOptions {
                fake_titlebar: a.titlebar,
                add_url,
                batch,
                quit,
                copied,
                notice: news.take(),
                quit_on_close: !has_tray,
                icon: Some((
                    ldm_platform::icon::rgba(64, ldm_platform::icon::Icon::App),
                    64,
                )),
            },
        );
        ldm_platform::window::finish_closing();
        host.set_window_open(false);
        // The window and its graphics driver freed a lot: hand it back.
        ldm_platform::memory::give_back();
        r.map_err(|e| anyhow::anyhow!("{e}"))?;
        if host.is_quitting() || !has_tray {
            break;
        }
        if !told_tray {
            told_tray = true;
            rt.block_on(ldm_platform::notify::show(
                "LDM is still running",
                "Downloads and schedules carry on. Open LDM again from its tray icon.",
            ))
            .ok();
        }
        next = ui_rx.recv().unwrap_or(UiMsg::Quit);
    }
    Ok(())
}

/// Another LDM runs for this state folder: ask it to show its window (and start
/// the queue, with `-s`), then exit.
fn forward(a: &Args, state_dir: &Path) -> anyhow::Result<()> {
    let wait = std::time::Duration::from_secs(10);
    let call = |req: Request| -> anyhow::Result<Reply> {
        instance::call(state_dir, &req, wait)
            .context("LDM is already running but doesn't answer")?
            .map_err(|e| anyhow::anyhow!("{e}"))
    };
    if let Some(name) = &a.start_queue {
        let Reply::Queues(s) = call(QueueReq::List.into())? else {
            anyhow::bail!("unexpected reply from the running LDM");
        };
        let q = s
            .queues
            .iter()
            .find(|q| &q.name == name)
            .with_context(|| format!("no queue named {name:?}"))?;
        call(QueueReq::Start { id: q.id }.into())?;
    }
    if a.headless {
        eprintln!("LDM is already running");
        return Ok(());
    }
    // Started minimized (at sign-in, or by the browser bridge) while LDM already
    // runs: nothing to show, nothing to do.
    if a.minimized && a.url.is_none() {
        return Ok(());
    }
    let shown = instance::call(
        state_dir,
        &AppReq::ShowUi {
            add_url: a.url.clone(),
            batch: false,
            quit: false,
        }
        .into(),
        wait,
    )
    .context("LDM is already running but doesn't answer")?;
    if let Err(why) = shown {
        // The running one has no window: say why nothing opens.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        if rt
            .block_on(ldm_platform::notify::show("LDM", &why))
            .is_err()
        {
            eprintln!("{why}");
        }
    }
    Ok(())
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
        () = term => {}
        () = host.quit_requested() => {}
    }
}

/// Run a batch's "when all are done" action on its first file.
fn group_action(action: &ldm_ipc::api::GroupAction, first: &Path) -> std::io::Result<()> {
    use ldm_ipc::api::GroupAction;
    match action {
        GroupAction::OpenFirst => open::that_detached(first),
        GroupAction::OpenFolder => open::that_detached(first.parent().unwrap_or(Path::new("."))),
        GroupAction::RunProgram { program, args } => {
            let mut child = ldm_sched::actions::run_program(Path::new(program), args, Some(first))?;
            // Reap it when it exits.
            std::thread::spawn(move || child.wait());
            Ok(())
        }
    }
}
