//! The selection in the download list, and what it allows.

use egui::Modifiers;
use rdm_ipc::api::{ItemId, QueueId};

use super::RdmApp;
use crate::store::{View, shown};

impl RdmApp {
    pub(crate) fn select_only(&mut self, id: ItemId) {
        self.sel.clear();
        self.sel.insert(id);
        self.anchor = Some(id);
        self.cursor = Some(id);
        self.scroll_to_cursor = true;
    }

    /// Click semantics: plain = only this; command = toggle; shift = range from anchor.
    pub(crate) fn click_row(&mut self, id: ItemId, m: Modifiers) {
        if m.shift {
            let rows = self.store.index().to_vec();
            let a = self.anchor.and_then(|a| rows.iter().position(|x| *x == a));
            let b = rows.iter().position(|x| *x == id);
            if let (Some(a), Some(b)) = (a, b) {
                if !m.command {
                    self.sel.clear();
                }
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                self.sel.extend(rows[lo..=hi].iter().copied());
                self.cursor = Some(id);
                return;
            }
        }
        if m.command {
            if !self.sel.remove(&id) {
                self.sel.insert(id);
            }
            self.anchor = Some(id);
            self.cursor = Some(id);
            return;
        }
        self.select_only(id);
    }

    /// Arrow/Page/Home/End movement; `extend` keeps the anchor (Shift).
    pub(crate) fn move_cursor(&mut self, delta: isize, extend: bool) {
        let rows = self.store.index().to_vec();
        if rows.is_empty() {
            return;
        }
        let cur = self.cursor.and_then(|c| rows.iter().position(|x| *x == c));
        let next = match cur {
            None if delta >= 0 => 0,
            None => rows.len() - 1,
            Some(i) => i.saturating_add_signed(delta).min(rows.len() - 1),
        };
        let id = rows[next];
        if extend {
            let anchor = self.anchor.unwrap_or(id);
            self.anchor = Some(anchor);
            self.click_row(id, Modifiers::SHIFT);
        } else {
            self.select_only(id);
        }
        self.scroll_to_cursor = true;
    }

    pub(crate) fn selected_shown(
        &self,
    ) -> impl Iterator<Item = (ItemId, crate::store::Shown)> + '_ {
        self.sel.iter().filter_map(|id| {
            let it = self.store.items.get(id)?;
            Some((*id, shown(it, self.store.progress.get(id))))
        })
    }

    pub(crate) fn can_resume(&self) -> bool {
        self.selected_shown()
            .any(|(_, s)| !s.is_active() && s != crate::store::Shown::Completed)
    }

    pub(crate) fn can_stop(&self) -> bool {
        self.selected_shown()
            .any(|(_, s)| s.is_active() || s == crate::store::Shown::Queued)
    }

    pub(crate) fn any_active(&self) -> bool {
        !self.store.progress.is_empty()
    }

    /// The queue the toolbar's Start/Stop queue buttons act on.
    pub(crate) fn focused_queue(&self) -> Option<QueueId> {
        match self.store.view() {
            View::Queue(q) => Some(*q),
            _ => self.store.queues.iter().find(|q| q.is_main()).map(|q| q.id),
        }
    }
}
