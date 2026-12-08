//! The General page: look, list rows, font, start at sign-in.

use egui::Ui;
use rdm_ipc::api::SettingsReq;

use crate::app::Density;
use crate::theme;
use crate::widgets::controls;
use crate::widgets::form;
use crate::widgets::menu::{self, Lead};
use crate::win::{Act, OptionsWin, Shared};

impl OptionsWin {
    pub(super) fn general_page(&mut self, ui: &mut Ui, sh: &Shared, acts: &mut Vec<Act>) {
        let pref = ui.ctx().options(|x| x.theme_preference);
        controls::row(ui, "Appearance", |ui| {
            let cur = match pref {
                egui::ThemePreference::System => "Follow the system",
                egui::ThemePreference::Light => "Light",
                egui::ThemePreference::Dark => "Dark",
            };
            let mut set = None;
            controls::dropdown(ui, "Appearance", cur, 240.0, |ui| {
                for (p, l) in [
                    (egui::ThemePreference::System, "Follow the system"),
                    (egui::ThemePreference::Light, "Light"),
                    (egui::ThemePreference::Dark, "Dark"),
                ] {
                    if menu::item(ui, Lead::Radio(pref == p), l, None, true).clicked() {
                        set = Some(p);
                    }
                }
            });
            if let Some(p) = set {
                acts.push(Act::Theme(p));
            }
        });
        controls::row(ui, "List rows", |ui| {
            let cur = match sh.density {
                Density::Comfortable => "Comfortable (two lines)",
                Density::Compact => "Compact",
            };
            let mut set = None;
            controls::dropdown(ui, "List rows", cur, 240.0, |ui| {
                for (d, l) in [
                    (Density::Comfortable, "Comfortable (two lines)"),
                    (Density::Compact, "Compact"),
                ] {
                    if menu::item(ui, Lead::Radio(sh.density == d), l, None, true).clicked() {
                        set = Some(d);
                    }
                }
            });
            if let Some(d) = set {
                acts.push(Act::Density(d));
            }
        });
        controls::row(ui, "Font", |ui| {
            let cur = sh.font;
            let mut set = None;
            controls::dropdown(ui, "Font", cur.label(), 240.0, |ui| {
                for f in crate::theme::UiFont::ALL {
                    if menu::item(ui, Lead::Radio(cur == f), f.label(), None, true).clicked() {
                        set = Some(f);
                    }
                }
            });
            if let Some(f) = set {
                acts.push(Act::Font(f));
            }
        });
        let mut autostart = self.autostart;
        if let Some(on) = autostart.as_mut() {
            ui.add_space(theme::SP3);
            form::group(ui, "Startup");
            let changed = ui
                .horizontal(|ui| {
                    let c = controls::checkbox(ui, on, "Start rdm when I sign in").changed();
                    form::info(
                        ui,
                        "rdm starts in the background when you sign in to your computer \
                         and waits in the tray, near the clock. It can then take downloads \
                         from your browser and run your scheduled queues. No window opens.",
                    );
                    c
                })
                .inner;
            if changed {
                let on = *on;
                self.autostart = Some(on);
                acts.push(Act::Send((SettingsReq::SetAutostart { on }).into()));
            }
        }
    }
}
