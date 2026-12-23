//! The host: the services that answer requests, bundled, and the router that
//! hands each request to its service.
//!
//! Each service is a module that owns a state struct (its fields are private to
//! it) and the `impl Host` block with its handlers:
//!
//! | Service | Module | Requests |
//! |---|---|---|
//! | app | `app` | hello, snapshot, diagnostics, "when done", countdown, window, quit |
//! | items | `items` | add, probe, start, pause, remove, edit, speed limit, detail |
//! | queues | `queues` | queues, categories, runs, the scheduler |
//! | browser | `browser` | captures, link lists, browser setup |
//! | settings | `settings` | settings, starting at sign-in, free space |
//!
//! They share [`Ctx`](crate::ctx::Ctx): the catalog thread, the download manager,
//! the configuration and the event stream.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ldm_catalog::queues::{ItemEdit, ItemStatus as CatStatus};
use ldm_catalog::{Catalog, Db};
use ldm_core::download::Policy;
use ldm_ipc::api::Settings;
use ldm_ipc::api::{EventMsg, Reply, Request};
use ldm_sched::manager::Manager;
use tokio::sync::broadcast;
use tracing::warn;
use url::Url;

use crate::app::App;
use crate::app::after::{GroupFn, PowerFn};
use crate::browser::Browser;
use crate::ctx::{ApiResult, Ctx};
use crate::items::Items;
use crate::net::Net;
use crate::queues::Queues;
use crate::updates::Updates;

#[derive(Clone)]
pub struct HostConfig {
    /// Fallback download folder.
    pub default_dir: PathBuf,
    /// Base policy for every download (site rules refine it).
    pub policy: Policy,
    /// Shuts down / suspends the computer; `None` (headless, tests) refuses power
    /// actions.
    pub power: Option<PowerFn>,
    /// Runs "when this batch finishes" actions; `None` (headless) skips them.
    pub group: Option<GroupFn>,
    /// A window can be shown (not `--headless`): downloads taken from the browser
    /// open File Info instead of starting at once.
    pub interactive: bool,
    /// Browser setup (Options > Browsers); `None` means not offered.
    pub browser: Option<crate::browsers::BrowserPaths>,
    /// Countdown before a "when done" action runs.
    pub countdown: Duration,
    /// The state folder and the log file, shown on the About page in Options.
    pub state_dir: Option<PathBuf>,
    pub log_file: Option<PathBuf>,
    /// Where to look for a newer version; `None` (headless, tests, distro
    /// packages) never looks.
    pub updates: Option<crate::updates::UpdateSource>,
    /// Installs a newer version; `None` for a copy LDM shouldn't replace (a
    /// portable folder, for example). It needs `state_dir`.
    pub installer: Option<crate::updates::Installer>,
}

impl HostConfig {
    /// No power actions, the default countdown.
    pub fn new(default_dir: PathBuf, policy: Policy) -> Self {
        Self {
            default_dir,
            policy,
            power: None,
            group: None,
            interactive: false,
            browser: None,
            countdown: crate::app::after::COUNTDOWN,
            state_dir: None,
            log_file: None,
            updates: None,
            installer: None,
        }
    }
}

impl std::fmt::Debug for HostConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostConfig")
            .field("default_dir", &self.default_dir)
            .field("power", &self.power.is_some())
            .field("countdown", &self.countdown)
            .finish_non_exhaustive()
    }
}

pub struct Host {
    pub(crate) ctx: Ctx,
    pub(crate) app: App,
    pub(crate) items: Items,
    pub(crate) queues: Queues,
    pub(crate) browser: Browser,
    pub(crate) net: Net,
    pub(crate) updates: Updates,
}

impl std::fmt::Debug for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Host")
            .field("seq", &self.ctx.seq())
            .finish_non_exhaustive()
    }
}

impl Host {
    /// Create the host and start its background tasks (needs a tokio runtime).
    /// The catalog gets a thread of its own.
    pub async fn start(catalog: Arc<Catalog>, cfg: HostConfig) -> std::io::Result<Arc<Self>> {
        let db = Db::start(catalog)?;
        let max_total = db
            .call(|c| Ok(c.settings()?.max_total))
            .await
            .unwrap_or_else(|_| Settings::default().max_total);
        tidy_items(&db).await;
        let manager = Manager::new(db.clone(), max_total).await;
        let host = Arc::new(Self {
            ctx: Ctx::new(db, manager, cfg),
            app: App::default(),
            items: Items::default(),
            queues: Queues::default(),
            browser: Browser::default(),
            net: Net::default(),
            updates: Updates::default(),
        });
        tokio::spawn(crate::items::manager_events(host.clone()));
        tokio::spawn(crate::items::progress_fan_in(host.clone()));
        tokio::spawn(crate::queues::run_scheduler(host.clone()));
        tokio::spawn(crate::updates::check_daily(host.clone()));
        tokio::spawn(crate::updates::clean_up(host.clone()));
        // "When done" actions saved by the previous run.
        host.load_item_actions().await;
        // A batch whose last part finished while no desktop host ran.
        host.groups_completed(None).await;
        Ok(host)
    }

    /// Answer one request: the service of its group does.
    pub async fn handle(self: &Arc<Self>, req: impl Into<Request>) -> ApiResult<Reply> {
        match req.into() {
            Request::App(r) => self.handle_app(r).await,
            Request::Items(r) => self.handle_items(r).await,
            Request::Queues(r) => self.handle_queues(r).await,
            Request::Browser(r) => self.handle_browser(r).await,
            Request::Settings(r) => self.handle_settings(r).await,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EventMsg> {
        self.ctx.subscribe()
    }

    pub fn manager(&self) -> &Arc<Manager> {
        &self.ctx.manager
    }

    /// The catalog thread.
    pub fn db(&self) -> &Db {
        &self.ctx.db
    }
}

/// At start: downloads left "downloading" by a crash or kill are paused, and
/// addresses saved before they were stored in one normal form get it now
/// (duplicate detection compares them as text).
async fn tidy_items(db: &Db) {
    let r = db
        .call(|c| {
            for it in c.items()? {
                if it.status == CatStatus::Downloading {
                    c.set_item_status(it.id, CatStatus::Paused, None)?;
                }
                if let Ok(u) = Url::parse(it.url.trim())
                    && u.as_str() != it.url
                {
                    let edit = ItemEdit {
                        url: Some(u.to_string()),
                        description: None,
                        category: None,
                        headers: None,
                        file_name: None,
                    };
                    c.edit_item(it.id, &edit)?;
                }
            }
            Ok(())
        })
        .await;
    if let Err(e) = r {
        warn!(%e, "could not tidy the download list");
    }
}
