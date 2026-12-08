//! Properties of a download: its address, referer, description, checksum and
//! category can be changed; the rest is shown. Saved on Save.

use egui::{Key, Ui};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{ApiError, ItemId, ItemPatch, ItemReq, ItemView, Reply, Request};

use super::frame::{folder_of, footer, pressed, size};
use super::{Act, Shared, Spec, Window, close_requested, failed};
use crate::app::Action;
use crate::fmt;
use crate::list::status_text;
use crate::theme;
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;
use crate::widgets::menu::{self, Lead};

pub(super) const KEY: &str = "properties";

#[derive(Debug)]
pub struct Properties {
    pub id: ItemId,
    pub url: String,
    pub referer: String,
    pub description: String,
    pub category: Option<String>,
    pub checksum: String,
    pub error: Option<String>,
    pub busy: bool,
}

/// The stored checksum as hex, as the field shows it.
fn checksum_of(it: &ItemView) -> &str {
    it.checksum
        .as_deref()
        .map(form::checksum_hex)
        .unwrap_or_default()
}

impl Properties {
    pub fn new(it: &ItemView) -> Self {
        Self {
            id: it.id,
            url: it.url.clone(),
            referer: it.referer.clone().unwrap_or_default(),
            description: it.description.clone().unwrap_or_default(),
            category: it.category.clone(),
            checksum: checksum_of(it).to_string(),
            error: None,
            busy: false,
        }
    }

    /// The fields that can be changed.
    fn fields(&mut self, ui: &mut Ui, it: &ItemView, sh: &Shared) {
        controls::field_row(
            ui,
            "Address",
            egui::Id::new("pr-url"),
            &mut self.url,
            "https://...",
        );
        controls::field_row(
            ui,
            "Referer",
            egui::Id::new("pr-ref"),
            &mut self.referer,
            "optional",
        );
        controls::field_row(
            ui,
            "Description",
            egui::Id::new("pr-desc"),
            &mut self.description,
            "optional",
        );
        let info = it
            .checksum_source
            .filter(|_| self.checksum.trim().eq_ignore_ascii_case(checksum_of(it)))
            .map_or(form::CHECKSUM_INFO, form::server_checksum_info);
        form::field_info_row(
            ui,
            "Checksum",
            egui::Id::new("pr-sum"),
            &mut self.checksum,
            "optional",
            info,
        );
        controls::row(ui, "Category", |ui| {
            let cur = self.category.clone().unwrap_or_else(|| "None".into());
            controls::dropdown(ui, "Category", &cur, 220.0, |ui| {
                if menu::item(ui, Lead::Radio(self.category.is_none()), "None", None, true)
                    .clicked()
                {
                    self.category = None;
                }
                menu::separator(ui);
                for c in &sh.store.categories {
                    let on = self.category.as_ref() == Some(&c.name);
                    if menu::item(ui, Lead::Radio(on), &c.name, None, true).clicked() {
                        self.category = Some(c.name.clone());
                    }
                }
            });
        });
    }

    /// What differs from the download as stored.
    fn patch(&self, it: &ItemView) -> ItemPatch {
        let opt = |new: &str, old: Option<&str>| {
            let new = new.trim();
            (new != old.unwrap_or_default()).then(|| new.to_string())
        };
        ItemPatch {
            url: opt(&self.url, Some(&it.url)),
            referer: opt(&self.referer, it.referer.as_deref()),
            description: opt(&self.description, it.description.as_deref()),
            category: (self.category != it.category)
                .then(|| self.category.clone().unwrap_or_default()),
            checksum: (!self.checksum.trim().eq_ignore_ascii_case(checksum_of(it)))
                .then(|| self.checksum.trim().to_string()),
        }
    }
}

impl Window for Properties {
    fn spec(&mut self, sh: &Shared) -> Option<Spec> {
        let it = sh.store.items.get(&self.id)?;
        Some(Spec::new(
            KEY,
            format!("Properties of {}", it.name),
            size::PROPERTIES,
        ))
    }

    fn show(&mut self, ui: &mut Ui, sh: &Shared) -> Vec<Act> {
        let Some(it) = sh.store.items.get(&self.id) else {
            return Vec::new();
        };
        let mut cancel = close_requested(ui);
        let mut save = false;
        let mut open_folder = false;
        ui.spacing_mut().item_spacing.y = theme::SP2;
        controls::fact(ui, "File name", &it.name);
        controls::fact(ui, "Saved in", &folder_of(it));
        ui.add_space(theme::SP1);
        self.fields(ui, it, sh);
        ui.add_space(theme::SP2);
        facts(ui, it, sh);
        if let Some(e) = &self.error {
            let pal = theme::palette(ui.ctx());
            controls::message(ui, icon::WARNING_CIRCLE, e, pal.error);
        }
        let patch = self.patch(it);
        let changed = patch != ItemPatch::default();
        footer(ui, |ui| {
            if controls::button(ui, "Save", Kind::Primary, changed && !self.busy).clicked() {
                save = true;
            }
            if controls::button(ui, "Cancel", Kind::Secondary, true).clicked() {
                cancel = true;
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                if controls::button(ui, "Open folder", Kind::Secondary, true).clicked() {
                    open_folder = true;
                }
            });
        });
        if changed && !self.busy && pressed(ui, Key::Enter) {
            save = true;
        }
        let mut acts = Vec::new();
        if cancel {
            acts.push(Act::Close);
        } else if save {
            self.busy = true;
            self.error = None;
            acts.push(Act::Send(ItemReq::Update { id: self.id, patch }.into()));
        }
        if open_folder {
            acts.push(Act::Do(Action::OpenFolder(self.id)));
        }
        acts
    }

    fn on_reply(&mut self, req: &Request, r: Result<Reply, ApiError>) -> Vec<Act> {
        match (req, r) {
            (Request::Items(ItemReq::Update { .. }), Ok(_)) => vec![Act::Close],
            (Request::Items(ItemReq::Update { .. }), Err(e)) => {
                self.busy = false;
                self.error = Some(e.message);
                Vec::new()
            }
            (_, Err(e)) => vec![failed(req, &e)],
            (_, Ok(_)) => Vec::new(),
        }
    }
}

/// What can't be changed: size, dates, status.
fn facts(ui: &mut Ui, it: &ItemView, sh: &Shared) {
    let pal = theme::palette(ui.ctx());
    let size = it.total.map_or_else(|| "Unknown".into(), fmt::size);
    controls::fact(ui, "Size", &size);
    controls::fact(ui, "Added", &fmt::full_date(it.added_unix, sh.now));
    let st = status_text(it, sh.store.progress.get(&it.id), pal).line_long();
    controls::fact(ui, "Status", &st);
    controls::fact(ui, "Can resume", if it.resumable { "Yes" } else { "No" });
    if let Some(c) = form::checksum_state(it) {
        controls::fact(ui, "Checked", &c);
    }
}
