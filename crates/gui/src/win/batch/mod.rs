//! The batch window: many addresses at once (the list itself is in [`list`]).

use std::fmt::Write as _;
use std::time::Duration;

use egui::{Key, Ui};
use list::{After, SIZE, Size};
use rdm_ipc::api::{
    AddOutcome, AddRequest, ApiError, AppReq, ItemId, ItemReq, NoticeLevel, QueueKind, QueueReq,
    Reply, Request, SettingsReq,
};

use super::frame::{footer, picked, pressed};
use super::{Act, Shared, Spec, Window, close_requested, failed};

mod list;
mod ranges;
mod rows;

use crate::theme;
use crate::widgets::controls::{self, Kind};
pub(crate) use list::{Batch, Source, links_in};

pub(super) const KEY: &str = "batch";

impl Batch {
    /// The size and free-space lookups the list needs.
    fn lookups(&mut self) -> Vec<Act> {
        let (urls, dirs) = self.next_lookups();
        let mut acts: Vec<Act> = urls
            .into_iter()
            .map(|url| {
                // Links behind a login need the browser's cookies to be checked.
                let (referer, cookies, user_agent) = self.context(&url);
                Act::Send(
                    ItemReq::Probe {
                        url,
                        referer,
                        cookies,
                        user_agent,
                    }
                    .into(),
                )
            })
            .collect();
        acts.extend(
            dirs.into_iter()
                .map(|dir| Act::Send(SettingsReq::FreeSpace { dir }.into())),
        );
        if self.sizing() {
            // Until the list settles and the answers are in (not while idle).
            acts.push(Act::RepaintAfter(Duration::from_millis(250)));
        }
        acts
    }

    /// Add the chosen addresses (into a new queue, which is made first).
    fn send(&mut self) -> Vec<Act> {
        // A new queue first; the downloads go in once it exists.
        if let Some(name) = self.new_queue.clone() {
            self.waiting = 1;
            self.error = None;
            let req = QueueReq::Create {
                name: name.trim().to_string(),
                kind: QueueKind::Download,
            };
            return vec![Act::Send(req.into())];
        }
        let urls = self.chosen();
        self.waiting = urls.len();
        self.added = 0;
        self.skipped = 0;
        self.failed.clear();
        self.error = None;
        let dest_dir = Some(self.dest_dir.trim().to_string()).filter(|d| !d.is_empty());
        let (queue, start) = (self.queue, self.start);
        // With an action, the downloads start only once it is set (when every add
        // is answered), so none can finish without it.
        let start_now = start && queue.is_none() && self.after == After::Nothing;
        self.start_after = start && queue.is_none() && !start_now;
        self.sent.clone_from(&urls);
        urls.into_iter()
            .map(|url| {
                let (referer, cookies, user_agent) = self.context(&url);
                let req = AddRequest {
                    url,
                    dest_dir: dest_dir.clone(),
                    queue,
                    // In a queue the queue starts them (in order, at its pace).
                    start: start_now,
                    referer,
                    cookies,
                    user_agent,
                    ..AddRequest::default()
                };
                Act::Send(ItemReq::Add(req).into())
            })
            .collect()
    }

    /// One add of the list was answered: `index` in the list, the download's id.
    /// Once all are, set the action, start what should start, and say how it went.
    fn one_added(
        &mut self,
        index: usize,
        id: Option<ItemId>,
        outcome: Result<bool, String>,
    ) -> Vec<Act> {
        self.waiting = self.waiting.saturating_sub(1);
        if let Some(id) = id {
            self.ids.push((index, id, outcome == Ok(true)));
        }
        match outcome {
            Ok(true) => self.added += 1,
            Ok(false) => self.skipped += 1,
            Err(e) => self.failed.push(e),
        }
        if self.waiting > 0 {
            return Vec::new();
        }
        let mut acts = self.when_all_added();
        let (added, skipped) = (self.added, self.skipped);
        if self.failed.is_empty() {
            acts.push(Act::Close);
        } else {
            self.error = Some(format!(
                "{} couldn't be added: {}",
                self.failed.len(),
                self.failed.first().cloned().unwrap_or_default()
            ));
            self.added = 0;
            self.skipped = 0;
            self.failed.clear();
        }
        let mut text = format!(
            "Added {added} download{}",
            if added == 1 { "" } else { "s" }
        );
        if skipped > 0 {
            let _ = write!(text, " ({skipped} already in the list)");
        }
        acts.push(Act::Notify(NoticeLevel::Info, text));
        acts
    }

    /// The action, then the starts (so no part finishes without the action).
    fn when_all_added(&mut self) -> Vec<Act> {
        let start_queue = self.start.then_some(self.queue).flatten();
        self.ids.sort_by_key(|(i, _, _)| *i);
        let mut acts = Vec::new();
        if let Some(action) = self.group_action().filter(|_| !self.ids.is_empty()) {
            let ids = self.ids.iter().map(|(_, id, _)| *id).collect();
            acts.push(Act::Send(AppReq::SetGroupAction { ids, action }.into()));
        }
        let start_ids: Vec<ItemId> = if self.start_after {
            self.ids
                .iter()
                .filter(|(_, _, new)| *new)
                .map(|(_, id, _)| *id)
                .collect()
        } else {
            Vec::new()
        };
        self.start_after = false;
        self.ids.clear();
        if !start_ids.is_empty() {
            acts.push(Act::Send(ItemReq::Start { ids: start_ids }.into()));
        }
        if self.added > 0
            && let Some(id) = start_queue
        {
            acts.push(Act::Send(QueueReq::Start { id }.into()));
        }
        acts
    }
}

impl Window for Batch {
    fn spec(&mut self, _sh: &Shared) -> Option<Spec> {
        let title = if self.source == Source::Browser {
            "Download links"
        } else {
            "Add many downloads"
        };
        Some(Spec::new(KEY, title, SIZE))
    }

    fn show(&mut self, ui: &mut Ui, sh: &Shared) -> Vec<Act> {
        let mut acts = self.lookups();
        if let Some(p) = picked(&mut self.picking) {
            self.dest_dir = p;
        }
        if let Some(p) = picked(&mut self.picking_program) {
            self.program = p;
        }
        let busy = self.waiting > 0;
        let mut cancel = close_requested(ui) && !busy;
        let mut add = false;
        ui.spacing_mut().item_spacing.y = theme::SP2;
        self.source_rows(ui);
        self.refresh();
        ui.add_space(theme::SP1);
        let chosen = self.list.iter().filter(|(_, on)| *on).count();
        self.review_list(ui, chosen);
        ui.add_space(theme::SP2);
        self.where_rows(ui, sh);
        self.after_rows(ui);
        let run_ok = self.after != After::Run || !self.program.trim().is_empty();
        let queue_ok = self.new_queue.as_ref().is_none_or(|n| !n.trim().is_empty());
        let can_add = chosen > 0 && !busy && run_ok && queue_ok;
        footer(ui, |ui| {
            let label = if busy {
                "Adding...".to_string()
            } else {
                format!("Add {chosen}")
            };
            if controls::button(ui, &label, Kind::Primary, can_add).clicked() {
                add = true;
            }
            if controls::button(ui, "Cancel", Kind::Secondary, !busy).clicked() {
                cancel = true;
            }
        });
        if can_add && pressed(ui, Key::Enter) && ui.ctx().memory(|m| m.focused().is_none()) {
            add = true;
        }
        if cancel {
            acts.push(Act::Close);
        } else if add {
            acts.extend(self.send());
        }
        acts
    }

    fn on_reply(&mut self, req: &Request, r: Result<Reply, ApiError>) -> Vec<Act> {
        match req {
            Request::Items(ItemReq::Add(add)) => {
                let index = self.sent.iter().position(|u| *u == add.url).unwrap_or(0);
                match r {
                    Ok(Reply::Added(out)) => {
                        let (added, id) = match out {
                            AddOutcome::Added(id) => (true, Some(id)),
                            AddOutcome::Existing(id) => (false, Some(id)),
                            AddOutcome::Duplicate { existing, .. } => (false, existing),
                        };
                        self.one_added(index, id, Ok(added))
                    }
                    Ok(_) => Vec::new(),
                    Err(e) => self.one_added(index, None, Err(e.message)),
                }
            }
            Request::Items(ItemReq::Probe { url, .. }) => {
                let size = match r {
                    Ok(Reply::Probed(p)) => Size::Known {
                        bytes: p.size,
                        dir: p.dest_dir,
                    },
                    _ => Size::Failed,
                };
                self.probing = self.probing.saturating_sub(1);
                self.sizes.insert(url.clone(), size);
                Vec::new()
            }
            Request::Settings(SettingsReq::FreeSpace { dir }) => {
                let free = match r {
                    Ok(Reply::FreeSpace(free)) => free,
                    _ => None,
                };
                self.free.insert(dir.clone(), free);
                Vec::new()
            }
            Request::Queues(QueueReq::Create { .. }) => {
                self.waiting = 0;
                match r {
                    Ok(Reply::QueueCreated(id)) => {
                        self.queue = Some(id);
                        self.new_queue = None;
                        self.send()
                    }
                    Ok(_) => Vec::new(),
                    Err(e) => {
                        self.error = Some(format!("Couldn't make the queue: {}", e.message));
                        Vec::new()
                    }
                }
            }
            _ => r.err().map(|e| failed(req, &e)).into_iter().collect(),
        }
    }
}
