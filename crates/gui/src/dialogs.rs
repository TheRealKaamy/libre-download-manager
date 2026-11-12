//! Dialogs. Step 4 shows them as in-window modals; step 5
//! moves them to their own windows (deferred viewports) with File Info, progress and
//! completion dialogs.

use egui::{Key, RichText, Ui};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{AddRequest, DuplicateChoice, ItemId, QueueId, Request};

use crate::app::{Pending, RdmApp};
use crate::theme;

#[derive(Debug)]
pub struct AddUrl {
    pub url: String,
    pub queue: Option<QueueId>,
    pub error: Option<String>,
    pub busy: bool,
    focused: bool,
}

impl AddUrl {
    pub fn new(url: String, queue: Option<QueueId>) -> Self {
        Self {
            url,
            queue,
            error: None,
            busy: false,
            focused: false,
        }
    }
}

#[derive(Debug)]
pub struct Duplicate {
    pub request: AddRequest,
    pub existing: Option<ItemId>,
    pub existing_name: Option<String>,
    pub path_exists: Option<String>,
}

impl Duplicate {
    pub fn new(
        request: AddRequest,
        existing: Option<ItemId>,
        existing_name: Option<String>,
        path_exists: Option<String>,
    ) -> Self {
        Self {
            request,
            existing,
            existing_name,
            path_exists,
        }
    }
}

#[derive(Debug)]
pub struct Confirm {
    pub ids: Vec<ItemId>,
    pub unfinished: usize,
}

impl Confirm {
    pub fn delete(ids: Vec<ItemId>, unfinished: usize) -> Self {
        Self { ids, unfinished }
    }
}

fn title(ui: &mut Ui, glyph: &str, text: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(glyph).size(theme::HEADING + 2.0));
        ui.label(RichText::new(text).size(theme::HEADING).strong());
    });
    ui.add_space(theme::SP2);
}

/// A primary button: accent fill, white text.
fn primary(ui: &mut Ui, text: &str, enabled: bool) -> egui::Response {
    let pal = theme::palette(ui.ctx());
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).color(egui::Color32::WHITE))
            .fill(pal.accent_b)
            .min_size(egui::vec2(96.0, 30.0)),
    )
}

fn secondary(ui: &mut Ui, text: &str) -> egui::Response {
    ui.add(egui::Button::new(text).min_size(egui::vec2(88.0, 30.0)))
}

impl RdmApp {
    pub(crate) fn dialogs(&mut self, ctx: &egui::Context) {
        if self.duplicate.is_some() {
            self.duplicate_dialog(ctx);
        } else if self.add_url.is_some() {
            self.add_url_dialog(ctx);
        }
        if self.confirm_delete.is_some() {
            self.delete_dialog(ctx);
        }
    }

    fn add_url_dialog(&mut self, ctx: &egui::Context) {
        let pal = theme::palette(ctx);
        let queue_name = self
            .add_url
            .as_ref()
            .and_then(|a| a.queue)
            .and_then(|q| self.store.queue_name(q))
            .map(crate::sidebar::display_queue_name);
        let mut close = false;
        let mut send: Option<bool> = None;
        let modal = egui::Modal::new(egui::Id::new("add-url")).show(ctx, |ui| {
            let Some(a) = self.add_url.as_mut() else {
                return;
            };
            ui.set_width(460.0);
            title(ui, icon::LINK, "Add a download");
            ui.label(RichText::new("Address").small().color(pal.text2));
            let r = ui.add(
                egui::TextEdit::singleline(&mut a.url)
                    .hint_text("https://…")
                    .desired_width(f32::INFINITY),
            );
            if !a.focused {
                a.focused = true;
                r.request_focus();
            }
            if r.changed() {
                a.error = None;
            }
            if let Some(e) = &a.error {
                ui.add_space(4.0);
                ui.label(RichText::new(format!("{} {e}", icon::WARNING_CIRCLE)).color(pal.error));
            }
            ui.add_space(theme::SP3);
            let valid = {
                let t = a.url.trim();
                t.starts_with("http://") || t.starts_with("https://")
            };
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if primary(ui, "Download now", valid && !a.busy).clicked() {
                        send = Some(true);
                    }
                    let later = match &queue_name {
                        Some(q) => format!("Add to {q}"),
                        None => "Download later".into(),
                    };
                    if ui
                        .add_enabled(
                            valid && !a.busy,
                            egui::Button::new(later).min_size(egui::vec2(88.0, 30.0)),
                        )
                        .clicked()
                    {
                        send = Some(false);
                    }
                    if secondary(ui, "Cancel").clicked() {
                        close = true;
                    }
                });
            });
            if valid && !a.busy && ui.input(|i| i.key_pressed(Key::Enter)) {
                send = Some(true);
            }
        });
        if modal.should_close() {
            close = true;
        }
        if close {
            self.add_url = None;
            return;
        }
        if let Some(start) = send
            && let Some(a) = self.add_url.as_mut()
        {
            a.busy = true;
            let req = AddRequest {
                url: a.url.trim().to_string(),
                queue: if start { None } else { a.queue },
                start,
                ..AddRequest::default()
            };
            self.send_add(req);
        }
    }

    fn duplicate_dialog(&mut self, ctx: &egui::Context) {
        let pal = theme::palette(ctx);
        let mut choice: Option<Option<DuplicateChoice>> = None;
        let modal = egui::Modal::new(egui::Id::new("duplicate")).show(ctx, |ui| {
            let Some(d) = self.duplicate.as_ref() else {
                return;
            };
            ui.set_width(460.0);
            title(ui, icon::COPY, "Already in your list");
            if let Some(name) = &d.existing_name {
                ui.label(format!("\u{201c}{name}\u{201d} has the same address."));
            } else if d.existing.is_some() {
                ui.label("A download with this address is already in your list.");
            }
            if let Some(p) = &d.path_exists {
                ui.label(
                    RichText::new(format!("A file named {p} already exists.")).color(pal.text2),
                );
            }
            ui.add_space(theme::SP3);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if primary(ui, "Add with a new name", true).clicked() {
                        choice = Some(Some(DuplicateChoice::Rename));
                    }
                    if d.existing.is_some() && secondary(ui, "Show existing").clicked() {
                        choice = Some(Some(DuplicateChoice::ShowExisting));
                    }
                    if secondary(ui, "Cancel").clicked() {
                        choice = Some(None);
                    }
                });
            });
            if ui.input(|i| i.key_pressed(Key::Enter)) {
                choice = Some(Some(DuplicateChoice::Rename));
            }
        });
        if modal.should_close() && choice.is_none() {
            choice = Some(None);
        }
        if let Some(c) = choice {
            self.resolve_duplicate(c);
        }
    }

    fn delete_dialog(&mut self, ctx: &egui::Context) {
        let pal = theme::palette(ctx);
        let mut decided: Option<bool> = None;
        let modal = egui::Modal::new(egui::Id::new("delete")).show(ctx, |ui| {
            let Some(c) = self.confirm_delete.as_ref() else {
                return;
            };
            ui.set_width(420.0);
            let n = c.ids.len();
            let what = if n == 1 {
                "this download".to_string()
            } else {
                format!("{n} downloads")
            };
            title(ui, icon::TRASH, &format!("Remove {what} from the list?"));
            if c.unfinished > 0 {
                let t = if c.unfinished == 1 {
                    "The unfinished download's partial data will be deleted.".to_string()
                } else {
                    format!(
                        "Partial data of {} unfinished downloads will be deleted.",
                        c.unfinished
                    )
                };
                ui.label(RichText::new(t).color(pal.text2));
            }
            ui.label(RichText::new("Finished files stay on disk.").color(pal.text2));
            ui.add_space(theme::SP3);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let r = ui.add(
                        egui::Button::new(RichText::new("Remove").color(egui::Color32::WHITE))
                            .fill(pal.error)
                            .min_size(egui::vec2(96.0, 30.0)),
                    );
                    if r.clicked() {
                        decided = Some(true);
                    }
                    if secondary(ui, "Cancel").clicked() {
                        decided = Some(false);
                    }
                });
            });
            if ui.input(|i| i.key_pressed(Key::Enter)) {
                decided = Some(true);
            }
        });
        if modal.should_close() && decided.is_none() {
            decided = Some(false);
        }
        if let Some(yes) = decided
            && let Some(c) = self.confirm_delete.take()
            && yes
        {
            self.request(
                Request::Remove {
                    ids: c.ids,
                    delete_files: false,
                },
                Pending::Other("Couldn't remove"),
            );
        }
    }
}
