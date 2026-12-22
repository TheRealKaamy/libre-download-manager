//! The tabs of the download window: Download, Speed limit and When done.

use egui::{RichText, Ui, vec2};
use egui_phosphor::regular as icon;
use ldm_ipc::api::{DetailView, ItemView, ProgressView};
use ldm_model::num;

use super::{OnDone, UNITS};
use crate::list::{galley, status_text, type_icon};
use crate::store::Shown;
use crate::widgets::controls::{self, Slot};
use crate::widgets::form;
use crate::widgets::menu::{self, Lead};
use crate::win::ProgressWin;
use crate::{fmt, theme};

#[allow(clippy::too_many_arguments)]
pub(super) fn download_page(
    ui: &mut Ui,
    it: &ItemView,
    p: Option<&ProgressView>,
    detail: Option<&DetailView>,
    s: Shown,
    total: Option<u64>,
    done: u64,
    pct: Option<f32>,
    live_speed: f64,
) {
    let pal = theme::palette(ui.ctx());
    let active = s.is_active();
    header(ui, &it.name, &it.url);
    ui.add_space(theme::SP3);
    ui.spacing_mut().item_spacing.y = 0.0;
    controls::fact(ui, "Status", &status_text(it, p, pal).line_long());
    controls::fact(
        ui,
        "File size",
        &total.map_or_else(|| "Unknown".into(), fmt::size),
    );
    // Live values sit in fixed slots: what follows them never moves.
    let got = fmt::size_precise(done);
    let pct_text = pct.map(|v| format!("{v:.1}%")).unwrap_or_default();
    controls::fact_slots(
        ui,
        "Downloaded",
        &[
            Slot {
                text: &got,
                reserve: Some("888.88 MB"),
                muted: false,
            },
            Slot {
                text: &pct_text,
                reserve: None,
                muted: true,
            },
        ],
    );
    let (rate, avg) = if active && live_speed >= 1.0 {
        (
            fmt::speed(live_speed),
            detail
                .filter(|d| d.avg_speed > 0.0)
                .map(|d| format!("average {}", fmt::speed(d.avg_speed)))
                .unwrap_or_default(),
        )
    } else {
        ("-".into(), String::new())
    };
    controls::fact_slots(
        ui,
        "Transfer rate",
        &[
            Slot {
                text: &rate,
                reserve: Some("88.8 MB/s"),
                muted: false,
            },
            Slot {
                text: &avg,
                reserve: None,
                muted: true,
            },
        ],
    );
    // Time left from the engine's slow (5 s) average, not the fast speed shown
    // above, so it doesn't jump with every burst: the rate implied by its estimate
    // at the last sample, applied to the bytes still to go now.
    let eta = match (total, p) {
        (Some(t), Some(pv)) if active => match pv.eta_secs.filter(|e| *e > 0) {
            Some(e) => {
                let slow = t.saturating_sub(pv.received) as f64 / e as f64;
                if slow > 1.0 {
                    fmt::eta_words(num::f64_to_u64(t.saturating_sub(done) as f64 / slow))
                } else {
                    "-".into()
                }
            }
            None => "-".into(),
        },
        _ => "-".into(),
    };
    controls::fact(ui, "Time left", &eta);
    let resumable = p.map_or(it.resumable, |p| p.resumable);
    controls::fact(ui, "Resume", if resumable { "Yes" } else { "No" });
    let limit = it
        .speed_limit
        .map_or_else(|| "None".into(), |l| fmt::speed(l as f64));
    controls::fact(ui, "Speed limit", &limit);
}

/// File-type tile, name and address.
fn header(ui: &mut Ui, name: &str, url: &str) {
    let pal = theme::palette(ui.ctx());
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = theme::SP3;
        let (tile, _) = ui.allocate_exact_size(vec2(40.0, 40.0), egui::Sense::hover());
        ui.painter().rect_filled(
            tile,
            egui::CornerRadius::same(theme::RADIUS_CARD),
            pal.accent_b.gamma_multiply(0.16),
        );
        let g = galley(
            ui.painter(),
            type_icon(name),
            theme::font(theme::ICON_TOOL + 2.0),
            pal.accent_b,
            40.0,
        );
        ui.painter()
            .galley(tile.center() - g.size() / 2.0, g, pal.accent_b);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.add(
                egui::Label::new(
                    RichText::new(name)
                        .font(theme::font_bold(theme::HEADING))
                        .color(pal.text),
                )
                .truncate(),
            );
            ui.add(
                egui::Label::new(RichText::new(url).size(theme::SMALL).color(pal.text2)).truncate(),
            );
        });
    });
}

/// Speed limit page. Returns a new limit to apply (`Some(None)` turns it off).
#[expect(
    clippy::option_option,
    reason = "None: no change; Some(None): the limit was turned off"
)]
pub(super) fn speed_limit_page(
    ui: &mut Ui,
    w: &mut ProgressWin,
    current: Option<u64>,
    speed: f64,
    active: bool,
) -> Option<Option<u64>> {
    let pal = theme::palette(ui.ctx());
    let mut on = current.is_some();
    let mut changed = false;
    ui.spacing_mut().item_spacing.y = theme::SP2;
    form::line(ui, |ui| {
        if controls::checkbox(ui, &mut on, "Limit this download to").changed() {
            changed = true;
        }
        if form::spin(
            ui,
            egui::Id::new(("pw-limit", w.id)),
            &mut w.limit_amount,
            1..=99_999,
            false,
            on,
        ) {
            changed = true;
        }
        let mut unit = w.limit_unit;
        ui.add_enabled_ui(on, |ui| {
            controls::dropdown(ui, "Unit", UNITS[unit.min(1)].0, 96.0, |ui| {
                for (i, (u, _)) in UNITS.iter().enumerate() {
                    if menu::item(ui, Lead::Radio(unit == i), u, None, true).clicked() {
                        unit = i;
                    }
                }
            });
        });
        if unit != w.limit_unit {
            w.limit_unit = unit;
            changed = true;
        }
    });
    ui.add_space(theme::SP2);
    let mut pick: Option<(u32, usize)> = None;
    form::line(ui, |ui| {
        ui.add_space(26.0);
        ui.label(RichText::new("Quick").color(pal.text2));
        ui.add_space(theme::SP1);
        ui.spacing_mut().item_spacing.x = theme::SP1;
        for (a, u, label) in [
            (100, 0, "100 KB/s"),
            (500, 0, "500 KB/s"),
            (1, 1, "1 MB/s"),
            (5, 1, "5 MB/s"),
        ] {
            let sel = on && w.limit_amount == a && w.limit_unit == u;
            if form::chip(ui, sel, label, true).clicked() {
                pick = Some((a, u));
            }
        }
    });
    if let Some((a, u)) = pick {
        w.limit_amount = a;
        w.limit_unit = u;
        on = true;
        changed = true;
    }
    ui.add_space(theme::SP3);
    let now = if active && speed >= 1.0 {
        fmt::speed(speed)
    } else {
        "-".into()
    };
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(icon::GAUGE)
                .size(theme::ICON_SM)
                .color(pal.text2),
        );
        ui.label(RichText::new(format!("Current speed  {now}")).color(pal.text2));
    });
    changed.then(|| on.then(|| u64::from(w.limit_amount) * UNITS[w.limit_unit.min(1)].1))
}

/// The *When done* page: what this window does with the file, and what the
/// computer does (kept by the host, so it applies with the window closed too).
/// Returns a new computer action when the user picked one.
#[expect(
    clippy::option_option,
    reason = "None: nothing picked; Some(None): the user picked doing nothing"
)]
pub(super) fn when_done(
    ui: &mut Ui,
    on_done: &mut OnDone,
    power: Option<ldm_ipc::api::WhenDone>,
    finished: bool,
    tip: &str,
) -> Option<Option<ldm_ipc::api::WhenDone>> {
    let mut picked = None;
    ui.columns(2, |cols| {
        let ui = &mut cols[0];
        form::group(ui, "When this download finishes");
        for (v, label) in [
            (OnDone::ShowWindow, "Show the Download complete window"),
            (OnDone::OpenFile, "Open the file"),
            (OnDone::OpenFolder, "Open its folder"),
            (OnDone::Nothing, "Do nothing"),
        ] {
            if form::radio(ui, *on_done == v, label).clicked() {
                *on_done = v;
            }
        }
        let ui = &mut cols[1];
        ui.horizontal(|ui| {
            form::group(ui, "Then the computer");
            form::info(ui, tip);
        });
        ui.add_enabled_ui(!finished, |ui| {
            for (a, label) in fmt::WHEN_DONE_CHOICES {
                // "Do nothing" is taken by the left column.
                let label = if a.is_none() { "Nothing else" } else { label };
                if form::radio(ui, power == a, label).clicked() && power != a {
                    picked = Some(a);
                }
            }
        });
    });
    picked
}
