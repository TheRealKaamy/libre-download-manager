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
    pub fn clipboard_offer(&self, text: &str) -> Vec<String> {
        let on = self
            .catalog()
            .setting::<bool>(CLIPBOARD_WATCH_KEY)
            .ok()
            .flatten()
            .unwrap_or(true);
        if !on || text.len() > 1 << 20 {
            return Vec::new();
        }
        let links = links_in(text);
        if links.is_empty() {
            return links;
        }
        let exts: HashSet<String> = self
            .catalog()
            .categories()
            .unwrap_or_default()
            .into_iter()
            .flat_map(|c| c.extensions)
            .map(|e| e.to_ascii_lowercase())
            .collect();
        let known: HashSet<String> = self
            .catalog()
            .items()
            .unwrap_or_default()
            .into_iter()
            .map(|i| i.url)
            .collect();
        links
            .into_iter()
            .filter(|l| !known.contains(l))
            .filter(|l| url_extension(l).is_some_and(|e| exts.contains(&e)))
            .collect()
    }

    /// The clipboard changed: open Add URL (one link) or the batch list (several).
    pub fn clipboard_changed(&self, text: &str) {
        let offer = self.clipboard_offer(text);
        if offer.is_empty() {
            return;
        }
        debug!(links = offer.len(), "download links copied");
        self.emit(Event::ShowUi {
            add_url: Some(offer.join("\n")),
            batch: false,
            quit: false,
        });
    }
}

/// Watch the clipboard for the life of the host.
pub fn watch(host: Arc<Host>) {
    rdm_platform::clipboard::watch(move |text| {
        if host.is_quitting() {
            return false;
        }
        host.clipboard_changed(&text);
        true
    });
}
