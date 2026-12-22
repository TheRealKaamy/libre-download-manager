//! Live progress and the ends of runs: what the download manager reports,
//! turned into events for clients.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ldm_ipc::api::{DetailView, Event, ItemId, NoticeLevel, ProgressView};
use ldm_sched::manager::{Done, ManagerEvent, Origin};
use ldm_sched::queue::ItemOutcome;
use tokio::sync::broadcast;

use crate::host::Host;
use crate::views::{self, LIST_SPANS};

/// How often progress is collected and sent (5 times a second; the GUI moves the
/// numbers smoothly in between).
const PROGRESS_EVERY: Duration = Duration::from_millis(200);

/// One run's progress, with its detail when a window watches it.
type Gathered = (ItemId, u64, ProgressView, Option<DetailView>);

impl Host {
    /// The progress of every running download, for a snapshot.
    pub(crate) fn live_progress(&self) -> Vec<ProgressView> {
        self.ctx
            .manager
            .handles()
            .into_iter()
            .map(|(id, h)| {
                let v = h.progress.borrow().clone();
                views::progress_view(id, &v, *h.has_slot.borrow(), LIST_SPANS)
            })
            .collect()
    }

    /// Publish what changed in the live views. A run that ended while they were
    /// being gathered is skipped: its `Idle` is out (or about to be), and progress
    /// after that would leave the item looking active for good.
    fn publish_progress(&self, views: Vec<Gathered>) {
        let Ok(mut live) = self.items.live.lock() else {
            return;
        };
        let mut changed = Vec::new();
        for (id, run, pv, detail) in views {
            // Checked under the lock: the run is removed before its end is announced,
            // and `emit_idle` needs this lock, so "current" here means no `Idle` yet.
            if !self.ctx.manager.is_current(id, run) {
                continue;
            }
            if let Some(d) = detail {
                self.ctx.emit(Event::Detail(d));
            }
            if live.get(&id) != Some(&pv) {
                live.insert(id, pv.clone());
                changed.push(pv);
            }
        }
        if !changed.is_empty() {
            self.ctx.emit(Event::Progress(changed));
        }
    }

    /// The item stopped being live (see [`Host::publish_progress`] for the ordering).
    fn emit_idle(&self, id: ItemId) {
        let Ok(mut live) = self.items.live.lock() else {
            self.ctx.emit(Event::Idle(id));
            return;
        };
        // Started again already (an event arriving late): still live, no `Idle`.
        if self.ctx.manager.is_running(id) {
            return;
        }
        live.remove(&id);
        self.ctx.emit(Event::Idle(id));
    }

    /// A run ended: tell clients, and do what follows a completed download.
    async fn run_ended(self: &Arc<Self>, id: ItemId, done: Done, origin: Origin, replaced: bool) {
        // A run replaced by a new one (resumed while it was still pausing)
        // leaves the item live: its progress simply carries on.
        if !replaced {
            self.emit_idle(id);
        }
        self.update_activity();
        let completed = matches!(done, Done::Finished(ItemOutcome::Completed, _));
        if completed {
            // Cleared before the item is published, so no client sees an action
            // that is about to run.
            self.item_completed(id).await;
        }
        self.emit_item(id).await;
        match done {
            Done::Finished(ItemOutcome::Completed, _) => self.ctx.emit(Event::Finished {
                id,
                by_queue: origin == Origin::Queue,
            }),
            Done::Finished(ItemOutcome::Permanent, Some(e)) if origin == Origin::Manual => {
                self.ctx.notice(NoticeLevel::Error, e, Some(id));
            }
            _ => {}
        }
    }
}

/// Mirror manager events into API events.
pub(crate) async fn manager_events(host: Arc<Host>) {
    let mut rx = host.ctx.manager.subscribe();
    loop {
        match rx.recv().await {
            Ok(ManagerEvent::Started { id, .. }) => {
                host.wake_progress();
                host.update_activity();
                host.emit_item(id).await;
            }
            Ok(ManagerEvent::Active { id }) => host.emit_item(id).await,
            Ok(ManagerEvent::Finished {
                id,
                done,
                origin,
                replaced,
            }) => host.run_ended(id, done, origin, replaced).await,
            Ok(ManagerEvent::Changed { id, queue }) => {
                host.emit_item(id).await;
                if let Some(q) = queue {
                    host.emit_queue(q).await;
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                // Ends may have been missed: forget what was published for items
                // that no longer run; clients reload everything.
                if let Ok(mut live) = host.items.live.lock() {
                    live.retain(|id, _| host.ctx.manager.is_running(*id));
                }
                host.ctx.emit(Event::Resync);
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

/// Per item: the run being averaged, when it was first seen, bytes it had then.
type Averages = HashMap<ItemId, (u64, Instant, u64)>;

/// Publish live progress at most 5 times a second while anything runs; rest
/// otherwise.
pub(crate) async fn progress_fan_in(host: Arc<Host>) {
    let mut avg = Averages::new();
    loop {
        if host.ctx.manager.handles().is_empty() {
            avg.clear();
            host.items.wake_progress.notified().await;
            continue;
        }
        tokio::time::sleep(PROGRESS_EVERY).await;
        let views = gather(&host, &mut avg);
        host.publish_progress(views);
    }
}

fn gather(host: &Host, avg: &mut Averages) -> Vec<Gathered> {
    let handles = host.ctx.manager.handles();
    let watched = host.items.detail.lock().ok().and_then(|d| *d);
    avg.retain(|id, _| handles.iter().any(|(h, _)| h == id));
    let mut views = Vec::with_capacity(handles.len());
    for (id, h) in &handles {
        let v = h.progress.borrow().clone();
        let slot = *h.has_slot.borrow();
        let pv = views::progress_view(*id, &v, slot, LIST_SPANS);
        let detail = (watched == Some(*id)).then(|| {
            let start = avg
                .entry(*id)
                .or_insert((h.run, Instant::now(), v.received));
            if start.0 != h.run {
                *start = (h.run, Instant::now(), v.received);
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
    views
}
