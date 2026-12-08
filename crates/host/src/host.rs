//! `HostCore`: owns the catalog, the download manager and the
//! queue sessions; answers API requests; publishes events.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rdm_catalog::Catalog;
use rdm_catalog::queues::{Category, Item, ItemEdit, ItemStatus as CatStatus, NewItem};
use rdm_catalog::rules::Context;
use rdm_core::download::Policy;
use rdm_core::journal::{Journal, RecordState};
use rdm_ipc::api::{
    AddOutcome, AddRequest, ApiError, DetailView, DuplicateChoice, ErrorCode, Event, EventMsg,
    HostInfo, ItemId, ItemPatch, ItemView, NoticeLevel, ProbeView, ProgressView, QueueId,
    QueueKind, QueuePatch, QueueView, Reply, Request, Snapshot,
};
use rdm_sched::manager::{Done, Manager, ManagerEvent, Origin};
use rdm_sched::queue::{ItemOutcome, QueueKind as SchedKind};
use rdm_sched::service::{RunOptions, SessionCmd, run_queue_with};
use tokio::sync::{Notify, broadcast, mpsc, watch};
use tracing::{info, warn};
use url::Url;

use crate::after::{After, PowerFn};
use crate::scheduler::{self, SyncNext, Timers};
use crate::views::{self, LIST_SPANS};

/// Settings key: how many downloads may run at once (default 4).
pub const MAX_TOTAL_KEY: &str = "downloads.max_total";
pub const DEFAULT_MAX_TOTAL: u32 = 4;
/// Settings key: download folder used when no category folder applies (overrides
/// [`HostConfig::default_dir`]).
pub const DEFAULT_DIR_KEY: &str = "downloads.default_dir";
/// Settings key: connections per download (1 to 32; site rules may lower it).
pub const MAX_CONNECTIONS_KEY: &str = "downloads.max_connections";
/// How often progress is collected and sent (5 times a second; the GUI moves the
/// numbers smoothly in between).
const PROGRESS_EVERY: Duration = Duration::from_millis(200);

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
    pub group: Option<crate::after::GroupFn>,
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
            countdown: crate::after::COUNTDOWN,
            state_dir: None,
            log_file: None,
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

struct Session {
    stop: watch::Sender<bool>,
    ctl: mpsc::UnboundedSender<SessionCmd>,
}

pub struct Host {
    catalog: Arc<Catalog>,
    pub(crate) manager: Arc<Manager>,
    pub(crate) cfg: HostConfig,
    seq: AtomicU64,
    keys: AtomicU64,
    events: broadcast::Sender<EventMsg>,
    sessions: Mutex<HashMap<QueueId, Session>>,
    detail: Mutex<Option<ItemId>>,
    /// Live progress as last published, per item. `Progress`, `Detail` and `Idle`
    /// are all sent while holding this lock, which is what keeps them in order: no
    /// progress for an item can follow its `Idle`.
    live: Mutex<HashMap<ItemId, ProgressView>>,
    wake_progress: Notify,
    quit: Notify,
    pub(crate) timers: Mutex<Timers>,
    pub(crate) sched_wake: Notify,
    /// Next start time last published per queue (unix seconds).
    published_next: Mutex<HashMap<QueueId, Option<i64>>>,
    pub(crate) after: Mutex<After>,
    pub(crate) net: Mutex<crate::net::Net>,
    /// True while any download runs (sleep inhibitor, tray icon).
    activity: watch::Sender<bool>,
    quitting: AtomicBool,
    /// Downloads taken from the browser that the window hasn't fetched yet.
    pub(crate) captures: Mutex<std::collections::VecDeque<rdm_ipc::api::Capture>>,
    /// Link lists from the browser that the window hasn't fetched yet.
    pub(crate) link_batches: Mutex<std::collections::VecDeque<rdm_ipc::api::LinkBatch>>,
    started: std::time::Instant,
}

impl std::fmt::Debug for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Host")
            .field("seq", &self.seq)
            .finish_non_exhaustive()
    }
}

pub(crate) fn err(code: ErrorCode, m: impl Into<String>) -> ApiError {
    ApiError::new(code, m)
}

fn parse_url(s: &str) -> ApiResult<Url> {
    let url = Url::parse(s.trim()).map_err(|e| {
        err(
            ErrorCode::InvalidRequest,
            format!("not a valid address: {e}"),
        )
    })?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(err(
            ErrorCode::InvalidRequest,
            format!("{}: addresses aren't supported yet", url.scheme()),
        ));
    }
    Ok(url)
}

pub(crate) fn internal(e: impl std::fmt::Display) -> ApiError {
    err(ErrorCode::Internal, e.to_string())
}

fn not_found(what: &str, id: i64) -> ApiError {
    err(ErrorCode::NotFound, format!("no {what} with id {id}"))
}

pub(crate) type ApiResult<T> = Result<T, ApiError>;

impl Host {
    /// Create the host and start its background tasks (needs a tokio runtime).
    pub fn start(catalog: Arc<Catalog>, cfg: HostConfig) -> Arc<Self> {
        let max_total = catalog
            .setting::<u32>(MAX_TOTAL_KEY)
            .ok()
            .flatten()
            .unwrap_or(DEFAULT_MAX_TOTAL);
        let manager = Manager::new(catalog.clone(), max_total);
        if let Ok(items) = catalog.items() {
            // Items left "downloading" by a crash or kill are paused now.
            for it in items.iter().filter(|i| i.status == CatStatus::Downloading) {
                let _ = catalog.set_item_status(it.id, CatStatus::Paused, None);
            }
            // Addresses are stored in one normal form (duplicate detection compares
            // them as text); bring along any that were saved before that held.
            for it in &items {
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
                    if let Err(e) = catalog.edit_item(it.id, &edit) {
                        warn!(item = it.id, %e, "could not normalize the stored address");
                    }
                }
            }
        }
        let host = Arc::new(Self {
            catalog,
            manager,
            cfg,
            seq: AtomicU64::new(0),
            keys: AtomicU64::new(0),
            events: broadcast::channel(1024).0,
            sessions: Mutex::new(HashMap::new()),
            detail: Mutex::new(None),
            live: Mutex::new(HashMap::new()),
            wake_progress: Notify::new(),
            quit: Notify::new(),
            timers: Mutex::new(Timers::default()),
            sched_wake: Notify::new(),
            published_next: Mutex::new(HashMap::new()),
            after: Mutex::new(After::default()),
            net: Mutex::new(crate::net::Net::default()),
            activity: watch::channel(false).0,
            quitting: AtomicBool::new(false),
            captures: Mutex::new(std::collections::VecDeque::new()),
            link_batches: Mutex::new(std::collections::VecDeque::new()),
            started: std::time::Instant::now(),
        });
        tokio::spawn(manager_events(host.clone()));
        tokio::spawn(progress_fan_in(host.clone()));
        tokio::spawn(scheduler::run(host.clone()));
        // "When done" actions saved by the previous run.
        host.load_item_actions();
        // A batch whose last part finished while no desktop host ran.
        host.groups_completed(None);
        host
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EventMsg> {
        self.events.subscribe()
    }

    pub fn manager(&self) -> &Arc<Manager> {
        &self.manager
    }

    pub fn catalog(&self) -> &Arc<Catalog> {
        &self.catalog
    }

    /// Resolves when a client asked the host to quit.
    pub async fn quit_requested(&self) {
        self.quit.notified().await;
    }

    /// Ask whoever runs the host to quit (resolves [`Host::quit_requested`]).
    pub(crate) fn request_quit(&self) {
        self.quit.notify_waiters();
    }

    /// True once [`Host::shutdown`] has begun.
    pub fn is_quitting(&self) -> bool {
        self.quitting.load(Ordering::SeqCst)
    }

    /// True while any download runs (for the sleep inhibitor and the tray icon).
    pub fn activity(&self) -> watch::Receiver<bool> {
        self.activity.subscribe()
    }

    fn update_activity(&self) {
        let busy = !self.manager.handles().is_empty();
        self.activity.send_if_modified(|v| {
            let changed = *v != busy;
            *v = busy;
            changed
        });
    }

    pub(crate) fn emit(&self, event: Event) {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.events.send(EventMsg { seq, event });
    }

    pub fn info(&self) -> HostInfo {
        HostInfo {
            version: env!("CARGO_PKG_VERSION").into(),
            protocol: rdm_ipc::PROTOCOL_VERSION,
            default_dir: self.default_dir().to_string_lossy().into_owned(),
        }
    }

    /// The download folder setting, else the configured one.
    fn default_dir(&self) -> PathBuf {
        self.catalog
            .setting::<String>(DEFAULT_DIR_KEY)
            .ok()
            .flatten()
            .filter(|d| !d.trim().is_empty())
            .map_or_else(|| self.cfg.default_dir.clone(), PathBuf::from)
    }

    /// Base policy with the user's settings applied.
    fn policy(&self) -> Policy {
        let mut p = self.cfg.policy.clone();
        if let Ok(Some(n)) = self.catalog.setting::<u32>(MAX_CONNECTIONS_KEY) {
            p.max_connections = n.clamp(1, 32);
        }
        if let Ok(Some(on)) = self
            .catalog
            .setting::<bool>(rdm_ipc::api::CHECKSUM_FILES_KEY)
        {
            p.checksum_files = on;
        }
        p
    }

    /// Pause everything and wait (bounded) until downloads have committed.
    pub async fn shutdown(&self) {
        self.quitting.store(true, Ordering::SeqCst);
        self.emit(Event::Quitting);
        self.pause_everything().await;
    }

    /// Stop every queue and download and wait (bounded) for their commits.
    /// Set the global speed limit from the setting and the clock.
    pub fn apply_global_limit(&self) {
        let g: rdm_ipc::api::GlobalLimit = self
            .catalog
            .setting(rdm_ipc::api::GLOBAL_LIMIT_KEY)
            .ok()
            .flatten()
            .unwrap_or_default();
        let now = jiff::Zoned::now();
        let minute =
            u16::try_from(i32::from(now.hour()) * 60 + i32::from(now.minute())).unwrap_or(0);
        let rate = g.rate_at(minute);
        if rate != self.manager.global_limit() {
            info!(?rate, "global speed limit");
            self.manager.set_global_limit(rate);
            self.emit(Event::GlobalLimit(rate));
        }
    }

    /// Queues with a run in progress.
    pub(crate) fn running_queues(&self) -> Vec<QueueId> {
        self.sessions
            .lock()
            .map(|s| s.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Downloads that belong to one of `queues`.
    pub(crate) fn items_in_runs(&self, queues: &[QueueId]) -> std::collections::HashSet<ItemId> {
        self.catalog
            .item_queues()
            .map(|m| {
                m.into_iter()
                    .filter(|(_, q)| queues.contains(q))
                    .map(|(i, _)| i)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) async fn pause_everything(&self) {
        if let Ok(s) = self.sessions.lock() {
            for sess in s.values() {
                let _ = sess.stop.send(true);
            }
        }
        self.manager.stop_all();
        let handles = self.manager.handles();
        let wait = async {
            for (_, h) in handles {
                h.finished().await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(15), wait)
            .await
            .is_err()
        {
            warn!("some downloads did not pause within 15 s");
        }
    }

    // -- views ---------------------------------------------------------------------

    /// Display name of a download.
    pub fn item_name(&self, id: ItemId) -> Option<String> {
        self.item_view(id).ok().flatten().map(|v| v.name)
    }

    pub(crate) fn item_view(&self, id: ItemId) -> ApiResult<Option<ItemView>> {
        let Some(it) = self.catalog.item(id).map_err(internal)? else {
            return Ok(None);
        };
        let facts = self.catalog.item_facts().map_err(internal)?;
        let queues = self.catalog.item_queues().map_err(internal)?;
        let mut v = views::item_view(&it, facts.get(&id), queues.get(&id).copied());
        v.when_done = self.when_done_of(id);
        Ok(Some(v))
    }

    pub(crate) fn emit_item(&self, id: ItemId) {
        match self.item_view(id) {
            Ok(Some(v)) => self.emit(Event::ItemChanged(v)),
            Ok(None) => {}
            Err(e) => warn!(item = id, %e, "item view"),
        }
    }

    /// Publish what changed in the live views. A run that ended while they were
    /// being gathered is skipped: its `Idle` is out (or about to be), and progress
    /// after that would leave the item looking active for good.
    fn publish_progress(&self, views: Vec<(ItemId, u64, ProgressView, Option<DetailView>)>) {
        let Ok(mut live) = self.live.lock() else {
            return;
        };
        let mut changed = Vec::new();
        for (id, run, pv, detail) in views {
            // Checked under the lock: the run is removed before its end is announced,
            // and `emit_idle` needs this lock, so "current" here means no `Idle` yet.
            if !self.manager.is_current(id, run) {
                continue;
            }
            if let Some(d) = detail {
                self.emit(Event::Detail(d));
            }
            if live.get(&id) != Some(&pv) {
                live.insert(id, pv.clone());
                changed.push(pv);
            }
        }
        if !changed.is_empty() {
            self.emit(Event::Progress(changed));
        }
    }

    /// The item stopped being live (see [`Host::publish_progress`] for the ordering).
    fn emit_idle(&self, id: ItemId) {
        let Ok(mut live) = self.live.lock() else {
            self.emit(Event::Idle(id));
            return;
        };
        // Started again already (an event arriving late): still live, no `Idle`.
        if self.manager.is_running(id) {
            return;
        }
        live.remove(&id);
        self.emit(Event::Idle(id));
    }

    fn session_running(&self, q: QueueId) -> bool {
        self.sessions.lock().is_ok_and(|s| s.contains_key(&q))
    }

    pub(crate) fn is_queue_running(&self, q: QueueId) -> bool {
        self.session_running(q)
    }

    /// When the queue starts next by itself (unix seconds); none while it runs.
    fn next_start(&self, q: QueueId) -> Option<i64> {
        if self.session_running(q) {
            return None;
        }
        self.timers
            .lock()
            .ok()
            .and_then(|t| t.next_for(q).map(|z| z.timestamp().as_second()))
    }

    /// Publish queues whose next start time changed since the last publish.
    pub(crate) fn emit_queues_if_next_changed(&self) {
        let Ok(rows) = self.catalog.queues() else {
            return;
        };
        let mut changed = Vec::new();
        if let Ok(mut last) = self.published_next.lock() {
            last.retain(|id, _| rows.iter().any(|q| q.id == *id));
            for q in &rows {
                let n = self.next_start(q.id);
                // Unseen queues count as "no next start": nothing to announce.
                if last.get(&q.id).copied().flatten() != n {
                    last.insert(q.id, n);
                    changed.push(q.id);
                }
            }
        }
        for id in changed {
            self.emit_queue(id);
        }
    }

    fn queue_view(&self, id: QueueId) -> ApiResult<Option<QueueView>> {
        let rows = self.catalog.queues().map_err(internal)?;
        let Some(row) = rows.into_iter().find(|q| q.id == id) else {
            return Ok(None);
        };
        let items = self.catalog.queue_items(id).map_err(internal)?;
        Ok(Some(views::queue_view(
            &row,
            self.session_running(id),
            items,
            self.next_start(id),
        )))
    }

    pub(crate) fn emit_queue(&self, id: QueueId) {
        match self.queue_view(id) {
            Ok(Some(v)) => self.emit(Event::QueueChanged(v)),
            Ok(None) => self.emit(Event::QueueRemoved(id)),
            Err(e) => warn!(queue = id, %e, "queue view"),
        }
    }

    fn live_progress(&self) -> Vec<ProgressView> {
        self.manager
            .handles()
            .into_iter()
            .map(|(id, h)| {
                let v = h.progress.borrow().clone();
                views::progress_view(id, &v, *h.has_slot.borrow(), LIST_SPANS)
            })
            .collect()
    }

    pub fn snapshot(&self) -> ApiResult<Snapshot> {
        // Read seq first: events after it may already be reflected; clients apply
        // events idempotently.
        let seq = self.seq.load(Ordering::SeqCst);
        let facts = self.catalog.item_facts().map_err(internal)?;
        let queues_of = self.catalog.item_queues().map_err(internal)?;
        let items = self
            .catalog
            .items()
            .map_err(internal)?
            .iter()
            .map(|it| {
                let mut v = views::item_view(it, facts.get(&it.id), queues_of.get(&it.id).copied());
                v.when_done = self.when_done_of(it.id);
                v
            })
            .collect();
        let mut queues = Vec::new();
        for q in self.catalog.queues().map_err(internal)? {
            let items = self.catalog.queue_items(q.id).map_err(internal)?;
            queues.push(views::queue_view(
                &q,
                self.session_running(q.id),
                items,
                self.next_start(q.id),
            ));
        }
        let categories = self
            .catalog
            .categories()
            .map_err(internal)?
            .iter()
            .map(views::category_view)
            .collect();
        Ok(Snapshot {
            seq,
            info: self.info(),
            items,
            queues,
            categories,
            progress: self.live_progress(),
            countdown: self.countdown(),
            online: !self.is_offline(),
            global_limit: self.manager.global_limit(),
        })
    }

    // -- requests ----------------------------------------------------------------

    #[expect(clippy::too_many_lines, reason = "split in pass 3 (host services)")]
    pub async fn handle(self: &Arc<Self>, req: Request) -> ApiResult<Reply> {
        match req {
            Request::Hello { .. } => Ok(Reply::Hello(self.info())),
            Request::List => Ok(Reply::Snapshot(Box::new(self.snapshot()?))),
            Request::Probe {
                url,
                referer,
                cookies,
                user_agent,
            } => {
                let headers = crate::capture::browser_headers(
                    referer.as_deref(),
                    cookies.as_deref(),
                    user_agent.as_deref(),
                );
                self.probe(&url, headers).await.map(Reply::Probed)
            }
            Request::Capture(c) => self.capture(c),
            Request::TakeCaptures => Ok(Reply::Captures(self.take_captures())),
            Request::CaptureLinks(b) => Ok(self.capture_links(b)),
            Request::TakeLinkBatches => Ok(Reply::LinkBatches(self.take_link_batches())),
            Request::Browsers => Ok(Reply::Browsers(self.browsers())),
            Request::Diagnostics => Ok(Reply::Diagnostics(self.diagnostics())),
            Request::Autostart => {
                let on = tokio::task::spawn_blocking(rdm_platform::autostart::enabled)
                    .await
                    .map_err(internal)?;
                Ok(Reply::Value(serde_json::json!({
                    "supported": rdm_platform::autostart::supported(),
                    "on": on,
                })))
            }
            Request::SetAutostart { on } => {
                let exe = std::env::current_exe().map_err(internal)?;
                tokio::task::spawn_blocking(move || rdm_platform::autostart::set(on, &exe))
                    .await
                    .map_err(internal)?
                    .map_err(|e| {
                        err(
                            ErrorCode::Internal,
                            format!("couldn't change starting at sign-in: {e}"),
                        )
                    })?;
                Ok(Reply::Ok)
            }
            Request::SetupBrowser { id } => self.setup_browser(&id).await.map(Reply::BrowserSetup),
            Request::FreeSpace { dir } => {
                let dir = if dir.trim().is_empty() {
                    self.default_dir()
                } else {
                    std::path::PathBuf::from(dir.trim())
                };
                let free = tokio::task::spawn_blocking(move || rdm_core::storage::free_space(&dir))
                    .await
                    .ok()
                    .flatten();
                Ok(Reply::Value(serde_json::json!(free)))
            }
            Request::Add(r) => self.add(r).map(Reply::Added),
            Request::Start { ids } => {
                for id in ids {
                    self.start_item(id)?;
                }
                Ok(Reply::Ok)
            }
            Request::Pause { ids } => {
                for id in ids {
                    self.pause_item(id);
                }
                Ok(Reply::Ok)
            }
            Request::PauseAll => {
                let ids: Vec<QueueId> = self
                    .sessions
                    .lock()
                    .map(|s| s.keys().copied().collect())
                    .unwrap_or_default();
                for q in ids {
                    self.stop_queue(q);
                }
                self.manager.stop_all();
                Ok(Reply::Ok)
            }
            Request::Remove { ids, delete_files } => {
                if delete_files {
                    return Err(err(
                        ErrorCode::Unsupported,
                        "moving files to the trash isn't available yet",
                    ));
                }
                for id in ids {
                    self.remove_item(id).await?;
                }
                Ok(Reply::Ok)
            }
            Request::RemoveCompleted => {
                let done: Vec<ItemId> = self
                    .catalog
                    .items()
                    .map_err(internal)?
                    .into_iter()
                    .filter(|i| i.status == CatStatus::Completed)
                    .map(|i| i.id)
                    .collect();
                for id in done {
                    self.remove_item(id).await?;
                }
                Ok(Reply::Ok)
            }
            Request::Update { id, patch } => self.update_item(id, patch).map(|()| Reply::Ok),
            Request::SetSpeedLimit { id, limit } => {
                self.item(id)?;
                let limit = limit
                    .filter(|l| *l > 0)
                    .map(|l| l.max(rdm_core::limit::MIN_RATE));
                self.catalog
                    .set_item_speed_limit(id, limit)
                    .map_err(internal)?;
                self.manager.set_speed_limit(id, limit);
                self.emit_item(id);
                Ok(Reply::Ok)
            }
            Request::WatchDetail { id } => {
                if let Ok(mut d) = self.detail.lock() {
                    *d = id;
                }
                // Not running: send the saved segment map once (for the disk map).
                if let Some(id) = id
                    && !self.manager.is_running(id)
                    && let Some(d) = self.stored_detail(id)?
                {
                    self.emit(Event::Detail(d));
                }
                self.wake_progress.notify_one();
                Ok(Reply::Ok)
            }
            Request::CreateQueue { name, kind } => {
                let name = name.trim();
                if name.is_empty() {
                    return Err(err(ErrorCode::InvalidRequest, "a queue needs a name"));
                }
                let kind = match kind {
                    QueueKind::Download => "download",
                    QueueKind::Sync => "sync",
                };
                if self
                    .catalog
                    .queue_by_name(name)
                    .map_err(internal)?
                    .is_some()
                {
                    return Err(err(
                        ErrorCode::Conflict,
                        format!("there's already a queue called {name}"),
                    ));
                }
                let id = self
                    .catalog
                    .create_queue(name, kind)
                    .map_err(|e| err(ErrorCode::Conflict, e.to_string()))?;
                self.emit_queue(id);
                Ok(Reply::QueueCreated(id))
            }
            Request::UpdateQueue { id, patch } => self.update_queue(id, patch).map(|()| Reply::Ok),
            Request::DeleteQueue { id } => {
                let row = self.queue_row(id)?;
                if row.builtin {
                    return Err(err(
                        ErrorCode::InvalidRequest,
                        "built-in queues can't be deleted",
                    ));
                }
                let items = self.catalog.queue_items(id).map_err(internal)?;
                self.stop_queue(id);
                self.catalog.delete_queue(id).map_err(internal)?;
                self.emit(Event::QueueRemoved(id));
                for it in items {
                    self.emit_item(it);
                }
                self.sched_wake.notify_one();
                Ok(Reply::Ok)
            }
            Request::StartQueue { id } => self.start_queue(id).map(|()| Reply::Ok),
            Request::StopQueue { id } => {
                self.stop_queue(id);
                Ok(Reply::Ok)
            }
            Request::SetQueueOrder { id, ids } => {
                self.catalog.set_queue_order(id, &ids).map_err(internal)?;
                self.session_cmd(id, SessionCmd::Reorder(ids));
                self.emit_queue(id);
                Ok(Reply::Ok)
            }
            Request::MoveToQueue { ids, to } => self.move_to_queue(&ids, to).map(|()| Reply::Ok),
            Request::SetCategory(c) => {
                self.catalog
                    .set_category(&Category {
                        name: c.name,
                        extensions: c.extensions.iter().map(|e| e.to_lowercase()).collect(),
                        folder: c.folder.map(PathBuf::from),
                    })
                    .map_err(internal)?;
                let cats = self
                    .catalog
                    .categories()
                    .map_err(internal)?
                    .iter()
                    .map(views::category_view)
                    .collect();
                self.emit(Event::CategoriesChanged(cats));
                Ok(Reply::Ok)
            }
            Request::GetSetting { key } => Ok(Reply::Value(
                self.catalog
                    .setting::<serde_json::Value>(&key)
                    .map_err(internal)?
                    .unwrap_or(serde_json::Value::Null),
            )),
            Request::SetSetting { key, value } => {
                if key == MAX_CONNECTIONS_KEY
                    && !value.as_u64().is_some_and(|n| (1..=32).contains(&n))
                {
                    return Err(err(ErrorCode::InvalidRequest, "expected 1 to 32"));
                }
                if key == rdm_ipc::api::GLOBAL_LIMIT_KEY {
                    let g: rdm_ipc::api::GlobalLimit = serde_json::from_value(value.clone())
                        .map_err(|e| err(ErrorCode::InvalidRequest, e.to_string()))?;
                    if g.on && g.rate < rdm_core::limit::MIN_RATE {
                        return Err(err(ErrorCode::InvalidRequest, "the limit is too low"));
                    }
                }
                if key == MAX_TOTAL_KEY {
                    let n = value
                        .as_u64()
                        .filter(|n| (1..=64).contains(n))
                        .and_then(|n| u32::try_from(n).ok())
                        .ok_or_else(|| err(ErrorCode::InvalidRequest, "expected 1 to 64"))?;
                    self.manager.set_max_total(n);
                }
                self.catalog.set_setting(&key, &value).map_err(internal)?;
                let global = key == rdm_ipc::api::GLOBAL_LIMIT_KEY;
                self.emit(Event::SettingChanged { key, value });
                if global {
                    self.apply_global_limit();
                }
                Ok(Reply::Ok)
            }
            Request::SetGroupAction { ids, action } => {
                self.set_group_action(&ids, &action).map(|()| Reply::Ok)
            }
            Request::SetWhenDone { id, action } => {
                self.set_when_done(id, action).map(|()| Reply::Ok)
            }
            Request::CancelCountdown => {
                self.end_countdown(false);
                Ok(Reply::Ok)
            }
            Request::RunCountdownNow => {
                self.end_countdown(true);
                Ok(Reply::Ok)
            }
            Request::ShowUi {
                add_url,
                batch,
                quit,
            } => {
                self.emit(Event::ShowUi {
                    add_url,
                    batch,
                    quit,
                });
                Ok(Reply::Ok)
            }
            Request::Quit => {
                self.request_quit();
                Ok(Reply::Ok)
            }
        }
    }

    /// Detail of a download that isn't running, from its journal record.
    fn stored_detail(&self, id: ItemId) -> ApiResult<Option<DetailView>> {
        let Some(it) = self.catalog.item(id).map_err(internal)? else {
            return Ok(None);
        };
        let Some(rec) = self.catalog.load(&it.key).map_err(internal)? else {
            return Ok(None);
        };
        let facts = self.catalog.item_facts().map_err(internal)?;
        let total = facts.get(&id).and_then(|f| f.total);
        Ok(Some(views::stored_detail(id, &rec, total)))
    }

    fn new_key(&self) -> String {
        let n = self.keys.fetch_add(1, Ordering::Relaxed);
        let t = jiff::Timestamp::now().as_nanosecond();
        format!("host|{t:x}-{n}")
    }

    async fn probe(&self, url: &str, headers: Vec<(String, String)>) -> ApiResult<ProbeView> {
        let url = parse_url(url)?;
        let p = rdm_core::download::probe(&url, &headers, &self.policy())
            .await
            .map_err(|e| err(ErrorCode::Network, e.to_string()))?;
        let rules = self
            .catalog
            .effective(&Context {
                host: p.final_url.host_str().unwrap_or(""),
                file_name: &p.file_name,
                ..Context::default()
            })
            .map_err(internal)?;
        Ok(ProbeView {
            final_url: p.final_url.to_string(),
            dest_dir: rules
                .folder
                .unwrap_or_else(|| self.default_dir())
                .to_string_lossy()
                .into_owned(),
            file_name: p.file_name,
            size: p.total,
            resumable: p.resumable,
            content_type: p.content_type,
            category: rules.category,
            checksum_source: p.digest.as_ref().map(|d| {
                match d.origin {
                    rdm_core::proto::DigestOrigin::Sidecar => "checksum-file",
                    _ => "server",
                }
                .to_string()
            }),
            checksum: p
                .digest
                .map(|d| rdm_core::proto::stored_checksum(d.algo, &d.value)),
        })
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 3 (host services)")]
    pub(crate) fn add(self: &Arc<Self>, r: AddRequest) -> ApiResult<AddOutcome> {
        let url = parse_url(&r.url)?;
        let file_name = r
            .file_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(rdm_core::proto::sanitize_filename);
        let guess = file_name.clone().or_else(|| {
            rdm_core::proto::filename_from_url(&url).map(|n| rdm_core::proto::sanitize_filename(&n))
        });
        let rules = self
            .catalog
            .effective(&Context {
                host: url.host_str().unwrap_or(""),
                file_name: guess.as_deref().unwrap_or(""),
                ..Context::default()
            })
            .map_err(internal)?;
        let category = r.category.clone().or(rules.category);
        let dest_dir = r
            .dest_dir
            .as_deref()
            .map(PathBuf::from)
            .or(rules.folder)
            .unwrap_or_else(|| self.default_dir());

        let existing = self
            .catalog
            .items_by_url(url.as_str())
            .map_err(internal)?
            .last()
            .copied();
        let path_exists = guess
            .as_ref()
            .map(|n| dest_dir.join(n))
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().into_owned());
        match r.on_duplicate {
            None if existing.is_some() || path_exists.is_some() => {
                return Ok(AddOutcome::Duplicate {
                    existing,
                    path_exists,
                });
            }
            Some(DuplicateChoice::ShowExisting) => {
                if let Some(id) = existing {
                    if r.start {
                        self.start_item(id)?;
                    }
                    return Ok(AddOutcome::Existing(id));
                }
            }
            _ => {}
        }
        // "Overwrite": target exactly the name that collided, and replace that file
        // when the download finishes (the old file stays until then).
        let overwrite = r.on_duplicate == Some(DuplicateChoice::Overwrite);
        let file_name = if overwrite {
            file_name.or(guess)
        } else {
            file_name
        };

        let checksum = crate::checksum::checksum_arg(r.checksum.as_deref().unwrap_or(""))?;
        let headers = crate::capture::browser_headers(
            r.referer.as_deref(),
            r.cookies.as_deref(),
            r.user_agent.as_deref(),
        );
        let id = self
            .catalog
            .add_item(
                &NewItem {
                    url: url.to_string(),
                    dest_dir,
                    file_name,
                    headers,
                    description: r.description.filter(|d| !d.trim().is_empty()),
                    category,
                    overwrite,
                },
                &self.new_key(),
            )
            .map_err(internal)?;
        if checksum.is_some() {
            self.catalog
                .set_item_checksum(id, checksum.as_deref())
                .map_err(internal)?;
        }
        let queue = match r.queue {
            Some(q) => Some(q),
            None if !r.start => rules
                .queue
                .as_deref()
                .and_then(|n| self.catalog.queue_by_name(n).ok().flatten())
                .map(|q| q.id),
            None => None,
        };
        if let Some(q) = queue {
            self.catalog.enqueue(q, id).map_err(internal)?;
            self.session_cmd(q, SessionCmd::Add(id));
        }
        if let Some(v) = self.item_view(id)? {
            self.emit(Event::ItemAdded(v));
        }
        if let Some(q) = queue {
            self.emit_queue(q);
        }
        if r.start {
            self.start_item(id)?;
        }
        info!(item = id, url = %url, "added");
        Ok(AddOutcome::Added(id))
    }

    pub(crate) fn item(&self, id: ItemId) -> ApiResult<Item> {
        self.catalog
            .item(id)
            .map_err(internal)?
            .ok_or_else(|| not_found("download", id))
    }

    pub(crate) fn start_item(self: &Arc<Self>, id: ItemId) -> ApiResult<()> {
        let it = self.item(id)?;
        if it.status == CatStatus::Completed {
            return Ok(());
        }
        let base = self.policy();
        let policy = Policy {
            max_attempts: base.max_attempts.max(1),
            ..base
        };
        self.manager
            .start(it, SchedKind::Download, &policy, Origin::Manual);
        self.wake_progress.notify_one();
        Ok(())
    }

    fn pause_item(&self, id: ItemId) {
        if let Ok(map) = self.catalog.item_queues()
            && let Some(q) = map.get(&id)
        {
            self.session_cmd(*q, SessionCmd::Hold(id));
        }
        if !self.manager.stop(id) {
            // Not running: a queued item becomes paused so queues skip it.
            if let Ok(Some(it)) = self.catalog.item(id)
                && it.status == CatStatus::Queued
            {
                let _ = self.catalog.set_item_status(id, CatStatus::Paused, None);
                self.emit_item(id);
            }
        }
    }

    async fn remove_item(&self, id: ItemId) -> ApiResult<()> {
        let it = self.item(id)?;
        if let Ok(map) = self.catalog.item_queues()
            && let Some(q) = map.get(&id)
        {
            self.session_cmd(*q, SessionCmd::Hold(id));
        }
        if let Some(h) = self.manager.handle(id) {
            h.stop();
            let _ = tokio::time::timeout(Duration::from_secs(15), h.finished()).await;
        }
        // An unfinished download's temp file can't be resumed without its entry.
        let rec = self.catalog.load(&it.key).map_err(internal)?;
        if let Some(rec) = rec {
            if rec.state != RecordState::Completed {
                remove_part(&rec.part_path);
            }
            self.catalog.remove(&it.key).map_err(internal)?;
        }
        let queue = self
            .catalog
            .item_queues()
            .ok()
            .and_then(|m| m.get(&id).copied());
        self.catalog.remove_item(id).map_err(internal)?;
        self.forget_when_done(id);
        self.emit(Event::ItemRemoved(id));
        if let Some(q) = queue {
            self.emit_queue(q);
        }
        Ok(())
    }

    fn update_item(self: &Arc<Self>, id: ItemId, p: ItemPatch) -> ApiResult<()> {
        let it = self.item(id)?;
        // Checked first: a bad checksum changes nothing.
        let checksum = p
            .checksum
            .as_deref()
            .map(crate::checksum::checksum_arg)
            .transpose()?;
        // Same checks and the same stored form as a newly added address; one that
        // only differs in spelling from the current one is no change at all.
        let url = match &p.url {
            Some(u) => Some(parse_url(u)?.to_string()).filter(|u| *u != it.url),
            None => None,
        };
        if url.is_some() && self.manager.is_running(id) {
            return Err(err(
                ErrorCode::Conflict,
                "pause the download before changing its address",
            ));
        }
        let headers = p.referer.as_ref().map(|r| {
            let mut h: Vec<(String, String)> = it
                .headers
                .iter()
                .filter(|(k, _)| !k.eq_ignore_ascii_case("referer"))
                .cloned()
                .collect();
            if !r.trim().is_empty() {
                h.push(("Referer".into(), r.trim().into()));
            }
            h
        });
        self.catalog
            .edit_item(
                id,
                &ItemEdit {
                    url,
                    description: p.description,
                    category: p.category,
                    headers,
                    file_name: None,
                },
            )
            .map_err(internal)?;
        if let Some(c) = checksum
            && it.checksum != c
        {
            self.set_checksum(id, c.as_deref().unwrap_or(""))?;
        }
        self.emit_item(id);
        Ok(())
    }

    // -- queues --------------------------------------------------------------------

    fn session_cmd(&self, q: QueueId, c: SessionCmd) {
        if let Ok(s) = self.sessions.lock()
            && let Some(sess) = s.get(&q)
        {
            let _ = sess.ctl.send(c);
        }
    }

    fn queue_row(&self, id: QueueId) -> ApiResult<rdm_catalog::queues::QueueRow> {
        self.catalog
            .queues()
            .map_err(internal)?
            .into_iter()
            .find(|q| q.id == id)
            .ok_or_else(|| not_found("queue", id))
    }

    fn start_queue(self: &Arc<Self>, id: QueueId) -> ApiResult<()> {
        self.start_queue_at(id, None)
    }

    /// Start (or top up) a queue run. The queue's stop time applies to every run;
    /// `window_start` is the start of a synchronization window this pass continues
    /// (the stop time counts from there), `None` for a new run.
    pub(crate) fn start_queue_at(
        self: &Arc<Self>,
        id: QueueId,
        window_start: Option<jiff::Zoned>,
    ) -> ApiResult<()> {
        let row = self.queue_row(id)?;
        // Items the user paused rejoin when the queue is (re)started.
        for item in self.catalog.queue_items(id).map_err(internal)? {
            if let Ok(Some(it)) = self.catalog.item(item)
                && it.status == CatStatus::Paused
            {
                let _ = self.catalog.set_item_status(item, CatStatus::Queued, None);
                self.emit_item(item);
            }
        }
        let Ok(mut sessions) = self.sessions.lock() else {
            return Err(internal("session table unavailable"));
        };
        if let Some(sess) = sessions.get(&id) {
            for item in self.catalog.queue_items(id).map_err(internal)? {
                let _ = sess.ctl.send(SessionCmd::Add(item));
            }
            return Ok(());
        }
        let (stop_tx, stop_rx) = watch::channel(false);
        let (ctl_tx, ctl_rx) = mpsc::unbounded_channel();
        sessions.insert(
            id,
            Session {
                stop: stop_tx,
                ctl: ctl_tx,
            },
        );
        drop(sessions);
        let pass_start = jiff::Zoned::now();
        let window_start = window_start.unwrap_or_else(|| pass_start.clone());
        let sch = scheduler::schedule_of(row.schedule_json.as_deref());
        let stop_at = sch
            .as_ref()
            .and_then(|s| s.stop_after(&window_start))
            .map(|t| {
                // A stop time already behind us (late sync pass) means "stop now",
                // not "stop that long from now".
                let left = pass_start.duration_until(&t);
                let left = if left.is_negative() {
                    Duration::ZERO
                } else {
                    left.unsigned_abs()
                };
                std::time::Instant::now() + left
            });
        let opts = RunOptions {
            manager: Some(self.manager.clone()),
            stop_at,
            policy: Policy {
                max_attempts: 1,
                ..self.policy()
            },
            ..RunOptions::default()
        };
        let me = self.clone();
        let name = row.name.clone();
        let sync = row.kind == "sync";
        if let Ok(mut t) = self.timers.lock() {
            t.sync.remove(&id);
        }
        tokio::spawn(async move {
            let r = run_queue_with(me.catalog.clone(), &name, opts, stop_rx, ctl_rx).await;
            if let Ok(mut s) = me.sessions.lock() {
                s.remove(&id);
            }
            match r {
                Ok(sum) if sum.finished_naturally => {
                    // Synchronization repeats inside its window.
                    let next = sync
                        .then(|| me.catalog.queues().ok())
                        .flatten()
                        .and_then(|rows| rows.into_iter().find(|q| q.id == id))
                        .and_then(|q| scheduler::schedule_of(q.schedule_json.as_deref()))
                        .and_then(|s| s.next_sync(&pass_start, &window_start));
                    if let Some(at) = next {
                        if let Ok(mut t) = me.timers.lock() {
                            t.sync.insert(id, SyncNext { at, window_start });
                        }
                        me.sched_wake.notify_one();
                    } else {
                        let shown = views::queue_display_name(&name);
                        me.emit(Event::Notice {
                            level: NoticeLevel::Info,
                            text: format!("Queue {shown} is done"),
                            item: None,
                        });
                        me.queue_finished(shown, &sum.actions);
                    }
                }
                Ok(_) => {}
                Err(e) => me.emit(Event::Notice {
                    level: NoticeLevel::Error,
                    text: format!("Queue {} stopped: {e}", views::queue_display_name(&name)),
                    item: None,
                }),
            }
            me.emit_queue(id);
            me.sched_wake.notify_one();
        });
        self.emit_queue(id);
        self.wake_progress.notify_one();
        Ok(())
    }

    pub(crate) fn stop_queue(&self, id: QueueId) {
        if let Ok(s) = self.sessions.lock()
            && let Some(sess) = s.get(&id)
        {
            let _ = sess.stop.send(true);
        }
    }

    fn update_queue(&self, id: QueueId, p: QueuePatch) -> ApiResult<()> {
        let mut row = self
            .catalog
            .queues()
            .map_err(internal)?
            .into_iter()
            .find(|q| q.id == id)
            .ok_or_else(|| not_found("queue", id))?;
        if let Some(n) = &p.name {
            let n = n.trim();
            if n != row.name {
                if row.builtin {
                    return Err(err(
                        ErrorCode::InvalidRequest,
                        "built-in queues can't be renamed",
                    ));
                }
                if n.is_empty() {
                    return Err(err(ErrorCode::InvalidRequest, "a queue needs a name"));
                }
                if self.session_running(id) {
                    return Err(err(
                        ErrorCode::Conflict,
                        "stop the queue before renaming it",
                    ));
                }
                if self.catalog.queue_by_name(n).map_err(internal)?.is_some() {
                    return Err(err(
                        ErrorCode::Conflict,
                        format!("there's already a queue called {n}"),
                    ));
                }
                self.catalog.rename_queue(id, n).map_err(internal)?;
                row.name = n.to_string();
            }
        }
        if let Some(n) = p.max_parallel {
            row.max_parallel = n.clamp(1, 64);
        }
        if let Some(c) = p.retry_cap {
            row.retry_cap = c;
        }
        if let Some(s) = p.schedule {
            row.schedule_json = s.map(|v| v.to_string());
        }
        let mut takes_when_done = false;
        if let Some(a) = p.actions {
            row.actions_json = a.to_string();
            takes_when_done = crate::after::has_exclusive(&row.actions_json);
            if takes_when_done {
                let a: Option<rdm_ipc::api::WhenDone> = serde_json::from_str::<
                    Vec<rdm_sched::actions::CompletionAction>,
                >(&row.actions_json)
                .ok()
                .and_then(|v| crate::after::from_plan(&rdm_sched::actions::plan(&v)).0);
                self.check_supported_pub(a)?;
            }
        }
        if let Some(s) = &row.schedule_json
            && serde_json::from_str::<rdm_sched::schedule::Schedule>(s).is_err()
        {
            return Err(err(ErrorCode::InvalidRequest, "not a valid schedule"));
        }
        self.catalog.update_queue(&row).map_err(internal)?;
        if takes_when_done {
            // One "when done" action at a time: this queue now holds it.
            self.clear_when_done_except(None, Some(id));
        }
        self.emit_queue(id);
        self.sched_wake.notify_one();
        Ok(())
    }

    fn move_to_queue(&self, ids: &[ItemId], to: Option<QueueId>) -> ApiResult<()> {
        let before = self.catalog.item_queues().map_err(internal)?;
        let mut touched: Vec<QueueId> = Vec::new();
        for id in ids {
            if let Some(q) = before.get(id) {
                self.session_cmd(*q, SessionCmd::Hold(*id));
                touched.push(*q);
            }
            match to {
                Some(q) => {
                    self.catalog.enqueue(q, *id).map_err(internal)?;
                    self.session_cmd(q, SessionCmd::Add(*id));
                    touched.push(q);
                }
                None => self.catalog.dequeue(*id).map_err(internal)?,
            }
            self.emit_item(*id);
        }
        touched.sort_unstable();
        touched.dedup();
        for q in touched {
            self.emit_queue(q);
        }
        Ok(())
    }
}

impl Host {
    /// For the About page in Options: version, memory and folders.
    pub fn diagnostics(&self) -> rdm_ipc::api::DiagnosticsView {
        use rdm_core::storage::io_gate;
        let mem = rdm_platform::process::memory();
        let path = |p: &Option<PathBuf>| p.as_ref().map(|p| p.display().to_string());
        rdm_ipc::api::DiagnosticsView {
            version: env!("CARGO_PKG_VERSION").into(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            uptime_secs: self.started.elapsed().as_secs(),
            resident_bytes: mem.map(|m| m.resident),
            private_bytes: mem.map(|m| m.private),
            threads: mem.and_then(|m| m.threads),
            buffer_bytes: io_gate::buffered_bytes(),
            buffer_budget_bytes: u64::from(io_gate::BUFFER_BUDGET_MIB) << 20,
            running: self.manager.handles().len(),
            state_dir: path(&self.cfg.state_dir),
            log_file: path(&self.cfg.log_file),
        }
    }
}

fn remove_part(path: &Path) {
    match rdm_core::storage::remove_owned_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => warn!(path = %path.display(), %e, "could not remove the temporary file"),
    }
}

/// Mirror manager events into API events.
async fn manager_events(host: Arc<Host>) {
    let mut rx = host.manager.subscribe();
    loop {
        match rx.recv().await {
            Ok(ManagerEvent::Started { id, .. }) => {
                host.wake_progress.notify_one();
                host.update_activity();
                host.emit_item(id);
            }
            Ok(ManagerEvent::Active { id }) => host.emit_item(id),
            Ok(ManagerEvent::Finished {
                id,
                done,
                origin,
                replaced,
            }) => {
                // A run replaced by a new one (resumed while it was still pausing)
                // leaves the item live: its progress simply carries on.
                if !replaced {
                    host.emit_idle(id);
                }
                host.update_activity();
                let completed = matches!(done, Done::Finished(ItemOutcome::Completed, _));
                if completed {
                    // Cleared before the item is published, so no client sees an
                    // action that is about to run.
                    host.item_completed(id);
                }
                host.emit_item(id);
                match done {
                    Done::Finished(ItemOutcome::Completed, _) => host.emit(Event::Finished {
                        id,
                        by_queue: origin == Origin::Queue,
                    }),
                    Done::Finished(ItemOutcome::Permanent, Some(e)) if origin == Origin::Manual => {
                        host.emit(Event::Notice {
                            level: NoticeLevel::Error,
                            text: e,
                            item: Some(id),
                        });
                    }
                    _ => {}
                }
            }
            Ok(ManagerEvent::Changed { id, queue }) => {
                host.emit_item(id);
                if let Some(q) = queue {
                    host.emit_queue(q);
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                // Ends may have been missed: forget what was published for items
                // that no longer run; clients reload everything.
                if let Ok(mut live) = host.live.lock() {
                    live.retain(|id, _| host.manager.is_running(*id));
                }
                host.emit(Event::Resync);
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

/// Publish live progress at most 5 times a second while anything runs; rest
/// otherwise.
async fn progress_fan_in(host: Arc<Host>) {
    // Per item: the run being averaged, when it was first seen, bytes it had then.
    let mut avg: HashMap<ItemId, (u64, std::time::Instant, u64)> = HashMap::new();
    loop {
        if host.manager.handles().is_empty() {
            avg.clear();
            host.wake_progress.notified().await;
            continue;
        }
        tokio::time::sleep(PROGRESS_EVERY).await;
        let handles = host.manager.handles();
        let watched = host.detail.lock().ok().and_then(|d| *d);
        avg.retain(|id, _| handles.iter().any(|(h, _)| h == id));
        let mut views = Vec::with_capacity(handles.len());
        for (id, h) in &handles {
            let v = h.progress.borrow().clone();
            let slot = *h.has_slot.borrow();
            let pv = views::progress_view(*id, &v, slot, LIST_SPANS);
            let detail = (watched == Some(*id)).then(|| {
                let start =
                    avg.entry(*id)
                        .or_insert((h.run, std::time::Instant::now(), v.received));
                if start.0 != h.run {
                    *start = (h.run, std::time::Instant::now(), v.received);
                }
                let secs = start.1.elapsed().as_secs_f64();
                let avg_speed = if secs > 0.5 {
                    v.received.saturating_sub(start.2) as f64 / secs
                } else {
                    pv.speed
                };
                DetailView {
                    progress: views::progress_view(*id, &v, slot, views::DETAIL_SPANS),
                    connections: views::connections(&v),
                    avg_speed,
                }
            });
            views.push((*id, h.run, pv, detail));
        }
        host.publish_progress(views);
    }
}
