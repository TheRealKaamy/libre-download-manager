//! The one owner of running downloads.
//!
//! Every start goes through [`Manager::start`]: manual starts from the host and items
//! started by queue sessions alike. That gives three guarantees:
//! - an item never runs twice (a second start returns the running handle), and
//! - at most `max_total` downloads transfer at once (a global slot pool; a started
//!   download waits for a slot and can be stopped while waiting).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rdm_catalog::Catalog;
use rdm_catalog::queues::{Item, ItemStatus};
use rdm_catalog::rules::Context;
use rdm_core::download::{
    self, DownloadError, DownloadRequest, DownloadView, Outcome, Policy, RemoteState, check_remote,
};
use rdm_core::journal::{Journal, RecordState};
use rdm_core::limit::Limiter;
use tokio::sync::{Semaphore, broadcast, watch};
use tracing::{debug, info, warn};
use url::Url;

use crate::queue::{ItemOutcome, QueueKind};

/// How one run of an item ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    Finished(ItemOutcome, Option<String>),
    /// Sync pass: the remote is unchanged; nothing was downloaded.
    Unchanged,
}

/// Who asked for a run (decides the final catalog status and which dialogs show).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Manual,
    Queue,
}

/// A running (or slot-waiting) download.
#[derive(Debug, Clone)]
pub struct Handle {
    stop: Arc<watch::Sender<bool>>,
    pub progress: watch::Receiver<DownloadView>,
    /// `true` once the download holds a slot and is transferring.
    pub has_slot: watch::Receiver<bool>,
    /// Set when the run ends.
    pub done: watch::Receiver<Option<Done>>,
    pub origin: Origin,
}

impl Handle {
    pub fn stop(&self) {
        let _ = self.stop.send(true);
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagerEvent {
    /// A run was created (it may still wait for a slot).
    Started {
        id: i64,
        origin: Origin,
    },
    /// It got a slot and is transferring.
    Active {
        id: i64,
    },
    Finished {
        id: i64,
        done: Done,
        origin: Origin,
    },
}

pub struct Manager {
    catalog: Arc<Catalog>,
    journal: Arc<dyn Journal>,
    slots: Arc<Semaphore>,
    max_total: Mutex<u32>,
    running: Mutex<HashMap<i64, Handle>>,
    /// Speed limiters of running downloads (changed live by [`Manager::set_speed_limit`]).
    limiters: Mutex<HashMap<i64, Limiter>>,
    events: broadcast::Sender<ManagerEvent>,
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
    pub fn new(catalog: Arc<Catalog>, max_total: u32) -> Arc<Self> {
        let max_total = max_total.clamp(1, UNLIMITED);
        let journal: Arc<dyn Journal> = catalog.clone();
        Arc::new(Self {
            catalog,
            journal,
            slots: Arc::new(Semaphore::new(max_total as usize)),
            max_total: Mutex::new(max_total),
            running: Mutex::new(HashMap::new()),
            limiters: Mutex::new(HashMap::new()),
            events: broadcast::channel(256).0,
        })
    }

    pub fn catalog(&self) -> &Arc<Catalog> {
        &self.catalog
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ManagerEvent> {
        self.events.subscribe()
    }

    pub fn max_total(&self) -> u32 {
        self.max_total.lock().map(|g| *g).unwrap_or(1)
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

    pub fn running_ids(&self) -> Vec<i64> {
        self.running
            .lock()
            .map(|m| m.keys().copied().collect())
            .unwrap_or_default()
    }

    pub fn handle(&self, id: i64) -> Option<Handle> {
        self.running.lock().ok().and_then(|m| m.get(&id).cloned())
    }

    pub fn handles(&self) -> Vec<(i64, Handle)> {
        self.running
            .lock()
            .map(|m| m.iter().map(|(k, v)| (*k, v.clone())).collect())
            .unwrap_or_default()
    }

    pub fn is_running(&self, id: i64) -> bool {
        self.handle(id).is_some()
    }

    /// Pause one download (no-op if it isn't running).
    pub fn stop(&self, id: i64) -> bool {
        match self.handle(id) {
            Some(h) => {
                h.stop();
                true
            }
            None => false,
        }
    }

    pub fn stop_all(&self) {
        for (_, h) in self.handles() {
            h.stop();
        }
    }

    /// Start `it`, or return its handle if it's already running.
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
                stop: Arc::new(watch::channel(false).0),
                progress: watch::channel(DownloadView::default()).1,
                has_slot: watch::channel(false).1,
                done,
                origin,
            };
        };
        if let Some(h) = running.get(&it.id) {
            return h.clone();
        }
        let (stop_tx, stop_rx) = watch::channel(false);
        let (ptx, prx) = watch::channel(DownloadView::default());
        let (slot_tx, slot_rx) = watch::channel(false);
        let (done_tx, done_rx) = watch::channel(None);
        let handle = Handle {
            stop: Arc::new(stop_tx),
            progress: prx,
            has_slot: slot_rx,
            done: done_rx,
            origin,
        };
        running.insert(it.id, handle.clone());
        drop(running);

        let policy = self.policy_for(&it, base);
        let me = self.clone();
        let id = it.id;
        let _ = self.events.send(ManagerEvent::Started { id, origin });
        tokio::spawn(async move {
            let done = me
                .run(it, kind, policy, ptx, stop_rx, slot_tx, origin)
                .await;
            if origin == Origin::Manual {
                me.record_manual(id, &done);
            }
            if let Ok(mut m) = me.running.lock() {
                m.remove(&id);
            }
            if let Ok(mut m) = me.limiters.lock() {
                m.remove(&id);
            }
            let _ = done_tx.send(Some(done.clone()));
            let _ = me.events.send(ManagerEvent::Finished { id, done, origin });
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
        _origin: Origin,
    ) -> Done {
        let permit = tokio::select! {
            p = self.slots.clone().acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => return Done::Finished(ItemOutcome::Paused, None),
            },
            _ = stop.wait_for(|s| *s) => return Done::Finished(ItemOutcome::Paused, None),
        };
        let _ = has_slot.send(true);
        if let Err(e) = self
            .catalog
            .set_item_status(it.id, ItemStatus::Downloading, None)
        {
            warn!(item = it.id, %e, "could not record download start");
        }
        let _ = self.events.send(ManagerEvent::Active { id: it.id });
        let done = run_item(it, kind, policy, self.journal.clone(), progress, stop).await;
        drop(permit);
        done
    }

    /// Final status for a manual run (queue sessions record their own).
    fn record_manual(&self, id: i64, done: &Done) {
        let (status, err) = match done {
            Done::Unchanged | Done::Finished(ItemOutcome::Completed, _) => {
                (ItemStatus::Completed, None)
            }
            Done::Finished(ItemOutcome::Paused, _) => (ItemStatus::Paused, None),
            Done::Finished(_, e) => (ItemStatus::Failed, e.clone()),
        };
        if let Err(e) = self.catalog.set_item_status(id, status, err.as_deref()) {
            warn!(item = id, %e, "could not record download result");
        }
    }

    /// Change a running download's speed limit (`None` = unlimited). The caller
    /// stores it too; downloads that aren't running pick it up when they start.
    pub fn set_speed_limit(&self, id: i64, limit: Option<u64>) {
        if let Ok(m) = self.limiters.lock()
            && let Some(l) = m.get(&id)
        {
            l.set_rate(limit);
        }
    }

    /// Base policy refined by pre-probe site rules (host, extension, origin).
    fn policy_for(&self, it: &Item, base: &Policy) -> Policy {
        let mut policy = base.clone();
        policy.overwrite |= it.overwrite;
        let limiter = Limiter::new(it.speed_limit);
        if let Ok(mut m) = self.limiters.lock() {
            m.insert(it.id, limiter.clone());
        }
        policy.limiter = limiter;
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
            if let Ok(a) = self.catalog.effective(&cx) {
                if let Some(n) = a.max_connections {
                    policy.max_connections = n.clamp(1, 32);
                }
                if let Some(ua) = a.user_agent {
                    policy.user_agent = ua;
                }
            }
        }
        policy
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
            debug!(item = it.id, %e, "download failed");
            Done::Finished(classify(&e), Some(e.to_string()))
        }
    }
}
