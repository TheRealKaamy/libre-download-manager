//! Reaching the app: connect to the one that runs for the state folder, or
//! start one without a window and connect to that.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use ldm_ipc::PROTOCOL_VERSION;
use ldm_ipc::api::{AppReq, Reply};
use ldm_ipc::local::{Conn, ConnError};

/// How long it may take to reach an app: one that is quitting to go away,
/// and a freshly started one to listen.
const START_WAIT: Duration = Duration::from_secs(15);

/// Between tries while an app quits or starts.
const RETRY: Duration = Duration::from_millis(50);

/// Between starts of a new app while another one still holds the folder.
const RESTART: Duration = Duration::from_millis(500);

/// The absolute path of an existing folder. On Windows not `canonicalize`: its
/// answer starts with `\\?\`, which people shouldn't see and many programs refuse.
pub fn full_path(dir: &Path) -> std::io::Result<PathBuf> {
    if cfg!(windows) {
        std::path::absolute(dir)
    } else {
        std::fs::canonicalize(dir)
    }
}

/// A connection to the app for `state_dir`, started if needed, that speaks our
/// protocol version.
///
/// An app that has started to quit (one this command or an earlier one
/// started, now idle) closes new connections before it answers anything.
/// Then this waits until it is gone and starts a new one.
pub async fn connect(state_dir: &Path) -> anyhow::Result<Conn> {
    std::fs::create_dir_all(state_dir)
        .with_context(|| format!("creating {}", state_dir.display()))?;
    let state_dir = full_path(state_dir)?;
    let deadline = Instant::now() + START_WAIT;
    loop {
        let conn = match Conn::connect(&state_dir).await {
            Ok(c) => c,
            Err(_) => start_and_connect(&state_dir, deadline).await?,
        };
        match hello(conn).await {
            Err(e) if Instant::now() < deadline && turned_away(&e) => {
                tokio::time::sleep(RETRY).await;
            }
            other => return other,
        }
    }
}

/// The app closed the connection before it answered: it is quitting.
fn turned_away(e: &anyhow::Error) -> bool {
    e.downcast_ref::<ConnError>()
        .is_some_and(ConnError::is_closed)
}

/// Check that the app speaks our protocol version.
async fn hello(mut conn: Conn) -> anyhow::Result<Conn> {
    let reply = conn
        .call(AppReq::Hello {
            protocol: PROTOCOL_VERSION,
        })
        .await?;
    let Reply::Hello(info) = reply else {
        bail!("unexpected answer from LDM: {reply:?}");
    };
    if info.protocol != PROTOCOL_VERSION {
        bail!(
            "the running LDM ({}) speaks protocol {}, this ldm-cli speaks {}; \
             quit LDM and try again",
            info.version,
            info.protocol,
            PROTOCOL_VERSION
        );
    }
    Ok(conn)
}

/// The app's program, next to this one.
fn app_path() -> anyhow::Result<PathBuf> {
    let me = std::env::current_exe().context("finding ldm-cli's own path")?;
    let app = me
        .with_file_name("libre-download-manager")
        .with_extension(std::env::consts::EXE_EXTENSION);
    if !app.is_file() {
        bail!(
            "LDM isn't running, and ldm-cli can't start it: {} is missing",
            app.display()
        );
    }
    Ok(app)
}

/// Start `libre-download-manager --exit-when-idle` for `state_dir` and wait until it listens.
async fn start_and_connect(state_dir: &Path, deadline: Instant) -> anyhow::Result<Conn> {
    let mut child = start(state_dir)?;
    let mut started = Instant::now();
    loop {
        match Conn::connect(state_dir).await {
            Ok(c) => return Ok(c),
            Err(e) if Instant::now() >= deadline => {
                return Err(e).context("LDM was started but doesn't answer");
            }
            Err(_) => {}
        }
        if let Ok(Some(status)) = child.try_wait()
            && (!status.success() || started.elapsed() >= RESTART)
        {
            if !status.success() {
                bail!(
                    "LDM stopped right after starting ({status}); see ldm.log in {}",
                    state_dir.display()
                );
            }
            // It found another LDM holding the folder and left. That one
            // answers soon, or it was quitting: then nobody will, and a new
            // one must try once the folder is free.
            child = start(state_dir)?;
            started = Instant::now();
        }
        tokio::time::sleep(RETRY).await;
    }
}

/// `libre-download-manager --exit-when-idle` for `state_dir`, in the background.
fn start(state_dir: &Path) -> anyhow::Result<std::process::Child> {
    let mut cmd = Command::new(app_path()?);
    cmd.arg("--exit-when-idle")
        .arg("--state-dir")
        .arg(state_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach(&mut cmd);
    cmd.spawn().context("starting LDM")
}

/// The app keeps running after this program ends, and Ctrl-C in the terminal
/// reaches only this program (which then pauses its own download).
fn detach(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
}
