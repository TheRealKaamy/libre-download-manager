//! Reaching the app: connect to the one that runs for the state folder, or
//! start one without a window and connect to that.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use rdm_ipc::PROTOCOL_VERSION;
use rdm_ipc::api::{AppReq, Reply};
use rdm_ipc::local::Conn;

/// How long a freshly started app may take to listen.
const START_WAIT: Duration = Duration::from_secs(15);

/// A connection to the app for `state_dir`, started if needed, that speaks our
/// protocol version.
pub async fn connect(state_dir: &Path) -> anyhow::Result<Conn> {
    std::fs::create_dir_all(state_dir)
        .with_context(|| format!("creating {}", state_dir.display()))?;
    let state_dir = std::fs::canonicalize(state_dir)?;
    let mut conn = match Conn::connect(&state_dir).await {
        Ok(c) => c,
        Err(_) => start_and_connect(&state_dir).await?,
    };
    let reply = conn
        .call(AppReq::Hello {
            protocol: PROTOCOL_VERSION,
        })
        .await?;
    let Reply::Hello(info) = reply else {
        bail!("unexpected answer from rdm: {reply:?}");
    };
    if info.protocol != PROTOCOL_VERSION {
        bail!(
            "the running rdm ({}) speaks protocol {}, this rdm-cli speaks {}; \
             quit rdm and try again",
            info.version,
            info.protocol,
            PROTOCOL_VERSION
        );
    }
    Ok(conn)
}

/// The app's program, next to this one.
fn app_path() -> anyhow::Result<PathBuf> {
    let me = std::env::current_exe().context("finding rdm-cli's own path")?;
    let app = me
        .with_file_name("rdm")
        .with_extension(std::env::consts::EXE_EXTENSION);
    if !app.is_file() {
        bail!(
            "rdm isn't running, and rdm-cli can't start it: {} is missing",
            app.display()
        );
    }
    Ok(app)
}

/// Start `rdm --exit-when-idle` for `state_dir` and wait until it listens.
async fn start_and_connect(state_dir: &Path) -> anyhow::Result<Conn> {
    let mut cmd = Command::new(app_path()?);
    cmd.arg("--exit-when-idle")
        .arg("--state-dir")
        .arg(state_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach(&mut cmd);
    let mut child = cmd.spawn().context("starting rdm")?;
    let deadline = Instant::now() + START_WAIT;
    loop {
        match Conn::connect(state_dir).await {
            Ok(c) => return Ok(c),
            Err(e) if Instant::now() >= deadline => {
                return Err(e).context("rdm was started but doesn't answer");
            }
            Err(_) => {}
        }
        // It lost the race to another rdm (which then answers soon), or it
        // failed: then say so instead of waiting.
        if let Ok(Some(status)) = child.try_wait()
            && !status.success()
        {
            bail!(
                "rdm stopped right after starting ({status}); see rdm.log in {}",
                state_dir.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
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
