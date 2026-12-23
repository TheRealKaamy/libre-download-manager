//! Copied links: copying a link to a file offers to download it; copying
//! several opens the batch list. A link counts when its extension belongs to a
//! category (zip, iso, mp4 and so on), so copying a web page address does
//! nothing. Links already in the list are skipped (this also covers LDM's own
//! "Copy address").
//!
//! When it offers them is a setting ([`CopiedLinks`]). By default LDM reads the
//! clipboard only when the user comes back to one of its windows.

use std::collections::HashSet;
use std::sync::Arc;

use ldm_ipc::api::{Event, EventMsg, Settings};
use ldm_ipc::text::{links_in, url_extension};
use ldm_model::settings::CopiedLinks;
use ldm_platform::clipboard::Clipboard;
use tokio::runtime::Handle;
use tokio::sync::broadcast::error::RecvError;
use tracing::debug;

use crate::host::Host;

impl Host {
    /// The links in `text` worth offering, or none.
    pub async fn clipboard_offer(&self, text: &str) -> Vec<String> {
        let setting = self.ctx.settings().await.copied_links();
        if setting == CopiedLinks::Ignore || text.len() > 1 << 20 {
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

    /// The clipboard has a new text: offer the download links in it.
    pub async fn clipboard_changed(&self, text: &str) {
        let offer = self.clipboard_offer(text).await;
        if offer.is_empty() {
            return;
        }
        debug!(links = offer.len(), "download links copied");
        self.ctx.emit(Event::LinksCopied(offer));
    }
}

/// Follow the clipboard for the life of the host.
pub fn watch(host: Arc<Host>, rt: &Handle) {
    let clipboard = Clipboard::start(on_text(&host, rt));
    rt.spawn(follow(host, clipboard));
}

/// Like [`watch`], but the text comes from `read` (for tests).
pub fn watch_reader(
    host: Arc<Host>,
    rt: &Handle,
    read: impl FnMut() -> Option<String> + Send + 'static,
) {
    let clipboard = Clipboard::with_reader(read, on_text(&host, rt));
    rt.spawn(follow(host, clipboard));
}

/// The clipboard is read on a thread of its own; the work runs on `rt`.
fn on_text(host: &Arc<Host>, rt: &Handle) -> impl FnMut(String) + Send + 'static {
    let (host, rt) = (host.clone(), rt.clone());
    move |text| {
        let host = host.clone();
        rt.spawn(async move { host.clipboard_changed(&text).await });
    }
}

/// Read the clipboard as the settings say: all the time, when the user comes
/// back to LDM, or never.
async fn follow(host: Arc<Host>, clipboard: Clipboard) {
    let all_the_time = |s: &Settings| s.copied_links() == CopiedLinks::Anywhere;
    let mut events = host.subscribe();
    clipboard.watch(all_the_time(&host.settings().await));
    loop {
        tokio::select! {
            () = host.app.focused.notified() => {
                if host.settings().await.copied_links() != CopiedLinks::Ignore {
                    clipboard.look();
                }
            }
            e = events.recv() => match e {
                Ok(EventMsg { event: Event::SettingsChanged(s), .. }) => {
                    clipboard.watch(all_the_time(&s));
                }
                // A settings change may be among the missed events.
                Err(RecvError::Lagged(_)) => {
                    clipboard.watch(all_the_time(&host.settings().await));
                }
                Ok(EventMsg { event: Event::Quitting, .. }) | Err(RecvError::Closed) => return,
                Ok(_) => {}
            }
        }
    }
}
