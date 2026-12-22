//! The programs the harnesses run: building them, and starting, reaching and
//! stopping the app for a state folder.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use ldm_ipc::api::{AppReq, Reply, Request};

/// Release builds only: debug builds of the app are slow and heavy to make.
pub fn build(packages: &[&str], example: Option<&str>) -> anyhow::Result<PathBuf> {
    let mut c = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    c.current_dir(crate::workspace_root())
        .args(["build", "-q", "--release"]);
    for p in packages {
        c.args(["-p", p]);
    }
    if let Some(e) = example {
        c.args(["--example", e]);
    }
    if !c.status()?.success() {
        bail!("building {packages:?} failed");
    }
    Ok(crate::workspace_root().join("target").join("release"))
}

/// A program in `dir`, with the OS's file extension.
pub fn exe(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
        .with_extension(std::env::consts::EXE_EXTENSION)
}

/// One blocking request to the app for `state`, waiting up to `wait` for it.
pub fn call(state: &Path, req: impl Into<Request>, wait: Duration) -> anyhow::Result<Reply> {
    ldm_ipc::local::call(state, &req.into(), wait)?.map_err(|e| anyhow::anyhow!(e))
}

/// Start `libre-download-manager --headless` for `state` and wait until it answers. Fails when
/// another app already runs there (it would be the wrong one to kill).
pub fn start(app: &Path, state: &Path) -> anyhow::Result<Child> {
    // Made first, so the app and its clients name the same socket.
    std::fs::create_dir_all(state)?;
    let mut child = Command::new(app)
        .arg("--headless")
        .arg("--state-dir")
        .arg(state)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("starting LDM")?;
    call(state, AppReq::Snapshot, Duration::from_secs(15)).context("LDM doesn't answer")?;
    if let Some(status) = child.try_wait()? {
        bail!(
            "LDM exited ({status}): another one runs for {}",
            state.display()
        );
    }
    Ok(child)
}

/// Wait until the app for `state` has a download in its list.
pub fn wait_for_item(state: &Path) -> anyhow::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if let Ok(Reply::Snapshot(s)) = call(state, AppReq::Snapshot, Duration::from_secs(1))
            && !s.items.is_empty()
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    bail!("no download showed up in LDM")
}

/// Ask the app for `state` to quit, if one runs, and wait until it has.
pub fn stop(state: &Path) -> anyhow::Result<()> {
    let _ = call(state, AppReq::Quit, Duration::ZERO);
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state.join("host.lock"))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(()),
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => bail!("LDM for {} didn't quit: {e}", state.display()),
        }
    }
}
