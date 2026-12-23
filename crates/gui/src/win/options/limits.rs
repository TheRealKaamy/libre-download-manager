//! The Limits page: how much queues may download, and the total speed.

use egui::{RichText, Ui, vec2};
use ldm_ipc::api::{GlobalLimit, Quota, SettingsPatch};
use ldm_model::num;

use crate::theme;
use crate::widgets::controls;
use crate::widgets::form;
use crate::widgets::menu::{self, Lead};
use crate::win::{Act, OptionsWin};

impl OptionsWin {
    pub(super) fn load_speed(&mut self, g: &GlobalLimit) {
        self.speed_on = g.on;
        if g.rate >= 1_000_000 && g.rate.is_multiple_of(1_000_000) {
            self.speed_unit = 1;
            self.speed_amount = u32::try_from((g.rate / 1_000_000).clamp(1, 99_999)).unwrap_or(1);
        } else if g.rate > 0 {
            self.speed_unit = 0;
            self.speed_amount = u32::try_from((g.rate / 1000).clamp(1, 99_999)).unwrap_or(1);
        }
        self.speed_hours = g.between.is_some();
        if let Some((a, b)) = g.between {
            self.speed_from = (u32::from(a / 60), u32::from(a % 60));
            self.speed_to = (u32::from(b / 60), u32::from(b % 60));
        }
    }

    pub(super) fn load_quota(&mut self, q: Option<&Quota>) {
        self.quota_on = q.is_some();
        let Some(q) = q else {
            return;
        };
        let gb = 1_000_000_000;
        let l = q.limit_bytes;
        if l >= gb && l.is_multiple_of(gb) {
            self.quota_unit = 1;
            self.quota_amount = u32::try_from((l / gb).clamp(1, 9999)).unwrap_or(1);
        } else {
            self.quota_unit = 0;
            self.quota_amount = u32::try_from((l / 1_000_000).clamp(1, 9999)).unwrap_or(1);
        }
        self.quota_hours = num::i64_to_u32((q.window_secs / 3600).clamp(1, 720));
    }

    fn speed_value(&self) -> GlobalLimit {
        let unit: u64 = if self.speed_unit == 1 {
            1_000_000
        } else {
            1000
        };
        let m = |(h, m): (u32, u32)| u16::try_from(h * 60 + m).unwrap_or(0);
        GlobalLimit {
            on: self.speed_on,
            rate: u64::from(self.speed_amount) * unit,
            between: self
                .speed_hours
                .then(|| (m(self.speed_from), m(self.speed_to))),
        }
    }

    fn quota_value(&self) -> Option<Quota> {
        if !self.quota_on {
            return None;
        }
        let unit: u64 = if self.quota_unit == 1 {
            1_000_000_000
        } else {
            1_000_000
        };
        Some(Quota {
            limit_bytes: u64::from(self.quota_amount) * unit,
            window_secs: i64::from(self.quota_hours) * 3600,
        })
    }

    pub(super) fn limits_page(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        self.quota_section(ui, acts);
        self.speed_section(ui, acts);
    }

    /// How much queues may download in a time.
    fn quota_section(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let pal = theme::palette(ui.ctx());
        let before = self.quota_value();
        form::group(ui, "Download limit");
        ui.horizontal(|ui| {
            controls::checkbox(ui, &mut self.quota_on, "Limit how much queues download");
            form::info(
                ui,
                "Queues stop when they have downloaded this much in the time you set. \
                 They go on when that time has passed. Useful if your internet plan \
                 charges for each gigabyte.\n\n\
                 Downloads you start yourself are not counted.",
            );
        });
        let on = self.quota_on;
        form::line(ui, |ui| {
            ui.add_space(26.0);
            ui.label(RichText::new("At most").color(pal.text2));
            form::spin(
                ui,
                egui::Id::new("opt-q-amount"),
                &mut self.quota_amount,
                1..=9999,
                false,
                on,
            );
            ui.add_enabled_ui(on, |ui| {
                let units = ["MB", "GB"];
                let mut unit = self.quota_unit;
                controls::dropdown(ui, "Unit", units[unit.min(1)], 84.0, |ui| {
                    for (i, u) in units.iter().enumerate() {
                        if menu::item(ui, Lead::Radio(unit == i), u, None, true).clicked() {
                            unit = i;
                        }
                    }
                });
                self.quota_unit = unit;
            });
            ui.label(RichText::new("every").color(pal.text2));
            form::spin(
                ui,
                egui::Id::new("opt-q-hours"),
                &mut self.quota_hours,
                1..=720,
                false,
                on,
            );
            ui.label(RichText::new("hours").color(pal.text2));
        });
        ui.add_space(theme::SP3);
        let after = self.quota_value();
        if after != before {
            acts.push(Act::Settings(SettingsPatch {
                quota: Some(after),
                ..SettingsPatch::default()
            }));
        }
    }

    /// The speed of all downloads together, maybe only in some hours.
    fn speed_section(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let pal = theme::palette(ui.ctx());
        let before = self.speed_value();
        form::group(ui, "Speed limit");
        ui.horizontal(|ui| {
            controls::checkbox(ui, &mut self.speed_on, "Limit the total download speed");
            form::info(
                ui,
                "The highest speed for all downloads together, so they don't use all \
                 of your internet.\n\n\
                 You can also give one download its own limit in its window.",
            );
        });
        let on = self.speed_on;
        form::line(ui, |ui| {
            ui.add_space(26.0);
            ui.label(RichText::new("At most").color(pal.text2));
            form::spin(
                ui,
                egui::Id::new("opt-speed"),
                &mut self.speed_amount,
                1..=99_999,
                false,
                on,
            );
            ui.add_enabled_ui(on, |ui| {
                let units = ["KB/s", "MB/s"];
                let mut unit = self.speed_unit;
                controls::dropdown(ui, "Speed unit", units[unit.min(1)], 96.0, |ui| {
                    for (i, u) in units.iter().enumerate() {
                        if menu::item(ui, Lead::Radio(unit == i), u, None, true).clicked() {
                            unit = i;
                        }
                    }
                });
                self.speed_unit = unit;
            });
        });
        form::line(ui, |ui| {
            ui.add_space(26.0);
            ui.add_enabled_ui(on, |ui| {
                controls::checkbox(ui, &mut self.speed_hours, "Only during these hours");
            });
            form::info(
                ui,
                "The limit is used only between these times. Example: limit the \
                 speed during the day, and download at full speed at night.",
            );
        });
        let hours = on && self.speed_hours;
        for (label, id, t) in [
            ("From", "opt-speed-from", &mut self.speed_from),
            ("To", "opt-speed-to", &mut self.speed_to),
        ] {
            form::line(ui, |ui| {
                ui.add_space(52.0);
                let (r, _) =
                    ui.allocate_exact_size(vec2(44.0, theme::CONTROL_H), egui::Sense::hover());
                ui.painter().text(
                    r.left_center(),
                    egui::Align2::LEFT_CENTER,
                    label,
                    theme::font(theme::BODY),
                    pal.text2,
                );
                form::time(ui, egui::Id::new(id), t, hours);
            });
        }
        let after = self.speed_value();
        if after != before {
            acts.push(Act::Settings(SettingsPatch {
                global_limit: Some(after),
                ..SettingsPatch::default()
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Going from 1 MB/s to KB/s gives 1 KB/s. LDM refused that, and the form
    /// jumped back to MB/s.
    #[test]
    fn the_unit_can_change_from_mb_to_kb_at_the_lowest_amount() {
        let mut o = OptionsWin::new("/d".into(), &[]);
        o.load_speed(&GlobalLimit {
            on: true,
            rate: 1_000_000,
            between: None,
        });
        assert_eq!((o.speed_amount, o.speed_unit), (1, 1));
        o.speed_unit = 0;
        let limit = o.speed_value();
        let settings = ldm_model::settings::Settings {
            global_limit: limit.clone(),
            ..ldm_model::settings::Settings::default()
        };
        assert_eq!(settings.check(), Ok(()));
        o.load_speed(&limit);
        assert_eq!((o.speed_amount, o.speed_unit), (1, 0));
    }

    #[test]
    fn quota_round_trip() {
        let mut o = OptionsWin::new("/d".into(), &[]);
        assert_eq!(o.quota_value(), None);
        let five_gb_a_day = Quota {
            limit_bytes: 5_000_000_000,
            window_secs: 86_400,
        };
        o.load_quota(Some(&five_gb_a_day));
        assert!(o.quota_on);
        assert_eq!((o.quota_amount, o.quota_unit, o.quota_hours), (5, 1, 24));
        assert_eq!(o.quota_value(), Some(five_gb_a_day));
        o.load_quota(Some(&Quota {
            limit_bytes: 750_000_000,
            window_secs: 3_600,
        }));
        assert_eq!((o.quota_amount, o.quota_unit, o.quota_hours), (750, 0, 1));
        o.load_quota(None);
        assert_eq!(o.quota_value(), None);
    }
}
