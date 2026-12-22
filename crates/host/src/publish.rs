//! Fresh views of downloads and queues, and the events that carry them. Every
//! service calls these after it changed something.

use ldm_ipc::api::{Event, ItemId, ItemView, ItemsView, QueueId, QueueView, QueuesView};
use tracing::warn;

use crate::ctx::ApiResult;
use crate::host::Host;
use crate::views;

impl Host {
    pub(crate) async fn item_view(&self, id: ItemId) -> ApiResult<Option<ItemView>> {
        let v = self
            .ctx
            .call(move |c| {
                let Some(it) = c.item(id)? else {
                    return Ok(None);
                };
                let facts = c.item_facts()?;
                let queue = c.item_queues()?.get(&id).copied();
                Ok(Some(views::item_view(&it, facts.get(&id), queue)))
            })
            .await?;
        Ok(v.map(|mut v| {
            v.when_done = self.when_done_of(id);
            v
        }))
    }

    /// Some downloads with their live progress (`items.get`). The order of
    /// the reads matters: the event count first, so no later event is missed;
    /// then the runs; then the list. A run's final status is saved before the
    /// run ends, so a download without a run here has its final status below.
    pub(crate) async fn items_view(&self, ids: Vec<ItemId>) -> ApiResult<ItemsView> {
        let seq = self.ctx.seq();
        let progress = self
            .live_progress()
            .into_iter()
            .filter(|p| ids.contains(&p.id))
            .collect();
        let items = self
            .ctx
            .call(move |c| {
                let facts = c.item_facts()?;
                let queues = c.item_queues()?;
                let mut out = Vec::with_capacity(ids.len());
                for id in ids {
                    if let Some(it) = c.item(id)? {
                        out.push(views::item_view(
                            &it,
                            facts.get(&id),
                            queues.get(&id).copied(),
                        ));
                    }
                }
                Ok(out)
            })
            .await?;
        let items = items
            .into_iter()
            .map(|mut v: ItemView| {
                v.when_done = self.when_done_of(v.id);
                v
            })
            .collect();
        Ok(ItemsView {
            seq,
            items,
            progress,
        })
    }

    /// Every queue (`queues.list`, and the snapshot).
    pub(crate) async fn queues_view(&self) -> ApiResult<QueuesView> {
        let seq = self.ctx.seq();
        let rows = self
            .ctx
            .call(|c| {
                let mut rows = Vec::new();
                for q in c.queues()? {
                    let members = c.queue_items(q.id)?;
                    rows.push((q, members));
                }
                Ok(rows)
            })
            .await?;
        let queues = rows
            .into_iter()
            .map(|(q, members)| {
                let (running, next) = (self.is_queue_running(q.id), self.next_start(q.id));
                views::queue_view(&q, running, members, next)
            })
            .collect();
        Ok(QueuesView { seq, queues })
    }

    /// Display name of a download.
    pub async fn item_name(&self, id: ItemId) -> Option<String> {
        self.item_view(id).await.ok().flatten().map(|v| v.name)
    }

    pub(crate) async fn emit_item(&self, id: ItemId) {
        match self.item_view(id).await {
            Ok(Some(v)) => self.ctx.emit(Event::ItemChanged(v)),
            Ok(None) => {}
            Err(e) => warn!(item = %id, %e, "item view"),
        }
    }

    async fn queue_view(&self, id: QueueId) -> ApiResult<Option<QueueView>> {
        let found = self
            .ctx
            .call(move |c| {
                let Some(row) = c.queues()?.into_iter().find(|q| q.id == id) else {
                    return Ok(None);
                };
                let items = c.queue_items(id)?;
                Ok(Some((row, items)))
            })
            .await?;
        Ok(found.map(|(row, items)| {
            views::queue_view(&row, self.is_queue_running(id), items, self.next_start(id))
        }))
    }

    pub(crate) async fn emit_queue(&self, id: QueueId) {
        match self.queue_view(id).await {
            Ok(Some(v)) => self.ctx.emit(Event::QueueChanged(v)),
            Ok(None) => self.ctx.emit(Event::QueueRemoved(id)),
            Err(e) => warn!(queue = %id, %e, "queue view"),
        }
    }
}
