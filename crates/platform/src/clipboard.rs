//! Clipboard watching: report the clipboard text each time it changes.
//! Uses `arboard` (Windows, macOS, Linux X11, and Linux Wayland through the
//! data-control protocol, so no window focus is needed). Checks once a second on
//! its own thread.

use std::time::Duration;

/// Watch the clipboard until `on_change` returns false. The text present when
/// watching starts is not reported. Returns at once (with a warning) when the
/// clipboard can't be opened.
pub fn watch(mut on_change: impl FnMut(String) -> bool + Send + 'static) {
    let spawned = std::thread::Builder::new()
        .name("rdm-clipboard".into())
        .spawn(move || {
            let mut cb = match arboard::Clipboard::new() {
                Ok(c) => c,
                Err(e) => {
                    tracing::info!(%e, "clipboard not available; not watching it");
                    return;
                }
            };
            let mut last = cb.get_text().ok();
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let now = cb.get_text().ok();
                if now.is_some() && now != last {
                    last.clone_from(&now);
                    if let Some(t) = now
                        && !on_change(t)
                    {
                        return;
                    }
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(%e, "could not start the clipboard watcher");
    }
}
