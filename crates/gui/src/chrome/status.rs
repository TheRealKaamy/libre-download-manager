//! The status strip at the bottom: what runs, the speed, the limits.

use egui::{Align, Layout, Pos2, Sense, Stroke, Ui, pos2, vec2};
use egui_phosphor::regular as icon;
use ldm_ipc::api::{NoticeLevel, UpdateStep};
use ldm_model::num;

use crate::app::LdmApp;
use crate::fmt;
use crate::store::Shown;
use crate::theme::{self, Palette};
use crate::widgets::menu;

impl LdmApp {
    pub(crate) fn status_bar(&mut self, ui: &mut Ui) {
        let pal = theme::palette(ui.ctx());
        egui::Panel::bottom("status")
            .exact_size(theme::STATUS_H)
            .frame(
                egui::Frame::NONE
                    .fill(pal.bg_app)
                    .inner_margin(egui::Margin::symmetric(theme::margin(theme::GUTTER) + 4, 0)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = theme::SP2;
                    self.speed_and_counts(ui, pal);
                    self.flags(ui, pal);
                    self.update_note(ui, pal);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.last_notice(ui, pal);
                    });
                });
            });
    }

    /// Downloads running, waiting and queued.
    fn counts(&self) -> (usize, usize, usize) {
        let mut active = 0;
        let mut waiting = 0;
        for (id, p) in &self.store.progress {
            if let Some(it) = self.store.items.get(id) {
                match crate::store::shown(it, Some(p)) {
                    Shown::Waiting => waiting += 1,
                    s if s.is_active() => active += 1,
                    _ => {}
                }
            }
        }
        let queued = self
            .store
            .items
            .values()
            .filter(|i| i.status == ldm_ipc::api::ItemStatus::Queued)
            .count();
        (active, waiting, queued)
    }

    /// The total speed (or Idle), its sparkline, and the counts.
    fn speed_and_counts(&self, ui: &mut Ui, pal: &Palette) {
        let (active, waiting, queued) = self.counts();
        let speed = self.store.total_speed();
        let gc = if active > 0 { pal.accent_a } else { pal.text2 };
        ui.label(
            egui::RichText::new(icon::ARROW_DOWN)
                .size(theme::ICON_SM)
                .color(gc),
        );
        ui.label(
            egui::RichText::new(if active > 0 {
                fmt::speed(speed)
            } else {
                "Idle".into()
            })
            .font(theme::font_bold(theme::BODY))
            .color(if active > 0 { pal.text } else { pal.text2 }),
        );
        if active > 0 {
            self.sparkline(ui, pal);
        }
        let mut parts = vec![format!("{active} active")];
        if waiting > 0 {
            parts.push(format!("{waiting} waiting"));
        }
        parts.push(format!("{queued} queued"));
        ui.add_space(theme::SP2);
        ui.label(small(parts.join(", "), pal.text2));
    }

    /// The speed limit, No network, and what happens when all is done.
    fn flags(&mut self, ui: &mut Ui, pal: &Palette) {
        if let Some(r) = self.store.global_limit {
            ui.add_space(theme::SP2);
            let text = format!("{}  Limit {}", icon::GAUGE, fmt::speed(r as f64));
            let r = ui
                .add(egui::Label::new(small(text, pal.text2)).sense(Sense::click()))
                .on_hover_text("Total speed limit. Click to change it.");
            if r.clicked() {
                self.open_options(Some(crate::win::options::LIMITS_PAGE));
            }
        }
        if self.store.offline {
            ui.add_space(theme::SP2);
            ui.label(small(
                format!("{}  No network", icon::WIFI_SLASH),
                pal.paused,
            ));
            crate::widgets::form::info(
                ui,
                "Your internet connection is down, so LDM paused the \
                 downloads. They start again by themselves when the \
                 connection is back.",
            );
        }
        if let Some(armed) = self.store.armed() {
            ui.add_space(theme::SP2);
            let text = format!(
                "{}  {} after {}",
                icon::POWER,
                fmt::when_done(armed.action),
                armed.what
            );
            let r = ui
                .add(
                    egui::Label::new(small(text, pal.accent_a))
                        .truncate()
                        .sense(Sense::click()),
                )
                .on_hover_text("Click to change or turn off");
            egui::Popup::menu(&r).style(menu::style()).show(|ui| {
                self.when_done_items(ui, armed.holder);
            });
        }
    }

    /// The newer version on offer, and how far installing it is.
    fn update_note(&mut self, ui: &mut Ui, pal: &Palette) {
        let Some(u) = &self.store.update else {
            return;
        };
        ui.add_space(theme::SP2);
        let v = &u.version;
        let (glyph, text, hint) = match u.step {
            UpdateStep::Offered => (
                icon::ARROW_CIRCLE_UP,
                format!("LDM {v} is out"),
                "See what's new",
            ),
            UpdateStep::Downloading => {
                let done = fmt::percent(u.received, u.size).unwrap_or(0.0);
                let text = format!("Downloading LDM {v} ({done:.0}%)");
                (icon::ARROW_CIRCLE_DOWN, text, "Show the update")
            }
            UpdateStep::Waiting => (
                icon::CHECK_CIRCLE,
                format!("LDM {v} is ready"),
                "LDM installs it when your downloads finish",
            ),
            UpdateStep::Installing => (
                icon::ARROWS_CLOCKWISE,
                format!("Installing LDM {v}"),
                "Show the update",
            ),
            UpdateStep::Failed => (
                icon::WARNING_CIRCLE,
                format!("LDM {v} wasn't installed"),
                "See why",
            ),
        };
        let color = if u.step == UpdateStep::Failed {
            pal.error
        } else {
            pal.accent_a
        };
        let r = ui
            .add(egui::Label::new(small(format!("{glyph}  {text}"), color)).sense(Sense::click()))
            .on_hover_text(hint);
        if r.clicked() {
            self.act(crate::app::Action::ShowUpdate);
        }
    }

    /// At the right: the last notice, or else the download folder.
    fn last_notice(&self, ui: &mut Ui, pal: &Palette) {
        if let Some(n) = self.notices.back() {
            let (g, c) = match n.level {
                NoticeLevel::Error => (icon::WARNING_CIRCLE, pal.error),
                NoticeLevel::Warning => (icon::WARNING, pal.paused),
                NoticeLevel::Info => (icon::INFO, pal.text2),
            };
            ui.label(small(format!("{g}  {}", n.text), c));
        } else if let Some(info) = &self.store.info {
            ui.label(small(
                format!("{}  {}", icon::FOLDER_SIMPLE, info.default_dir),
                pal.text2,
            ));
        }
    }

    fn sparkline(&self, ui: &mut Ui, pal: &Palette) {
        let (rect, _) = ui.allocate_exact_size(vec2(72.0, 18.0), Sense::hover());
        let pts: Vec<(f32, f64)> = {
            let now = std::time::Instant::now();
            self.speed_hist
                .iter()
                .filter(|(_, v)| v.is_finite())
                .map(|(t, v)| (60.0 - now.duration_since(*t).as_secs_f32(), *v))
                .collect()
        };
        if pts.len() < 2 {
            return;
        }
        let max = pts.iter().map(|p| p.1).fold(1.0, f64::max);
        let to = |(t, v): (f32, f64)| -> Pos2 {
            pos2(
                rect.left() + (t / 60.0).clamp(0.0, 1.0) * rect.width(),
                rect.bottom() - num::f64_to_f32(v / max) * rect.height(),
            )
        };
        let line: Vec<Pos2> = pts.into_iter().map(to).collect();
        ui.painter()
            .add(egui::Shape::line(line, Stroke::new(1.5, pal.accent_a)));
    }
}

/// Small text in the strip.
fn small(t: String, c: egui::Color32) -> egui::RichText {
    egui::RichText::new(t).size(theme::SMALL).color(c)
}
