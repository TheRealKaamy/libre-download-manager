//! The batch window: many addresses at once (see [`crate::batch`] for the list).

use std::fmt::Write as _;
use std::time::Duration;

use egui::{Key, RichText, Ui, vec2};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{
    AddOutcome, AddRequest, ApiError, AppReq, ItemId, ItemReq, NoticeLevel, QueueId, QueueKind,
    QueueReq, Reply, Request, SettingsReq,
};

use super::frame::{footer, muted, pick_folder, picked, pressed};
use super::{Act, Shared, Spec, Window, close_requested, failed};
use crate::batch::{After, Batch, LIST_H, SIZE, Size, Source, new_queue_name, pick_program};
use crate::fmt;
use crate::theme;
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;
use crate::widgets::menu::{self, Lead};

pub(super) const KEY: &str = "batch";

impl Batch {
    /// The tabs (pattern or pasted links) and the fields of the source.
    fn source_rows(&mut self, ui: &mut Ui) {
        let pal = theme::palette(ui.ctx());
        if self.source != Source::Browser {
            let mut tab = match self.source {
                Source::Pasted => 1,
                _ => 0,
            };
            if form::tabs(
                ui,
                "batch-tabs",
                &mut tab,
                &["From a pattern", "Pasted links"],
            ) {
                self.focused = false;
            }
            self.source = if tab == 0 {
                Source::Template
            } else {
                Source::Pasted
            };
            ui.add_space(theme::SP1);
        }
        match self.source {
            Source::Browser => {
                let from = self
                    .page_host()
                    .map_or("the browser".to_string(), |h| h.clone());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Links you selected on {from}")).color(pal.text2),
                    );
                    form::info(
                        ui,
                        "Uncheck the links you don't want. rdm downloads each one with your \
                         browser's login for that site, like the browser would.",
                    );
                });
            }
            Source::Template => self.template_rows(ui),
            Source::Pasted => {
                controls::row(ui, "Links", |ui| {
                    let r = ui.add_sized(
                        vec2(ui.available_width(), 84.0),
                        egui::TextEdit::multiline(&mut self.pasted)
                            .id(egui::Id::new("batch-pasted"))
                            .hint_text("Paste links here, one per line")
                            .font(egui::TextStyle::Monospace),
                    );
                    if !self.focused {
                        self.focused = true;
                        r.request_focus();
                    }
                });
            }
        }
    }

    fn template_rows(&mut self, ui: &mut Ui) {
        let pal = theme::palette(ui.ctx());
        let r = controls::field_row(
            ui,
            "Address",
            egui::Id::new("batch-template"),
            &mut self.template,
            "https://example.com/file.part*.rar",
        );
        if !self.focused {
            self.focused = true;
            r.request_focus();
        }
        controls::row(ui, "From", |ui| {
            ui.spacing_mut().item_spacing.x = theme::SP2;
            ui.allocate_ui(vec2(90.0, theme::CONTROL_H + 4.0), |ui| {
                controls::field(ui, egui::Id::new("batch-from"), &mut self.from, "1")
            });
            ui.label(RichText::new("to").color(pal.text2));
            ui.allocate_ui(vec2(90.0, theme::CONTROL_H + 4.0), |ui| {
                controls::field(ui, egui::Id::new("batch-to"), &mut self.to, "16")
            });
            ui.add_space(theme::SP3);
            ui.label(RichText::new("every").color(pal.text2));
            form::spin(
                ui,
                egui::Id::new("batch-step"),
                &mut self.step,
                1..=1000,
                false,
                true,
            );
            form::info(
                ui,
                "Write * in the address where the number goes. rdm adds one download for \
                 each number from the first to the last.\n\n\
                 Example: file.part*.rar from 1 to 3 gives file.part1.rar, file.part2.rar \
                 and file.part3.rar.\n\n\
                 Letters work too (a to z). To get 01, 02, 03, write 01 as the first \
                 number.",
            );
        });
    }

    /// The addresses with check marks and sizes, and the space they need.
    fn review_list(&mut self, ui: &mut Ui, chosen: usize) {
        let pal = theme::palette(ui.ctx());
        let n = self.list.len();
        let space = self.space();
        let sizing = self.sizing();
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(if n == 0 {
                    "No addresses yet".to_string()
                } else {
                    format!("{chosen} of {n} addresses")
                })
                .font(theme::font_bold(theme::BODY)),
            );
            if chosen > 0 && (space.total > 0 || sizing) {
                let t = if sizing {
                    "Checking sizes...".to_string()
                } else if space.unknown > 0 {
                    format!("{} + {} unknown", fmt::size(space.total), space.unknown)
                } else {
                    fmt::size(space.total)
                };
                ui.label(RichText::new(t).color(pal.text2));
            }
            if n > 0 {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if controls::flat_button(ui, icon::SQUARE, "None").clicked() {
                        self.list.iter_mut().for_each(|(_, on)| *on = false);
                    }
                    if controls::flat_button(ui, icon::CHECK_SQUARE, "All").clicked() {
                        self.list.iter_mut().for_each(|(_, on)| *on = true);
                    }
                });
            }
        });
        let frame = egui::Frame::NONE
            .fill(pal.bg_sunken)
            .corner_radius(egui::CornerRadius::same(theme::RADIUS_CONTROL))
            .inner_margin(egui::Margin::same(theme::margin(theme::SP2)));
        frame.show(ui, |ui| {
            ui.set_min_size(vec2(ui.available_width(), LIST_H));
            ui.set_max_height(LIST_H);
            if let Some(e) = &self.error {
                controls::message(ui, icon::WARNING_CIRCLE, e, pal.error);
            } else if n == 0 {
                muted(
                    ui,
                    match self.source {
                        Source::Template => "The addresses appear here as you type.",
                        Source::Pasted => "The links you paste appear here.",
                        Source::Browser => "The selection had no links.",
                    },
                );
            } else {
                self.list_rows(ui);
            }
        });
        for (dir, need, free) in &space.short {
            let where_ = if dir.is_empty() {
                "the download folder"
            } else {
                dir
            };
            controls::message(
                ui,
                icon::WARNING,
                &format!(
                    "Not enough space in {where_}: needs {}, {} free.",
                    fmt::size(*need),
                    fmt::size(*free)
                ),
                pal.paused,
            );
        }
    }

    fn list_rows(&mut self, ui: &mut Ui) {
        let pal = theme::palette(ui.ctx());
        let row_h = 24.0;
        let n = self.list.len();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .max_height(LIST_H)
            .show_rows(ui, row_h, n, |ui, rows| {
                let w = ui.available_width();
                for i in rows {
                    let size = match self.sizes.get(&self.list[i].0) {
                        Some(Size::Known { bytes: Some(s), .. }) => fmt::size(*s),
                        Some(Size::Known { bytes: None, .. }) => "?".into(),
                        Some(Size::Failed) => "-".into(),
                        _ => String::new(),
                    };
                    let text = self
                        .browser
                        .as_ref()
                        .and_then(|x| x.texts.get(&self.list[i].0))
                        .cloned();
                    let (u, on) = &mut self.list[i];
                    let label = u.clone();
                    ui.horizontal(|ui| {
                        ui.allocate_ui(vec2(w - 90.0, row_h), |ui| {
                            let r = controls::checkbox(ui, on, &label);
                            if let Some(t) = &text {
                                r.on_hover_text(t);
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new(size).size(theme::SMALL).color(pal.text2));
                        });
                    });
                }
            });
    }

    /// Folder and queue.
    fn where_rows(&mut self, ui: &mut Ui, sh: &Shared) {
        let (_, browse) = form::folder_row(
            ui,
            "Save to",
            egui::Id::new("batch-dir"),
            &mut self.dest_dir,
            "Category folder, else the default folder",
            self.picking.is_none(),
            None,
        );
        if browse {
            self.picking = Some(pick_folder(ui.ctx(), self.dest_dir.trim()));
        }
        let queues: Vec<(QueueId, &str)> = sh
            .store
            .queues
            .iter()
            .filter(|q| q.kind == QueueKind::Download)
            .map(|q| (q.id, rdm_model::queue_display_name(&q.name)))
            .collect();
        let current = if self.new_queue.is_some() {
            "New queue".to_string()
        } else {
            self.queue
                .and_then(|q| queues.iter().find(|(id, _)| *id == q))
                .map_or("No queue".to_string(), |(_, n)| (*n).to_string())
        };
        let suggested = new_queue_name(self.page_host().as_deref(), queues.iter().map(|q| q.1));
        let mut name_focus = false;
        controls::row(ui, "Queue", |ui| {
            controls::dropdown(ui, "Queue", &current, 240.0, |ui| {
                let none = self.queue.is_none() && self.new_queue.is_none();
                if menu::item(ui, Lead::Radio(none), "No queue", None, true).clicked() {
                    self.queue = None;
                    self.new_queue = None;
                }
                for (id, name) in &queues {
                    let on = self.new_queue.is_none() && self.queue == Some(*id);
                    if menu::item(ui, Lead::Radio(on), name, None, true).clicked() {
                        self.queue = Some(*id);
                        self.new_queue = None;
                    }
                }
                menu::separator(ui);
                if menu::item(ui, Lead::Icon(icon::PLUS), "New queue...", None, true).clicked() {
                    self.new_queue = Some(suggested.clone());
                    name_focus = true;
                }
            });
            ui.add_space(theme::SP3);
            let start = if self.queue.is_some() || self.new_queue.is_some() {
                "Start the queue"
            } else {
                "Start now"
            };
            controls::checkbox(ui, &mut self.start, start);
        });
        if let Some(name) = self.new_queue.as_mut() {
            let r = controls::field_row(
                ui,
                "Queue name",
                egui::Id::new("batch-new-queue"),
                name,
                "Name of the new queue",
            );
            if name_focus {
                r.request_focus();
            }
        }
    }

    /// What to do once every download is done.
    fn after_rows(&mut self, ui: &mut Ui) {
        controls::row(ui, "When done", |ui| {
            controls::dropdown(ui, "When done", self.after.label(), 240.0, |ui| {
                for a in After::ALL {
                    if menu::item(ui, Lead::Radio(self.after == a), a.label(), None, true).clicked()
                    {
                        self.after = a;
                    }
                }
            });
            form::info(
                ui,
                "rdm does this one time, after all the files in this list are \
                 downloaded.\n\n\"The first file\" is the top file in the list. For a split \
                 archive, that is part 1.",
            );
        });
        if self.after != After::Run {
            return;
        }
        let (_, browse) = form::folder_row(
            ui,
            "Program",
            egui::Id::new("batch-program"),
            &mut self.program,
            "Program to run",
            self.picking_program.is_none(),
            None,
        );
        if browse {
            self.picking_program = Some(pick_program(ui.ctx()));
        }
        form::field_info_row(
            ui,
            "Arguments",
            egui::Id::new("batch-args"),
            &mut self.args,
            "[File]",
            "What rdm passes to the program. rdm puts the path of the first file where \
             you write [File].\n\n\
             Example, to unpack with 7-Zip: x [File]\n\n\
             If a part has spaces in it, put it in quotes.",
        );
    }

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
