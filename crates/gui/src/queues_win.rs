//! Queues and scheduler window: the queues on the left; on the right the selected
//! queue with tabs Schedule, Files and Settings. Every change is saved at once and
//! shown before the
//! host confirms it, so controls never jump back.

use std::fmt::Write as _;

use egui::{Align, Key, Layout, RichText, Ui, vec2};
use egui_phosphor::regular as icon;
use jiff::civil::{Date, Time};
use rdm_ipc::api::{ItemId, QueueId, QueueKind, QueuePatch, QueueView, Request, WhenDone};
use rdm_model::actions::{when_done_of, with_when_done};
use rdm_model::queue_display_name;
use rdm_model::schedule::{Days, Schedule};

use crate::app::{Pending, RdmApp};
use crate::dialogs::{Spec, close_requested, footer, heading, muted};
use crate::fmt;
use crate::list::{galley, status_text};
use crate::store::Holder;
use crate::theme;
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;

pub fn schedule_of(q: &QueueView) -> Schedule {
    q.schedule.clone().unwrap_or_default()
}

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// Window state.
#[derive(Debug, Default)]
pub struct QueuesWin {
    pub sel: Option<QueueId>,
    /// 0 = Schedule, 1 = Files, 2 = Settings.
    pub tab: usize,
    pub file_sel: Option<ItemId>,
    /// Name field (custom queues), for the queue it was filled from.
    name: String,
    name_for: Option<QueueId>,
    /// "Once on" date field, for the queue it was filled from.
    date: String,
    date_for: Option<QueueId>,
    confirm_delete: bool,
    pub error: Option<String>,
    pub focus_name: bool,
}

impl QueuesWin {
    pub fn new(sel: Option<QueueId>) -> Self {
        Self {
            sel,
            ..Self::default()
        }
    }
}

pub mod size {
    pub const QUEUES: (f32, f32) = (860.0, 580.0);
}

const LIST_W: f32 = 220.0;

fn hm(t: Time) -> (u32, u32) {
    (
        u32::try_from(t.hour()).unwrap_or(0),
        u32::try_from(t.minute()).unwrap_or(0),
    )
}

fn time_of((h, m): (u32, u32)) -> Time {
    jiff::civil::time(h.min(23) as i8, m.min(59) as i8, 0, 0)
}

/// "tomorrow at 02:00"-style text for a coming unix time.
fn when(unix: i64, now: &jiff::Zoned) -> String {
    fmt::future_date(unix, now)
}

/// Tooltip for a "when done" choice: what it does, and where it is set now.
pub(crate) fn when_done_tip(armed: Option<crate::store::Armed>, here: Holder) -> String {
    let mut t = String::from(
        "This happens only when the download or queue finishes by itself, not when \
         you stop it. You get 60 seconds to cancel.\n\n\
         Only one download or queue can have this at a time.",
    );
    if let Some(a) = armed.filter(|a| a.holder != here) {
        let _ = write!(
            t,
            "\n\nRight now it is set to {} after {}. If you choose something here, \
             it moves here.",
            fmt::when_done(a.action),
            a.what
        );
    }
    t
}

impl RdmApp {
    pub(crate) fn open_queues(&mut self, sel: Option<QueueId>) {
        let sel = sel.or_else(|| self.store.queues.first().map(|q| q.id));
        match &mut self.queues_win {
            Some(w) => {
                if sel.is_some() {
                    w.sel = sel;
                }
                self.focus_dialog("queues");
            }
            None => self.queues_win = Some(QueuesWin::new(sel)),
        }
    }

    /// Set (or clear) the one "when done" action on a download or a queue. The store
    /// shows the move at once: the host takes it away from every other holder.
    pub(crate) fn set_when_done(&mut self, holder: Holder, a: Option<WhenDone>) {
        if a.is_some() {
            for it in self.store.items.values_mut() {
                if holder != Holder::Item(it.id) {
                    it.when_done = None;
                }
            }
            for q in &mut self.store.queues {
                if holder != Holder::Queue(q.id) && when_done_of(&q.actions).is_some() {
                    q.actions = with_when_done(&q.actions, None);
                }
            }
        }
        match holder {
            Holder::Item(id) => {
                if let Some(it) = self.store.items.get_mut(&id) {
                    it.when_done = a;
                }
                self.request(
                    Request::SetWhenDone { id, action: a },
                    Pending::Other("Couldn't set that"),
                );
            }
            Holder::Queue(id) => {
                let Some(actions) = self
                    .store
                    .queues
                    .iter()
                    .find(|q| q.id == id)
                    .map(|q| with_when_done(&q.actions, a))
                else {
                    return;
                };
                self.patch_queue(
                    id,
                    QueuePatch {
                        actions: Some(actions),
                        ..QueuePatch::default()
                    },
                );
            }
        }
    }

    /// Change a queue now in the store (so the form shows it) and tell the host.
    fn patch_queue(&mut self, id: QueueId, patch: QueuePatch) {
        if let Some(q) = self.store.queues.iter_mut().find(|q| q.id == id) {
            if let Some(n) = patch.max_parallel {
                q.max_parallel = n;
            }
            if let Some(r) = patch.retry_cap {
                q.retry_cap = r;
            }
            if let Some(s) = &patch.schedule {
                q.schedule.clone_from(s);
            }
            if let Some(a) = &patch.actions {
                q.actions.clone_from(a);
            }
        }
        self.request(
            Request::UpdateQueue { id, patch },
            Pending::Queue("Couldn't change the queue"),
        );
    }

    fn set_schedule(&mut self, id: QueueId, s: &Schedule) {
        let v = s.is_set().then(|| s.clone());
        self.patch_queue(
            id,
            QueuePatch {
                schedule: Some(v),
                ..QueuePatch::default()
            },
        );
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    pub(crate) fn queues_dialog(&mut self, ctx: &egui::Context, inline: &mut Option<&mut Ui>) {
        let mut spec = Spec::new("queues", "Queues and scheduler", size::QUEUES);
        spec.resizable = true;
        let now = self.now.clone();
        self.window(ctx, inline, spec, |app, ui| {
            let pal = theme::palette(ui.ctx());
            let mut close = close_requested(ui);
            let queues = app.store.queues.clone();
            let sel = {
                let Some(w) = app.queues_win.as_mut() else {
                    return;
                };
                if !w.sel.is_some_and(|s| queues.iter().any(|q| q.id == s)) {
                    w.sel = queues.first().map(|q| q.id);
                }
                w.sel
            };
            let mut pick: Option<QueueId> = None;
            let body_h = ui.available_height() - theme::CONTROL_H - theme::SP4 - MARGIN_GAP;
            let mut new_queue = false;
            ui.horizontal_top(|ui| {
                // Queue list.
                ui.vertical(|ui| {
                    ui.set_width(LIST_W);
                    ui.set_height(body_h);
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for q in &queues {
                        let glyph = if q.kind == QueueKind::Sync {
                            icon::ARROWS_CLOCKWISE
                        } else {
                            icon::QUEUE
                        };
                        let badge = if q.running {
                            Some((icon::PLAY, pal.done))
                        } else if q.next_start_unix.is_some() {
                            Some((icon::CLOCK, pal.text2))
                        } else {
                            None
                        };
                        let r = form::nav_item(
                            ui,
                            glyph,
                            queue_display_name(&q.name),
                            sel == Some(q.id),
                            badge,
                        );
                        if r.clicked() {
                            pick = Some(q.id);
                        }
                    }
                    ui.add_space(theme::SP2);
                    if controls::button(
                        ui,
                        &format!("{}  New queue", icon::PLUS),
                        Kind::Secondary,
                        true,
                    )
                    .clicked()
                    {
                        new_queue = true;
                    }
                });
                let (sep, _) = ui.allocate_exact_size(vec2(1.0, body_h), egui::Sense::hover());
                ui.painter().vline(
                    sep.center().x,
                    sep.y_range(),
                    egui::Stroke::new(1.0, pal.hairline),
                );
                ui.add_space(theme::SP4);
                ui.vertical(|ui| {
                    ui.set_height(body_h);
                    if let Some(q) = sel.and_then(|s| queues.iter().find(|q| q.id == s)) {
                        app.queue_page(ui, q, &now);
                    } else {
                        muted(ui, "No queues.");
                    }
                });
            });
            if let Some(id) = pick
                && let Some(w) = app.queues_win.as_mut()
                && w.sel != Some(id)
            {
                w.sel = Some(id);
                w.file_sel = None;
                w.confirm_delete = false;
                w.error = None;
            }
            if new_queue {
                let mut n = 1;
                let name = loop {
                    let candidate = if n == 1 {
                        "New queue".to_string()
                    } else {
                        format!("New queue {n}")
                    };
                    if !queues.iter().any(|q| q.name == candidate) {
                        break candidate;
                    }
                    n += 1;
                };
                app.request(
                    Request::CreateQueue {
                        name,
                        kind: QueueKind::Download,
                    },
                    Pending::QueueCreated,
                );
            }
            footer(ui, |ui| {
                if controls::button(ui, "Close", Kind::Primary, true).clicked() {
                    close = true;
                }
            });
            if close {
                app.queues_win = None;
            }
        });
    }

    /// The right side: header, tabs, page.
    fn queue_page(&mut self, ui: &mut Ui, q: &QueueView, now: &jiff::Zoned) {
        let pal = theme::palette(ui.ctx());
        let name = queue_display_name(&q.name);
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                heading(ui, name);
                let n = q.items.len();
                let files = match n {
                    0 => "no files".to_string(),
                    1 => "1 file".to_string(),
                    n => format!("{n} files"),
                };
                let state = if q.running {
                    "Running".to_string()
                } else if let Some(t) = q.next_start_unix {
                    format!("Starts {}", when(t, now))
                } else {
                    "Not scheduled".to_string()
                };
                ui.label(
                    RichText::new(format!("{state}, {files}"))
                        .size(theme::SMALL + 0.5)
                        .color(pal.text2),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if q.running {
                    if controls::button(ui, "Stop", Kind::Secondary, true).clicked() {
                        self.request(
                            Request::StopQueue { id: q.id },
                            Pending::Other("Couldn't stop the queue"),
                        );
                    }
                } else if controls::button(ui, "Start now", Kind::Secondary, true).clicked() {
                    self.request(
                        Request::StartQueue { id: q.id },
                        Pending::Other("Couldn't start the queue"),
                    );
                }
            });
        });
        ui.add_space(theme::SP2);
        let Some(w) = self.queues_win.as_mut() else {
            return;
        };
        form::tabs(ui, "q-tabs", &mut w.tab, &["Schedule", "Files", "Settings"]);
        ui.add_space(theme::SP3);
        let tab = w.tab;
        if let Some(e) = w.error.clone() {
            controls::message(ui, icon::WARNING_CIRCLE, &e, pal.error);
            ui.add_space(theme::SP2);
        }
        match tab {
            0 => self.schedule_page(ui, q),
            1 => self.files_page(ui, q),
            _ => self.settings_page(ui, q),
        }
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn schedule_page(&mut self, ui: &mut Ui, q: &QueueView) {
        let pal = theme::palette(ui.ctx());
        let mut s = schedule_of(q);
        let before = s.clone();
        let indent = 26.0;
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
            ui.add_space(indent);
            ui.label(RichText::new("at").color(pal.text2));
            let mut v = hm(t);
            if form::time(ui, egui::Id::new(("q-start", q.id)), &mut v, enabled) {
                t = time_of(v);
            }
        });
        let Some(w) = self.queues_win.as_mut() else {
            return;
        };
        if w.date_for != Some(q.id) {
            w.date_for = Some(q.id);
            w.date = match &days {
                Days::Once(d) => d.to_string(),
                _ => self.now.date().to_string(),
            };
        }
        let mut bad_date = false;
        ui.horizontal(|ui| {
            ui.add_space(indent);
            ui.add_enabled_ui(enabled, |ui| {
                if form::radio(ui, days == Days::Daily, "Every day").clicked() {
                    days = Days::Daily;
                }
                ui.add_space(theme::SP3);
                if form::radio(ui, matches!(days, Days::Weekdays(_)), "On these days").clicked()
                    && !matches!(days, Days::Weekdays(_))
                {
                    days = Days::Weekdays(0b001_1111);
                }
                ui.add_space(theme::SP3);
                if form::radio(ui, matches!(days, Days::Once(_)), "Once").clicked()
                    && !matches!(days, Days::Once(_))
                    && let Ok(d) = w.date.trim().parse::<Date>()
                {
                    days = Days::Once(d);
                }
            });
        });
        match &mut days {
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
                            egui::Id::new(("q-date", q.id)),
                            &mut w.date,
                            "YYYY-MM-DD",
                        );
                        if r.changed() {
                            match w.date.trim().parse::<Date>() {
                                Ok(x) => *d = x,
                                Err(_) => bad_date = true,
                            }
                        }
                    });
                });
                if bad_date || w.date.trim().parse::<Date>().is_err() {
                    form::problem(ui, indent, "Use the format 2026-12-24.");
                }
            }
            Days::Daily => {}
        }
        if enabled {
            s.start = Some((t, days));
        }

        ui.add_space(theme::SP3);
        let mut stops = s.stop.is_some();
        form::line(ui, |ui| {
            if controls::checkbox(ui, &mut stops, "Stop the queue at").changed() {
                s.stop = stops.then(|| jiff::civil::time(7, 0, 0, 0));
            }
            let mut v = hm(s.stop.unwrap_or(jiff::civil::time(7, 0, 0, 0)));
            if form::time(
                ui,
                egui::Id::new(("q-stop", q.id)),
                &mut v,
                s.stop.is_some(),
            ) {
                s.stop = Some(time_of(v));
            }
            form::info(
                ui,
                "At this time the queue pauses its downloads. They go on the next \
                 time the queue starts.",
            );
        });

        if q.kind == QueueKind::Sync {
            ui.add_space(theme::SP3);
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
                    egui::Id::new(("q-sync", q.id)),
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
        if s != before && !bad_date {
            self.set_schedule(q.id, &s);
        }
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn files_page(&mut self, ui: &mut Ui, q: &QueueView) {
        let pal = theme::palette(ui.ctx());
        let Some(w) = self.queues_win.as_mut() else {
            return;
        };
        if w.file_sel.is_some_and(|f| !q.items.contains(&f)) {
            w.file_sel = None;
        }
        let file_sel = w.file_sel;
        let list_h = ui.available_height() - theme::CONTROL_H - theme::SP3;
        let mut clicked: Option<ItemId> = None;
        let mut open: Option<ItemId> = None;
        egui::Frame::NONE
            .fill(pal.bg_sunken)
            .stroke(egui::Stroke::new(1.0, pal.hairline))
            .corner_radius(theme::RADIUS_CONTROL)
            .inner_margin(egui::Margin::same(4))
            .show(ui, |ui| {
                ui.set_height(list_h - 10.0);
                ui.set_width(ui.available_width());
                if q.items.is_empty() {
                    ui.add_space(theme::SP2);
                    ui.horizontal(|ui| {
                        ui.add_space(theme::SP2);
                        muted(ui, "No files in this queue yet.");
                        form::info(
                            ui,
                            "To put a download in a queue, choose \"Download later\" \
                             when you add it. Or right-click a download in the list and \
                             choose \"Move to queue\".",
                        );
                    });
                    return;
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for (i, id) in q.items.iter().enumerate() {
                            let Some(it) = self.store.items.get(id) else {
                                continue;
                            };
                            let (r, resp) = ui.allocate_exact_size(
                                vec2(ui.available_width(), 30.0),
                                egui::Sense::click(),
                            );
                            let on = file_sel == Some(*id);
                            if on {
                                ui.painter()
                                    .rect_filled(r, theme::RADIUS_ITEM, pal.row_selected);
                            } else if resp.hovered() {
                                ui.painter()
                                    .rect_filled(r, theme::RADIUS_ITEM, pal.row_hover);
                            }
                            let p = self.store.progress.get(id);
                            let num = galley(
                                ui.painter(),
                                format!("{}", i + 1),
                                theme::font(theme::SMALL),
                                pal.text2,
                                28.0,
                            );
                            ui.painter().galley(
                                egui::pos2(
                                    r.left() + theme::SP2,
                                    r.center().y - num.size().y / 2.0,
                                ),
                                num,
                                pal.text2,
                            );
                            let st = status_text(it, p, pal).line_long();
                            let sg = galley(
                                ui.painter(),
                                &st,
                                theme::font(theme::SMALL),
                                pal.text2,
                                180.0,
                            );
                            let sx = r.right() - theme::SP2 - 180.0;
                            ui.painter().galley(
                                egui::pos2(sx, r.center().y - sg.size().y / 2.0),
                                sg,
                                pal.text2,
                            );
                            let ng = galley(
                                ui.painter(),
                                &it.name,
                                theme::font(theme::BODY),
                                pal.text,
                                sx - r.left() - 44.0,
                            );
                            ui.painter().galley(
                                egui::pos2(r.left() + 36.0, r.center().y - ng.size().y / 2.0),
                                ng,
                                pal.text,
                            );
                            let name = it.name.clone();
                            resp.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::WidgetType::SelectableLabel,
                                    true,
                                    on,
                                    &name,
                                )
                            });
                            if resp.clicked() {
                                clicked = Some(*id);
                            }
                            if resp.double_clicked() {
                                open = Some(*id);
                            }
                        }
                    });
            });
        let Some(w) = self.queues_win.as_mut() else {
            return;
        };
        if let Some(c) = clicked {
            w.file_sel = Some(c);
        }
        let pos = w
            .file_sel
            .and_then(|f| q.items.iter().position(|x| *x == f));
        let typing = ui.ctx().egui_wants_keyboard_input();
        let alt = |k: Key| !typing && ui.input_mut(|i| i.consume_key(egui::Modifiers::ALT, k));
        let mut mv: Option<isize> = None;
        let mut remove = false;
        if alt(Key::ArrowUp) {
            mv = Some(-1);
        }
        if alt(Key::ArrowDown) {
            mv = Some(1);
        }
        ui.add_space(theme::SP3);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = theme::SP2;
            let n = q.items.len();
            if controls::button(
                ui,
                &format!("{}  Move up", icon::ARROW_UP),
                Kind::Secondary,
                pos.is_some_and(|p| p > 0),
            )
            .on_hover_text("Alt+Up")
            .clicked()
            {
                mv = Some(-1);
            }
            if controls::button(
                ui,
                &format!("{}  Move down", icon::ARROW_DOWN),
                Kind::Secondary,
                pos.is_some_and(|p| p + 1 < n),
            )
            .on_hover_text("Alt+Down")
            .clicked()
            {
                mv = Some(1);
            }
            if controls::button(ui, "Remove from queue", Kind::Secondary, pos.is_some())
                .on_hover_text("The download stays in the list")
                .clicked()
            {
                remove = true;
            }
        });
        if let (Some(d), Some(p)) = (mv, pos)
            && let Some(to) = p.checked_add_signed(d).filter(|&t| t < q.items.len())
        {
            let mut order = q.items.clone();
            order.swap(p, to);
            if let Some(x) = self.store.queues.iter_mut().find(|x| x.id == q.id) {
                x.items.clone_from(&order);
            }
            self.request(
                Request::SetQueueOrder {
                    id: q.id,
                    ids: order,
                },
                Pending::Other("Couldn't reorder the queue"),
            );
        }
        if remove && let Some(id) = self.queues_win.as_ref().and_then(|w| w.file_sel) {
            self.request(
                Request::MoveToQueue {
                    ids: vec![id],
                    to: None,
                },
                Pending::Other("Couldn't remove from the queue"),
            );
        }
        if let Some(id) = open {
            self.activate(id);
        }
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn settings_page(&mut self, ui: &mut Ui, q: &QueueView) {
        let pal = theme::palette(ui.ctx());
        ui.spacing_mut().item_spacing.y = theme::SP2;
        let Some(w) = self.queues_win.as_mut() else {
            return;
        };
        let mut rename: Option<String> = None;
        if q.builtin {
            controls::fact(ui, "Name", queue_display_name(&q.name));
        } else {
            if w.name_for != Some(q.id) {
                w.name_for = Some(q.id);
                w.name.clone_from(&q.name);
            }
            let r = controls::field_row(
                ui,
                "Name",
                egui::Id::new(("q-name", q.id)),
                &mut w.name,
                "queue name",
            );
            if w.focus_name {
                w.focus_name = false;
                r.request_focus();
            }
            let enter = r.has_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if (r.lost_focus() || enter) && w.name.trim() != q.name && !w.name.trim().is_empty() {
                rename = Some(w.name.trim().to_string());
            }
        }
        controls::fact(
            ui,
            "Kind",
            if q.kind == QueueKind::Sync {
                "Sync queue (checks finished files for updates)"
            } else {
                "Download queue"
            },
        );
        ui.add_space(theme::SP2);
        let mut par = q.max_parallel;
        let mut par_changed = false;
        controls::row(ui, "At once", |ui| {
            par_changed = form::spin(
                ui,
                egui::Id::new(("q-par", q.id)),
                &mut par,
                1..=16,
                false,
                true,
            );
            ui.label(RichText::new("downloads at the same time").color(pal.text2));
        });
        ui.add_space(theme::SP2);
        let mut capped = q.retry_cap.is_some();
        let mut cap = q.retry_cap.unwrap_or(5);
        let mut cap_changed = false;
        form::line(ui, |ui| {
            if controls::checkbox(ui, &mut capped, "Give up on a file after").changed() {
                cap_changed = true;
            }
            if form::spin(
                ui,
                egui::Id::new(("q-cap", q.id)),
                &mut cap,
                1..=99,
                false,
                capped,
            ) {
                cap_changed = true;
            }
            ui.label(RichText::new("failed tries").color(pal.text2));
            form::info(
                ui,
                "rdm stops trying a file after it fails this many times. If this is \
                 off, rdm keeps trying: the file moves to the end of the queue and is \
                 tried again later.",
            );
        });
        ui.add_space(theme::SP2);
        let finish = when_done_of(&q.actions);
        let mut new_finish: Option<Option<WhenDone>> = None;
        let shown = fmt::WHEN_DONE_CHOICES
            .iter()
            .find(|(a, _)| *a == finish)
            .map_or("Do nothing", |(_, l)| *l);
        let tip = when_done_tip(self.store.armed(), Holder::Queue(q.id));
        controls::row(ui, "When done", |ui| {
            controls::dropdown(ui, "When the queue finishes", shown, 280.0, |ui| {
                for (a, label) in fmt::WHEN_DONE_CHOICES {
                    if crate::widgets::menu::item(
                        ui,
                        crate::widgets::menu::Lead::Radio(finish == a),
                        label,
                        None,
                        true,
                    )
                    .clicked()
                        && finish != a
                    {
                        new_finish = Some(a);
                    }
                }
            });
            form::info(ui, &tip);
        });

        let mut delete = false;
        if !q.builtin {
            ui.add_space(theme::SP4);
            if w.confirm_delete {
                ui.horizontal(|ui| {
                    ui.label(format!(
                        "Delete {}? Its downloads stay in your list.",
                        q.name
                    ));
                });
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = theme::SP2;
                    if controls::button(ui, "Delete queue", Kind::Danger, true).clicked() {
                        delete = true;
                    }
                    if controls::button(ui, "Keep it", Kind::Secondary, true).clicked() {
                        w.confirm_delete = false;
                    }
                });
            } else if controls::button(ui, "Delete queue...", Kind::Secondary, true).clicked() {
                w.confirm_delete = true;
            }
        }
        if let Some(name) = rename {
            self.request(
                Request::UpdateQueue {
                    id: q.id,
                    patch: QueuePatch {
                        name: Some(name),
                        ..QueuePatch::default()
                    },
                },
                Pending::Queue("Couldn't rename the queue"),
            );
        }
        if par_changed {
            self.patch_queue(
                q.id,
                QueuePatch {
                    max_parallel: Some(par),
                    ..QueuePatch::default()
                },
            );
        }
        if cap_changed {
            self.patch_queue(
                q.id,
                QueuePatch {
                    retry_cap: Some(capped.then_some(cap)),
                    ..QueuePatch::default()
                },
            );
        }
        if let Some(a) = new_finish {
            self.set_when_done(Holder::Queue(q.id), a);
        }
        if delete {
            if let Some(w) = self.queues_win.as_mut() {
                w.confirm_delete = false;
            }
            self.request(
                Request::DeleteQueue { id: q.id },
                Pending::Queue("Couldn't delete the queue"),
            );
        }
    }
}

/// Space under the body before the footer's hairline.
const MARGIN_GAP: f32 = theme::SP5;
