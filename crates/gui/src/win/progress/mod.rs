//! The download window: one per download.
//!
//! A familiar layout, drawn in the app's own style: tabs *Download*, *Speed limit*
//! and *When done*; the facts as one column of rows; the overall progress bar with
//! the per-connection strip under it; the details tabs (*Disk map*, *Connections*,
//! *Speed*), shown by default; and the button bar at the bottom ("Hide details" on
//! the left, Cancel and Pause/Resume on the right). The window has a fixed size, so
//! tiling compositors float it; showing or hiding details changes its height in
//! place (no re-open).
//!
//! Live numbers: the host sends progress 5 times a second; between samples the window
//! moves the byte counter along at the measured speed and eases the speed toward
//! each new value, redrawing at about 30 fps only while the window has focus and the
//! download runs (otherwise it redraws on each sample).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use egui::{Align, Key, Layout, Ui, vec2};
use rdm_ipc::api::{DetailView, ItemId, ItemReq, ItemView, ProgressView, Span};
use rdm_model::num;

use crate::app::Action;
use crate::list::{bar_state, galley};
use crate::store::{Shown, shown};
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;
use crate::widgets::segbar::{self, Bar};
use crate::win::frame::{close_requested, disclosure, footer};
use crate::win::{Act, Shared, Spec, Window};
use crate::{fmt, theme};

mod details;
mod pages;

use details::{connection_table, disk_map, speed_page};
use pages::{download_page, speed_limit_page, when_done};

/// What happens when this download finishes, chosen per window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnDone {
    ShowWindow,
    OpenFile,
    OpenFolder,
    Nothing,
}

#[derive(Debug)]
pub struct ProgressWin {
    pub id: ItemId,
    pub details: bool,
    /// 0 = Download, 1 = Speed limit, 2 = When done.
    pub tab: usize,
    /// 0 = Disk map, 1 = Connections, 2 = Speed.
    pub detail_tab: usize,
    pub on_done: OnDone,
    /// Speed limit form: amount in `limit_unit`s (0 = KB/s, 1 = MB/s).
    pub limit_amount: u32,
    pub limit_unit: usize,
    /// Eased live numbers while it runs.
    live: Option<Live>,
    /// Speed samples for the Speed tab.
    pub hist: VecDeque<(Instant, f64)>,
    /// This frame's numbers, from `spec`.
    frame: Option<Frame>,
}

/// Window width; the height follows the content.
pub const WIDTH: f32 = 620.0;
/// Height of the page area under the top tabs (fits the Download page).
pub const PAGE_H: f32 = 224.0;
/// Height of the details area under its tabs.
pub const DETAILS_H: f32 = 232.0;
/// Seconds of speed history the graph shows.
pub const GRAPH_SPAN: f32 = 120.0;
/// Redraw interval while animating (about 30 fps).
const FRAME: Duration = Duration::from_millis(33);

const UNITS: [(&str, u64); 2] = [("KB/s", 1_000), ("MB/s", 1_000_000)];

fn limit_form(limit: Option<u64>) -> (u32, usize) {
    match limit {
        Some(b) if b >= 1_000_000 && b % 1_000_000 == 0 => ((b / 1_000_000).min(99_999) as u32, 1),
        Some(b) => ((b / 1000).clamp(1, 99_999) as u32, 0),
        None => (500, 0),
    }
}

/// Displayed live values of one download, eased between host samples.
#[derive(Debug, Clone)]
pub struct Live {
    at: Instant,
    received: u64,
    speed: f64,
    shown_received: f64,
    shown_speed: f64,
    frame: Instant,
}

impl Live {
    fn new(p: &ProgressView) -> Self {
        let now = Instant::now();
        Self {
            at: now,
            received: p.received,
            speed: p.speed,
            shown_received: p.received as f64,
            shown_speed: p.speed,
            frame: now,
        }
    }

    fn sample(&mut self, p: &ProgressView) {
        self.at = Instant::now();
        self.received = p.received;
        self.speed = p.speed;
        // Far behind (a resume, a long pause): jump instead of crawling up.
        if (p.received as f64) > self.shown_received + 4.0 * self.speed.max(1.0) {
            self.shown_received = p.received as f64;
        }
    }

    /// Advance to `now`; returns (bytes received, bytes/s) to show. The counter
    /// never runs backwards: if it ran ahead, it waits for the real bytes.
    fn advance(&mut self, now: Instant, total: Option<u64>) -> (u64, f64) {
        let dt = now
            .saturating_duration_since(self.frame)
            .as_secs_f64()
            .min(1.0);
        self.frame = now;
        let ease = |tau: f64| 1.0 - (-dt / tau).exp();
        self.shown_speed += (self.speed - self.shown_speed) * ease(0.45);
        // Expected bytes now, at most 0.4 s past the last sample (no long guesses).
        let since = now
            .saturating_duration_since(self.at)
            .as_secs_f64()
            .min(0.4);
        let mut target = self.received as f64 + self.speed * since;
        if let Some(t) = total {
            target = target.min(t as f64);
        }
        let next = self.shown_received + (target - self.shown_received) * ease(0.12);
        self.shown_received = next.max(self.shown_received);
        (
            num::f64_to_u64(self.shown_received),
            self.shown_speed.max(0.0),
        )
    }
}

impl ProgressWin {
    pub(crate) fn new(id: ItemId, store: &crate::store::Store) -> Self {
        let limit = store.items.get(&id).and_then(|i| i.speed_limit);
        let (limit_amount, limit_unit) = limit_form(limit);
        Self {
            id,
            details: true,
            tab: 0,
            detail_tab: 0,
            on_done: if store.settings.show_complete {
                OnDone::ShowWindow
            } else {
                OnDone::Nothing
            },
            limit_amount,
            limit_unit,
            live: None,
            hist: VecDeque::new(),
            frame: None,
        }
    }

    /// A new progress sample of this download: the live numbers and the speed
    /// history (graph).
    pub(crate) fn sample(&mut self, p: &ProgressView) {
        match &mut self.live {
            Some(l) => l.sample(p),
            None => self.live = Some(Live::new(p)),
        }
        let now = Instant::now();
        let h = &mut self.hist;
        if h.back()
            .is_some_and(|(t, _)| now.duration_since(*t) < Duration::from_millis(450))
        {
            return;
        }
        h.push_back((now, p.speed));
        while h
            .front()
            .is_some_and(|(t, _)| now.duration_since(*t).as_secs_f32() > GRAPH_SPAN + 5.0)
        {
            h.pop_front();
        }
    }
}

impl Window for ProgressWin {
    /// Work out this frame's numbers; the title shows the live percentage. `None`
    /// until the download is in the list (the add's answer can come first).
    fn spec(&mut self, sh: &Shared) -> Option<Spec> {
        let it = sh.store.items.get(&self.id)?.clone();
        let detail = sh
            .store
            .detail
            .as_ref()
            .filter(|d| d.progress.id == self.id)
            .cloned();
        let p = sh.store.progress.get(&self.id).cloned();
        let s = shown(&it, p.as_ref());
        // Numbers from the detail when there is one (it carries all spans).
        let p = match (&p, &detail) {
            (Some(_), Some(d)) => Some(d.progress.clone()),
            _ => p,
        };
        let active = s.is_active();
        let total = p.as_ref().and_then(|p| p.total).or(it.total);
        let (live_recv, live_speed) = match (&p, active) {
            (Some(pv), true) => self
                .live
                .get_or_insert_with(|| Live::new(pv))
                .advance(Instant::now(), total),
            _ => (p.as_ref().map_or(it.done, |p| p.received), 0.0),
        };
        let done = if s == Shown::Completed {
            total.unwrap_or(it.done)
        } else {
            live_recv
        };
        let pct = fmt::percent(done, total);
        let title = match pct {
            Some(v) if active => format!("{v:.0}% {}", it.name),
            _ => it.name.clone(),
        };
        self.frame = Some(Frame {
            it,
            detail,
            p,
            s,
            total,
            done,
            pct,
            live_speed,
        });
        // Fixed size (floats on tiling compositors); the height fits the content.
        Some(Spec::new(("progress", self.id), title, (WIDTH, 560.0)))
    }

    fn show(&mut self, ui: &mut Ui, sh: &Shared) -> Vec<Act> {
        let Some(f) = self.frame.take() else {
            return Vec::new();
        };
        let close = close_requested(ui);
        let mut acts = Vec::new();
        let focused = ui.input(|i| i.viewport().focused.unwrap_or(false));
        if f.s.is_active() && focused {
            acts.push(Act::RepaintAfter(FRAME));
        }
        ui.spacing_mut().item_spacing.y = theme::SP1 + 2.0;
        self.pages(ui, &f, sh, &mut acts);
        ui.add_space(theme::SP3);
        bars(ui, &f);
        if self.details {
            self.details_area(ui, &f);
        }
        self.buttons(ui, &f, close, &mut acts);
        acts
    }
}

impl ProgressWin {
    /// The tabs and their page.
    fn pages(&mut self, ui: &mut Ui, f: &Frame, sh: &Shared, acts: &mut Vec<Act>) {
        let pages = ["Download", "Speed limit", "When done"];
        let (fwd, back) = ui.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::CTRL, Key::Tab),
                i.consume_key(egui::Modifiers::CTRL | egui::Modifiers::SHIFT, Key::Tab),
            )
        });
        if fwd {
            self.tab = (self.tab + 1) % pages.len();
        } else if back {
            self.tab = (self.tab + pages.len() - 1) % pages.len();
        }
        form::tabs(ui, "pw-tabs", &mut self.tab, &pages);
        ui.add_space(theme::SP3);
        // The pages share one fixed-height area, so the bar and details below
        // never move when switching tabs.
        let (page_rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), PAGE_H), egui::Sense::hover());
        let mut page = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(page_rect)
                .layout(Layout::top_down(Align::Min)),
        );
        page.set_clip_rect(page_rect.intersect(ui.clip_rect()));
        let it = &f.it;
        match self.tab {
            0 => {
                download_page(
                    &mut page,
                    it,
                    f.p.as_ref(),
                    f.detail.as_ref(),
                    f.s,
                    f.total,
                    f.done,
                    f.pct,
                    f.live_speed,
                );
            }
            1 => {
                let limit = speed_limit_page(
                    &mut page,
                    self,
                    it.speed_limit,
                    f.live_speed,
                    f.s.is_active(),
                );
                if let Some(l) = limit {
                    acts.push(Act::SpeedLimit(self.id, l));
                }
            }
            _ => {
                let finished = it.status == rdm_ipc::api::ItemStatus::Completed;
                let holder = crate::store::Holder::Item(it.id);
                let tip = crate::win::queues::when_done_tip(sh.store.armed(), holder);
                if let Some(a) =
                    when_done(&mut page, &mut self.on_done, it.when_done, finished, &tip)
                {
                    acts.push(Act::Do(Action::SetWhenDone(holder, a)));
                }
            }
        }
    }

    /// Disk map, connections or speed, under the bars.
    fn details_area(&mut self, ui: &mut Ui, f: &Frame) {
        let hist: Vec<(f32, f64)> = {
            let now = Instant::now();
            self.hist
                .iter()
                .map(|(t, v)| (now.duration_since(*t).as_secs_f32(), *v))
                .collect()
        };
        let active = f.s.is_active();
        ui.add_space(theme::SP4);
        form::tabs(
            ui,
            "pw-detail-tabs",
            &mut self.detail_tab,
            &["Disk map", "Connections", "Speed"],
        );
        ui.add_space(theme::SP3);
        let (area, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), DETAILS_H), egui::Sense::hover());
        let mut page = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(area)
                .layout(Layout::top_down(Align::Min)),
        );
        match self.detail_tab {
            0 => disk_map(
                &mut page,
                f.total,
                f.detail.as_ref(),
                f.p.as_ref().map(|p| p.spans.as_slice()),
                if f.s == Shown::Completed {
                    f.done
                } else {
                    f.it.done
                },
                bar_state(f.s),
            ),
            1 => connection_table(&mut page, f.detail.as_ref(), active),
            _ => speed_page(&mut page, &hist, f.detail.as_ref(), active),
        }
    }

    /// The button bar, and Space to pause or resume.
    fn buttons(&mut self, ui: &mut Ui, f: &Frame, mut close: bool, acts: &mut Vec<Act>) {
        let (s, active) = (f.s, f.s.is_active());
        let finished = s == Shown::Completed;
        let mut pause = false;
        let mut resume = false;
        let mut new_address = false;
        footer(ui, |ui| {
            // Right to left: Cancel on the far right, Pause/Resume to its left.
            if controls::button(ui, "Cancel", Kind::Secondary, true)
                .on_hover_text("Stop the download and close")
                .clicked()
            {
                if active || s == Shown::Queued {
                    pause = true;
                }
                close = true;
            }
            if active {
                if controls::button(ui, "Pause", Kind::Secondary, true).clicked() {
                    pause = true;
                }
            } else if !finished && controls::button(ui, "Resume", Kind::Primary, true).clicked() {
                resume = true;
            }
            // A failed download often has an expired link: offer a new one.
            if s == Shown::Failed
                && controls::button(ui, "New address...", Kind::Secondary, true).clicked()
            {
                new_address = true;
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                if disclosure(ui, self.details, "Hide details", "Show details") {
                    self.details = !self.details;
                }
            });
        });
        let typing = ui.ctx().egui_wants_keyboard_input();
        if !typing && ui.input(|i| i.key_pressed(Key::Space)) {
            if active {
                pause = true;
            } else if !finished {
                resume = true;
            }
        }
        if new_address {
            acts.push(Act::Do(Action::NewAddress(self.id)));
        }
        if pause {
            acts.push(Act::Send(ItemReq::Pause { ids: vec![self.id] }.into()));
        }
        if resume {
            acts.push(Act::Send(ItemReq::Start { ids: vec![self.id] }.into()));
        }
        if close {
            acts.push(Act::Close);
        }
    }
}

/// The overall bar with the percentage, and the strip with each connection.
fn bars(ui: &mut Ui, f: &Frame) {
    let pal = theme::palette(ui.ctx());
    let finished = f.s == Shown::Completed;
    let pct_w = 56.0;
    let (row, bresp) =
        ui.allocate_exact_size(vec2(ui.available_width(), 10.0), egui::Sense::hover());
    let bar = egui::Rect::from_min_max(row.min, egui::pos2(row.right() - pct_w, row.bottom()));
    // The overall bar: the list's bar drawn as one span (gradient, on-disk
    // band), so it reads the same as in the main window.
    let total = if finished {
        f.total.or(Some(1))
    } else {
        f.total
    };
    let whole = Bar {
        total,
        done: f.done,
        spans: &[],
        state: bar_state(f.s),
        ticks: false,
    };
    segbar::paint(ui.painter(), bar, &whole, pal);
    let pt = f.pct.map(|v| format!("{v:.1}%")).unwrap_or_default();
    let g = galley(
        ui.painter(),
        &pt,
        theme::font_bold(theme::BODY),
        pal.text,
        pct_w,
    );
    ui.painter().galley(
        egui::pos2(row.right() - g.size().x, row.center().y - g.size().y / 2.0),
        g,
        pal.text,
    );
    if let Some(v) = f.pct {
        bresp.on_hover_text(format!("{v:.1}% received"));
    }
    // Where each connection is (the classic second bar).
    ui.add_space(theme::SP1);
    let (strip, sresp) = ui.allocate_exact_size(
        vec2(ui.available_width() - pct_w, 6.0),
        egui::Sense::hover(),
    );
    let spans: Vec<Span> = match (&f.detail, &f.p) {
        (Some(d), _) => d.progress.spans.clone(),
        (None, Some(p)) => p.spans.clone(),
        _ => Vec::new(),
    };
    let parts = Bar {
        total,
        done: f.done,
        spans: &spans,
        state: bar_state(f.s),
        ticks: true,
    };
    segbar::paint(ui.painter(), strip, &parts, pal);
    sresp.on_hover_text("Where each connection is downloading");
}

/// What one frame of the window shows.
#[derive(Debug)]
struct Frame {
    it: ItemView,
    detail: Option<DetailView>,
    p: Option<ProgressView>,
    s: Shown,
    total: Option<u64>,
    done: u64,
    pct: Option<f32>,
    live_speed: f64,
}

#[cfg(test)]
mod tests;
