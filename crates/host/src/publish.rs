//! Fresh views of downloads and queues, and the events that carry them. Every
//! service calls these after it changed something.

use rdm_ipc::api::{Event, ItemId, ItemView, QueueId, QueueView};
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
