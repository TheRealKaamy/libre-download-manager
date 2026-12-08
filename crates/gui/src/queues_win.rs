//! Queues and scheduler window: the queues on the left; on the right the selected
//! queue with tabs Schedule, Files and Settings. Every change is saved at once and
//! shown before the
//! host confirms it, so controls never jump back.

use std::fmt::Write as _;

use egui::{Align, Key, Layout, RichText, Ui, vec2};
use egui_phosphor::regular as icon;
use jiff::civil::{Date, Time};
use rdm_ipc::api::{ApiError, QueueReq, Reply, Request};
use rdm_ipc::api::{ItemId, QueueId, QueueKind, QueuePatch, QueueView};
use rdm_model::actions::when_done_of;
use rdm_model::queue_display_name;
use rdm_model::schedule::{Days, Schedule};

use crate::app::Action;
use crate::win::frame::{close_requested, footer, heading, muted};
use crate::win::{Act, Shared, Spec, Window, failed, failure_text};

pub(crate) const KEY: &str = "queues";
use crate::fmt;
use crate::list::{galley, status_text};
use crate::store::Holder;
use crate::theme;
use crate::widgets::binder::{self, Field, Save};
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

impl QueuesWin {
    /// The right side: header, tabs, page.
    fn queue_page(&mut self, ui: &mut Ui, q: &QueueView, sh: &Shared, acts: &mut Vec<Act>) {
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
                    format!("Starts {}", when(t, sh.now))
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
                        acts.push(Act::Send(QueueReq::Stop { id: q.id }.into()));
                    }
                } else if controls::button(ui, "Start now", Kind::Secondary, true).clicked() {
                    acts.push(Act::Send(QueueReq::Start { id: q.id }.into()));
                }
            });
        });
        ui.add_space(theme::SP2);
        form::tabs(
            ui,
            "q-tabs",
            &mut self.tab,
            &["Schedule", "Files", "Settings"],
        );
        ui.add_space(theme::SP3);
        let tab = self.tab;
        if let Some(e) = self.error.clone() {
            controls::message(ui, icon::WARNING_CIRCLE, &e, pal.error);
            ui.add_space(theme::SP2);
        }
        match tab {
            0 => self.schedule_page(ui, q, sh, acts),
            1 => self.files_page(ui, q, sh, acts),
            _ => self.settings_page(ui, q, sh, acts),
        }
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn schedule_page(&mut self, ui: &mut Ui, q: &QueueView, sh: &Shared, acts: &mut Vec<Act>) {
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
        if self.date_for != Some(q.id) {
            self.date_for = Some(q.id);
            self.date = match &days {
                Days::Once(d) => d.to_string(),
                _ => sh.now.date().to_string(),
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
                    && let Ok(d) = self.date.trim().parse::<Date>()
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
            acts.push(Act::PatchQueue(
                q.id,
                QueuePatch {
                    schedule: Some(s.is_set().then_some(s)),
                    ..QueuePatch::default()
                },
            ));
        }
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn files_page(&mut self, ui: &mut Ui, q: &QueueView, sh: &Shared, acts: &mut Vec<Act>) {
        let pal = theme::palette(ui.ctx());
        if self.file_sel.is_some_and(|f| !q.items.contains(&f)) {
            self.file_sel = None;
        }
        let file_sel = self.file_sel;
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
                            let Some(it) = sh.store.items.get(id) else {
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
                            let p = sh.store.progress.get(id);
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
        if let Some(c) = clicked {
            self.file_sel = Some(c);
        }
        let pos = self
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
            acts.push(Act::Reorder(q.id, order));
        }
        if remove && let Some(id) = self.file_sel {
            acts.push(Act::Send(
                QueueReq::MoveItems {
                    ids: vec![id],
                    to: None,
                }
                .into(),
            ));
        }
        if let Some(id) = open {
            acts.extend(crate::win::activate(sh.store, id).map(Act::Do));
        }
    }

    fn settings_page(&mut self, ui: &mut Ui, q: &QueueView, sh: &Shared, acts: &mut Vec<Act>) {
        ui.spacing_mut().item_spacing.y = theme::SP2;
        let before = QueueForm::of(q, sh);
        let mut d = before.clone();
        binder::draw(ui, q.id, Save::AtOnce, &queue_fields(q.builtin), &mut d);
        if self.focus_name {
            self.focus_name = false;
            ui.memory_mut(|m| m.request_focus(binder::id(q.id, "Name")));
        }
        let patch = QueuePatch {
            name: (d.name != before.name).then(|| d.name.clone()),
            max_parallel: (d.max_parallel != before.max_parallel).then_some(d.max_parallel),
            retry_cap: (d.retry_cap != before.retry_cap).then_some(d.retry_cap),
            ..QueuePatch::default()
        };
        if patch != QueuePatch::default() {
            acts.push(Act::PatchQueue(q.id, patch));
        }
        if d.finish != before.finish {
            let a = fmt::WHEN_DONE_CHOICES[d.finish].0;
            acts.push(Act::Do(Action::SetWhenDone(Holder::Queue(q.id), a)));
        }

        let mut delete = false;
        if !q.builtin {
            ui.add_space(theme::SP4);
            if self.confirm_delete {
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
                        self.confirm_delete = false;
                    }
                });
            } else if controls::button(ui, "Delete queue...", Kind::Secondary, true).clicked() {
                self.confirm_delete = true;
            }
        }
        if delete {
            self.confirm_delete = false;
            acts.push(Act::Send(QueueReq::Delete { id: q.id }.into()));
        }
    }
}

/// What the Settings page of a queue shows and edits.
#[derive(Debug, Clone)]
struct QueueForm {
    name: String,
    sync: bool,
    max_parallel: u32,
    retry_cap: Option<u32>,
    /// Index in [`fmt::WHEN_DONE_CHOICES`].
    finish: usize,
    /// The "i" of When done: it says what is set elsewhere.
    tip: String,
}

impl QueueForm {
    fn of(q: &QueueView, sh: &Shared) -> Self {
        let finish = when_done_of(&q.actions);
        Self {
            name: q.name.clone(),
            sync: q.kind == QueueKind::Sync,
            max_parallel: q.max_parallel,
            retry_cap: q.retry_cap,
            finish: fmt::WHEN_DONE_CHOICES
                .iter()
                .position(|(a, _)| *a == finish)
                .unwrap_or(0),
            tip: when_done_tip(sh.store.armed(), Holder::Queue(q.id)),
        }
    }
}

fn queue_fields(builtin: bool) -> Vec<Field<QueueForm>> {
    type F = Field<QueueForm>;
    let name = if builtin {
        F::fact("Name", |f| queue_display_name(&f.name).to_string())
    } else {
        F::text("Name", |f| &mut f.name, "queue name").required()
    };
    vec![
        name,
        F::fact("Kind", |f| {
            if f.sync {
                "Sync queue (checks finished files for updates)"
            } else {
                "Download queue"
            }
            .to_string()
        }),
        F::space(theme::SP2),
        F::number(
            "At once",
            |f| &mut f.max_parallel,
            1..=16,
            "downloads at the same time",
        ),
        F::space(theme::SP2),
        F::optional(
            "Give up on a file after",
            |f| &mut f.retry_cap,
            5,
            1..=99,
            "failed tries",
        )
        .info(
            "rdm stops trying a file after it fails this many times. If this is \
             off, rdm keeps trying: the file moves to the end of the queue and is \
             tried again later.",
        ),
        F::space(theme::SP2),
        F {
            label: "When done",
            info: binder::Info::Of(|f| f.tip.clone()),
            when: None,
            control: binder::Control::Choice {
                menu: "When the queue finishes",
                width: 280.0,
                names: |_| {
                    fmt::WHEN_DONE_CHOICES
                        .iter()
                        .map(|(_, l)| (*l).to_string())
                        .collect()
                },
                picked: |f| Some(f.finish),
                shown: |f| fmt::WHEN_DONE_CHOICES[f.finish].1.to_string(),
                pick: |f, i| f.finish = i,
                split: None,
            },
        },
    ]
}

impl Window for QueuesWin {
    fn spec(&mut self, _sh: &Shared) -> Option<Spec> {
        Some(Spec::new(KEY, "Queues and scheduler", size::QUEUES).resizable())
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn show(&mut self, ui: &mut Ui, sh: &Shared) -> Vec<Act> {
        let pal = theme::palette(ui.ctx());
        let mut close = close_requested(ui);
        let mut acts = Vec::new();
        let queues = &sh.store.queues;
        if !self.sel.is_some_and(|s| queues.iter().any(|q| q.id == s)) {
            self.sel = queues.first().map(|q| q.id);
        }
        let sel = self.sel;
        let mut pick: Option<QueueId> = None;
        let body_h = ui.available_height() - theme::CONTROL_H - theme::SP4 - MARGIN_GAP;
        let mut new_queue = false;
        ui.horizontal_top(|ui| {
            // Queue list.
            ui.vertical(|ui| {
                ui.set_width(LIST_W);
                ui.set_height(body_h);
                ui.spacing_mut().item_spacing.y = 2.0;
                for q in queues {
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
                    self.queue_page(ui, q, sh, &mut acts);
                } else {
                    muted(ui, "No queues.");
                }
            });
        });
        if let Some(id) = pick
            && self.sel != Some(id)
        {
            self.sel = Some(id);
            self.file_sel = None;
            self.confirm_delete = false;
            self.error = None;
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
            acts.push(Act::Send(
                QueueReq::Create {
                    name,
                    kind: QueueKind::Download,
                }
                .into(),
            ));
        }
        footer(ui, |ui| {
            if controls::button(ui, "Close", Kind::Primary, true).clicked() {
                close = true;
            }
        });
        if close {
            acts.push(Act::Close);
        }
        acts
    }

    /// Changes to a queue show their errors in the window, other requests as
    /// usual. A refused change was already shown, so the list is read again.
    fn on_reply(&mut self, req: &Request, r: Result<Reply, ApiError>) -> Vec<Act> {
        let here = matches!(
            req,
            Request::Queues(
                QueueReq::Create { .. } | QueueReq::Update { .. } | QueueReq::Delete { .. }
            )
        );
        match r {
            Ok(Reply::QueueCreated(id)) => {
                self.sel = Some(id);
                self.tab = 2;
                self.focus_name = true;
                self.error = None;
                Vec::new()
            }
            Ok(_) => {
                if here {
                    self.error = None;
                }
                Vec::new()
            }
            Err(e) if here => {
                let what = failure_text(req).unwrap_or("Couldn't change the queue");
                self.error = Some(format!("{what}: {}", e.message));
                vec![Act::Reload]
            }
            Err(e) => vec![failed(req, &e)],
        }
    }
}

/// Space under the body before the footer's hairline.
const MARGIN_GAP: f32 = theme::SP5;
