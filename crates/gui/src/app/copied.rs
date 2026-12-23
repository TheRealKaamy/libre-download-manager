//! Links the user copied. When they come back to LDM, the window tells the host,
//! which reads the clipboard and answers with [`Event::LinksCopied`] if there are
//! new download links in it.
//!
//! [`Event::LinksCopied`]: ldm_ipc::api::Event::LinksCopied

use ldm_ipc::api::{AppReq, BrowserReq, Request};
use ldm_model::settings::CopiedLinks;

use super::LdmApp;
use crate::win::{Open, Win};

/// Without the focus for less than this (seconds), the user didn't leave: the
/// focus only moved between LDM's own windows.
const LEFT_AFTER: f64 = 0.3;

/// Knows when the user comes back to LDM from another program.
#[derive(Debug)]
pub(super) struct Presence {
    /// Since when none of LDM's windows has the focus.
    gone_since: Option<f64>,
    /// They left, and haven't been back at the main window yet.
    away: bool,
}

impl Presence {
    pub(super) fn new() -> Self {
        Self {
            gone_since: None,
            away: true,
        }
    }

    /// Called each frame. `any`: one of LDM's windows has the focus. `main`: it is
    /// the main window, or one that counts as it. Returns whether the user has
    /// just come back. A window that opens by itself (a finished download)
    /// doesn't bring them back.
    fn update(&mut self, any: bool, main: bool, now: f64) -> bool {
        if !any {
            self.gone_since.get_or_insert(now);
            return false;
        }
        if let Some(t) = self.gone_since.take() {
            self.away |= now - t >= LEFT_AFTER;
        }
        main && std::mem::take(&mut self.away)
    }
}

impl LdmApp {
    /// Tell the host when the user comes back to LDM.
    pub(super) fn watch_focus(&mut self, ctx: &egui::Context) {
        let (root, now) = ctx.input(|i| (i.viewport().focused == Some(true), i.time));
        let focused = self.frames.focused;
        let add_url = self
            .find_win(|w| matches!(w, Win::AddUrl(_)))
            .is_some_and(|w| focused == Some(w.win.viewport()));
        // LDM may be in front only because the browser gave it a download. That
        // is known once the host has answered.
        let main = (root || add_url) && !self.asked_for_captures();
        let any = root || focused.is_some();
        if self.presence.update(any, main, now) && !self.busy() {
            self.request(AppReq::Focused);
        }
    }

    fn asked_for_captures(&self) -> bool {
        let captures = |r: &Request| {
            matches!(
                r,
                Request::Browser(BrowserReq::Take | BrowserReq::TakeLinks)
            )
        };
        self.pending.values().any(|(_, r)| captures(r))
    }

    /// The host found new links. If the user has left LDM again, they see them
    /// only if they want to see them right away.
    pub(super) fn links_copied(&mut self, links: &[String]) {
        let anywhere = self.store.settings.copied_links() == CopiedLinks::Anywhere;
        if anywhere || self.presence.gone_since.is_none() {
            self.offer_copied(links);
        }
    }

    /// Offer to add links the user copied: Add URL for one, the batch window for
    /// several. Does nothing while they are busy with something else.
    pub fn offer_copied(&mut self, links: &[String]) {
        if links.is_empty() || self.busy() {
            return;
        }
        self.focus_main();
        if let [link] = links {
            self.open_add_url(Some(link.clone()));
            let add_url = self.find_win(|w| matches!(w, Win::AddUrl(_)));
            if let Some(Open {
                win: Win::AddUrl(a),
                ..
            }) = add_url
            {
                a.copied = true;
            }
        } else {
            self.wins.retain(|w| !matches!(w.win, Win::AddUrl(_)));
            self.open_batch(Some(&links.join("\n")));
        }
    }

    /// The user is adding a download or has a question to answer. An empty Add
    /// URL doesn't count, nor one that still shows the link LDM offered.
    fn busy(&self) -> bool {
        self.store.countdown.is_some()
            || self.wins.iter().any(|w| match &w.win {
                Win::AddUrl(a) => a.probing || !(a.copied || a.url.trim().is_empty()),
                Win::FileInfo(_)
                | Win::Duplicate(_)
                | Win::Batch(_)
                | Win::NewAddress(_)
                | Win::Delete(_)
                | Win::Quit(_)
                | Win::Countdown(_) => true,
                Win::Properties(_)
                | Win::Progress(_)
                | Win::Complete(_)
                | Win::Queues(_)
                | Win::Options(_)
                | Win::Update(_) => false,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_ldm_counts_as_coming_back_once() {
        let mut p = Presence::new();
        assert!(!p.update(false, false, 0.0), "no focus yet");
        assert!(p.update(true, true, 0.1));
        assert!(!p.update(true, true, 5.0), "still here");
    }

    #[test]
    fn coming_back_from_another_program_counts() {
        let mut p = Presence::new();
        p.update(true, true, 0.0);
        assert!(!p.update(false, false, 10.0));
        assert!(!p.update(false, false, 11.0));
        assert!(p.update(true, true, 12.0));
    }

    #[test]
    fn moving_between_ldms_windows_does_not_count() {
        let mut p = Presence::new();
        p.update(true, true, 0.0);
        // The main window loses the focus a moment before the other one gets it.
        assert!(!p.update(false, false, 10.0));
        assert!(!p.update(true, false, 10.1), "another window");
        assert!(!p.update(false, false, 20.0));
        assert!(!p.update(true, true, 20.1), "and back");
    }

    #[test]
    fn a_window_that_opens_by_itself_does_not_count() {
        let mut p = Presence::new();
        p.update(true, true, 0.0);
        p.update(false, false, 10.0);
        assert!(!p.update(true, false, 20.0), "it took the focus");
        assert!(p.update(true, true, 21.0), "now they click the main window");
    }
}
