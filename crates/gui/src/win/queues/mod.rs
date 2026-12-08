//! Queues and scheduler window: the queues on the left; on the right the selected
//! queue with tabs Schedule, Files and Settings. Every change is saved at once and
//! shown before the
//! host confirms it, so controls never jump back.

use std::fmt::Write as _;

use egui::{Align, Layout, RichText, Ui, vec2};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{ApiError, ItemId, QueueId, QueueKind, QueueReq, QueueView, Reply, Request};
use rdm_model::queue_display_name;

use crate::win::frame::{close_requested, footer, heading, muted};
use crate::win::{Act, Shared, Spec, Window, failed, failure_text};

mod files;
mod schedule;
mod settings;

pub(crate) const KEY: &str = "queues";
use crate::fmt;
use crate::store::Holder;
use crate::theme;
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;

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
}

impl Window for QueuesWin {
    fn spec(&mut self, _sh: &Shared) -> Option<Spec> {
        Some(Spec::new(KEY, "Queues and scheduler", size::QUEUES).resizable())
    }

    fn show(&mut self, ui: &mut Ui, sh: &Shared) -> Vec<Act> {
        let pal = theme::palette(ui.ctx());
        let mut close = close_requested(ui);
        let mut acts = Vec::new();
        let queues = &sh.store.queues;
        if !self.sel.is_some_and(|s| queues.iter().any(|q| q.id == s)) {
            self.sel = queues.first().map(|q| q.id);
        }
        let sel = self.sel;
        let body_h = ui.available_height() - theme::CONTROL_H - theme::SP4 - MARGIN_GAP;
        let mut pick: Option<QueueId> = None;
        let mut new_queue = false;
        ui.horizontal_top(|ui| {
            let (p, n) = queue_list(ui, queues, sel, body_h);
            pick = p;
            new_queue = n;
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
            let name = new_name(queues);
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

/// The list of queues on the left, and New queue under it. Returns the queue
/// clicked, and whether New queue was.
fn queue_list(
    ui: &mut Ui,
    queues: &[QueueView],
    sel: Option<QueueId>,
    body_h: f32,
) -> (Option<QueueId>, bool) {
    let pal = theme::palette(ui.ctx());
    let mut pick = None;
    let mut new_queue = false;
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
            let name = queue_display_name(&q.name);
            if form::nav_item(ui, glyph, name, sel == Some(q.id), badge).clicked() {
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
    (pick, new_queue)
}

/// "New queue", or "New queue 2" and so on when that name is taken.
fn new_name(queues: &[QueueView]) -> String {
    let mut n = 1;
    loop {
        let candidate = if n == 1 {
            "New queue".to_string()
        } else {
            format!("New queue {n}")
        };
        if !queues.iter().any(|q| q.name == candidate) {
            return candidate;
        }
        n += 1;
    }
}
