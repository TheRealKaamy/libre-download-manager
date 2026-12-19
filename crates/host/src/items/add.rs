//! Adding a download: where it goes, whether it is already there, and the new
//! row in the list.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use rdm_catalog::queues::NewItem;
use rdm_core::proto::{filename_from_url, sanitize_filename};
use rdm_ipc::api::{AddOutcome, AddRequest, DuplicateChoice, Event, ItemId, QueueId};
use rdm_sched::service::SessionCmd;
use tracing::info;
use url::Url;

use super::checksum_arg;
use crate::capture::browser_headers;
use crate::ctx::{ApiResult, parse_url};
use crate::host::Host;

impl Host {
    pub(crate) async fn add(self: &Arc<Self>, r: AddRequest) -> ApiResult<AddOutcome> {
        let url = parse_url(&r.url)?;
        let file_name = r
            .file_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(sanitize_filename);
        let guess = file_name
            .clone()
            .or_else(|| filename_from_url(&url).map(|n| sanitize_filename(&n)));
        let rules = self
            .rules_for(url.host_str().unwrap_or(""), guess.as_deref().unwrap_or(""))
            .await?;
        let dest_dir = match (r.dest_dir.as_deref(), rules.folder) {
            (Some(d), _) => PathBuf::from(d),
            (None, Some(f)) => f,
            (None, None) => self.ctx.default_dir().await,
        };
        if let Some(found) = self
            .duplicate(&r, &url, guess.as_deref(), &dest_dir)
            .await?
        {
            return Ok(found);
        }
        // "Overwrite": target exactly the name that collided, and replace that file
        // when the download finishes (the old file stays until then).
        let overwrite = r.on_duplicate == Some(DuplicateChoice::Overwrite);
        let checksum = checksum_arg(r.checksum.as_deref().unwrap_or(""))?;
        let new = NewItem {
            url: url.to_string(),
            dest_dir,
            file_name: if overwrite {
                file_name.or(guess)
            } else {
                file_name
            },
            headers: request_headers(&r),
            description: r.description.filter(|d| !d.trim().is_empty()),
            category: r.category.or(rules.category),
            overwrite,
        };
        // A queue named by a site rule only applies when the download isn't
        // started at once.
        let rule_queue = rules.queue.filter(|_| r.queue.is_none() && !r.start);
        let (id, queue) = self.insert(new, checksum, r.queue, rule_queue).await?;
        if let Some(q) = queue {
            self.session_cmd(q, SessionCmd::Add(id));
        }
        if let Some(v) = self.item_view(id).await? {
            self.ctx.emit(Event::ItemAdded(v));
        }
        if let Some(q) = queue {
            self.emit_queue(q).await;
        }
        if r.start {
            self.start_item(id).await?;
        }
        info!(item = %id, url = %url, "added");
        Ok(AddOutcome::Added(id))
    }

    /// The same address is in the list, or a file of that name is in the
    /// folder. Without a choice yet the caller asks the user; "show existing"
    /// answers with the download that is there.
    async fn duplicate(
        &self,
        r: &AddRequest,
        url: &Url,
        guess: Option<&str>,
        dest_dir: &std::path::Path,
    ) -> ApiResult<Option<AddOutcome>> {
        let u = url.to_string();
        let existing = self
            .ctx
            .call(move |c| c.items_by_url(&u))
            .await?
            .last()
            .copied();
        let path_exists = match guess.map(|n| dest_dir.join(n)) {
            Some(p) if tokio::fs::try_exists(&p).await.unwrap_or(false) => {
                Some(p.to_string_lossy().into_owned())
            }
            _ => None,
        };
        match (r.on_duplicate, existing) {
            (None, _) if existing.is_some() || path_exists.is_some() => {
                Ok(Some(AddOutcome::Duplicate {
                    existing,
                    path_exists,
                }))
            }
            (Some(DuplicateChoice::ShowExisting), Some(id)) => {
                if r.start {
                    self.start_item(id).await?;
                }
                Ok(Some(AddOutcome::Existing(id)))
            }
            _ => Ok(None),
        }
    }

    /// The new row, its checksum and its queue, in one call.
    async fn insert(
        &self,
        new: NewItem,
        checksum: Option<String>,
        queue: Option<QueueId>,
        rule_queue: Option<String>,
    ) -> ApiResult<(ItemId, Option<QueueId>)> {
        let n = self.items.keys.fetch_add(1, Ordering::Relaxed);
        let t = jiff::Timestamp::now().as_nanosecond();
        let key = format!("host|{t:x}-{n}");
        self.ctx
            .call(move |c| {
                let id = c.add_item(&new, &key)?;
                if checksum.is_some() {
                    c.set_item_checksum(id, checksum.as_deref())?;
                }
                let queue = match (queue, rule_queue) {
                    (Some(q), _) => Some(q),
                    (None, Some(name)) => c.queue_by_name(&name).ok().flatten().map(|q| q.id),
                    (None, None) => None,
                };
                if let Some(q) = queue {
                    c.enqueue(q, id)?;
                }
                Ok((id, queue))
            })
            .await
    }
}

/// The headers the request asks for: the browser's three, then the others.
/// One with a line break, or a name that is empty or has spaces, is dropped.
fn request_headers(r: &AddRequest) -> Vec<(String, String)> {
    let mut h = browser_headers(
        r.referer.as_deref(),
        r.cookies.as_deref(),
        r.user_agent.as_deref(),
    );
    for (k, v) in &r.headers {
        let (k, v) = (k.trim(), v.trim());
        let bad_name = k.is_empty() || k.contains(|c: char| c.is_whitespace() || c == ':');
        if bad_name || v.contains(['\r', '\n']) {
            continue;
        }
        h.push((k.to_string(), v.to_string()));
    }
    h
}
