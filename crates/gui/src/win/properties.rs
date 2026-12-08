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
use crate::widgets::binder::{self, Control, Field, Info, Save};
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;

pub(super) const KEY: &str = "properties";

#[derive(Debug)]
pub struct Properties {
    pub id: ItemId,
    draft: Draft,
    pub error: Option<String>,
    pub busy: bool,
}

/// What can be changed, as edited so far; saved on Save.
#[derive(Debug, Clone, Default)]
struct Draft {
    url: String,
    referer: String,
    description: String,
    category: Option<String>,
    checksum: String,
    /// Read each frame: the category names, and the checksum's "i" text.
    categories: Vec<String>,
    sum_info: &'static str,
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
            draft: Draft {
                url: it.url.clone(),
                referer: it.referer.clone().unwrap_or_default(),
                description: it.description.clone().unwrap_or_default(),
                category: it.category.clone(),
                checksum: checksum_of(it).to_string(),
                ..Draft::default()
            },
            error: None,
            busy: false,
        }
    }

    /// What differs from the download as stored.
    fn patch(&self, it: &ItemView) -> ItemPatch {
        let d = &self.draft;
        let opt = |new: &str, old: Option<&str>| {
            let new = new.trim();
            (new != old.unwrap_or_default()).then(|| new.to_string())
        };
        ItemPatch {
            url: opt(&d.url, Some(&it.url)),
            referer: opt(&d.referer, it.referer.as_deref()),
            description: opt(&d.description, it.description.as_deref()),
            category: (d.category != it.category).then(|| d.category.clone().unwrap_or_default()),
            checksum: (!d.checksum.trim().eq_ignore_ascii_case(checksum_of(it)))
                .then(|| d.checksum.trim().to_string()),
        }
    }
}

/// The fields that can be changed.
fn fields() -> Vec<Field<Draft>> {
    type F = Field<Draft>;
    vec![
        F::text("Address", |d| &mut d.url, "https://..."),
        F::text("Referer", |d| &mut d.referer, "optional"),
        F::text("Description", |d| &mut d.description, "optional"),
        F::text("Checksum", |d| &mut d.checksum, "optional").info_of(|d| d.sum_info.to_string()),
        F {
            label: "Category",
            info: Info::None,
            when: None,
            control: Control::Choice {
                menu: "Category",
                width: 220.0,
                names: |d| {
                    std::iter::once("None".to_string())
                        .chain(d.categories.iter().cloned())
                        .collect()
                },
                picked: |d| match &d.category {
                    None => Some(0),
                    Some(c) => d.categories.iter().position(|n| n == c).map(|i| i + 1),
                },
                shown: |d| d.category.clone().unwrap_or_else(|| "None".into()),
                pick: |d, i| {
                    d.category = i.checked_sub(1).and_then(|i| d.categories.get(i).cloned());
                },
                split: Some(1),
            },
        },
    ]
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
        let d = &mut self.draft;
        d.categories = sh.store.categories.iter().map(|c| c.name.clone()).collect();
        d.sum_info = it
            .checksum_source
            .filter(|_| d.checksum.trim().eq_ignore_ascii_case(checksum_of(it)))
            .map_or(form::CHECKSUM_INFO, form::server_checksum_info);
        binder::draw(ui, "pr", Save::OnOk, &fields(), d);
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
