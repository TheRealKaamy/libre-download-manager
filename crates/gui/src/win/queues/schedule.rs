//! The Schedule page of a queue: when it starts and stops, on which days.

use egui::{RichText, Ui, vec2};
use jiff::civil::{Date, Time};
use rdm_ipc::api::{QueueId, QueueKind, QueuePatch, QueueView};
use rdm_model::schedule::{Days, Schedule};

use crate::theme;
use crate::widgets::controls;
use crate::widgets::form;
use crate::win::{Act, QueuesWin, Shared};

fn schedule_of(q: &QueueView) -> Schedule {
    q.schedule.clone().unwrap_or_default()
}

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

fn hm(t: Time) -> (u32, u32) {
    (
        u32::try_from(t.hour()).unwrap_or(0),
        u32::try_from(t.minute()).unwrap_or(0),
    )
}

fn time_of((h, m): (u32, u32)) -> Time {
    jiff::civil::time(h.min(23) as i8, m.min(59) as i8, 0, 0)
}

impl QueuesWin {
    pub(super) fn schedule_page(
        &mut self,
        ui: &mut Ui,
        q: &QueueView,
        sh: &Shared,
        acts: &mut Vec<Act>,
    ) {
        let pal = theme::palette(ui.ctx());
        let mut s = schedule_of(q);
        let before = s.clone();
        ui.spacing_mut().item_spacing.y = theme::SP2;

        let mut starts = s.start.is_some();
        if controls::checkbox(ui, &mut starts, "Start the queue by itself").changed() {
            s.start = starts.then(|| (jiff::civil::time(2, 0, 0, 0), Days::Daily));
        }
        let enabled = s.start.is_some();
        let (mut t, mut days) = s
            .start
            .clone()
            .unwrap_or((jiff::civil::time(2, 0, 0, 0), Days::Daily));
        form::line(ui, |ui| {
            ui.add_space(INDENT);
            ui.label(RichText::new("at").color(pal.text2));
            let mut v = hm(t);
            if form::time(ui, egui::Id::new(("q-start", q.id)), &mut v, enabled) {
                t = time_of(v);
            }
        });
        if self.date_for != Some(q.id) {
            self.date_for = Some(q.id);
            self.date = match &days {
                Days::Once(d) => d.to_string(),
                _ => sh.now.date().to_string(),
            };
        }
        self.day_choice(ui, &mut days, enabled, INDENT);
        let bad_date = self.day_details(ui, q.id, &mut days, enabled, INDENT);
        if enabled {
            s.start = Some((t, days));
        }

        ui.add_space(theme::SP3);
        stop_row(ui, q.id, &mut s);

        if q.kind == QueueKind::Sync {
            ui.add_space(theme::SP3);
            sync_row(ui, q.id, &mut s);
        }
        if s != before && !bad_date {
            acts.push(Act::PatchQueue(
                q.id,
                QueuePatch {
                    schedule: Some(s.is_set().then_some(s)),
                    ..QueuePatch::default()
                },
            ));
        }
    }

    /// Every day, on some days, or once.
    fn day_choice(&self, ui: &mut Ui, days: &mut Days, enabled: bool, indent: f32) {
        ui.horizontal(|ui| {
            ui.add_space(indent);
            ui.add_enabled_ui(enabled, |ui| {
                if form::radio(ui, *days == Days::Daily, "Every day").clicked() {
                    *days = Days::Daily;
                }
                ui.add_space(theme::SP3);
                if form::radio(ui, matches!(days, Days::Weekdays(_)), "On these days").clicked()
                    && !matches!(days, Days::Weekdays(_))
                {
                    *days = Days::Weekdays(0b001_1111);
                }
                ui.add_space(theme::SP3);
                if form::radio(ui, matches!(days, Days::Once(_)), "Once").clicked()
                    && !matches!(days, Days::Once(_))
                    && let Ok(d) = self.date.trim().parse::<Date>()
                {
                    *days = Days::Once(d);
                }
            });
        });
    }

    /// The weekdays, or the date. Returns whether the typed date is bad.
    fn day_details(
        &mut self,
        ui: &mut Ui,
        id: QueueId,
        days: &mut Days,
        enabled: bool,
        indent: f32,
    ) -> bool {
        let pal = theme::palette(ui.ctx());
        let mut bad_date = false;
        match days {
            Days::Weekdays(mask) => {
                ui.horizontal(|ui| {
                    ui.add_space(indent);
                    ui.spacing_mut().item_spacing.x = theme::SP1;
                    for (i, d) in WEEKDAYS.iter().enumerate() {
                        let on = *mask & (1 << i) != 0;
                        if form::chip(ui, on, d, enabled).clicked() {
                            *mask ^= 1 << i;
                        }
                    }
                });
                if *mask == 0 && enabled {
                    form::problem(ui, indent, "Pick at least one day.");
                }
            }
            Days::Once(d) => {
                form::line(ui, |ui| {
                    ui.add_space(indent);
                    ui.label(RichText::new("on").color(pal.text2));
                    ui.allocate_ui(vec2(150.0, theme::CONTROL_H + 4.0), |ui| {
                        let r = controls::field(
                            ui,
                            egui::Id::new(("q-date", id)),
                            &mut self.date,
                            "YYYY-MM-DD",
                        );
                        if r.changed() {
                            match self.date.trim().parse::<Date>() {
                                Ok(x) => *d = x,
                                Err(_) => bad_date = true,
                            }
                        }
                    });
                });
                if bad_date || self.date.trim().parse::<Date>().is_err() {
                    form::problem(ui, indent, "Use the format 2026-12-24.");
                }
            }
            Days::Daily => {}
        }
        bad_date
    }
}

/// How far the rows under a check box are indented.
const INDENT: f32 = 26.0;

/// "Stop the queue at" and the time.
fn stop_row(ui: &mut Ui, id: QueueId, s: &mut Schedule) {
    let mut stops = s.stop.is_some();
    form::line(ui, |ui| {
        if controls::checkbox(ui, &mut stops, "Stop the queue at").changed() {
            s.stop = stops.then(|| jiff::civil::time(7, 0, 0, 0));
        }
        let mut v = hm(s.stop.unwrap_or(jiff::civil::time(7, 0, 0, 0)));
        if form::time(ui, egui::Id::new(("q-stop", id)), &mut v, s.stop.is_some()) {
            s.stop = Some(time_of(v));
        }
        form::info(
            ui,
            "At this time the queue pauses its downloads. They go on the next \
             time the queue starts.",
        );
    });
}

/// Sync queues: how often to check the files for changes.
fn sync_row(ui: &mut Ui, id: QueueId, s: &mut Schedule) {
    let pal = theme::palette(ui.ctx());
    let mut repeat = s.sync_every.is_some();
    form::line(ui, |ui| {
        if controls::checkbox(ui, &mut repeat, "Check for changes every").changed() {
            s.sync_every = repeat.then(|| jiff::SignedDuration::from_mins(60));
        }
        let mut mins = s.sync_every.map_or(60, |d| {
            u32::try_from((d.as_secs() / 60).clamp(1, 1440)).unwrap_or(1440)
        });
        if form::spin(
            ui,
            egui::Id::new(("q-sync", id)),
            &mut mins,
            5..=720,
            false,
            s.sync_every.is_some(),
        ) {
            s.sync_every = Some(jiff::SignedDuration::from_mins(i64::from(mins)));
        }
        ui.label(RichText::new("minutes").color(pal.text2));
        form::info(
            ui,
            "rdm checks the files in this queue again and again, at this \
             interval. If a file changed on the website, rdm downloads the new \
             version.",
        );
    });
}
