//! The app service: the first hello, the full snapshot, diagnostics, "when
//! done" actions with their countdown, the window, and quitting.

pub mod after;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ldm_ipc::api::{
    ApiError, AppReq, DiagnosticsView, ErrorCode, Event, HostInfo, Reply, Snapshot,
};
use tokio::sync::{Notify, watch};
use tracing::warn;

use crate::ctx::ApiResult;
use crate::host::Host;
use crate::views;

pub(crate) struct App {
    after: Mutex<after::After>,
    /// The user came back to LDM (see `clip.rs`).
    pub(crate) focused: Notify,
    quit: Notify,
    /// A quit was asked for (kept, so a request before anyone waits counts).
    quit_asked: AtomicBool,
    quitting: AtomicBool,
    /// A window is open, not only the tray icon.
    window: AtomicBool,
    /// True while any download runs (sleep inhibitor, tray icon).
    activity: watch::Sender<bool>,
    started: Instant,
}

impl Default for App {
    fn default() -> Self {
        Self {
            after: Mutex::default(),
            focused: Notify::new(),
            quit: Notify::new(),
            quit_asked: AtomicBool::new(false),
            quitting: AtomicBool::new(false),
            window: AtomicBool::new(false),
            activity: watch::channel(false).0,
            started: Instant::now(),
        }
    }
}

impl Host {
    pub(crate) async fn handle_app(self: &Arc<Self>, r: AppReq) -> ApiResult<Reply> {
        match r {
            AppReq::Hello { .. } => Ok(Reply::Hello(self.info().await)),
            AppReq::Snapshot => Ok(Reply::Snapshot(Box::new(self.snapshot().await?))),
            // The socket server does the work; in process, events come anyway.
            AppReq::Subscribe => Ok(Reply::Ok),
            AppReq::Diagnostics => Ok(Reply::Diagnostics(self.diagnostics())),
            AppReq::SetWhenDone { id, action } => {
                self.set_when_done(id, action).await.map(|()| Reply::Ok)
            }
            AppReq::SetGroupAction { ids, action } => self
                .set_group_action(&ids, &action)
                .await
                .map(|()| Reply::Ok),
            AppReq::CancelCountdown => {
                self.end_countdown(false);
                Ok(Reply::Ok)
            }
            AppReq::RunCountdownNow => {
                self.end_countdown(true);
                Ok(Reply::Ok)
            }
            AppReq::ShowUi { .. } if !self.ctx.cfg.interactive => Err(ApiError::new(
                ErrorCode::Unsupported,
                "LDM already runs without a window (started by ldm-cli or with \
                 --headless). Open LDM again once that one has closed.",
            )),
            AppReq::ShowUi {
                add_url,
                batch,
                quit,
            } => {
                self.ctx.emit(Event::ShowUi {
                    add_url,
                    batch,
                    quit,
                });
                Ok(Reply::Ok)
            }
            AppReq::Focused => {
                self.app.focused.notify_one();
                Ok(Reply::Ok)
            }
            AppReq::Quit => {
                self.request_quit();
                Ok(Reply::Ok)
            }
            AppReq::CheckUpdates => self.check_updates(true).await.map(Reply::Update),
            AppReq::SkipUpdate { version } => self.skip_update(version).await.map(|()| Reply::Ok),
            AppReq::InstallUpdate { when_idle } => {
                self.install_update(when_idle).map(|()| Reply::Ok)
            }
            AppReq::CancelUpdate => self.cancel_update().map(|()| Reply::Ok),
        }
    }

    pub async fn info(&self) -> HostInfo {
        HostInfo {
            version: env!("CARGO_PKG_VERSION").into(),
            protocol: ldm_ipc::PROTOCOL_VERSION,
            default_dir: self.ctx.default_dir().await.to_string_lossy().into_owned(),
            updates: self.ctx.cfg.updates.is_some(),
        }
    }

    pub async fn snapshot(&self) -> ApiResult<Snapshot> {
        // Read seq first: events after it may already be reflected; clients apply
        // events idempotently. Then the runs, then the list: a run's final
        // status is saved before the run ends, so a download without a run
        // here shows its final status (see `items_view`).
        let seq = self.ctx.seq();
        let progress = self.live_progress();
        let (items, queues, categories) = self
            .ctx
            .call(|c| {
                let facts = c.item_facts()?;
                let queue_of = c.item_queues()?;
                let items: Vec<_> = c
                    .items()?
                    .iter()
                    .map(|it| {
                        views::item_view(it, facts.get(&it.id), queue_of.get(&it.id).copied())
                    })
                    .collect();
                let mut queues = Vec::new();
                for q in c.queues()? {
                    let members = c.queue_items(q.id)?;
                    queues.push((q, members));
                }
                let categories: Vec<_> = c.categories()?.iter().map(views::category_view).collect();
                Ok((items, queues, categories))
            })
            .await?;
        let items = items
            .into_iter()
            .map(|mut v| {
                v.when_done = self.when_done_of(v.id);
                v
            })
            .collect();
        let queues = queues
            .into_iter()
            .map(|(q, members)| {
                let (running, next) = (self.is_queue_running(q.id), self.next_start(q.id));
                views::queue_view(&q, running, members, next)
            })
            .collect();
        Ok(Snapshot {
            seq,
            info: self.info().await,
            items,
            queues,
            categories,
            progress,
            countdown: self.countdown(),
            online: !self.is_offline(),
            global_limit: self.ctx.manager.global_limit(),
            update: self.update(),
        })
    }

    /// For the About page in Options: version, memory and folders.
    pub fn diagnostics(&self) -> DiagnosticsView {
        use ldm_core::storage::io_gate;
        let mem = ldm_platform::process::memory();
        let path = |p: &Option<std::path::PathBuf>| p.as_ref().map(|p| p.display().to_string());
        DiagnosticsView {
            version: env!("CARGO_PKG_VERSION").into(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            uptime_secs: self.app.started.elapsed().as_secs(),
            resident_bytes: mem.map(|m| m.resident),
            private_bytes: mem.map(|m| m.private),
            threads: mem.and_then(|m| m.threads),
            buffer_bytes: io_gate::buffered_bytes(),
            buffer_budget_bytes: u64::from(io_gate::BUFFER_BUDGET_MIB) << 20,
            running: self.ctx.manager.handles().len(),
            state_dir: path(&self.ctx.cfg.state_dir),
            log_file: path(&self.ctx.cfg.log_file),
        }
    }

    /// Resolves when a client asked the host to quit, also when it asked
    /// before this was called.
    pub async fn quit_requested(&self) {
        let notified = self.app.quit.notified();
        tokio::pin!(notified);
        // Registered before the flag is read: a request in between still wakes it.
        notified.as_mut().enable();
        if self.app.quit_asked.load(Ordering::SeqCst) {
            return;
        }
        notified.await;
    }

    /// Ask whoever runs the host to quit (resolves [`Host::quit_requested`]).
    pub(crate) fn request_quit(&self) {
        self.app.quit_asked.store(true, Ordering::SeqCst);
        self.app.quit.notify_waiters();
    }

    /// True once [`Host::shutdown`] has begun.
    pub fn is_quitting(&self) -> bool {
        self.app.quitting.load(Ordering::SeqCst)
    }

    /// Whether a window is open; the desktop session keeps it current.
    pub fn window_open(&self) -> bool {
        self.app.window.load(Ordering::SeqCst)
    }

    pub fn set_window_open(&self, open: bool) {
        self.app.window.store(open, Ordering::SeqCst);
    }

    /// Nothing to do: no download or queue runs and no countdown waits.
    pub fn is_idle(&self) -> bool {
        self.ctx.manager.handles().is_empty()
            && self.running_queues().is_empty()
            && self.countdown().is_none()
    }

    /// True while any download runs (for the sleep inhibitor and the tray icon).
    pub fn activity(&self) -> watch::Receiver<bool> {
        self.app.activity.subscribe()
    }

    pub(crate) fn update_activity(&self) {
        let busy = !self.ctx.manager.handles().is_empty();
        self.app.activity.send_if_modified(|v| {
            let changed = *v != busy;
            *v = busy;
            changed
        });
    }

    /// Pause everything and wait (bounded) until downloads have committed.
    pub async fn shutdown(&self) {
        if !self.app.quitting.swap(true, Ordering::SeqCst) {
            self.note_update().await;
        }
        self.ctx.emit(Event::Quitting);
        self.pause_everything().await;
    }

    /// Stop every queue and download and wait (bounded) until they have stopped:
    /// a download saves its journal last, a queue what it used of the quota.
    pub(crate) async fn pause_everything(&self) {
        let stopped = async {
            loop {
                // Each time: a queue can start one more download before it sees
                // that it has to stop.
                self.stop_all_queues();
                self.ctx.manager.stop_all();
                let runs = self.ctx.manager.handles();
                if runs.is_empty() && self.running_queues().is_empty() {
                    break;
                }
                for (_, h) in runs {
                    h.finished().await;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(15), stopped)
            .await
            .is_err()
        {
            warn!("some downloads did not pause within 15 s");
        }
    }
}
