//! "Download complete", one per finished download.

use egui::{Key, RichText, Ui};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{ItemId, SettingsPatch};

use super::frame::{folder_of, footer, heading, pressed, size};
use super::{Act, Shared, Spec, Window, close_requested};
use crate::app::Action;
use crate::fmt;
use crate::theme;
use crate::widgets::controls::{self, Kind};

#[derive(Debug, Clone, PartialEq)]
pub struct Complete {
    pub id: ItemId,
    pub dont_show: bool,
}

impl Complete {
    pub fn new(id: ItemId) -> Self {
        Self {
            id,
            dont_show: false,
        }
    }
}

impl Window for Complete {
    fn spec(&mut self, sh: &Shared) -> Option<Spec> {
        sh.store.items.get(&self.id)?;
        Some(Spec::new(
            ("complete", self.id),
            "Download complete",
            size::COMPLETE,
        ))
    }

    fn show(&mut self, ui: &mut Ui, sh: &Shared) -> Vec<Act> {
        let Some(it) = sh.store.items.get(&self.id) else {
            return Vec::new();
        };
        let pal = theme::palette(ui.ctx());
        let mut close = close_requested(ui);
        let mut acts = Vec::new();
        ui.spacing_mut().item_spacing.y = theme::SP1 + 2.0;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(icon::CHECK_CIRCLE)
                    .size(theme::ICON_TOOL + 2.0)
                    .color(pal.done),
            );
            heading(ui, "Download complete");
        });
        ui.add_space(theme::SP2);
        controls::fact(ui, "File", &it.name);
        let size = it.total.map_or_else(|| fmt::size(it.done), fmt::size);
        controls::fact(ui, "Size", &size);
        controls::fact(ui, "Saved in", &folder_of(it));
        controls::fact(ui, "Address", &it.url);
        ui.add_space(theme::SP3);
        controls::checkbox(ui, &mut self.dont_show, "Don't show this window again");
        let can_open = it.path.is_some();
        footer(ui, |ui| {
            if controls::button(ui, "Open", Kind::Primary, can_open).clicked() {
                acts.push(Act::Do(Action::Open(self.id)));
                close = true;
            }
            if controls::button(ui, "Close", Kind::Secondary, true).clicked() {
                close = true;
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                if controls::button(ui, "Open folder", Kind::Secondary, true).clicked() {
                    acts.push(Act::Do(Action::OpenFolder(self.id)));
                    close = true;
                }
            });
        });
        if can_open && pressed(ui, Key::Enter) {
            acts.push(Act::Do(Action::Open(self.id)));
            close = true;
        }
        if close {
            if self.dont_show {
                acts.push(Act::Settings(SettingsPatch {
                    show_complete: Some(false),
                    ..SettingsPatch::default()
                }));
            }
            acts.push(Act::Close);
        }
        acts
    }
}
