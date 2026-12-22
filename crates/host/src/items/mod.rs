//! The items service: downloads. Adding, starting, pausing, removing and
//! editing them, live progress, and what happens when a run ends.

mod add;
mod checksum;
mod progress;

use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ldm_catalog::Catalog;
use ldm_catalog::queues::{ItemEdit, ItemStatus as CatStatus};
use ldm_catalog::rules::{Actions, Context};
use ldm_core::download::Policy;
use ldm_core::journal::{Journal, RecordState};
use ldm_ipc::api::{
    ChecksumSource, DetailView, ErrorCode, Event, ItemId, ItemPatch, ItemReq, ProbeView,
    ProgressView, Reply,
};
use ldm_sched::manager::Origin;
use ldm_sched::queue::QueueKind as SchedKind;
use ldm_sched::service::SessionCmd;
use tokio::sync::Notify;
use tracing::warn;

pub(crate) use checksum::checksum_arg;
pub(crate) use progress::{manager_events, progress_fan_in};

use crate::capture::browser_headers;
use crate::ctx::{ApiResult, err, parse_url};
use crate::host::Host;
use crate::views;

#[derive(Default)]
pub(crate) struct Items {
    /// Makes journal keys unique within one run of the host.
    keys: AtomicU64,
    /// The download whose details (connections, disk map) a window shows.
    detail: Mutex<Option<ItemId>>,
    /// Live progress as last published, per item. `Progress`, `Detail` and `Idle`
    /// are all sent while holding this lock, which is what keeps them in order: no
    /// progress for an item can follow its `Idle`.
    live: Mutex<HashMap<ItemId, ProgressView>>,
    wake_progress: Notify,
}

impl Host {
    pub(crate) async fn handle_items(self: &Arc<Self>, r: ItemReq) -> ApiResult<Reply> {
        match r {
            ItemReq::Probe {
                url,
                referer,
                cookies,
                user_agent,
            } => {
                let headers = browser_headers(
                    referer.as_deref(),
                    cookies.as_deref(),
                    user_agent.as_deref(),
                );
                self.probe(&url, headers).await.map(Reply::Probed)
            }
            ItemReq::Add(r) => self.add(r).await.map(Reply::Added),
            ItemReq::Start { ids } => {
                for id in ids {
                    self.start_item(id).await?;
                }
                Ok(Reply::Ok)
            }
            ItemReq::Pause { ids } => {
                for id in ids {
                    self.pause_item(id).await;
                }
                Ok(Reply::Ok)
            }
            ItemReq::PauseAll => {
                for q in self.running_queues() {
                    self.stop_queue(q);
                }
                self.ctx.manager.stop_all();
                Ok(Reply::Ok)
            }
            ItemReq::Remove { ids, delete_files } => {
                if delete_files {
                    return Err(err(
                        ErrorCode::Unsupported,
                        "moving files to the trash isn't available yet",
                    ));
                }
                for id in ids {
                    self.remove_item(id).await?;
                }
                Ok(Reply::Ok)
            }
            ItemReq::RemoveCompleted => {
                let done: Vec<ItemId> = self
                    .ctx
                    .call(Catalog::items)
                    .await?
                    .into_iter()
                    .filter(|i| i.status == CatStatus::Completed)
                    .map(|i| i.id)
                    .collect();
                for id in done {
                    self.remove_item(id).await?;
                }
                Ok(Reply::Ok)
            }
            ItemReq::Update { id, patch } => self.update_item(id, patch).await.map(|()| Reply::Ok),
            ItemReq::SetSpeedLimit { id, limit } => {
                self.set_speed_limit(id, limit).await.map(|()| Reply::Ok)
            }
            ItemReq::WatchDetail { id } => self.watch_detail(id).await.map(|()| Reply::Ok),
            ItemReq::Get { ids } => self.items_view(ids).await.map(Reply::Items),
        }
    }

    /// Let the progress task know something may run now.
    pub(crate) fn wake_progress(&self) {
        self.items.wake_progress.notify_one();
    }

    /// Site rules and category rules for a host and a file name.
    pub(crate) async fn rules_for(&self, host: &str, file_name: &str) -> ApiResult<Actions> {
        let (host, name) = (host.to_string(), file_name.to_string());
        self.ctx
            .call(move |c| {
                c.effective(&Context {
                    host: &host,
                    file_name: &name,
                    ..Context::default()
                })
            })
            .await
    }

    async fn probe(&self, url: &str, headers: Vec<(String, String)>) -> ApiResult<ProbeView> {
        let url = parse_url(url)?;
        let p = ldm_core::download::probe(&url, &headers, &self.ctx.policy().await)
            .await
            .map_err(|e| err(ErrorCode::Network, e.to_string()))?;
        let rules = self
            .rules_for(p.final_url.host_str().unwrap_or(""), &p.file_name)
            .await?;
        let dest_dir = match rules.folder {
            Some(f) => f,
            None => self.ctx.default_dir().await,
        };
        Ok(ProbeView {
            final_url: p.final_url.to_string(),
            dest_dir: dest_dir.to_string_lossy().into_owned(),
            file_name: p.file_name,
            size: p.total,
            resumable: p.resumable,
            content_type: p.content_type,
            category: rules.category,
            checksum_source: p.digest.as_ref().map(|d| match d.origin {
                ldm_core::proto::DigestOrigin::Sidecar => ChecksumSource::ChecksumFile,
                _ => ChecksumSource::Server,
            }),
            checksum: p
                .digest
                .map(|d| ldm_core::proto::stored_checksum(d.algo, &d.value)),
        })
    }

    pub(crate) async fn start_item(&self, id: ItemId) -> ApiResult<()> {
        let it = self.ctx.item(id).await?;
        if it.status == CatStatus::Completed {
            return Ok(());
        }
        let base = self.ctx.policy().await;
        let policy = Policy {
            max_attempts: base.max_attempts.max(1),
            ..base
        };
        self.ctx
            .manager
            .start(it, SchedKind::Download, &policy, Origin::Manual);
        self.wake_progress();
        Ok(())
    }

    async fn pause_item(&self, id: ItemId) {
        if let Some(q) = self.queue_of(id).await {
            self.session_cmd(q, SessionCmd::Hold(id));
        }
        if self.ctx.manager.stop(id) {
            return;
        }
        // Not running: a queued item becomes paused so queues skip it.
        let paused = self
            .ctx
            .call(move |c| match c.item(id)? {
                Some(it) if it.status == CatStatus::Queued => {
                    c.set_item_status(id, CatStatus::Paused, None)?;
                    Ok(true)
                }
                _ => Ok(false),
            })
            .await;
        if paused == Ok(true) {
            self.emit_item(id).await;
        }
    }

    async fn remove_item(&self, id: ItemId) -> ApiResult<()> {
        let it = self.ctx.item(id).await?;
        let queue = self.queue_of(id).await;
        if let Some(q) = queue {
            self.session_cmd(q, SessionCmd::Hold(id));
        }
        if let Some(h) = self.ctx.manager.handle(id) {
            h.stop();
            let _ = tokio::time::timeout(Duration::from_secs(15), h.finished()).await;
        }
        // An unfinished download's temp file can't be resumed without its entry,
        // so the file goes first.
        let key = it.key.clone();
        let rec = self.ctx.call(move |c| c.load(&key)).await?;
        if let Some(rec) = rec.filter(|r| r.state != RecordState::Completed) {
            let _ = tokio::task::spawn_blocking(move || remove_part(&rec.part_path)).await;
        }
        self.ctx
            .call(move |c| {
                c.remove(&it.key)?;
                c.remove_item(id)
            })
            .await?;
        self.forget_when_done(id).await;
        self.ctx.emit(Event::ItemRemoved(id));
        if let Some(q) = queue {
            self.emit_queue(q).await;
        }
        Ok(())
    }

    async fn update_item(self: &Arc<Self>, id: ItemId, p: ItemPatch) -> ApiResult<()> {
        let it = self.ctx.item(id).await?;
        // Checked first: a bad checksum changes nothing.
        let checksum = p.checksum.as_deref().map(checksum_arg).transpose()?;
        // Same checks and the same stored form as a newly added address; one that
        // only differs in spelling from the current one is no change at all.
        let url = match &p.url {
            Some(u) => Some(parse_url(u)?.to_string()).filter(|u| *u != it.url),
            None => None,
        };
        if url.is_some() && self.ctx.manager.is_running(id) {
            return Err(err(
                ErrorCode::Conflict,
                "pause the download before changing its address",
            ));
        }
        let headers = p
            .referer
            .as_ref()
            .map(|r| with_referer(&it.headers, r.trim()));
        let edit = ItemEdit {
            url,
            description: p.description,
            category: p.category,
            headers,
            file_name: None,
        };
        self.ctx.call(move |c| c.edit_item(id, &edit)).await?;
        if let Some(c) = checksum
            && it.checksum != c
        {
            self.set_checksum(id, c.as_deref().unwrap_or("")).await?;
        }
        self.emit_item(id).await;
        Ok(())
    }

    async fn set_speed_limit(&self, id: ItemId, limit: Option<u64>) -> ApiResult<()> {
        self.ctx.item(id).await?;
        let limit = limit
            .filter(|l| *l > 0)
            .map(|l| l.max(ldm_core::limit::MIN_RATE));
        self.ctx
            .call(move |c| c.set_item_speed_limit(id, limit))
            .await?;
        self.ctx.manager.set_speed_limit(id, limit);
        self.emit_item(id).await;
        Ok(())
    }

    async fn watch_detail(&self, id: Option<ItemId>) -> ApiResult<()> {
        if let Ok(mut d) = self.items.detail.lock() {
            *d = id;
        }
        // Not running: send the saved segment map once (for the disk map).
        if let Some(id) = id
            && !self.ctx.manager.is_running(id)
            && let Some(d) = self.stored_detail(id).await?
        {
            self.ctx.emit(Event::Detail(d));
        }
        self.wake_progress();
        Ok(())
    }

    /// Detail of a download that isn't running, from its journal record.
    async fn stored_detail(&self, id: ItemId) -> ApiResult<Option<DetailView>> {
        self.ctx
            .call(move |c| {
                let Some(it) = c.item(id)? else {
                    return Ok(None);
                };
                let Some(rec) = c.load(&it.key)? else {
                    return Ok(None);
                };
                let total = c.item_facts()?.get(&id).and_then(|f| f.total);
                Ok(Some(views::stored_detail(id, &rec, total)))
            })
            .await
    }
}

/// The headers with the referer replaced (an empty one removes it).
fn with_referer(headers: &[(String, String)], referer: &str) -> Vec<(String, String)> {
    let mut h: Vec<(String, String)> = headers
        .iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("referer"))
        .cloned()
        .collect();
    if !referer.is_empty() {
        h.push(("Referer".into(), referer.into()));
    }
    h
}

fn remove_part(path: &std::path::Path) {
    match ldm_core::storage::remove_owned_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => warn!(path = %path.display(), %e, "could not remove the temporary file"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_referer_replaces_the_old_one_and_empty_removes_it() {
        let h = vec![
            ("referer".to_string(), "http://a/".to_string()),
            ("X-Other".to_string(), "1".to_string()),
        ];
        let n = with_referer(&h, "http://b/");
        assert_eq!(
            n,
            vec![
                ("X-Other".to_string(), "1".to_string()),
                ("Referer".to_string(), "http://b/".to_string())
            ]
        );
        assert_eq!(with_referer(&h, ""), vec![("X-Other".into(), "1".into())]);
    }
}
