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
#![expect(
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    reason = "item ids are i64 in the catalog and u64 in the runner; one id type fixes this"
)]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rdm_catalog::Catalog;
use rdm_catalog::queues::{Item, ItemStatus};
use rdm_core::download::{Phase, Policy};
use rdm_core::journal::{Journal, JournalError, RecordState};
use tokio::sync::{mpsc, watch};
use tracing::info;

use crate::actions::{ActionPlan, CompletionAction, plan};
use crate::manager::{Done, Handle, Manager, Origin, UNLIMITED};
use crate::queue::{Command, ItemId, ItemOutcome, QueueConfig, QueueKind, QueueRunner, StopReason};
use crate::quota::Quota;
pub use crate::quota::{QUOTA_KEY, QUOTA_WINDOW_KEY};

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
    /// Shared download manager (global cap, no double runs). `None`: a private one
    /// without a global cap (standalone `rdm-cli queue run`).
    pub manager: Option<Arc<Manager>>,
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
            manager: None,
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
    handle: Handle,
    last_received: u64,
}

fn unix_now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// Live edits to a running queue session (from the host).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCmd {
    /// Take the item out of this run (the user paused it or moved it away); a
    /// running download is paused. Queue membership in the catalog is unchanged.
    Hold(i64),
    /// The item was added to the queue (or the user resumed the queue): run it.
    Add(i64),
    /// New order (ids not in the session are ignored).
    Reorder(Vec<i64>),
}

/// [`run_queue_with`] without live edits.
pub async fn run_queue(
    catalog: Arc<Catalog>,
    queue_name: &str,
    opts: RunOptions,
    stop: watch::Receiver<bool>,
) -> Result<RunSummary, ServiceError> {
    let (_tx, rx) = mpsc::unbounded_channel();
    run_queue_with(catalog, queue_name, opts, stop, rx).await
}

/// Run the named queue until it finishes, is stopped (`stop` set to true), reaches
/// `opts.stop_at`, or the quota blocks longer than `opts.max_quota_wait`.
#[expect(clippy::too_many_lines, reason = "split in pass 3 (host services)")]
pub async fn run_queue_with(
    catalog: Arc<Catalog>,
    queue_name: &str,
    opts: RunOptions,
    mut stop: watch::Receiver<bool>,
    mut ctl: mpsc::UnboundedReceiver<SessionCmd>,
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
    // `quota off` stores null. Re-read while running: the limit can be changed or
    // turned off at any time, also while it holds this queue back.
    let mut quota: Option<Quota> = catalog.setting::<Option<Quota>>(QUOTA_KEY)?.flatten();
    let mut quota_read = Instant::now();
    // The usage window is the manager's: every session counts into the same one.
    let manager = opts
        .manager
        .clone()
        .unwrap_or_else(|| Manager::new(catalog.clone(), UNLIMITED));

    let (done_tx, mut done_rx) = mpsc::channel::<(ItemId, u64, Done)>(64);
    let mut active: HashMap<ItemId, Active> = HashMap::new();
    let mut summary = RunSummary::default();
    let mut quota_until: Option<i64> = None;
    let mut held = false;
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
                    // Runs through the manager: waits for a global slot, and joins
                    // the existing run if the item is already downloading.
                    // Quota baseline: bytes this download already had (resumed, or
                    // joined while running) were counted when they arrived.
                    let on_disk = catalog
                        .load(&it.key)?
                        .filter(|r| r.state != RecordState::Completed)
                        .map_or(0, |r| r.durable_bytes());
                    let handle = manager.start(it, kind, &opts.policy, Origin::Queue);
                    // A run this session just paused may still be writing out its
                    // last bytes: what was counted for it stays counted.
                    let counted = active.get(&id).map_or(0, |a| a.last_received);
                    let last_received = on_disk.max(counted).max(handle.progress.borrow().received);
                    let (h, tx) = (handle.clone(), done_tx.clone());
                    tokio::spawn(async move {
                        let d = h.finished().await;
                        let _ = tx.send((id, h.run, d)).await;
                    });
                    active.insert(
                        id,
                        Active {
                            handle,
                            last_received,
                        },
                    );
                }
                Command::Pause(id) => {
                    if let Some(a) = active.get(&id) {
                        a.handle.stop();
                    }
                }
                Command::Finished { run_actions } => {
                    summary.finished_naturally = run_actions && stopping.is_none() && !held;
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
            Some((id, run, done)) = done_rx.recv() => {
                // Only the run this session is waiting on counts: an earlier run of
                // the item (paused, then started again) reports its end here too.
                if active.get(&id).is_none_or(|a| a.handle.run != run) {
                    continue;
                }
                active.remove(&id);
                let item_id = id as i64;
                // The manager has already recorded the item's status.
                let outcome = match done {
                    Done::Unchanged => {
                        summary.unchanged.push(item_id);
                        ItemOutcome::Completed
                    }
                    Done::Finished(o, err) => {
                        match o {
                            ItemOutcome::Completed => summary.completed.push(item_id),
                            ItemOutcome::Permanent => {
                                summary.failed.push((item_id, err.unwrap_or_default()));
                            }
                            ItemOutcome::Paused | ItemOutcome::Transient => {}
                        }
                        o
                    }
                };
                cmds.extend(runner.on_finished(id, outcome, Instant::now()));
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
                manager.touch(item_id, Some(row.id));
            }
            _ = tick.tick() => {
                let now = unix_now();
                if quota_read.elapsed() >= Duration::from_secs(1) {
                    quota = catalog.setting::<Option<Quota>>(QUOTA_KEY)?.flatten();
                    quota_read = Instant::now();
                }
                // Quota accounting from progress.
                let mut got = 0u64;
                for a in active.values_mut() {
                    let v = a.handle.progress.borrow();
                    if v.received >= a.last_received {
                        got = got.saturating_add(v.received - a.last_received);
                        a.last_received = v.received;
                    } else if v.phase == Phase::Downloading {
                        // Restarted from an earlier point (the file changed, or more
                        // was kept than could be resumed): count on from there.
                        a.last_received = v.received;
                    }
                }
                manager.quota_record(now, got, quota.as_ref());
                let blocked = quota
                    .as_ref()
                    .and_then(|q| manager.quota_blocked_until(q, now));
                match (quota_until, blocked) {
                    (None, Some(until)) => {
                        info!(until, "download limit reached; pausing the queue");
                        if opts.max_quota_wait.is_some_and(|w| until - now > w.as_secs() as i64) {
                            summary.stopped = Some(format!("download limit reached until unix time {until}"));
                            stopping = Some(StopReason::Condition);
                        }
                        cmds.extend(runner.stop(StopReason::Condition));
                        quota_until = Some(until);
                    }
                    // Also when the limit was raised or turned off meanwhile.
                    (Some(_), None) if stopping.is_none() => {
                        info!("download limit no longer reached; resuming the queue");
                        quota_until = None;
                        cmds.extend(runner.start(Instant::now()));
                    }
                    (Some(_), Some(until)) => quota_until = Some(until),
                    _ => {}
                }
                if stopping.is_some() {
                    quota_until = None;
                }
                if last_persist.elapsed() >= Duration::from_secs(10) {
                    manager.quota_persist()?;
                    last_persist = Instant::now();
                }
                if stopping.is_none() && opts.stop_at.is_some_and(|t| Instant::now() >= t) {
                    summary.stopped = Some("scheduled stop time reached".into());
                    stopping = Some(StopReason::Scheduled);
                    cmds.extend(runner.stop(StopReason::Scheduled));
                    quota_until = None;
                }
                if stopping.is_none() && quota_until.is_none() {
                    // Retry delays expiring.
                    if runner.next_wakeup().is_some_and(|t| t <= Instant::now()) {
                        cmds.extend(runner.tick(Instant::now()));
                    }
                }
            }
            Some(c) = ctl.recv() => {
                match c {
                    SessionCmd::Hold(id) => {
                        // The held item may have been the last one: re-tick so the
                        // run can end. Such an end isn't a natural drain (the item is
                        // still in the queue), so completion actions don't run.
                        held = true;
                        cmds.extend(runner.remove(id as ItemId));
                        cmds.extend(runner.tick(Instant::now()));
                    }
                    SessionCmd::Add(id) => {
                        if let Some(it) = catalog.item(id)? {
                            let done_download = kind == QueueKind::Download && it.status == ItemStatus::Completed;
                            if !done_download {
                                runner.reset(id as ItemId);
                                items.insert(id as ItemId, it);
                                if stopping.is_none() && quota_until.is_none() {
                                    cmds.extend(runner.tick(Instant::now()));
                                }
                            }
                        }
                    }
                    SessionCmd::Reorder(order) => {
                        for (i, id) in order.iter().enumerate() {
                            runner.move_to(*id as ItemId, i);
                        }
                    }
                }
            }
            r = stop.changed(), if stopping.is_none() => {
                if r.is_err() || *stop.borrow() {
                    summary.stopped = Some("stopped by the user".into());
                    stopping = Some(StopReason::Manual);
                    cmds.extend(runner.stop(StopReason::Manual));
                    quota_until = None;
                }
            }
        }
    }
    manager.quota_persist()?;
    Ok(summary)
}
