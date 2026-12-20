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
use std::sync::Arc;
use std::time::{Duration, Instant};

use rdm_catalog::Db;
use rdm_catalog::queues::{Item, ItemStatus};
use rdm_core::download::{Phase, Policy};
use rdm_core::journal::{Journal, JournalError, RecordState};
use rdm_model::QueueId;
use tokio::sync::{mpsc, watch};
use tracing::info;

use crate::actions::{ActionPlan, CompletionAction, plan};
use crate::manager::{Done, Handle, Manager, Origin, UNLIMITED};
use crate::queue::{Command, ItemId, ItemOutcome, QueueConfig, QueueKind, QueueRunner, StopReason};
pub use crate::quota::QUOTA_WINDOW_KEY;
use crate::quota::Quota;

/// Why a queue run couldn't start.
#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    /// There's no queue with this name.
    #[error("no queue named {0:?}")]
    NoQueue(String),
    /// The catalog failed.
    #[error(transparent)]
    Catalog(#[from] JournalError),
    /// The queue's stored settings can't be read.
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

/// How a queue run ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunSummary {
    /// Downloads that completed.
    pub completed: Vec<ItemId>,
    /// Synchronization downloads whose file hadn't changed.
    pub unchanged: Vec<ItemId>,
    /// Downloads that failed for good, with why.
    pub failed: Vec<(ItemId, String)>,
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
    Hold(ItemId),
    /// The item was added to the queue (or the user resumed the queue): run it.
    Add(ItemId),
    /// New order (ids not in the session are ignored).
    Reorder(Vec<ItemId>),
}

/// [`run_queue_with`] without live edits.
pub async fn run_queue(
    db: Db,
    queue_name: &str,
    opts: RunOptions,
    stop: watch::Receiver<bool>,
) -> Result<RunSummary, ServiceError> {
    let (_tx, rx) = mpsc::unbounded_channel();
    run_queue_with(db, queue_name, opts, stop, rx).await
}

/// Run the named queue until it finishes, is stopped (`stop` set to true), reaches
/// `opts.stop_at`, or the quota blocks longer than `opts.max_quota_wait`.
pub async fn run_queue_with(
    db: Db,
    queue_name: &str,
    opts: RunOptions,
    mut stop: watch::Receiver<bool>,
    mut ctl: mpsc::UnboundedReceiver<SessionCmd>,
) -> Result<RunSummary, ServiceError> {
    let (done_tx, mut done_rx) = mpsc::channel::<(ItemId, u64, Done)>(64);
    let mut s = Session::load(db, queue_name, opts, done_tx).await?;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        s.execute().await?;
        if !s.runner.is_running() && s.active.is_empty() && s.quota_until.is_none() {
            break;
        }
        tokio::select! {
            Some((id, run, done)) = done_rx.recv() => s.on_done(id, run, done).await?,
            _ = tick.tick() => s.on_tick().await?,
            Some(c) = ctl.recv() => s.on_cmd(c).await?,
            r = stop.changed(), if s.stopping.is_none() => {
                if r.is_err() || *stop.borrow() {
                    s.stop(StopReason::Manual, "stopped by the user");
                }
            }
        }
    }
    s.manager.quota_persist().await?;
    Ok(s.summary)
}

/// One run of a queue: the runner's decisions, the downloads it started, and
/// what the run did so far.
struct Session {
    db: Db,
    manager: Arc<Manager>,
    opts: RunOptions,
    queue: QueueId,
    kind: QueueKind,
    actions: Vec<CompletionAction>,
    runner: QueueRunner,
    items: HashMap<ItemId, Item>,
    /// `quota off` stores null. Re-read while running: the limit can be changed
    /// or turned off at any time, also while it holds this queue back.
    quota: Option<Quota>,
    quota_read: Instant,
    quota_until: Option<i64>,
    done_tx: mpsc::Sender<(ItemId, u64, Done)>,
    active: HashMap<ItemId, Active>,
    summary: RunSummary,
    held: bool,
    stopping: Option<StopReason>,
    last_persist: Instant,
    /// The runner's commands not carried out yet.
    cmds: Vec<Command>,
}

async fn read_quota(db: &Db) -> Result<Option<Quota>, JournalError> {
    db.call(|c| Ok(c.settings()?.quota)).await
}

impl Session {
    async fn load(
        db: Db,
        queue_name: &str,
        opts: RunOptions,
        done_tx: mpsc::Sender<(ItemId, u64, Done)>,
    ) -> Result<Self, ServiceError> {
        let name = queue_name.to_string();
        let (row, members) = db
            .call(move |c| {
                let Some(row) = c.queue_by_name(&name)? else {
                    return Ok((None, Vec::new()));
                };
                let mut members = Vec::new();
                for id in c.queue_items(row.id)? {
                    if let Some(it) = c.item(id)? {
                        members.push(it);
                    }
                }
                Ok((Some(row), members))
            })
            .await?;
        let row = row.ok_or_else(|| ServiceError::NoQueue(queue_name.into()))?;
        let kind = row.kind;
        let actions: Vec<CompletionAction> = serde_json::from_str(&row.actions_json)
            .map_err(|e| ServiceError::Config(e.to_string()))?;
        let mut runner = QueueRunner::new(QueueConfig {
            kind,
            max_parallel: opts.max_parallel.unwrap_or(row.max_parallel),
            retry_cap: row.retry_cap,
        });
        let mut items = HashMap::new();
        for it in members {
            if kind == QueueKind::Download && it.status == ItemStatus::Completed {
                continue;
            }
            runner.push(it.id);
            items.insert(it.id, it);
        }
        let quota = read_quota(&db).await?;
        // The usage window is the manager's: every session counts into the same one.
        let manager = match opts.manager.clone() {
            Some(m) => m,
            None => Manager::new(db.clone(), UNLIMITED).await,
        };
        let cmds = if kind == QueueKind::Sync {
            runner.begin_sync_pass(Instant::now())
        } else {
            runner.start(Instant::now())
        };
        Ok(Self {
            db,
            manager,
            opts,
            queue: row.id,
            kind,
            actions,
            runner,
            items,
            quota,
            quota_read: Instant::now(),
            quota_until: None,
            done_tx,
            active: HashMap::new(),
            summary: RunSummary::default(),
            held: false,
            stopping: None,
            last_persist: Instant::now(),
            cmds,
        })
    }

    /// Carry out the runner's commands.
    async fn execute(&mut self) -> Result<(), ServiceError> {
        for c in std::mem::take(&mut self.cmds) {
            match c {
                Command::Start(id) => self.start(id).await?,
                Command::Pause(id) => {
                    if let Some(a) = self.active.get(&id) {
                        a.handle.stop();
                    }
                }
                Command::Finished { run_actions } => {
                    self.summary.finished_naturally =
                        run_actions && self.stopping.is_none() && !self.held;
                    if self.summary.finished_naturally {
                        self.summary.actions = plan(&self.actions);
                    }
                }
            }
        }
        Ok(())
    }

    /// Runs through the manager: waits for a global slot, and joins the existing
    /// run if the item is already downloading.
    async fn start(&mut self, id: ItemId) -> Result<(), ServiceError> {
        let Some(it) = self.items.get(&id).cloned() else {
            return Ok(());
        };
        // Quota baseline: bytes this download already had (resumed, or joined
        // while running) were counted when they arrived.
        let key = it.key.clone();
        let on_disk = self
            .db
            .call(move |c| c.load(&key))
            .await?
            .filter(|r| r.state != RecordState::Completed)
            .map_or(0, |r| r.durable_bytes());
        let handle = self
            .manager
            .start(it, self.kind, &self.opts.policy, Origin::Queue);
        // A run this session just paused may still be writing out its last bytes:
        // what was counted for it stays counted.
        let counted = self.active.get(&id).map_or(0, |a| a.last_received);
        let last_received = on_disk.max(counted).max(handle.progress.borrow().received);
        let (h, tx) = (handle.clone(), self.done_tx.clone());
        tokio::spawn(async move {
            let d = h.finished().await;
            let _ = tx.send((id, h.run, d)).await;
        });
        self.active.insert(
            id,
            Active {
                handle,
                last_received,
            },
        );
        Ok(())
    }

    /// A download of this session ended.
    async fn on_done(&mut self, id: ItemId, run: u64, done: Done) -> Result<(), ServiceError> {
        // Only the run this session is waiting on counts: an earlier run of the
        // item (paused, then started again) reports its end here too.
        if self.active.get(&id).is_none_or(|a| a.handle.run != run) {
            return Ok(());
        }
        self.active.remove(&id);
        // The manager has already recorded the item's status.
        let outcome = match done {
            Done::Unchanged => {
                self.summary.unchanged.push(id);
                ItemOutcome::Completed
            }
            Done::Finished(o, err) => {
                match o {
                    ItemOutcome::Completed => self.summary.completed.push(id),
                    ItemOutcome::Permanent => {
                        self.summary.failed.push((id, err.unwrap_or_default()));
                    }
                    ItemOutcome::Paused | ItemOutcome::Transient => {}
                }
                o
            }
        };
        self.cmds
            .extend(self.runner.on_finished(id, outcome, Instant::now()));
        // Mirror the runner into the catalog: completed items leave a download
        // queue; a failed item's move to the end of the queue is persisted.
        let dequeue = self.kind == QueueKind::Download && outcome == ItemOutcome::Completed;
        let order: Vec<ItemId> = self.runner.order().collect();
        let gave_up = self.runner.state(id) == Some(crate::queue::ItemState::Failed)
            && outcome == ItemOutcome::Transient;
        let queue = self.queue;
        self.db
            .call(move |c| {
                if dequeue {
                    c.dequeue(id)?;
                }
                c.set_queue_order(queue, &order)?;
                if gave_up {
                    c.set_item_status(id, ItemStatus::Failed, Some("retry limit reached"))?;
                }
                Ok(())
            })
            .await?;
        if gave_up {
            self.summary.failed.push((id, "retry limit reached".into()));
        }
        self.manager.touch(id, Some(queue));
        Ok(())
    }

    async fn on_tick(&mut self) -> Result<(), ServiceError> {
        let now = unix_now();
        if self.quota_read.elapsed() >= Duration::from_secs(1) {
            self.quota = read_quota(&self.db).await?;
            self.quota_read = Instant::now();
        }
        self.count_quota(now);
        if self.last_persist.elapsed() >= Duration::from_secs(10) {
            self.manager.quota_persist().await?;
            self.last_persist = Instant::now();
        }
        if self.stopping.is_none() && self.opts.stop_at.is_some_and(|t| Instant::now() >= t) {
            self.stop(StopReason::Scheduled, "scheduled stop time reached");
        }
        if self.stopping.is_none()
            && self.quota_until.is_none()
            && self
                .runner
                .next_wakeup()
                .is_some_and(|t| t <= Instant::now())
        {
            // Retry delays expiring.
            self.cmds.extend(self.runner.tick(Instant::now()));
        }
        Ok(())
    }

    /// Count the bytes that arrived since the last tick, and pause or resume
    /// the queue at the download limit.
    fn count_quota(&mut self, now: i64) {
        let mut got = 0u64;
        for a in self.active.values_mut() {
            let v = a.handle.progress.borrow();
            if v.received >= a.last_received {
                got = got.saturating_add(v.received - a.last_received);
                a.last_received = v.received;
            } else if v.phase == Phase::Downloading {
                // Restarted from an earlier point (the file changed, or more was
                // kept than could be resumed): count on from there.
                a.last_received = v.received;
            }
        }
        self.manager.quota_record(now, got, self.quota.as_ref());
        let blocked = self
            .quota
            .as_ref()
            .and_then(|q| self.manager.quota_blocked_until(q, now));
        match (self.quota_until, blocked) {
            (None, Some(until)) => {
                info!(until, "download limit reached; pausing the queue");
                if self
                    .opts
                    .max_quota_wait
                    .is_some_and(|w| until - now > rdm_model::num::u64_to_i64(w.as_secs()))
                {
                    self.summary.stopped =
                        Some(format!("download limit reached until unix time {until}"));
                    self.stopping = Some(StopReason::Condition);
                }
                self.cmds.extend(self.runner.stop(StopReason::Condition));
                self.quota_until = Some(until);
            }
            // Also when the limit was raised or turned off meanwhile.
            (Some(_), None) if self.stopping.is_none() => {
                info!("download limit no longer reached; resuming the queue");
                self.quota_until = None;
                self.cmds.extend(self.runner.start(Instant::now()));
            }
            (Some(_), Some(until)) => self.quota_until = Some(until),
            _ => {}
        }
        if self.stopping.is_some() {
            self.quota_until = None;
        }
    }

    async fn on_cmd(&mut self, c: SessionCmd) -> Result<(), ServiceError> {
        match c {
            SessionCmd::Hold(id) => {
                // The held item may have been the last one: re-tick so the run can
                // end. Such an end isn't a natural drain (the item is still in the
                // queue), so completion actions don't run.
                self.held = true;
                self.cmds.extend(self.runner.remove(id));
                self.cmds.extend(self.runner.tick(Instant::now()));
            }
            SessionCmd::Add(id) => {
                let Some(it) = self.db.call(move |c| c.item(id)).await? else {
                    return Ok(());
                };
                if self.kind == QueueKind::Download && it.status == ItemStatus::Completed {
                    return Ok(());
                }
                self.runner.reset(id);
                self.items.insert(id, it);
                if self.stopping.is_none() && self.quota_until.is_none() {
                    self.cmds.extend(self.runner.tick(Instant::now()));
                }
            }
            SessionCmd::Reorder(order) => {
                for (i, id) in order.iter().enumerate() {
                    self.runner.move_to(*id, i);
                }
            }
        }
        Ok(())
    }

    fn stop(&mut self, reason: StopReason, why: &str) {
        self.summary.stopped = Some(why.into());
        self.stopping = Some(reason);
        self.cmds.extend(self.runner.stop(reason));
        self.quota_until = None;
    }
}
