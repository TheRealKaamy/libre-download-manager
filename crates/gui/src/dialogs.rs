//! Dialogs. Step 4 shows them as in-window modals; step 5
//! moves them to their own windows (deferred viewports) with File Info, progress and
//! completion dialogs.

use egui::{Key, RichText};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{AddRequest, DuplicateChoice, ItemId, QueueId, Request};

use crate::app::{Pending, RdmApp};
use crate::theme;
use crate::widgets::controls::{self, Kind};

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

fn modal(id: &str, ctx: &egui::Context) -> egui::Modal {
    let pal = theme::palette(ctx);
    egui::Modal::new(egui::Id::new(id))
        .frame(controls::dialog_frame(pal, ctx))
        .backdrop_color(pal.backdrop)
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
        let dest = self.store.info.as_ref().map(|i| i.default_dir.clone());
        let mut close = false;
        let mut send: Option<bool> = None;
        let modal = modal("add-url", ctx).show(ctx, |ui| {
            let Some(a) = self.add_url.as_mut() else {
                return;
            };
            ui.set_width(480.0);
            controls::dialog_title(
                ui,
                icon::LINK_SIMPLE,
                pal.accent_b,
                "Add a download",
                dest.as_deref().map(|d| format!("Saves to {d}")).as_deref(),
            );
            controls::caption(ui, "Address");
            let id = egui::Id::new("add-url-field");
            let r = controls::field(ui, id, &mut a.url, "https://…");
            if !a.focused {
                a.focused = true;
                r.request_focus();
            }
            if r.changed() {
                a.error = None;
            }
            let valid = {
                let t = a.url.trim();
                t.starts_with("http://") || t.starts_with("https://")
            };
            if let Some(e) = &a.error {
                controls::message(ui, icon::WARNING_CIRCLE, e, pal.error);
            } else if !a.url.trim().is_empty() && !valid {
                controls::message(
                    ui,
                    icon::INFO,
                    "Addresses start with http:// or https://",
                    pal.text2,
                );
            }
            controls::footer(ui, |ui| {
                if controls::button(ui, "Download now", Kind::Primary, valid && !a.busy).clicked() {
                    send = Some(true);
                }
                let later = match &queue_name {
                    Some(q) => format!("Add to {q}"),
                    None => "Download later".into(),
                };
                if controls::button(ui, &later, Kind::Secondary, valid && !a.busy).clicked() {
                    send = Some(false);
                }
                ui.add_space(theme::SP2);
                if controls::button(ui, "Cancel", Kind::Secondary, true).clicked() {
                    close = true;
                }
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
        let modal = modal("duplicate", ctx).show(ctx, |ui| {
            let Some(d) = self.duplicate.as_ref() else {
                return;
            };
            ui.set_width(480.0);
            controls::dialog_title(ui, icon::COPY, pal.paused, "Already in your list", None);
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
            controls::footer(ui, |ui| {
                if controls::button(ui, "Add with a new name", Kind::Primary, true).clicked() {
                    choice = Some(Some(DuplicateChoice::Rename));
                }
                if d.existing.is_some()
                    && controls::button(ui, "Show existing", Kind::Secondary, true).clicked()
                {
                    choice = Some(Some(DuplicateChoice::ShowExisting));
                }
                ui.add_space(theme::SP2);
                if controls::button(ui, "Cancel", Kind::Secondary, true).clicked() {
                    choice = Some(None);
                }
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
        let modal = modal("delete", ctx).show(ctx, |ui| {
            let Some(c) = self.confirm_delete.as_ref() else {
                return;
            };
            ui.set_width(440.0);
            let n = c.ids.len();
            let what = if n == 1 {
                "this download".to_string()
            } else {
                format!("{n} downloads")
            };
            controls::dialog_title(
                ui,
                icon::TRASH,
                pal.error,
                &format!("Remove {what} from the list?"),
                None,
            );
            ui.spacing_mut().item_spacing.y = theme::SP1;
            if c.unfinished > 0 {
                let t = if c.unfinished == 1 {
                    "The unfinished download's partial data will be deleted.".to_string()
                } else {
                    format!(
                        "Partial data of {} unfinished downloads will be deleted.",
                        c.unfinished
                    )
                };
                ui.label(RichText::new(t).color(pal.text));
            }
            ui.label(RichText::new("Finished files stay on disk.").color(pal.text2));
            controls::footer(ui, |ui| {
                if controls::button(ui, "Remove", Kind::Danger, true).clicked() {
                    decided = Some(true);
                }
                if controls::button(ui, "Cancel", Kind::Secondary, true).clicked() {
                    decided = Some(false);
                }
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
