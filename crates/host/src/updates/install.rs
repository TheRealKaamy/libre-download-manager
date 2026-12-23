//! Installing an update. LDM downloads its package with its own engine and
//! checks it against the signed `update.json`. If the user wants to wait, it
//! holds it until no download runs. Then the installer of this system takes
//! over ([`Installer`]): LDM closes and opens again as the new version.
//!
//! What was downloading is stored while LDM closes ([`Note`]), and continues
//! after the next start.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ldm_core::download::{DownloadError, DownloadRequest, DownloadView, Outcome, Policy};
use ldm_core::journal::MemJournal;
use ldm_core::proto::{DigestAlgo, filename_from_url};
use ldm_core::storage::remove_tree_within;
use ldm_ipc::api::{ApiError, ErrorCode, Event, NoticeLevel, UpdateStep, UpdateView};
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch};
use tracing::{debug, info, warn};

use super::UpdateSource;
use super::release::{Package, is_newer, newest};
use crate::ctx::ApiResult;
use crate::host::Host;
use crate::running::Running;

/// The folder for the package, in the state folder. Only updates use it.
const FOLDER: &str = "update";
/// The stored key of [`Note`].
const NOTE_KEY: &str = "updates.installing";
/// How often a waiting update looks whether downloads still run.
const IDLE_POLL: Duration = Duration::from_secs(1);
/// GitHub is fast enough with a few connections.
const CONNECTIONS: u32 = 4;

/// How this copy of LDM installs an update.
#[derive(Clone)]
pub struct Installer {
    /// The name of its package in `update.json`, like `windows-msi`.
    pub package: String,
    pub install: InstallFn,
}

/// Installs the package at this path. It gets a thread of its own and may block.
///
/// `Ok(Some(program))`: it is done, and LDM closes and starts `program`.
/// `Ok(None)`: the installer closes LDM by itself.
/// `Err`: why it didn't work, for the user.
pub type InstallFn = Arc<dyn Fn(&Path) -> Result<Option<PathBuf>, String> + Send + Sync>;

impl std::fmt::Debug for Installer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Installer")
            .field("package", &self.package)
            .finish_non_exhaustive()
    }
}

/// The user's side of an update that is on its way.
#[derive(Debug)]
pub(super) struct Job {
    cancel: watch::Sender<bool>,
    when_idle: watch::Sender<bool>,
}

/// The update's side of it.
struct Asked {
    cancel: watch::Receiver<bool>,
    when_idle: watch::Receiver<bool>,
}

impl Asked {
    /// Resolves when the user cancels.
    async fn cancelled(&mut self) {
        if self.cancel.wait_for(|c| *c).await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Stored while LDM closes for an update; the next start reads it.
#[derive(Debug, Serialize, Deserialize)]
struct Note {
    /// The new version.
    version: String,
    /// A window was open, not only the tray icon.
    window: bool,
    running: Running,
}

/// How an update ended, known at the start after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AfterUpdate {
    /// The version that was to be installed.
    pub version: String,
    /// It is the one that runs now.
    pub installed: bool,
    /// A window was open before.
    pub window: bool,
}

impl AfterUpdate {
    /// What to tell the user.
    pub fn notice(&self) -> (NoticeLevel, String) {
        let v = &self.version;
        if self.installed {
            (NoticeLevel::Info, format!("LDM is now version {v}"))
        } else {
            let text = format!("LDM {v} wasn't installed. You still have the version from before.");
            (NoticeLevel::Warning, text)
        }
    }
}

impl Host {
    /// Download and install the update on offer; with `when_idle` only once no
    /// download runs. One that is on its way only takes the new `when_idle`.
    pub(crate) fn install_update(self: &Arc<Self>, when_idle: bool) -> ApiResult<()> {
        let cfg = &self.ctx.cfg;
        let (Some(src), Some(installer), Some(dir)) =
            (&cfg.updates, &cfg.installer, &cfg.state_dir)
        else {
            return Err(ApiError::new(
                ErrorCode::Unsupported,
                "This copy of LDM can't update itself. Download the new version from its page.",
            ));
        };
        let mut st = self.updates.state();
        if let Some(job) = &st.job {
            job.when_idle.send_replace(when_idle);
            return Ok(());
        }
        if st.offer.is_none() {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "There is no new version to install. Check for updates first.",
            ));
        }
        let (cancel_tx, cancel) = watch::channel(false);
        let (when_idle_tx, when_idle) = watch::channel(when_idle);
        st.job = Some(Job {
            cancel: cancel_tx,
            when_idle: when_idle_tx,
        });
        drop(st);
        let update = Update {
            host: self.clone(),
            src: src.clone(),
            installer: installer.clone(),
            state_dir: dir.clone(),
            asked: Asked { cancel, when_idle },
        };
        tokio::spawn(update.run());
        Ok(())
    }

    /// Stop an update that isn't being installed yet.
    pub(crate) fn cancel_update(&self) -> ApiResult<()> {
        let st = self.updates.state();
        if st.is_installing() {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "The new version is being installed already.",
            ));
        }
        if let Some(job) = &st.job {
            job.cancel.send_replace(true);
        }
        Ok(())
    }

    /// The program to start once LDM has closed: the new version.
    pub fn start_next(&self) -> Option<PathBuf> {
        self.updates.state().start_next.clone()
    }

    /// LDM is closing. If that is for an update, store what runs; an update that
    /// still downloads stops.
    pub(crate) async fn note_update(&self) {
        let version = {
            let st = self.updates.state();
            if !st.is_installing() {
                if let Some(job) = &st.job {
                    job.cancel.send_replace(true);
                }
                return;
            }
            st.offer.as_ref().map(|u| u.version.clone())
        };
        let note = Note {
            version: version.unwrap_or_default(),
            window: self.window_open(),
            running: self.running_now().await,
        };
        info!(?note, "closing for the update");
        if let Err(e) = self
            .ctx
            .call(move |c| c.set_setting(NOTE_KEY, &Some(note)))
            .await
        {
            warn!(%e, "couldn't store what runs: it won't continue after the update");
        }
    }

    /// Call once after the start. If LDM closed for an update, what was
    /// downloading continues, and the answer says how the update went.
    pub async fn after_update(self: &Arc<Self>) -> Option<AfterUpdate> {
        let note = self
            .ctx
            .call(|c| {
                let note = c.setting::<Option<Note>>(NOTE_KEY)?.flatten();
                if note.is_some() {
                    c.set_setting(NOTE_KEY, &None::<Note>)?;
                }
                Ok(note)
            })
            .await
            .unwrap_or_default()?;
        let source = self.ctx.cfg.updates.as_ref();
        let current = source.map_or(env!("CARGO_PKG_VERSION"), |s| &s.current);
        let installed = !is_newer(&note.version, current);
        info!(?note, installed, "started after an update");
        self.resume(note.running).await;
        Some(AfterUpdate {
            version: note.version,
            installed,
            window: note.window,
        })
    }

    /// Change what is shown of the update on offer, and tell everyone.
    fn update_step(&self, change: impl FnOnce(&mut UpdateView)) {
        let view = {
            let mut st = self.updates.state();
            let Some(u) = &mut st.offer else {
                return;
            };
            change(u);
            u.clone()
        };
        self.ctx.emit(Event::UpdateChanged(view));
    }

    /// The package is ready, but downloads still run.
    fn show_waiting(&self) {
        let shown = self.update().is_some_and(|u| u.step == UpdateStep::Waiting);
        if !shown {
            self.update_step(|u| u.step = UpdateStep::Waiting);
        }
    }

    /// From now on it can't be cancelled. `false`: it was, just before.
    fn begin_installing(&self) -> bool {
        let cancelled = {
            let mut st = self.updates.state();
            let cancelled = st.job.as_ref().is_none_or(|j| *j.cancel.borrow());
            if let (false, Some(u)) = (cancelled, &mut st.offer) {
                u.step = UpdateStep::Installing;
            }
            cancelled
        };
        if !cancelled {
            self.update_step(|_| {});
        }
        !cancelled
    }
}

/// One try at updating LDM.
struct Update {
    host: Arc<Host>,
    src: UpdateSource,
    installer: Installer,
    state_dir: PathBuf,
    asked: Asked,
}

impl Update {
    async fn run(mut self) {
        let host = self.host.clone();
        let _folder = host.updates.folder.lock().await;
        let (step, error) = match self.steps().await {
            // LDM is closing; the next start cleans up.
            Ok(true) => return,
            Ok(false) => (UpdateStep::Offered, None),
            Err(e) => {
                warn!(%e, "the update wasn't installed");
                (UpdateStep::Failed, Some(e))
            }
        };
        if let Err(e) = remove_folder(self.state_dir).await {
            debug!(%e, "the update's folder stays until the next start");
        }
        host.updates.state().job = None;
        host.update_step(|u| {
            u.step = step;
            u.error.clone_from(&error);
            u.received = 0;
        });
        // Its window may be closed.
        if let (Some(why), Some(u)) = (error, host.update()) {
            let text = format!("LDM {} wasn't installed. {why}", u.version);
            host.ctx.notice(NoticeLevel::Error, text, None);
        }
    }

    /// `Ok(false)`: the user cancelled it. `Err` is for the user.
    async fn steps(&mut self) -> Result<bool, String> {
        self.host.update_step(|u| {
            u.step = UpdateStep::Downloading;
            u.error = None;
        });
        // Read again: what was offered can be a day old.
        let release = tokio::select! {
            r = newest(&self.host.ctx.cfg.policy, &self.src) => {
                r.map_err(|e| format!("Couldn't read about the new version: {e}."))?
            }
            () = self.asked.cancelled() => return Ok(false),
        }
        .ok_or("There is no newer version any more.")?;
        let package = release
            .package(&self.installer.package)
            .ok_or("The new version has no package for this computer.")?;
        let mut view = self.host.offer_of(&release);
        view.step = UpdateStep::Downloading;
        self.host.update_step(|u| *u = view);
        info!(version = release.version, url = %package.url, "downloading the update");
        let Some(file) = self.download(&package).await? else {
            return Ok(false);
        };
        if !(self.wait_for_downloads().await && self.host.begin_installing()) {
            return Ok(false);
        }
        info!(version = release.version, "installing the update");
        self.install(file).await.map(|()| true)
    }

    /// Download the package and check it; `None` if the user cancelled.
    async fn download(&self, package: &Package) -> Result<Option<PathBuf>, String> {
        let folder = self.state_dir.join(FOLDER);
        let new = async {
            remove_folder(self.state_dir.clone()).await?;
            tokio::fs::create_dir_all(&folder).await
        };
        new.await
            .map_err(|e| format!("Couldn't use the folder {}: {e}.", folder.display()))?;
        let request = DownloadRequest {
            key: "update".into(),
            url: package.url.clone(),
            dest_dir: folder,
            file_name: filename_from_url(&package.url),
            headers: Vec::new(),
            expected_digest: Some((DigestAlgo::Sha256, package.sha256.clone())),
        };
        let policy = Policy {
            max_connections: CONNECTIONS,
            limiter: self.host.ctx.manager.limiter(None),
            ..self.host.ctx.cfg.policy.clone()
        };
        let (tx, mut view) = watch::channel(DownloadView::default());
        let journal = Arc::new(MemJournal::default());
        let mut run = Box::pin(ldm_core::download::run(
            request,
            policy,
            journal,
            tx,
            self.asked.cancel.clone(),
        ));
        let outcome = loop {
            tokio::select! {
                r = &mut run => break r,
                Ok(()) = view.changed() => {
                    let received = view.borrow_and_update().received;
                    self.host.update_step(|u| u.received = received);
                }
            }
        };
        match outcome {
            Ok(Outcome::Completed(c)) => {
                self.host.update_step(|u| u.received = c.bytes);
                Ok(Some(c.path))
            }
            Ok(Outcome::Paused { .. }) => Ok(None),
            Err(DownloadError::Integrity { .. }) => {
                Err("The file LDM got isn't the released one, so it wasn't used.".into())
            }
            Err(DownloadError::Gone(code)) => Err(format!(
                "The new version isn't on the server (HTTP {code}). Try again later."
            )),
            Err(e) => Err(format!("The download failed: {e}.")),
        }
    }

    /// Wait as long as the user wants to and something downloads. `false`: the
    /// user cancelled.
    async fn wait_for_downloads(&mut self) -> bool {
        loop {
            if *self.asked.cancel.borrow_and_update() {
                return false;
            }
            let wait = *self.asked.when_idle.borrow_and_update();
            if !wait || (self.host.is_idle() && !self.host.waits_for_network()) {
                return true;
            }
            self.host.show_waiting();
            // The senders live as long as this update.
            tokio::select! {
                _ = self.asked.cancel.changed() => {}
                _ = self.asked.when_idle.changed() => {}
                () = tokio::time::sleep(IDLE_POLL) => {}
            }
        }
    }

    /// Run the installer; after this LDM closes. It works on a plain thread:
    /// on Windows it closes this LDM while it runs, and LDM would wait at its
    /// end for a task of the runtime.
    async fn install(&self, package: PathBuf) -> Result<(), String> {
        let (tx, done) = oneshot::channel();
        let install = self.installer.install.clone();
        std::thread::Builder::new()
            .name("ldm-update".into())
            .spawn(move || tx.send(install(&package)))
            .map_err(|e| format!("Couldn't start the installer: {e}."))?;
        let next = done
            .await
            .map_err(|_| "The installer stopped without an answer.")??;
        if let Some(program) = next {
            self.host.updates.state().start_next = Some(program);
            self.host.request_quit();
        } else if !self.host.is_quitting() {
            return Err("It is installed, but this LDM is still the old one. \
                        Quit LDM and open it again."
                .into());
        }
        Ok(())
    }
}

/// Delete the package of an earlier try, with its folder.
async fn remove_folder(state_dir: PathBuf) -> io::Result<()> {
    let remove = move || remove_tree_within(&state_dir.join(FOLDER), &state_dir, FOLDER);
    tokio::task::spawn_blocking(remove)
        .await
        .map_err(io::Error::other)?
}

/// After the start: delete what the last update left. The Windows installer can
/// still use its package for a moment after it has started the new version.
pub(crate) async fn clean_up(host: Arc<Host>) {
    let Some(dir) = host.ctx.cfg.state_dir.clone() else {
        return;
    };
    for _ in 0..5 {
        // Taken: a new update uses the folder, after emptying it.
        let Ok(folder) = host.updates.folder.try_lock() else {
            return;
        };
        match remove_folder(dir.clone()).await {
            Ok(()) => return,
            Err(e) => debug!(%e, "the last update's folder is still in use"),
        }
        drop(folder);
        tokio::time::sleep(Duration::from_secs(20)).await;
    }
}
