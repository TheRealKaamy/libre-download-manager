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

use std::path::PathBuf;
use std::sync::Arc;

use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Context;
use ldm_host::desktop::{self, UiMsg};
use ldm_host::{Host, HostConfig, LocalClient, instance};
use ldm_ipc::api::{AppReq, QueueReq};
use ldm_ipc::api::{Reply, Request};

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
fn log_target(state_dir: &std::path::Path) -> Option<std::fs::File> {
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

    // One host per state folder: a second launch hands over to the running one.
    let _lock = match instance::claim(&state_dir)
        .with_context(|| format!("locking {}", state_dir.display()))?
    {
        instance::Claim::Host(lock) => lock,
        instance::Claim::Taken => return forward(&a, &state_dir),
    };
    let log_file = init_logging(&state_dir);
    let db = state_dir.join("catalog.db");
    let catalog = Arc::new(
        ldm_catalog::Catalog::open(&db).with_context(|| format!("opening {}", db.display()))?,
    );
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("ldm-host")
        .build()?;
    let awake = Arc::new(Awake::default());
    let cfg = host_config(&a, &state_dir, log_file, &awake);
    let host = rt
        .block_on(Host::start(catalog, cfg))
        .context("starting the catalog thread")?;
    if let Some(name) = &a.start_queue {
        rt.block_on(start_queue_named(&host, name))?;
    }
    let clients = instance::Clients::default();
    spawn_background(&rt, &host, &state_dir, awake, &clients);
    if a.exit_when_idle {
        rt.spawn(instance::quit_when_idle(
            host.clone(),
            clients.clone(),
            std::time::Duration::from_secs(IDLE_GRACE_SECS),
        ));
    }

    // Ctrl-C / SIGTERM / a client's Quit: take no new clients (they start or
    // find the next host instead), then pause everything (commits the
    // journal), which also tells the GUI to close.
    if a.headless {
        rt.block_on(async {
            quit_signal(&host).await;
            clients.close();
            host.shutdown().await;
        });
        return Ok(());
    }
    let (h2, c2) = (host.clone(), clients.clone());
    rt.spawn(async move {
        quit_signal(&h2).await;
        c2.close();
        h2.shutdown().await;
    });
    let result = run_desktop(&a, &rt, &host);
    clients.close();
    rt.block_on(host.shutdown());
    result
}

/// How long the installer waits for a running LDM to pause and quit.
const INSTALLER_WAIT_SECS: u64 = 30;

/// `--quit` and `--uninstall`: never start LDM, never create its folder.
/// Uninstalling does every step even when one fails (the installer goes on
/// anyway, so a step skipped here would stay undone), then reports the first
/// failure.
fn installer_step(step: InstallerStep, state_dir: &std::path::Path) -> anyhow::Result<()> {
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
fn init_logging(state_dir: &std::path::Path) -> Option<PathBuf> {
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
    state_dir: &std::path::Path,
    log_file: Option<PathBuf>,
    awake: &Arc<Awake>,
) -> HostConfig {
    let aw = awake.clone();
    HostConfig {
        // A headless host has nobody to cancel a countdown: no power actions.
        power: (!a.headless)
            .then(|| -> ldm_host::PowerFn { Arc::new(move |w| aw.around(|| power(w))) }),
        interactive: !a.headless,
        browser: ldm_host::browsers::BrowserPaths::find(state_dir.join("browser")),
        // "When this batch finishes".
        group: (!a.headless).then(|| -> ldm_host::GroupFn { Arc::new(group_action) }),
        state_dir: Some(state_dir.to_path_buf()),
        log_file,
        updates: update_source(a),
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
fn update_source(a: &Args) -> Option<ldm_host::updates::UpdateSource> {
    let has_key = UPDATE_KEY.lines().filter(|l| !l.trim().is_empty()).count() >= 2;
    if a.headless || !has_key || option_env!("LDM_UPDATES") == Some("off") {
        return None;
    }
    Some(ldm_host::updates::UpdateSource {
        url: UPDATE_URL.parse().ok()?,
        public_key: UPDATE_KEY.into(),
        current: env!("CARGO_PKG_VERSION").into(),
        poll: std::time::Duration::from_mins(10),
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

/// The tasks that run beside the host for the life of the process.
fn spawn_background(
    rt: &tokio::runtime::Runtime,
    host: &Arc<Host>,
    state_dir: &std::path::Path,
    awake: Arc<Awake>,
    clients: &instance::Clients,
) {
    // Starting at sign-in keeps pointing at this program if LDM moved or updated.
    if let Ok(exe) = std::env::current_exe() {
        rt.spawn_blocking(move || {
            if let Err(e) = ldm_platform::autostart::refresh(&exe) {
                tracing::warn!(%e, "couldn't update starting at sign-in");
            }
        });
    }
    // An earlier browser setup gets this version's extension and ldm-nmh path.
    if let Some(p) = ldm_host::browsers::BrowserPaths::find(state_dir.join("browser")) {
        rt.spawn_blocking(move || ldm_host::browsers::refresh(&p));
    }
    rt.spawn(keep_awake(host.clone(), awake));
    rt.spawn(give_back_when_idle(host.clone()));
    // Pause when the network goes away, resume when it is back.
    rt.spawn(ldm_host::net::watch(host.clone()));
    // Waking from sleep: restart what ran on fresh connections.
    rt.spawn(ldm_host::net::watch_sleep(host.clone()));
    // The global speed limit follows its hours: check at every minute.
    let h = host.clone();
    rt.spawn(async move {
        loop {
            h.apply_global_limit().await;
            let second = u64::try_from(jiff::Zoned::now().second()).unwrap_or(0);
            let s = 60 - second.min(59);
            tokio::time::sleep(std::time::Duration::from_secs(s)).await;
        }
    });
    let (h, dir, c) = (host.clone(), state_dir.to_path_buf(), clients.clone());
    rt.spawn(async move {
        if let Err(e) = instance::serve(h, dir, c).await {
            tracing::warn!(%e, "local socket unavailable: a second launch can't reach this one");
        }
    });
}

/// The tray, the clipboard watch, and GUI sessions: closing the main window
/// ends one; with a tray the host keeps running until something asks for a
/// window again.
fn run_desktop(a: &Args, rt: &tokio::runtime::Runtime, host: &Arc<Host>) -> anyhow::Result<()> {
    let gui_open = Arc::new(AtomicBool::new(false));
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    rt.spawn(desktop::relay(host.clone(), gui_open.clone(), ui_tx));
    // Copying a link to a file offers to download it.
    ldm_host::clip::watch(host.clone(), rt.handle());
    let tray = rt.block_on(desktop::start_tray(host.clone()));
    let result = gui_sessions(a, rt, host, &gui_open, &ui_rx, tray.is_some());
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
    gui_open: &AtomicBool,
    ui_rx: &std::sync::mpsc::Receiver<UiMsg>,
    has_tray: bool,
) -> anyhow::Result<()> {
    let mut next = if a.minimized && a.url.is_none() && has_tray {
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
        gui_open.store(true, Ordering::SeqCst);
        let client = LocalClient::connect(host.clone(), rt.handle());
        let r = ldm_gui::run(
            Box::new(client),
            &ldm_gui::GuiOptions {
                fake_titlebar: a.titlebar,
                add_url,
                batch,
                quit,
                copied,
                quit_on_close: !has_tray,
                icon: Some((
                    ldm_platform::icon::rgba(64, ldm_platform::icon::Icon::App),
                    64,
                )),
            },
        );
        ldm_platform::window::finish_closing();
        gui_open.store(false, Ordering::SeqCst);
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
fn forward(a: &Args, state_dir: &std::path::Path) -> anyhow::Result<()> {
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

/// The sleep hold, taken while downloads run.
#[derive(Default)]
struct Awake {
    hold: std::sync::Mutex<Option<ldm_platform::power::AwakeHold>>,
    want: std::sync::atomic::AtomicBool,
}

impl Awake {
    fn set(&self, want: bool) {
        self.want.store(want, std::sync::atomic::Ordering::SeqCst);
        if let Ok(mut h) = self.hold.lock() {
            match (want, h.is_some()) {
                (true, false) => *h = Some(ldm_platform::power::AwakeHold::acquire("Downloading")),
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
        let on = host.settings().await.keep_awake;
        let aw = awake.clone();
        let _ = tokio::task::spawn_blocking(move || aw.set(busy && on)).await;
        if act.changed().await.is_err() {
            return;
        }
    }
}

/// When the last download stops, give the memory its write buffers used back to
/// the system. Wait a few seconds first: in a queue the next download
/// often starts right away.
async fn give_back_when_idle(host: Arc<Host>) {
    let mut act = host.activity();
    loop {
        if act.changed().await.is_err() {
            return;
        }
        if *act.borrow_and_update() {
            continue;
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        if !*act.borrow() {
            let _ = tokio::task::spawn_blocking(ldm_platform::memory::give_back).await;
        }
    }
}

/// Carry out a power action with the OS tools.
fn power(a: ldm_ipc::api::WhenDone) -> std::io::Result<()> {
    use ldm_ipc::api::WhenDone;
    use ldm_platform::power::{PowerAction, run};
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
        () = term => {}
        () = host.quit_requested() => {}
    }
}

/// Run a batch's "when all are done" action on its first file.
fn group_action(
    action: &ldm_ipc::api::GroupAction,
    first: &std::path::Path,
) -> std::io::Result<()> {
    use ldm_ipc::api::GroupAction;
    match action {
        GroupAction::OpenFirst => open::that_detached(first),
        GroupAction::OpenFolder => {
            open::that_detached(first.parent().unwrap_or(std::path::Path::new(".")))
        }
        GroupAction::RunProgram { program, args } => {
            let mut child =
                ldm_sched::actions::run_program(std::path::Path::new(program), args, Some(first))?;
            // Reap it when it exits.
            std::thread::spawn(move || child.wait());
            Ok(())
        }
    }
}
