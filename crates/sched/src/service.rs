//! Runs a catalog queue with real downloads. The decisions come from the pure
//! [`QueueRunner`]; this module only executes them and keeps the catalog in sync.
//!
//! - Download queues: completed items leave the queue.
//! - Sync queues: each pass checks finished items with a conditional request and
//!   re-downloads (overwriting the file this item produced) only when it changed.
//! - Quota: bytes are counted from progress; at the limit, active downloads pause and
//!   the queue resumes when the sliding window frees up.
//! - A scheduled stop or a manual stop pauses everything; completion actions are
//!   returned only for a natural finish.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rdm_catalog::Catalog;
use rdm_catalog::queues::{Item, ItemStatus};
use rdm_catalog::rules::Context;
use rdm_core::download::{
    self, DownloadError, DownloadRequest, DownloadView, Outcome, Policy, RemoteState, check_remote,
};
use rdm_core::journal::{Journal, JournalError, RecordState};
use tokio::sync::{mpsc, watch};
use tracing::info;
use url::Url;

use crate::actions::{ActionPlan, CompletionAction, plan};
use crate::queue::{Command, ItemId, ItemOutcome, QueueConfig, QueueKind, QueueRunner, StopReason};
use crate::quota::{Quota, QuotaWindow};

/// Settings keys.
pub const QUOTA_KEY: &str = "quota";
pub const QUOTA_WINDOW_KEY: &str = "quota_window";

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("no queue named {0:?}")]
    NoQueue(String),
    #[error(transparent)]
    Catalog(#[from] JournalError),
    #[error("bad queue configuration: {0}")]
    Config(String),
}

/// How the run should behave.
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// Base policy for every download (site rules refine it per item).
    pub policy: Policy,
    /// Stop (paused, no completion actions) at this instant.
    pub stop_at: Option<Instant>,
    /// Override the queue's parallelism.
    pub max_parallel: Option<u32>,
    /// If the quota blocks for longer than this, return instead of waiting.
    pub max_quota_wait: Option<Duration>,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            policy: Policy {
                max_attempts: 1,
                ..Policy::default()
            },
            stop_at: None,
            max_parallel: None,
            max_quota_wait: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunSummary {
    pub completed: Vec<i64>,
    pub unchanged: Vec<i64>,
    pub failed: Vec<(i64, String)>,
    /// True only when the queue drained by itself.
    pub finished_naturally: bool,
    /// Why the run ended otherwise.
    pub stopped: Option<String>,
    /// Completion actions to execute (only for a natural finish).
    pub actions: ActionPlan,
}

struct Active {
    stop: watch::Sender<bool>,
    progress: watch::Receiver<DownloadView>,
    last_received: u64,
}

enum Done {
    Finished(ItemOutcome, Option<String>),
    /// Sync pass: the remote is unchanged; nothing was downloaded.
    Unchanged,
}

fn classify(e: &DownloadError) -> ItemOutcome {
    match e {
        e if e.is_transient() => ItemOutcome::Transient,
        DownloadError::RetriesExhausted { .. } | DownloadError::Stalled(_) => {
            ItemOutcome::Transient
        }
        _ => ItemOutcome::Permanent,
    }
}

fn unix_now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// Run the named queue until it finishes, is stopped (`stop` set to true), reaches
/// `opts.stop_at`, or the quota blocks longer than `opts.max_quota_wait`.
pub async fn run_queue(
    catalog: Arc<Catalog>,
    queue_name: &str,
    opts: RunOptions,
    mut stop: watch::Receiver<bool>,
) -> Result<RunSummary, ServiceError> {
    let row = catalog
        .queue_by_name(queue_name)?
        .ok_or_else(|| ServiceError::NoQueue(queue_name.into()))?;
    let kind = if row.kind == "sync" {
        QueueKind::Sync
    } else {
        QueueKind::Download
    };
    let actions: Vec<CompletionAction> =
        serde_json::from_str(&row.actions_json).map_err(|e| ServiceError::Config(e.to_string()))?;
    let mut runner = QueueRunner::new(QueueConfig {
        kind,
        max_parallel: opts.max_parallel.unwrap_or(row.max_parallel),
        retry_cap: row.retry_cap,
    });
    let mut items: HashMap<ItemId, Item> = HashMap::new();
    for id in catalog.queue_items(row.id)? {
        let Some(it) = catalog.item(id)? else {
            continue;
        };
        if kind == QueueKind::Download && it.status == ItemStatus::Completed {
            continue;
        }
        runner.push(id as ItemId);
        items.insert(id as ItemId, it);
    }
    // `quota off` stores null.
    let quota: Option<Quota> = catalog.setting::<Option<Quota>>(QUOTA_KEY)?.flatten();
    let mut window: QuotaWindow = catalog.setting(QUOTA_WINDOW_KEY)?.unwrap_or_default();
    let journal: Arc<dyn Journal> = catalog.clone();

    let (done_tx, mut done_rx) = mpsc::channel::<(ItemId, Done)>(64);
    let mut active: HashMap<ItemId, Active> = HashMap::new();
    let mut summary = RunSummary::default();
    let mut quota_until: Option<i64> = None;
    let mut stopping: Option<StopReason> = None;
    let mut last_persist = Instant::now();
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut cmds = if kind == QueueKind::Sync {
        runner.begin_sync_pass(Instant::now())
    } else {
        runner.start(Instant::now())
    };
    loop {
        for c in std::mem::take(&mut cmds) {
            match c {
                Command::Start(id) => {
                    let Some(it) = items.get(&id).cloned() else {
                        continue;
                    };
                    catalog.set_item_status(it.id, ItemStatus::Downloading, None)?;
                    let a = spawn_item(&catalog, &journal, it, kind, &opts.policy, done_tx.clone());
                    active.insert(id, a);
                }
                Command::Pause(id) => {
                    if let Some(a) = active.get(&id) {
                        let _ = a.stop.send(true);
                    }
                }
                Command::Finished { run_actions } => {
                    summary.finished_naturally = run_actions && stopping.is_none();
                    if summary.finished_naturally {
                        summary.actions = plan(&actions);
                    }
                }
            }
        }
        if !runner.is_running() && active.is_empty() && quota_until.is_none() {
            break;
        }

        tokio::select! {
            Some((id, done)) = done_rx.recv() => {
                active.remove(&id);
                let item_id = id as i64;
                let outcome = match done {
                    Done::Unchanged => {
                        summary.unchanged.push(item_id);
                        catalog.set_item_status(item_id, ItemStatus::Completed, None)?;
                        ItemOutcome::Completed
                    }
                    Done::Finished(o, err) => {
                        let status = match o {
                            ItemOutcome::Completed => {
                                summary.completed.push(item_id);
                                ItemStatus::Completed
                            }
                            ItemOutcome::Paused => ItemStatus::Paused,
                            ItemOutcome::Transient => ItemStatus::Queued,
                            ItemOutcome::Permanent => {
                                summary.failed.push((item_id, err.clone().unwrap_or_default()));
                                ItemStatus::Failed
                            }
                        };
                        catalog.set_item_status(item_id, status, err.as_deref())?;
                        o
                    }
                };
                cmds = runner.on_finished(id, outcome, Instant::now());
                // Mirror the runner into the catalog: completed items leave a download
                // queue; a failed item's move to the end of the queue is persisted.
                if kind == QueueKind::Download && outcome == ItemOutcome::Completed {
                    catalog.dequeue(item_id)?;
                }
                let order: Vec<i64> = runner.order().map(|x| x as i64).collect();
                catalog.set_queue_order(row.id, &order)?;
                if runner.state(id) == Some(crate::queue::ItemState::Failed) && outcome == ItemOutcome::Transient {
                    catalog.set_item_status(item_id, ItemStatus::Failed, Some("retry limit reached"))?;
                    summary.failed.push((item_id, "retry limit reached".into()));
                }
            }
            _ = tick.tick() => {
                let now = unix_now();
                // Quota accounting from progress.
                for a in active.values_mut() {
                    let r = a.progress.borrow().received;
                    window.record(now, r.saturating_sub(a.last_received));
                    a.last_received = r;
                }
                if let Some(q) = &quota {
                    match (quota_until, window.blocked_until(q, now)) {
                        (None, Some(until)) => {
                            info!(until, "download limit reached; pausing the queue");
                            if opts.max_quota_wait.is_some_and(|w| until - now > w.as_secs() as i64) {
                                summary.stopped = Some(format!("download limit reached until unix time {until}"));
                                stopping = Some(StopReason::Condition);
                            }
                            cmds = runner.stop(StopReason::Condition);
                            quota_until = Some(until);
                        }
                        (Some(_), None) if stopping.is_none() => {
                            info!("download limit window freed; resuming the queue");
                            quota_until = None;
                            cmds = runner.start(Instant::now());
                        }
                        _ => {}
                    }
                    if stopping.is_some() {
                        quota_until = None;
                    }
                }
                if last_persist.elapsed() >= Duration::from_secs(10) {
                    catalog.set_setting(QUOTA_WINDOW_KEY, &window)?;
                    last_persist = Instant::now();
                }
                if stopping.is_none() && opts.stop_at.is_some_and(|t| Instant::now() >= t) {
                    summary.stopped = Some("scheduled stop time reached".into());
                    stopping = Some(StopReason::Scheduled);
                    cmds = runner.stop(StopReason::Scheduled);
                    quota_until = None;
                }
                if stopping.is_none() && quota_until.is_none() {
                    // Retry delays expiring.
                    if runner.next_wakeup().is_some_and(|t| t <= Instant::now()) {
                        cmds = runner.tick(Instant::now());
                    }
                }
            }
            r = stop.changed(), if stopping.is_none() => {
                if r.is_err() || *stop.borrow() {
                    summary.stopped = Some("stopped by the user".into());
                    stopping = Some(StopReason::Manual);
                    cmds = runner.stop(StopReason::Manual);
                    quota_until = None;
                }
            }
        }
    }
    catalog.set_setting(QUOTA_WINDOW_KEY, &window)?;
    Ok(summary)
}

fn spawn_item(
    catalog: &Arc<Catalog>,
    journal: &Arc<dyn Journal>,
    it: Item,
    kind: QueueKind,
    base: &Policy,
    done: mpsc::Sender<(ItemId, Done)>,
) -> Active {
    let (stop_tx, stop_rx) = watch::channel(false);
    let (ptx, prx) = watch::channel(DownloadView::default());
    let mut policy = base.clone();
    // Pre-probe site rules (host, extension, origin).
    if let Ok(url) = Url::parse(&it.url) {
        let name = it
            .file_name
            .clone()
            .or_else(|| rdm_core::proto::filename_from_url(&url))
            .unwrap_or_default();
        let cx = Context {
            host: url.host_str().unwrap_or(""),
            file_name: &name,
            ..Context::default()
        };
        if let Ok(a) = catalog.effective(&cx) {
            if let Some(n) = a.max_connections {
                policy.max_connections = n.clamp(1, 32);
            }
            if let Some(ua) = a.user_agent {
                policy.user_agent = ua;
            }
        }
    }
    let journal = journal.clone();
    let id = it.id as ItemId;
    tokio::spawn(async move {
        let result = run_item(it, kind, policy, journal, ptx, stop_rx).await;
        let _ = done.send((id, result)).await;
    });
    Active {
        stop: stop_tx,
        progress: prx,
        last_received: 0,
    }
}

async fn run_item(
    it: Item,
    kind: QueueKind,
    mut policy: Policy,
    journal: Arc<dyn Journal>,
    progress: watch::Sender<DownloadView>,
    stop: watch::Receiver<bool>,
) -> Done {
    let url = match Url::parse(&it.url) {
        Ok(u) => u,
        Err(e) => return Done::Finished(ItemOutcome::Permanent, Some(format!("invalid URL: {e}"))),
    };
    let mut file_name = it.file_name.clone();
    if kind == QueueKind::Sync {
        // Already downloaded before? Check cheaply and only re-download if changed.
        let rec = {
            let (j, k) = (journal.clone(), it.key.clone());
            tokio::task::spawn_blocking(move || j.load(&k))
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
        };
        if let Some(rec) = rec.filter(|r| r.state == RecordState::Completed && r.dest_path.exists())
        {
            match check_remote(&url, &it.headers, &rec.identity, &policy).await {
                Ok(RemoteState::Unchanged) => return Done::Unchanged,
                Ok(RemoteState::Changed(why)) => {
                    info!(item = it.id, why, "remote changed; re-downloading");
                    // Replace the file this item produced (and only that file).
                    file_name = rec
                        .dest_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned());
                    policy.overwrite = true;
                    let (j, k) = (journal.clone(), it.key.clone());
                    let _ = tokio::task::spawn_blocking(move || j.remove(&k)).await;
                }
                Err(e) => return Done::Finished(classify(&e), Some(e.to_string())),
            }
        }
    }
    let req = DownloadRequest {
        key: it.key.clone(),
        url,
        dest_dir: PathBuf::from(&it.dest_dir),
        file_name,
        headers: it.headers.clone(),
        expected_sha256: None,
    };
    match download::run(req, policy, journal, progress, stop).await {
        Ok(Outcome::Completed(_)) => Done::Finished(ItemOutcome::Completed, None),
        Ok(Outcome::Paused { .. }) => Done::Finished(ItemOutcome::Paused, None),
        Err(e) => {
            tracing::debug!(item = it.id, %e, "queue item failed");
            Done::Finished(classify(&e), Some(e.to_string()))
        }
    }
}
