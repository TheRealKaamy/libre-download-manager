//! Starting a queue run and what follows when it ends.

use std::sync::Arc;
use std::time::{Duration, Instant};

use jiff::Zoned;
use ldm_catalog::queues::ItemStatus as CatStatus;
use ldm_ipc::api::{NoticeLevel, QueueKind};
use ldm_model::{QueueId, queue_display_name};
use ldm_sched::service::{RunOptions, RunSummary, ServiceError, SessionCmd, run_queue_with};
use tokio::sync::{mpsc, watch};

use super::Session;
use super::scheduler::{SyncNext, schedule_of};
use crate::ctx::{ApiResult, internal};
use crate::host::Host;

impl Host {
    /// Start (or top up) a queue run. The queue's stop time applies to every run;
    /// `window_start` is the start of a synchronization window this pass continues
    /// (the stop time counts from there), `None` for a new run.
    pub(crate) async fn start_queue_at(
        self: &Arc<Self>,
        id: QueueId,
        window_start: Option<Zoned>,
    ) -> ApiResult<()> {
        let row = self.ctx.queue_row(id).await?;
        // Items the user paused rejoin when the queue is (re)started.
        let (members, rejoined) = self
            .ctx
            .call(move |c| {
                let members = c.queue_items(id)?;
                let mut rejoined = Vec::new();
                for item in &members {
                    if c.item(*item)?
                        .is_some_and(|it| it.status == CatStatus::Paused)
                    {
                        c.set_item_status(*item, CatStatus::Queued, None)?;
                        rejoined.push(*item);
                    }
                }
                Ok((members, rejoined))
            })
            .await?;
        for item in rejoined {
            self.emit_item(item).await;
        }
        let Some((stop_rx, ctl_rx)) = self.open_session(id, &members)? else {
            // Already running: it took the members in.
            return Ok(());
        };
        let pass_start = Zoned::now();
        let window_start = window_start.unwrap_or_else(|| pass_start.clone());
        let opts = RunOptions {
            manager: Some(self.ctx.manager.clone()),
            stop_at: stop_at(row.schedule_json.as_deref(), &pass_start, &window_start),
            // The engine's own short retries first; a download that still
            // fails goes to the back of the queue.
            policy: self.ctx.policy().await,
            ..RunOptions::default()
        };
        if let Ok(mut t) = self.queues.timers.lock() {
            t.sync.remove(&id);
        }
        let me = self.clone();
        let (name, sync) = (row.name, row.kind == QueueKind::Sync);
        tokio::spawn(async move {
            let r = run_queue_with(me.ctx.db.clone(), &name, opts, stop_rx, ctl_rx).await;
            if let Ok(mut s) = me.queues.sessions.lock() {
                s.remove(&id);
            }
            let ended = RunEnd {
                id,
                name,
                sync,
                pass_start,
                window_start,
            };
            me.queue_run_ended(ended, r).await;
        });
        self.emit_queue(id).await;
        self.wake_progress();
        Ok(())
    }

    /// Register a new run of `id`, or hand `members` to the run in progress
    /// (then `None`).
    #[allow(clippy::type_complexity)]
    fn open_session(
        &self,
        id: QueueId,
        members: &[ldm_model::ItemId],
    ) -> ApiResult<Option<(watch::Receiver<bool>, mpsc::UnboundedReceiver<SessionCmd>)>> {
        let Ok(mut sessions) = self.queues.sessions.lock() else {
            return Err(internal("session table unavailable"));
        };
        if let Some(sess) = sessions.get(&id) {
            for item in members {
                let _ = sess.ctl.send(SessionCmd::Add(*item));
            }
            return Ok(None);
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
        Ok(Some((stop_rx, ctl_rx)))
    }

    async fn queue_run_ended(self: &Arc<Self>, run: RunEnd, r: Result<RunSummary, ServiceError>) {
        let shown = queue_display_name(&run.name).to_string();
        match r {
            Ok(sum) if sum.finished_naturally => {
                // Synchronization repeats inside its window.
                if let Some(at) = self.next_sync(&run).await {
                    if let Ok(mut t) = self.queues.timers.lock() {
                        t.sync.insert(
                            run.id,
                            SyncNext {
                                at,
                                window_start: run.window_start,
                            },
                        );
                    }
                } else {
                    self.ctx
                        .notice(NoticeLevel::Info, format!("Queue {shown} is done"), None);
                    self.queue_finished(&shown, &sum.actions).await;
                }
            }
            Ok(_) => {}
            Err(e) => {
                self.ctx.notice(
                    NoticeLevel::Error,
                    format!("Queue {shown} stopped: {e}"),
                    None,
                );
            }
        }
        self.emit_queue(run.id).await;
        self.queues.wake.notify_one();
    }

    /// The next pass of a synchronization queue, if its window still has one.
    async fn next_sync(&self, run: &RunEnd) -> Option<Zoned> {
        if !run.sync {
            return None;
        }
        let row = self.ctx.queue_row(run.id).await.ok()?;
        schedule_of(row.schedule_json.as_deref())?.next_sync(&run.pass_start, &run.window_start)
    }
}

/// What the end of a run needs to know about it.
struct RunEnd {
    id: QueueId,
    name: String,
    sync: bool,
    pass_start: Zoned,
    window_start: Zoned,
}

/// When the queue's schedule stops this run.
fn stop_at(
    schedule_json: Option<&str>,
    pass_start: &Zoned,
    window_start: &Zoned,
) -> Option<Instant> {
    let t = schedule_of(schedule_json)?.stop_after(window_start)?;
    // A stop time already behind us (late sync pass) means "stop now", not
    // "stop that long from now".
    let left = pass_start.duration_until(&t);
    let left = if left.is_negative() {
        Duration::ZERO
    } else {
        left.unsigned_abs()
    };
    Some(Instant::now() + left)
}
