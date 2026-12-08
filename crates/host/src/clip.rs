//! Clipboard watching: copying a link to a file offers to download it;
//! copying several opens the batch list. A link counts when its extension belongs
//! to a category (zip, iso, mp4 and so on), so copying a web page address does
//! nothing.
//! Links already in the list are skipped (this also covers rdm's own "Copy
//! address").

use std::collections::HashSet;
use std::sync::Arc;

use rdm_ipc::api::{CLIPBOARD_WATCH_KEY, Event};
use rdm_ipc::text::{links_in, url_extension};
use tracing::debug;

use crate::host::Host;

impl Host {
    /// The links in `text` worth offering, or none.
    pub async fn clipboard_offer(&self, text: &str) -> Vec<String> {
        let on = self.ctx.setting::<bool>(CLIPBOARD_WATCH_KEY).await;
        if !on.unwrap_or(true) || text.len() > 1 << 20 {
            return Vec::new();
        }
        let links = links_in(text);
        if links.is_empty() {
            return links;
        }
        let known = self
            .ctx
            .call(|c| {
                let exts: HashSet<String> = c
                    .categories()?
                    .into_iter()
                    .flat_map(|c| c.extensions)
                    .map(|e| e.to_ascii_lowercase())
                    .collect();
                let urls: HashSet<String> = c.items()?.into_iter().map(|i| i.url).collect();
                Ok((exts, urls))
            })
            .await;
        let Ok((exts, urls)) = known else {
            return Vec::new();
        };
        links
            .into_iter()
            .filter(|l| !urls.contains(l))
            .filter(|l| url_extension(l).is_some_and(|e| exts.contains(&e)))
            .collect()
    }

    /// The clipboard changed: open Add URL (one link) or the batch list (several).
    pub async fn clipboard_changed(&self, text: &str) {
        let offer = self.clipboard_offer(text).await;
        if offer.is_empty() {
            return;
        }
        debug!(links = offer.len(), "download links copied");
        self.ctx.emit(Event::ShowUi {
            add_url: Some(offer.join("\n")),
            batch: false,
            quit: false,
        });
    }
}

/// Watch the clipboard for the life of the host. The platform calls back on a
/// thread of its own; the work runs on `rt`.
pub fn watch(host: Arc<Host>, rt: tokio::runtime::Handle) {
    rdm_platform::clipboard::watch(move |text| {
        if host.is_quitting() {
            return false;
        }
        let h = host.clone();
        rt.spawn(async move { h.clipboard_changed(&text).await });
        true
    });
}
