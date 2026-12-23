//! The General page: look, list rows, font, start at sign-in.

use egui::Ui;
use ldm_ipc::api::{SettingsPatch, SettingsReq};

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
        updates_group(ui, sh, acts);
        let mut autostart = self.autostart;
        if let Some(on) = autostart.as_mut() {
            ui.add_space(theme::SP3);
            form::group(ui, "Startup");
            let changed = ui
                .horizontal(|ui| {
                    let c = controls::checkbox(ui, on, "Start LDM when I sign in").changed();
                    form::info(
                        ui,
                        "LDM starts in the background when you sign in to your computer \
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

/// "Look for a newer version", when this copy of LDM can.
fn updates_group(ui: &mut Ui, sh: &Shared, acts: &mut Vec<Act>) {
    if !sh.store.info.as_ref().is_some_and(|i| i.updates) {
        return;
    }
    ui.add_space(theme::SP3);
    form::group(ui, "Updates");
    let mut on = sh.store.settings.check_updates;
    let changed = ui
        .horizontal(|ui| {
            let c = controls::checkbox(ui, &mut on, "Look for a new version once a day").changed();
            form::info(
                ui,
                "The first time you open LDM each day, it asks GitHub whether a new \
                 version is out, and shows it in the status bar. You decide when to \
                 install it. LDM sends nothing about you or your downloads. The answer \
                 is signed, so nobody else can fake an update. Help, Check for updates \
                 works also when this is off.",
            );
            c
        })
        .inner;
    if changed {
        acts.push(Act::Settings(SettingsPatch {
            check_updates: Some(on),
            ..SettingsPatch::default()
        }));
    }
}
