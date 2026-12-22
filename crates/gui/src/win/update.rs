//! "A new version of LDM is out": what changed, and where to get it.

use egui::{Key, RichText, Ui};
use egui_phosphor::regular as icon;
use ldm_ipc::api::{NoticeLevel, UpdateView};

use super::frame::{footer, heading, muted, pressed, size};
use super::{Act, Shared, Spec, Window, close_requested};
use crate::app::Action;
use crate::theme;
use crate::widgets::controls::{self, Kind};

pub(super) const KEY: &str = "update";

/// Opened from the status bar or Help > Check for updates.
#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    pub view: UpdateView,
}

impl Window for Update {
    fn spec(&mut self, _sh: &Shared) -> Option<Spec> {
        Some(Spec::new(KEY, "Update available", size::UPDATE))
    }

    fn show(&mut self, ui: &mut Ui, sh: &Shared) -> Vec<Act> {
        let pal = theme::palette(ui.ctx());
        let mut close = close_requested(ui);
        let mut acts = Vec::new();
        ui.spacing_mut().item_spacing.y = theme::SP1 + 2.0;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(icon::ARROW_CIRCLE_UP)
                    .size(theme::ICON_TOOL + 2.0)
                    .color(pal.accent_a),
            );
            heading(ui, &format!("LDM {} is out", self.view.version));
        });
        let current = sh.store.info.as_ref().map_or("", |i| i.version.as_str());
        muted(ui, &format!("You have version {current}."));
        if !self.view.summary.is_empty() {
            ui.add_space(theme::SP2);
            ui.label(RichText::new("What's new").font(theme::font_bold(theme::BODY)));
            for line in &self.view.summary {
                ui.horizontal_top(|ui| {
                    ui.label(RichText::new(icon::DOT).color(pal.text2));
                    ui.add(egui::Label::new(line).wrap());
                });
            }
        }
        ui.add_space(theme::SP3);
        let mut get = pressed(ui, Key::Enter);
        footer(ui, |ui| {
            get |= controls::button(ui, "Get it", Kind::Primary, true).clicked();
            if controls::button(ui, "Later", Kind::Secondary, true).clicked() {
                close = true;
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                if controls::button(ui, "Skip this version", Kind::Secondary, true).clicked() {
                    acts.push(Act::Do(Action::SkipUpdate(self.view.version.clone())));
                    close = true;
                }
            });
        });
        if get {
            // The release page: its notes and the packages.
            if let Err(e) = open::that_detached(&self.view.notes) {
                acts.push(Act::Notify(
                    NoticeLevel::Error,
                    format!("Couldn't open {}: {e}", self.view.notes),
                ));
            }
            close = true;
        }
        if close {
            acts.push(Act::Close);
        }
        acts
    }
}
