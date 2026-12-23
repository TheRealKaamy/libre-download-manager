//! The one owner of running downloads.
//!
//! Every start goes through [`Manager::start`]: manual starts from the host and items
//! started by queue sessions alike. That gives three guarantees:
//! - an item never runs twice (a second start returns the running handle; a start
//!   that arrives while the run is being paused queues a new run behind it),
//! - at most `max_total` downloads transfer at once (a global slot pool; a started
//!   download waits for a slot and can be stopped while waiting), and
//! - the item's final status is in the catalog before anyone is told the run ended.
//!
//! It also keeps the one download-limit window all queue sessions count into.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ldm_catalog::Db;
use ldm_catalog::queues::{Item, ItemStatus};
use ldm_catalog::rules::Context;
use ldm_core::download::{
    self, DownloadError, DownloadRequest, DownloadView, Outcome, Policy, RemoteState, check_remote,
};
use ldm_core::journal::{Journal, JournalError, RecordState};
use ldm_core::limit::Limiter;
use ldm_core::proto::DigestOrigin;
use ldm_model::{ChecksumSource, ItemId, QueueId};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, broadcast, watch};
use tracing::{debug, info, warn};
use url::Url;

use crate::queue::{ItemOutcome, QueueKind};
use crate::quota::{QUOTA_WINDOW_KEY, Quota, QuotaWindow};

/// How one run of an item ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    /// The engine stopped: how, and the error message when it failed.
    Finished(ItemOutcome, Option<String>),
    /// Sync pass: the remote is unchanged; nothing was downloaded.
    Unchanged,
}

/// Who asked for a run (decides the final catalog status and which dialogs show).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The user started it.
    Manual,
    /// A queue run started it.
    Queue,
}

/// A running (or slot-waiting) download.
#[derive(Debug, Clone)]
pub struct Handle {
    /// Identifies this run: an item's later runs get new numbers.
    pub run: u64,
    stop: Arc<watch::Sender<bool>>,
    limiter: Limiter,
    /// Live progress from the engine.
    pub progress: watch::Receiver<DownloadView>,
    /// `true` once the download holds a slot and is transferring.
    pub has_slot: watch::Receiver<bool>,
    /// Set when the run ends.
    pub done: watch::Receiver<Option<Done>>,
    /// Who started this run.
    pub origin: Origin,
}

impl Handle {
    /// Ask the run to stop. It pauses: the download can resume later.
    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }

    /// A stop was requested, or the run has ended: it won't transfer any more.
    pub fn stopping(&self) -> bool {
        *self.stop.borrow()
    }

    /// Wait until the run ends.
    pub async fn finished(&self) -> Done {
        let mut rx = self.done.clone();
        loop {
            if let Some(d) = rx.borrow_and_update().clone() {
                return d;
            }
            if rx.changed().await.is_err() {
                return Done::Finished(ItemOutcome::Paused, None);
            }
        }
    }
}

/// What the manager tells its listeners.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagerEvent {
    /// A run was created (it may still wait for a slot).
    Started {
        /// The download.
        id: ItemId,
        /// Who started the run.
        origin: Origin,
    },
    /// It got a slot and is transferring.
    Active {
        /// The download.
        id: ItemId,
    },
    /// The run ended; the item's status is already recorded. `replaced`: a new run
    /// of the same item is already waiting behind it.
    Finished {
        /// The download.
        id: ItemId,
        /// How it ended.
        done: Done,
        /// Who started the run.
        origin: Origin,
        /// A new run of it is already waiting.
        replaced: bool,
    },
    /// A queue session changed the item or its queue in the catalog (dequeued a
    /// finished item, reordered, marked it failed).
    Changed {
        /// The download.
        id: ItemId,
        /// The queue it is in now.
        queue: Option<QueueId>,
    },
}

/// The shared download-limit window and whether it has unsaved changes.
#[derive(Debug, Default)]
struct Ledger {
    window: QuotaWindow,
    dirty: bool,
}

/// Runs downloads: at most one run per download, at most `max_total`
/// transferring at once, all under one speed limit and one download quota.
pub struct Manager {
    db: Db,
    journal: Arc<dyn Journal>,
    slots: Arc<Semaphore>,
    max_total: Mutex<u32>,
    running: Mutex<HashMap<ItemId, Handle>>,
    runs: AtomicU64,
    quota: Mutex<Ledger>,
    events: broadcast::Sender<ManagerEvent>,
    /// The global speed limit; every download's limiter counts against it.
    global: Limiter,
}

impl std::fmt::Debug for Manager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Manager")
            .field("max_total", &self.max_total())
            .field("running", &self.running_ids())
            .finish_non_exhaustive()
    }
}

/// "Unlimited" for callers without a global cap (the CLI's queue runs).
pub const UNLIMITED: u32 = 1 << 16;

impl Manager {
    /// A manager over this catalog with room for `max_total` downloads at once.
    pub async fn new(db: Db, max_total: u32) -> Arc<Self> {
        let max_total = max_total.clamp(1, UNLIMITED);
        let journal: Arc<dyn Journal> = Arc::new(db.clone());
        // An unreadable window starts empty rather than blocking every queue run.
        let window = match db
            .call(|c| c.setting::<QuotaWindow>(QUOTA_WINDOW_KEY))
            .await
        {
            Ok(w) => w.unwrap_or_default(),
            Err(e) => {
                warn!(%e, "stored download-limit window is unreadable; starting empty");
                QuotaWindow::default()
            }
        };
        Arc::new(Self {
            db,
            journal,
            slots: Arc::new(Semaphore::new(max_total as usize)),
            max_total: Mutex::new(max_total),
            running: Mutex::new(HashMap::new()),
            runs: AtomicU64::new(0),
            quota: Mutex::new(Ledger {
                window,
                dirty: false,
            }),
            events: broadcast::channel(256).0,
            global: Limiter::default(),
        })
    }

    /// The catalog.
    pub fn db(&self) -> &Db {
        &self.db
    }

    /// Listen to what happens to runs.
    pub fn subscribe(&self) -> broadcast::Receiver<ManagerEvent> {
        self.events.subscribe()
    }

    /// How many downloads may transfer at once.
    pub fn max_total(&self) -> u32 {
        self.max_total.lock().map_or(1, |g| *g)
    }

    /// Change the global cap. Lowering it takes effect as running downloads finish.
    pub fn set_max_total(&self, n: u32) {
        let n = n.clamp(1, UNLIMITED);
        let Ok(mut cur) = self.max_total.lock() else {
            return;
        };
        if n > *cur {
            self.slots.add_permits((n - *cur) as usize);
        } else if n < *cur {
            let slots = self.slots.clone();
            let take = *cur - n;
            tokio::spawn(async move {
                if let Ok(p) = slots.acquire_many_owned(take).await {
                    p.forget();
                }
            });
        }
        *cur = n;
    }

    /// The downloads with a run now (transferring or waiting for a slot).
    pub fn running_ids(&self) -> Vec<ItemId> {
        self.running
            .lock()
            .map(|m| m.keys().copied().collect())
            .unwrap_or_default()
    }

    /// The run of this download, if it has one.
    pub fn handle(&self, id: ItemId) -> Option<Handle> {
        self.running.lock().ok().and_then(|m| m.get(&id).cloned())
    }

    /// Every run, with its download.
    pub fn handles(&self) -> Vec<(ItemId, Handle)> {
        self.running
            .lock()
            .map(|m| m.iter().map(|(k, v)| (*k, v.clone())).collect())
            .unwrap_or_default()
    }

    /// The download has a run now.
    pub fn is_running(&self, id: ItemId) -> bool {
        self.handle(id).is_some()
    }

    /// Whether `run` is the item's current run (not ended, not replaced).
    pub fn is_current(&self, id: ItemId, run: u64) -> bool {
        self.running
            .lock()
            .is_ok_and(|m| m.get(&id).is_some_and(|h| h.run == run))
    }

    /// Tell listeners that a queue session changed `id` (or its queue) in the catalog.
    pub fn touch(&self, id: ItemId, queue: Option<QueueId>) {
        let _ = self.events.send(ManagerEvent::Changed { id, queue });
    }

    // -- download limit ------------------------------------------------------------

    /// Count `bytes` downloaded at unix time `now` and drop usage that left the
    /// window. One window serves every queue session, so parallel queues add up.
    pub fn quota_record(&self, now: i64, bytes: u64, quota: Option<&Quota>) {
        if let Ok(mut l) = self.quota.lock() {
            let a = l.window.record(now, bytes, quota);
            let b = l.window.prune(quota, now);
            l.dirty |= a || b;
        }
    }

    /// See [`QuotaWindow::blocked_until`].
    pub fn quota_blocked_until(&self, quota: &Quota, now: i64) -> Option<i64> {
        self.quota
            .lock()
            .ok()
            .and_then(|mut l| l.window.blocked_until(quota, now))
    }

    /// Save the window if it changed since the last save.
    pub async fn quota_persist(&self) -> Result<(), JournalError> {
        let window = match self.quota.lock() {
            Ok(mut l) if l.dirty => {
                l.dirty = false;
                l.window.clone()
            }
            _ => return Ok(()),
        };
        let r = self
            .db
            .call(move |c| c.set_setting(QUOTA_WINDOW_KEY, &window))
            .await;
        if r.is_err()
            && let Ok(mut l) = self.quota.lock()
        {
            l.dirty = true;
        }
        r
    }

    /// Pause one download (no-op if it isn't running).
    pub fn stop(&self, id: ItemId) -> bool {
        match self.handle(id) {
            Some(h) => {
                h.stop();
                true
            }
            None => false,
        }
    }

    /// Ask every run to stop.
    pub fn stop_all(&self) {
        for (_, h) in self.handles() {
            h.stop();
        }
    }

    /// Start `it`, or return its handle if it's already running.
    ///
    /// If its run is being paused (or is just ending), a new run is queued behind
    /// it and returned: it starts as soon as the old one has stopped, so a resume
    /// right after a pause is never lost.
    pub fn start(
        self: &Arc<Self>,
        it: Item,
        kind: QueueKind,
        base: &Policy,
        origin: Origin,
    ) -> Handle {
        let Ok(mut running) = self.running.lock() else {
            // Poisoned lock: report an immediately-finished run instead of panicking.
            let (_, done) = watch::channel(Some(Done::Finished(
                ItemOutcome::Transient,
                Some("internal error: download table unavailable".into()),
            )));
            return Handle {
                run: 0,
                stop: Arc::new(watch::channel(true).0),
                limiter: Limiter::default(),
                progress: watch::channel(DownloadView::default()).1,
                has_slot: watch::channel(false).1,
                done,
                origin,
            };
        };
        let prev = match running.get(&it.id) {
            Some(h) if !h.stopping() => return h.clone(),
            other => other.cloned(),
        };
        let (stop_tx, stop_rx) = watch::channel(false);
        let (ptx, prx) = watch::channel(DownloadView::default());
        let (slot_tx, slot_rx) = watch::channel(false);
        let (done_tx, done_rx) = watch::channel(None);
        let mut policy = self.policy_for(&it, base);
        let run = self.runs.fetch_add(1, Ordering::Relaxed) + 1;
        let stop_tx = Arc::new(stop_tx);
        let handle = Handle {
            run,
            stop: stop_tx.clone(),
            limiter: policy.limiter.clone(),
            progress: prx,
            has_slot: slot_rx,
            done: done_rx,
            origin,
        };
        running.insert(it.id, handle.clone());
        drop(running);

        let me = self.clone();
        let id = it.id;
        // The user's checksum this run checks the file against (a stored server
        // checksum is only a record of an earlier check).
        let checked = it.checksum.clone().filter(|_| it.checksum_source.is_none());
        let _ = self.events.send(ManagerEvent::Started { id, origin });
        tokio::spawn(async move {
            // One run per item at a time: wait until the run we replace has ended
            // (it was already told to stop).
            if let Some(prev) = prev {
                prev.finished().await;
            }
            me.apply_site_rules(&it, &mut policy).await;
            // The slot stays taken until the end is recorded and announced, so
            // the next download's start never comes before this one's end.
            let (done, _slot) = me.run(it, kind, policy, ptx, stop_rx, slot_tx).await;
            // From here on this run counts as over: a start that arrives now gets a
            // new run instead of this one.
            let _ = stop_tx.send(true);
            // Status first, so everyone who hears about the end reads the result.
            me.record(id, origin, &done, checked).await;
            let replaced = match me.running.lock() {
                Ok(mut m) => {
                    if m.get(&id).is_some_and(|h| h.run == run) {
                        m.remove(&id);
                        false
                    } else {
                        true
                    }
                }
                Err(_) => false,
            };
            let _ = done_tx.send(Some(done.clone()));
            let _ = me.events.send(ManagerEvent::Finished {
                id,
                done,
                origin,
                replaced,
            });
        });
        handle
    }

    #[allow(clippy::too_many_arguments)]
    async fn run(
        &self,
        it: Item,
        kind: QueueKind,
        policy: Policy,
        progress: watch::Sender<DownloadView>,
        mut stop: watch::Receiver<bool>,
        has_slot: watch::Sender<bool>,
    ) -> (Done, Option<OwnedSemaphorePermit>) {
        let paused = || (Done::Finished(ItemOutcome::Paused, None), None);
        if *stop.borrow() {
            return paused();
        }
        let permit = tokio::select! {
            p = self.slots.clone().acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => return paused(),
            },
            _ = stop.wait_for(|s| *s) => return paused(),
        };
        let _ = has_slot.send(true);
        let id = it.id;
        if let Err(e) = self
            .db
            .call(move |c| c.set_item_status(id, ItemStatus::Downloading, None))
            .await
        {
            warn!(item = %it.id, %e, "could not record download start");
        }
        let _ = self.events.send(ManagerEvent::Active { id: it.id });
        let done = run_item(
            it,
            kind,
            policy,
            self.journal.clone(),
            self.db.clone(),
            progress,
            stop,
        )
        .await;
        (done, Some(permit))
    }

    /// The item's status after a run. A queue's item that failed in a way worth
    /// retrying goes back to "queued" (its session decides about retries); the same
    /// failure of a download the user started is shown as failed.
    async fn record(&self, id: ItemId, origin: Origin, done: &Done, checked: Option<String>) {
        let (status, err) = match done {
            Done::Unchanged | Done::Finished(ItemOutcome::Completed, _) => {
                (ItemStatus::Completed, None)
            }
            Done::Finished(ItemOutcome::Paused, _) => (ItemStatus::Paused, None),
            Done::Finished(ItemOutcome::Transient, e) if origin == Origin::Queue => {
                (ItemStatus::Queued, e.clone())
            }
            Done::Finished(_, e) => (ItemStatus::Failed, e.clone()),
        };
        let r = self
            .db
            .call(move |c| c.set_item_status(id, status, err.as_deref()))
            .await;
        if let Err(e) = r {
            warn!(item = %id, %e, "could not record download result");
        }
        // The engine checked the file against the checksum it was given; it still
        // counts if the user didn't change it meanwhile.
        let Some(checked) =
            checked.filter(|_| matches!(done, Done::Finished(ItemOutcome::Completed, _)))
        else {
            return;
        };
        let r = self
            .db
            .call(move |c| {
                let same = c
                    .item(id)?
                    .is_some_and(|it| it.checksum.as_deref() == Some(checked.as_str()));
                if same {
                    c.set_item_verified(id, Some(true))?;
                }
                Ok(())
            })
            .await;
        if let Err(e) = r {
            warn!(item = %id, %e, "could not record the checksum result");
        }
    }

    /// Change a running download's speed limit (`None` = unlimited). The caller
    /// stores it too; downloads that aren't running pick it up when they start.
    pub fn set_speed_limit(&self, id: ItemId, limit: Option<u64>) {
        if let Some(h) = self.handle(id) {
            h.limiter.set_rate(limit);
        }
    }

    /// The global speed limit, shared by all downloads (`None` = unlimited).
    pub fn set_global_limit(&self, rate: Option<u64>) {
        self.global.set_rate(rate);
    }

    /// A limiter for one transfer, with its own limit (`None`: none) under the
    /// global one.
    pub fn limiter(&self, own: Option<u64>) -> Limiter {
        Limiter::with_parent(own, &self.global)
    }

    /// The global speed limit in force, bytes per second; `None`: no limit.
    pub fn global_limit(&self) -> Option<u64> {
        self.global.own_rate()
    }

    /// The base policy with this item's own settings. Site rules come later,
    /// in [`Manager::apply_site_rules`], because they need the catalog.
    fn policy_for(&self, it: &Item, base: &Policy) -> Policy {
        let mut policy = base.clone();
        policy.overwrite |= it.overwrite;
        policy.limiter = self.limiter(it.speed_limit);
        policy
    }

    /// Refine the policy by pre-probe site rules (host, extension).
    async fn apply_site_rules(&self, it: &Item, policy: &mut Policy) {
        let Ok(url) = Url::parse(&it.url) else {
            return;
        };
        let name = it
            .file_name
            .clone()
            .or_else(|| ldm_core::proto::filename_from_url(&url))
            .unwrap_or_default();
        let host = url.host_str().unwrap_or("").to_string();
        let rules = self
            .db
            .call(move |c| {
                c.effective(&Context {
                    host: &host,
                    file_name: &name,
                    ..Context::default()
                })
            })
            .await;
        if let Ok(a) = rules {
            if let Some(n) = a.max_connections {
                policy.max_connections = n.clamp(1, 32);
            }
            if let Some(ua) = a.user_agent {
                policy.user_agent = ua;
            }
        }
    }
}

/// Map an engine error to a queue outcome.
pub fn classify(e: &DownloadError) -> ItemOutcome {
    match e {
        e if e.is_transient() => ItemOutcome::Transient,
        DownloadError::RetriesExhausted { .. } | DownloadError::Stalled(_) => {
            ItemOutcome::Transient
        }
        _ => ItemOutcome::Permanent,
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_item(
    it: Item,
    kind: QueueKind,
    mut policy: Policy,
    journal: Arc<dyn Journal>,
    db: Db,
    progress: watch::Sender<DownloadView>,
    stop: watch::Receiver<bool>,
) -> Done {
    let id = it.id;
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
                    info!(item = %it.id, why, "remote changed; re-downloading");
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
        // Only the user's own checksum: one the server gave last time is found
        // again from the server (the file may have changed since, as in a sync queue).
        expected_digest: it
            .checksum
            .as_deref()
            .filter(|_| it.checksum_source.is_none())
            .and_then(ldm_core::proto::parse_stored_checksum),
    };
    match download::run(req, policy, journal, progress, stop).await {
        Ok(Outcome::Completed(c)) => {
            // The file matched a checksum the server offered: keep it on record.
            if let Some(d) = c.digest.filter(|d| d.origin.is_server()) {
                let source = match d.origin {
                    DigestOrigin::Sidecar => ChecksumSource::ChecksumFile,
                    _ => ChecksumSource::Server,
                };
                let stored = ldm_core::proto::stored_checksum(d.algo, &d.value);
                let r = db
                    .call(move |c| c.set_item_server_checksum(id, &stored, source))
                    .await;
                if let Err(e) = r {
                    warn!(item = %id, %e, "could not record the server's checksum");
                }
            }
            Done::Finished(ItemOutcome::Completed, None)
        }
        Ok(Outcome::Paused { .. }) => Done::Finished(ItemOutcome::Paused, None),
        Err(e) => {
            debug!(item = %it.id, %e, "download failed");
            Done::Finished(classify(&e), Some(e.to_string()))
        }
    }
}
