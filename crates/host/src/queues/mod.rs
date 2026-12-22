//! The queues service: queues and categories, queue runs, and the scheduler
//! that starts them on time.

mod run;
pub mod scheduler;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ldm_catalog::Catalog;
use ldm_catalog::queues::{Category, QueueRow};
use ldm_ipc::api::{ErrorCode, Event, ItemId, QueuePatch, QueueReq, Reply};
use ldm_model::QueueId;
use ldm_sched::service::SessionCmd;
use tokio::sync::{Notify, mpsc, watch};

use scheduler::Timers;
pub(crate) use scheduler::run as run_scheduler;

use crate::ctx::{ApiResult, err, internal};
use crate::host::Host;
use crate::views;

/// A queue run in progress.
struct Session {
    stop: watch::Sender<bool>,
    ctl: mpsc::UnboundedSender<SessionCmd>,
}

#[derive(Default)]
pub(crate) struct Queues {
    sessions: Mutex<HashMap<QueueId, Session>>,
    timers: Mutex<Timers>,
    /// Next start time last published per queue (unix seconds).
    published_next: Mutex<HashMap<QueueId, Option<i64>>>,
    /// Wakes the scheduler early (a schedule changed, a run ended).
    wake: Notify,
}

impl Host {
    pub(crate) async fn handle_queues(self: &Arc<Self>, r: QueueReq) -> ApiResult<Reply> {
        match r {
            QueueReq::Create { name, kind } => {
                let name = name.trim().to_string();
                if name.is_empty() {
                    return Err(err(ErrorCode::InvalidRequest, "a queue needs a name"));
                }
                self.name_is_free(&name).await?;
                let id = self
                    .ctx
                    .db
                    .call(move |c| c.create_queue(&name, kind))
                    .await
                    .map_err(|e| err(ErrorCode::Conflict, e.to_string()))?;
                self.emit_queue(id).await;
                Ok(Reply::QueueCreated(id))
            }
            QueueReq::Update { id, patch } => {
                self.update_queue(id, patch).await.map(|()| Reply::Ok)
            }
            QueueReq::Delete { id } => self.delete_queue(id).await.map(|()| Reply::Ok),
            QueueReq::Start { id } => self.start_queue_at(id, None).await.map(|()| Reply::Ok),
            QueueReq::Stop { id } => {
                self.stop_queue(id);
                Ok(Reply::Ok)
            }
            QueueReq::SetOrder { id, ids } => {
                let order = ids.clone();
                self.ctx
                    .call(move |c| c.set_queue_order(id, &order))
                    .await?;
                self.session_cmd(id, SessionCmd::Reorder(ids));
                self.emit_queue(id).await;
                Ok(Reply::Ok)
            }
            QueueReq::MoveItems { ids, to } => {
                self.move_to_queue(&ids, to).await.map(|()| Reply::Ok)
            }
            QueueReq::List => self.queues_view().await.map(Reply::Queues),
            QueueReq::SetCategory(c) => {
                let cat = Category {
                    name: c.name,
                    extensions: c.extensions.iter().map(|e| e.to_lowercase()).collect(),
                    folder: c.folder.map(PathBuf::from),
                };
                let cats = self
                    .ctx
                    .call(move |c| {
                        c.set_category(&cat)?;
                        c.categories()
                    })
                    .await?;
                let cats = cats.iter().map(views::category_view).collect();
                self.ctx.emit(Event::CategoriesChanged(cats));
                Ok(Reply::Ok)
            }
        }
    }

    /// Queue names are unique.
    async fn name_is_free(&self, name: &str) -> ApiResult<()> {
        let n = name.to_string();
        if self.ctx.call(move |c| c.queue_by_name(&n)).await?.is_some() {
            return Err(err(
                ErrorCode::Conflict,
                format!("there's already a queue called {name}"),
            ));
        }
        Ok(())
    }

    async fn delete_queue(&self, id: QueueId) -> ApiResult<()> {
        let row = self.ctx.queue_row(id).await?;
        if row.builtin {
            return Err(err(
                ErrorCode::InvalidRequest,
                "built-in queues can't be deleted",
            ));
        }
        self.stop_queue(id);
        let items = self
            .ctx
            .call(move |c| {
                let items = c.queue_items(id)?;
                c.delete_queue(id)?;
                Ok(items)
            })
            .await?;
        self.ctx.emit(Event::QueueRemoved(id));
        for it in items {
            self.emit_item(it).await;
        }
        self.queues.wake.notify_one();
        Ok(())
    }

    async fn update_queue(&self, id: QueueId, p: QueuePatch) -> ApiResult<()> {
        let mut row = self.ctx.queue_row(id).await?;
        if let Some(n) = &p.name {
            self.rename(&mut row, n.trim()).await?;
        }
        if let Some(n) = p.max_parallel {
            row.max_parallel = n.clamp(1, 64);
        }
        if let Some(c) = p.retry_cap {
            row.retry_cap = c;
        }
        if let Some(s) = p.schedule {
            row.schedule_json = s
                .map(|v| serde_json::to_string(&v))
                .transpose()
                .map_err(internal)?;
        }
        let mut takes_when_done = false;
        if let Some(a) = p.actions {
            row.actions_json = serde_json::to_string(&a).map_err(internal)?;
            let choice = ldm_model::actions::when_done_of(&a);
            takes_when_done = choice.is_some();
            self.check_supported(choice)?;
        }
        self.ctx.call(move |c| c.update_queue(&row)).await?;
        if takes_when_done {
            // One "when done" action at a time: this queue now holds it.
            self.clear_when_done_except(None, Some(id)).await;
        }
        self.emit_queue(id).await;
        self.queues.wake.notify_one();
        Ok(())
    }

    async fn rename(&self, row: &mut QueueRow, n: &str) -> ApiResult<()> {
        if n == row.name {
            return Ok(());
        }
        if row.builtin {
            return Err(err(
                ErrorCode::InvalidRequest,
                "built-in queues can't be renamed",
            ));
        }
        if n.is_empty() {
            return Err(err(ErrorCode::InvalidRequest, "a queue needs a name"));
        }
        if self.is_queue_running(row.id) {
            return Err(err(
                ErrorCode::Conflict,
                "stop the queue before renaming it",
            ));
        }
        self.name_is_free(n).await?;
        let (id, name) = (row.id, n.to_string());
        self.ctx.call(move |c| c.rename_queue(id, &name)).await?;
        row.name = n.to_string();
        Ok(())
    }

    async fn move_to_queue(&self, ids: &[ItemId], to: Option<QueueId>) -> ApiResult<()> {
        let before = self.ctx.call(Catalog::item_queues).await?;
        let moved = ids.to_vec();
        self.ctx
            .call(move |c| {
                for id in moved {
                    match to {
                        Some(q) => c.enqueue(q, id)?,
                        None => c.dequeue(id)?,
                    }
                }
                Ok(())
            })
            .await?;
        let mut touched: Vec<QueueId> = Vec::new();
        for id in ids {
            if let Some(q) = before.get(id) {
                self.session_cmd(*q, SessionCmd::Hold(*id));
                touched.push(*q);
            }
            if let Some(q) = to {
                self.session_cmd(q, SessionCmd::Add(*id));
                touched.push(q);
            }
            self.emit_item(*id).await;
        }
        touched.sort_unstable();
        touched.dedup();
        for q in touched {
            self.emit_queue(q).await;
        }
        Ok(())
    }

    /// The queue a download is in, if any.
    pub(crate) async fn queue_of(&self, id: ItemId) -> Option<QueueId> {
        self.ctx
            .call(move |c| Ok(c.item_queues()?.get(&id).copied()))
            .await
            .ok()
            .flatten()
    }

    /// Tell a running queue about a change.
    pub(crate) fn session_cmd(&self, q: QueueId, c: SessionCmd) {
        if let Ok(s) = self.queues.sessions.lock()
            && let Some(sess) = s.get(&q)
        {
            let _ = sess.ctl.send(c);
        }
    }

    pub(crate) fn stop_queue(&self, id: QueueId) {
        if let Ok(s) = self.queues.sessions.lock()
            && let Some(sess) = s.get(&id)
        {
            let _ = sess.stop.send(true);
        }
    }

    /// Stop every queue run.
    pub(crate) fn stop_all_queues(&self) {
        if let Ok(s) = self.queues.sessions.lock() {
            for sess in s.values() {
                let _ = sess.stop.send(true);
            }
        }
    }

    pub(crate) fn is_queue_running(&self, q: QueueId) -> bool {
        self.queues
            .sessions
            .lock()
            .is_ok_and(|s| s.contains_key(&q))
    }

    /// Queues with a run in progress.
    pub(crate) fn running_queues(&self) -> Vec<QueueId> {
        self.queues
            .sessions
            .lock()
            .map(|s| s.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Downloads that belong to one of `queues`.
    pub(crate) async fn items_in_runs(&self, queues: &[QueueId]) -> HashSet<ItemId> {
        let queues = queues.to_vec();
        self.ctx
            .call(move |c| {
                Ok(c.item_queues()?
                    .into_iter()
                    .filter(|(_, q)| queues.contains(q))
                    .map(|(i, _)| i)
                    .collect())
            })
            .await
            .unwrap_or_default()
    }

    /// When the queue starts next by itself (unix seconds); none while it runs.
    pub(crate) fn next_start(&self, q: QueueId) -> Option<i64> {
        if self.is_queue_running(q) {
            return None;
        }
        self.queues
            .timers
            .lock()
            .ok()
            .and_then(|t| t.next_for(q).map(|z| z.timestamp().as_second()))
    }

    /// Publish queues whose next start time changed since the last publish.
    pub(crate) async fn emit_queues_if_next_changed(&self) {
        let Ok(rows) = self.ctx.call(Catalog::queues).await else {
            return;
        };
        let mut changed = Vec::new();
        if let Ok(mut last) = self.queues.published_next.lock() {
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
            self.emit_queue(id).await;
        }
    }
}
