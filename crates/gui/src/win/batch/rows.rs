//! The parts of the batch form: where the addresses come from, the list, where to save, what to do after.

use egui::{RichText, Ui, vec2};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{QueueId, QueueKind};

use super::list::{After, Batch, LIST_H, Size, Source, new_queue_name, pick_program};
use crate::widgets::controls;
use crate::widgets::form;
use crate::widgets::menu::{self, Lead};
use crate::win::Shared;
use crate::win::frame::{muted, pick_folder};
use crate::{fmt, theme};

impl Batch {
    /// The tabs (pattern or pasted links) and the fields of the source.
    pub(super) fn source_rows(&mut self, ui: &mut Ui) {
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

    pub(super) fn template_rows(&mut self, ui: &mut Ui) {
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
    pub(super) fn review_list(&mut self, ui: &mut Ui, chosen: usize) {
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

    pub(super) fn list_rows(&mut self, ui: &mut Ui) {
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
    pub(super) fn where_rows(&mut self, ui: &mut Ui, sh: &Shared) {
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
    pub(super) fn after_rows(&mut self, ui: &mut Ui) {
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
}
