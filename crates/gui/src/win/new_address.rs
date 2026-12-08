//! "New address" for a download whose link expired or broke.

use egui::{Ui, vec2};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{ApiError, ItemId, ItemPatch, ItemReq, Reply, Request};

use super::frame::{footer, size};
use super::{Act, Shared, Spec, Window, close_requested, failed};
use crate::theme;
use crate::widgets::controls::{self, Kind};

pub(super) const KEY: &str = "new-address";

#[derive(Debug, Clone)]
pub struct NewAddress {
    pub id: ItemId,
    pub url: String,
    pub error: Option<String>,
    pub busy: bool,
    pub focused: bool,
}

impl NewAddress {
    pub fn new(id: ItemId) -> Self {
        Self {
            id,
            url: String::new(),
            error: None,
            busy: false,
            focused: false,
        }
    }
}

impl Window for NewAddress {
    fn spec(&mut self, sh: &Shared) -> Option<Spec> {
        let it = sh.store.items.get(&self.id)?;
        Some(Spec::new(
            KEY,
            format!("New address for {}", it.name),
            size::NEW_ADDRESS,
        ))
    }

    fn show(&mut self, ui: &mut Ui, sh: &Shared) -> Vec<Act> {
        let Some(it) = sh.store.items.get(&self.id) else {
            return Vec::new();
        };
        let pal = theme::palette(ui.ctx());
        let mut cancel = close_requested(ui);
        let mut ok = false;
        let r = controls::row_with_id(ui, "New address", |ui, lid| {
            let w = ui.available_width() - theme::ICON_SM - theme::SP2 * 2.0;
            let r = ui
                .allocate_ui(vec2(w, theme::CONTROL_H + 4.0), |ui| {
                    controls::field(ui, egui::Id::new("na-url"), &mut self.url, "https://...")
                        .labelled_by(lid)
                })
                .inner;
            crate::widgets::form::info(
                ui,
                "If the old link stopped working (for example, it expired), get a new \
                 link to the same file from the website and paste it here. rdm makes \
                 sure it is the same file and goes on from where it stopped. Nothing \
                 is downloaded twice.",
            );
            r
        });
        if !self.focused {
            self.focused = true;
            r.request_focus();
        }
        if r.changed() {
            self.error = None;
        }
        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            ok = true;
        }
        if let Some(e) = &self.error {
            controls::message(ui, icon::WARNING_CIRCLE, e, pal.error);
        }
        let url = self.url.trim();
        let usable = !self.busy && !url.is_empty() && url != it.url;
        footer(ui, |ui| {
            if controls::button(ui, "Use it and resume", Kind::Primary, usable).clicked() {
                ok = true;
            }
            if controls::button(ui, "Cancel", Kind::Secondary, true).clicked() {
                cancel = true;
            }
        });
        if ok && usable {
            self.busy = true;
            let patch = ItemPatch {
                url: Some(url.to_string()),
                ..ItemPatch::default()
            };
            vec![Act::Send(ItemReq::Update { id: self.id, patch }.into())]
        } else if cancel {
            vec![Act::Close]
        } else {
            Vec::new()
        }
    }

    fn on_reply(&mut self, req: &Request, r: Result<Reply, ApiError>) -> Vec<Act> {
        match (req, r) {
            (Request::Items(ItemReq::Update { id, .. }), Ok(_)) => vec![
                Act::Close,
                Act::Send(ItemReq::Start { ids: vec![*id] }.into()),
            ],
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
