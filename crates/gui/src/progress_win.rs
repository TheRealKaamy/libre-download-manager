//! The download window: one per download.
//!
//! A classic desktop dialog, so it feels native and not like a web page: a
//! notebook with *Download*, *Speed limit* and *When done* pages; the
//! overall progress bar with the per-connection strip under it; the details notebook
//! (*Disk map*, *Connections*, *Speed*), shown by default; and the buttons at the
//! bottom right (Cancel, then Pause/Resume). The window has a fixed size, so tiling
//! compositors float it; showing or hiding details changes its height in place.
//!
//! Live numbers: the host sends progress 5 times a second; between samples the window
//! moves the byte counter along at the measured speed and eases the speed toward
//! each new value, redrawing at about 30 fps only while the window has focus and the
//! download runs (otherwise it redraws on each sample).

use std::time::{Duration, Instant};

use egui::{Align, Key, Layout, RichText, Ui, vec2};
use rdm_ipc::api::{DetailView, ItemId, ProgressView, Request, Span};

use crate::app::{Action, Pending, RdmApp};
use crate::dialogs::{Spec, close_requested, muted};
use crate::fmt;
use crate::list::{bar_state, galley, status_text, type_icon};
use crate::store::{Shown, shown};
use crate::theme;
use crate::widgets::diskmap;
use crate::widgets::form;
use crate::widgets::graph;
use crate::widgets::menu::{self, Lead};
use crate::widgets::native;
use crate::widgets::segbar::{self, Bar, BarState};

/// What happens when this download finishes, chosen per window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnDone {
    ShowWindow,
    OpenFile,
    OpenFolder,
    Nothing,
}

#[derive(Debug, Clone, PartialEq)]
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
}

/// Window width; the height follows the content.
pub const WIDTH: f32 = 620.0;
/// Height of the details notebook page.
pub const DETAILS_H: f32 = 236.0;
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
        (self.shown_received as u64, self.shown_speed.max(0.0))
    }
}

impl RdmApp {
    /// Open (or bring forward) the download window of `id`.
    pub(crate) fn show_progress(&mut self, id: ItemId) {
        if self.progress_wins.iter().any(|w| w.id == id) {
            self.focus_dialog(("progress", id));
            return;
        }
        let limit = self.store.items.get(&id).and_then(|i| i.speed_limit);
        let (limit_amount, limit_unit) = limit_form(limit);
        self.progress_wins.push(ProgressWin {
            id,
            details: true,
            tab: 0,
            detail_tab: 0,
            on_done: if self.flow.complete {
                OnDone::ShowWindow
            } else {
                OnDone::Nothing
            },
            limit_amount,
            limit_unit,
        });
    }

    /// A download finished: close its window and do what it was told to.
    pub(crate) fn progress_finished(&mut self, id: ItemId, by_queue: bool) {
        let win = self.progress_wins.iter().find(|w| w.id == id).cloned();
        self.progress_wins.retain(|w| w.id != id);
        self.dl_hist.remove(&id);
        self.live.remove(&id);
        match win.map(|w| w.on_done) {
            Some(OnDone::ShowWindow) => self.show_complete(id),
            Some(OnDone::OpenFile) => self.act(Action::Open(id)),
            Some(OnDone::OpenFolder) => self.act(Action::OpenFolder(id)),
            Some(OnDone::Nothing) => {}
            // No window: the setting decides; never for queue runs.
            None if self.flow.complete && !by_queue => self.show_complete(id),
            None => {}
        }
    }

    /// New progress samples: speed history (graph) and live values of downloads
    /// with an open window.
    pub(crate) fn sample_download_speeds(&mut self, ps: &[ProgressView]) {
        let now = Instant::now();
        for p in ps {
            if !self.progress_wins.iter().any(|w| w.id == p.id) {
                continue;
            }
            match self.live.get_mut(&p.id) {
                Some(l) => l.sample(p),
                None => {
                    self.live.insert(p.id, Live::new(p));
                }
            }
            let h = self.dl_hist.entry(p.id).or_default();
            if h.back()
                .is_some_and(|(t, _)| now.duration_since(*t) < Duration::from_millis(450))
            {
                continue;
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

    /// Ask the host for connection detail of the newest window showing details.
    pub(crate) fn update_watch(&mut self) {
        let wins = &self.progress_wins;
        self.dl_hist
            .retain(|id, _| wins.iter().any(|w| w.id == *id));
        self.live.retain(|id, _| wins.iter().any(|w| w.id == *id));
        let want = wins.iter().rev().find(|w| w.details).map(|w| w.id);
        if want != self.watched {
            self.watched = want;
            self.request(
                Request::WatchDetail { id: want },
                Pending::Other("Couldn't read download details"),
            );
        }
    }

    pub(crate) fn progress_dialog(
        &mut self,
        ctx: &egui::Context,
        inline: &mut Option<&mut Ui>,
        w: ProgressWin,
    ) {
        // The item may not have arrived yet (the Add reply can beat its event);
        // the window goes away on ItemRemoved.
        let Some(it) = self.store.items.get(&w.id).cloned() else {
            return;
        };
        let detail = self
            .store
            .detail
            .as_ref()
            .filter(|d| d.progress.id == w.id && w.details)
            .cloned();
        let p = self.store.progress.get(&w.id).cloned();
        let s = shown(&it, p.as_ref());
        // Numbers from the detail when there is one (it carries all spans).
        let p = match (&p, &detail) {
            (Some(_), Some(d)) => Some(d.progress.clone()),
            _ => p,
        };
        let finished = s == Shown::Completed;
        let active = s.is_active();
        let total = p.as_ref().and_then(|p| p.total).or(it.total);
        let (live_recv, live_speed) = match (&p, active) {
            (Some(pv), true) => {
                let l = self.live.entry(w.id).or_insert_with(|| Live::new(pv));
                l.advance(Instant::now(), total)
            }
            _ => (p.as_ref().map(|p| p.received).unwrap_or(it.done), 0.0),
        };
        let done = if finished {
            total.unwrap_or(it.done)
        } else {
            live_recv
        };
        let pct = fmt::percent(done, total);
        let title = match pct {
            Some(v) if active => format!("{v:.0}% {}", it.name),
            _ => it.name.clone(),
        };
        let mut spec = Spec::new(("progress", w.id), title, (WIDTH, 560.0));
        spec.footer = false;
        let hist: Vec<(f32, f64)> = {
            let now = Instant::now();
            self.dl_hist
                .get(&w.id)
                .map(|h| {
                    h.iter()
                        .map(|(t, v)| (now.duration_since(*t).as_secs_f32(), *v))
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut animate = false;
        self.window(ctx, inline, spec, |app, ui| {
            let pal = theme::palette(ui.ctx());
            let mut close = close_requested(ui);
            let mut next = w.clone();
            let mut set_limit: Option<Option<u64>> = None;
            let focused = ui.input(|i| i.viewport().focused.unwrap_or(false));
            animate = active && focused;
            ui.spacing_mut().item_spacing.y = theme::SP1;

            // -- top notebook -----------------------------------------------------
            // Every page takes the Download page's height: switching tabs never
            // resizes the window.
            let page_h_id = egui::Id::new(("pw-page-h", w.id));
            let want_h: Option<f32> = ui.ctx().data(|d| d.get_temp(page_h_id));
            let page_h = if next.tab == 0 { None } else { want_h };
            let mut tab_now = next.tab;
            let measured = native::notebook(
                ui,
                "pw-tabs",
                &mut tab_now,
                &["Download", "Speed limit", "When done"],
                page_h,
                true,
                |ui, tab| {
                    let top = ui.cursor().top();
                    ui.spacing_mut().item_spacing.y = 0.0;
                    match tab {
                        0 => download_page(
                            ui,
                            &it,
                            p.as_ref(),
                            detail.as_ref(),
                            s,
                            total,
                            done,
                            pct,
                            live_speed,
                        ),
                        1 => {
                            set_limit =
                                speed_limit_page(ui, &mut next, it.speed_limit, live_speed, active);
                        }
                        _ => when_done(ui, &mut next.on_done),
                    }
                    ui.cursor().top() - top
                },
            );
            next.tab = tab_now;
            if next.tab == 0 && w.tab == 0 {
                let h = measured + 2.0 * theme::SP3;
                if want_h.is_none_or(|x| (x - h).abs() > 0.5) {
                    ui.ctx().data_mut(|d| d.insert_temp(page_h_id, h));
                }
            }

            // -- progress ---------------------------------------------------------
            ui.add_space(theme::SP3);
            let pct_w = 56.0;
            let (row, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), 22.0), egui::Sense::hover());
            let bar =
                egui::Rect::from_min_max(row.min, egui::pos2(row.right() - pct_w, row.bottom()));
            let fill = match bar_state(s) {
                BarState::Done => pal.done,
                BarState::Failed => pal.error,
                BarState::Paused | BarState::Waiting => theme::desaturate(pal, pal.accent_b),
                BarState::Active => pal.accent_b,
            };
            let frac = if finished {
                Some(1.0)
            } else {
                pct.map(|v| v / 100.0)
            };
            native::progress(ui, bar, frac, fill);
            let pt = pct.map(|v| format!("{v:.1} %")).unwrap_or_default();
            let g = galley(ui.painter(), &pt, theme::font(theme::BODY), pal.text, pct_w);
            ui.painter().galley(
                egui::pos2(row.right() - g.size().x, row.center().y - g.size().y / 2.0),
                g,
                pal.text,
            );
            // Where each connection is (the classic second bar), thin and quiet.
            ui.add_space(theme::SP1);
            let (strip, sresp) = ui.allocate_exact_size(
                vec2(ui.available_width() - pct_w, 8.0),
                egui::Sense::hover(),
            );
            let spans: Vec<Span> = match (&detail, &p) {
                (Some(d), _) => d.progress.spans.clone(),
                (None, Some(p)) => p.spans.clone(),
                _ => Vec::new(),
            };
            segbar::paint(
                ui.painter(),
                strip,
                &Bar {
                    total: if finished { total.or(Some(1)) } else { total },
                    done,
                    spans: &spans,
                    state: bar_state(s),
                    ticks: true,
                },
                pal,
            );
            sresp.on_hover_text("Parts of the file, and where each connection is writing");

            // -- details ----------------------------------------------------------
            if w.details {
                ui.add_space(theme::SP3);
                native::notebook(
                    ui,
                    "pw-detail-tabs",
                    &mut next.detail_tab,
                    &["Disk map", "Connections", "Speed"],
                    Some(DETAILS_H),
                    false,
                    |page, tab| match tab {
                        0 => disk_map(
                            page,
                            total,
                            &detail,
                            p.as_ref().map(|p| p.spans.as_slice()),
                            if finished { done } else { it.done },
                            bar_state(s),
                        ),
                        1 => connection_table(page, detail.as_ref(), active),
                        _ => speed_page(page, &hist, detail.as_ref(), active),
                    },
                );
            }

            // -- buttons ----------------------------------------------------------
            ui.add_space(theme::SP4);
            let (row, _) = ui.allocate_exact_size(
                vec2(ui.available_width(), native::BUTTON_H),
                egui::Sense::hover(),
            );
            let mut buttons = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(row)
                    .layout(Layout::right_to_left(Align::Center)),
            );
            buttons.spacing_mut().item_spacing.x = theme::SP2;
            let mut pause = false;
            let mut resume = false;
            {
                let ui = &mut buttons;
                // Right to left: Pause/Resume rightmost, Cancel to its left.
                if active {
                    if native::button(ui, "Pause", false, true).clicked() {
                        pause = true;
                    }
                } else if !finished && native::button(ui, "Resume", true, true).clicked() {
                    resume = true;
                }
                if native::button(ui, "Cancel", false, true)
                    .on_hover_text("Stop the download and close this window")
                    .clicked()
                {
                    if active || s == Shown::Queued {
                        pause = true;
                    }
                    close = true;
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let (t, g) = if w.details {
                        ("Hide details", egui_phosphor::regular::CARET_UP)
                    } else {
                        ("Show details", egui_phosphor::regular::CARET_DOWN)
                    };
                    if ui
                        .add(egui::Button::new(format!("{g}  {t}")).frame(false))
                        .clicked()
                    {
                        next.details = !next.details;
                    }
                });
            }
            let typing = ui.ctx().egui_wants_keyboard_input();
            if !typing && ui.input(|i| i.key_pressed(Key::Space)) {
                if active {
                    pause = true;
                } else if !finished {
                    resume = true;
                }
            }
            if pause {
                app.request(
                    Request::Pause { ids: vec![w.id] },
                    Pending::Other("Couldn't pause"),
                );
            }
            if resume {
                app.request(
                    Request::Start { ids: vec![w.id] },
                    Pending::Other("Couldn't resume"),
                );
            }
            if let Some(limit) = set_limit {
                if let Some(i) = app.store.items.get_mut(&w.id) {
                    i.speed_limit = limit;
                }
                app.request(
                    Request::SetSpeedLimit { id: w.id, limit },
                    Pending::Other("Couldn't set the speed limit"),
                );
            }
            if close {
                app.progress_wins.retain(|x| x.id != w.id);
            } else if next != w
                && let Some(x) = app.progress_wins.iter_mut().find(|x| x.id == w.id)
            {
                *x = next;
            }
        });
        if animate {
            ctx.request_repaint_after(FRAME);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn download_page(
    ui: &mut Ui,
    it: &rdm_ipc::api::ItemView,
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
    let status = status_text(it, p, pal);
    let status_color = match s {
        Shown::Failed => Some(pal.error),
        Shown::Completed => Some(pal.done),
        _ => None,
    };
    native::row_colored(ui, "Status:", &status.line_long(), status_color);
    native::row(
        ui,
        "File size:",
        &total.map(fmt::size).unwrap_or_else(|| "Unknown".into()),
    );
    let got = match pct {
        Some(v) => format!("{}   ({v:.1} %)", fmt::size_precise(done)),
        None => fmt::size_precise(done),
    };
    native::row(ui, "Downloaded:", &got);
    let rate = if active && live_speed >= 1.0 {
        match detail {
            Some(d) if d.avg_speed > 0.0 => format!(
                "{}   (average {})",
                fmt::speed(live_speed),
                fmt::speed(d.avg_speed)
            ),
            _ => fmt::speed(live_speed),
        }
    } else {
        "—".into()
    };
    native::row(ui, "Transfer rate:", &rate);
    let eta = match total {
        Some(t) if active && live_speed > 1.0 => {
            fmt::eta_words((t.saturating_sub(done) as f64 / live_speed) as u64)
        }
        _ => "—".into(),
    };
    native::row(ui, "Time left:", &eta);
    let resumable = p.map(|p| p.resumable).unwrap_or(it.resumable);
    native::row(
        ui,
        "Resume:",
        if resumable {
            "Yes, it can continue after a pause or a lost connection"
        } else {
            "No, the server doesn't allow it"
        },
    );
    let limit = it
        .speed_limit
        .map(|l| fmt::speed(l as f64))
        .unwrap_or_else(|| "None".into());
    native::row(ui, "Speed limit:", &limit);
}

/// File-type tile, name and address.
fn header(ui: &mut Ui, name: &str, url: &str) {
    let pal = theme::palette(ui.ctx());
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = theme::SP3;
        let (tile, _) = ui.allocate_exact_size(vec2(38.0, 38.0), egui::Sense::hover());
        ui.painter()
            .rect_filled(tile, native::RADIUS, pal.accent_b.gamma_multiply(0.14));
        let g = galley(
            ui.painter(),
            type_icon(name),
            theme::font(22.0),
            pal.accent_b,
            38.0,
        );
        ui.painter()
            .galley(tile.center() - g.size() / 2.0, g, pal.accent_b);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.add(
                egui::Label::new(
                    RichText::new(name)
                        .font(theme::font_bold(theme::BODY + 1.0))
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
fn speed_limit_page(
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
        if crate::widgets::controls::checkbox(ui, &mut on, "Limit this download to").changed() {
            changed = true;
        }
        if form::spin_h(
            ui,
            egui::Id::new(("pw-limit", w.id)),
            &mut w.limit_amount,
            1..=99_999,
            false,
            on,
            native::BUTTON_H,
        ) {
            changed = true;
        }
        let mut unit = w.limit_unit;
        native::combo(ui, "Unit", UNITS[unit.min(1)].0, 84.0, on, |ui| {
            for (i, (u, _)) in UNITS.iter().enumerate() {
                if menu::item(ui, Lead::Radio(unit == i), u, None, true).clicked() {
                    unit = i;
                }
            }
        });
        if unit != w.limit_unit {
            w.limit_unit = unit;
            changed = true;
        }
    });
    form::hint(
        ui,
        26.0,
        "Applies right away and stays with this download, also after a restart. \
         Other downloads keep their speed.",
    );
    ui.add_space(theme::SP2);
    let mut pick: Option<(u32, usize)> = None;
    form::line(ui, |ui| {
        ui.add_space(26.0);
        ui.label(RichText::new("Quick:").color(pal.text2));
        ui.spacing_mut().item_spacing.x = theme::SP1;
        for (a, u, label) in [
            (100, 0, "100 KB/s"),
            (500, 0, "500 KB/s"),
            (1, 1, "1 MB/s"),
            (5, 1, "5 MB/s"),
        ] {
            let sel = on && w.limit_amount == a && w.limit_unit == u;
            if native::button(ui, label, sel, true).clicked() {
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
        "—".into()
    };
    native::row(ui, "Current speed:", &now);
    changed.then(|| on.then(|| u64::from(w.limit_amount) * UNITS[w.limit_unit.min(1)].1))
}

fn when_done(ui: &mut Ui, on_done: &mut OnDone) {
    native::group(ui, "When this download finishes", |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        for (v, label) in [
            (
                OnDone::ShowWindow,
                "Show the \u{201c}Download complete\u{201d} window",
            ),
            (OnDone::OpenFile, "Open the file"),
            (OnDone::OpenFolder, "Open the folder that holds it"),
            (OnDone::Nothing, "Do nothing"),
        ] {
            if form::radio(ui, *on_done == v, label).clicked() {
                *on_done = v;
            }
        }
    });
    ui.add_space(theme::SP2);
    form::hint(
        ui,
        0.0,
        "Applies to this download only. The default is in Options \u{2192} Downloads.",
    );
}

/// Disk map tab: the grid plus a legend with byte counts.
fn disk_map(
    ui: &mut Ui,
    total: Option<u64>,
    detail: &Option<DetailView>,
    live_spans: Option<&[Span]>,
    done: u64,
    state: BarState,
) {
    let pal = theme::palette(ui.ctx());
    let Some(total) = total.filter(|t| *t > 0) else {
        muted(
            ui,
            "The server didn't say how big the file is, so there is no map to draw.",
        );
        return;
    };
    let spans: &[Span] = match (detail, live_spans) {
        (Some(d), _) => &d.progress.spans,
        (None, Some(s)) if state != BarState::Done => s,
        _ => &[],
    };
    let legend_h = 20.0;
    let area = ui.available_rect_before_wrap();
    let grid_area = egui::Rect::from_min_max(
        area.min,
        egui::pos2(area.right(), area.bottom() - legend_h - theme::SP2),
    );
    let (cols, rows) = diskmap::grid(grid_area);
    let counts = diskmap::show(ui, grid_area, total, spans, done, state);
    let blocks = (cols * rows)
        .min(usize::try_from(total).unwrap_or(usize::MAX))
        .max(1);
    let block = total / blocks as u64;
    ui.allocate_rect(grid_area, egui::Sense::hover());
    ui.add_space(theme::SP2);
    let (full, light) = diskmap::layer_colors(pal, 0.5, state);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = theme::SP1 + 2.0;
        let small = |t: String| RichText::new(t).size(theme::SMALL).color(pal.text2);
        diskmap::swatch(ui, full, None);
        ui.label(small(format!("On disk {}", fmt::size(counts.on_disk))));
        ui.add_space(theme::SP2);
        if state != BarState::Done {
            diskmap::swatch(ui, light, None);
            ui.label(small(format!("Received {}", fmt::size(counts.buffered))))
                .on_hover_text("Received, not yet written to disk");
            ui.add_space(theme::SP2);
            diskmap::swatch(ui, pal.track, None);
            ui.label(small(format!("To go {}", fmt::size(counts.remaining))));
            ui.add_space(theme::SP2);
            diskmap::swatch(ui, pal.track, Some(pal.text));
            ui.label(small("Writing".into()));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(small(format!(
                "1 block \u{2248} {}",
                fmt::size(block.max(1))
            )));
        });
    });
}

/// Per-connection table, with a bar comparing each connection's speed.
fn connection_table(ui: &mut Ui, detail: Option<&DetailView>, active: bool) {
    let pal = theme::palette(ui.ctx());
    let w = ui.available_width();
    let fixed = [36.0, 0.0, 104.0, 168.0];
    let flex = w - fixed.iter().sum::<f32>();
    let widths = fixed.map(|x| if x == 0.0 { flex } else { x });
    let max_speed = detail
        .map(|d| d.connections.iter().map(|c| c.speed).fold(1.0, f64::max))
        .unwrap_or(1.0);
    let line = |ui: &mut Ui,
                cells: [String; 4],
                color: egui::Color32,
                font: egui::FontId,
                speed: Option<f64>| {
        let (r, _) = ui.allocate_exact_size(vec2(w, 24.0), egui::Sense::hover());
        let mut x = r.left();
        for (i, t) in cells.iter().enumerate() {
            let g = galley(ui.painter(), t, font.clone(), color, widths[i] - theme::SP2);
            let gx = if i >= 2 {
                x + widths[i] - g.size().x
            } else {
                x
            };
            if i == 3
                && let Some(v) = speed
            {
                let bw = 56.0;
                let track = egui::Rect::from_min_size(
                    egui::pos2(x + theme::SP2, r.center().y - 2.0),
                    vec2(bw, 4.0),
                );
                ui.painter().rect_filled(track, 2.0, pal.track);
                let mut fill = track;
                fill.set_width((bw * (v / max_speed) as f32).max(1.0));
                ui.painter().rect_filled(fill, 2.0, pal.accent_b);
            }
            ui.painter()
                .galley(egui::pos2(gx, r.center().y - g.size().y / 2.0), g, color);
            x += widths[i];
        }
    };
    line(
        ui,
        ["#", "Server", "Downloaded", "Speed"].map(str::to_string),
        pal.text2,
        theme::font(theme::SMALL),
        None,
    );
    let y = ui.cursor().top();
    ui.painter().hline(
        egui::Rangef::new(ui.cursor().left(), ui.cursor().left() + w),
        y,
        egui::Stroke::new(1.0, native::border(pal)),
    );
    match detail {
        Some(d) if !d.connections.is_empty() => {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for c in &d.connections {
                        line(
                            ui,
                            [
                                c.id.to_string(),
                                c.peer.clone(),
                                fmt::size(c.bytes),
                                fmt::speed(c.speed),
                            ],
                            pal.text,
                            theme::font(theme::BODY),
                            Some(c.speed),
                        );
                    }
                });
        }
        _ if !active => {
            ui.add_space(theme::SP2);
            muted(ui, "No connections: the download isn't running.");
        }
        Some(_) => {
            ui.add_space(theme::SP2);
            muted(ui, "No open connections right now.");
        }
        None => {
            ui.add_space(theme::SP2);
            muted(ui, "Connection details appear in a moment.");
        }
    }
}

fn speed_page(ui: &mut Ui, hist: &[(f32, f64)], detail: Option<&DetailView>, active: bool) {
    let rect = ui.available_rect_before_wrap();
    if hist.len() < 2 {
        muted(
            ui,
            if active {
                "The graph fills in while the download runs."
            } else {
                "Speed is recorded while this window is open and the download runs."
            },
        );
        return;
    }
    graph::paint(
        ui,
        rect,
        hist,
        GRAPH_SPAN,
        detail.map(|d| d.avg_speed).filter(|_| active),
    );
    ui.allocate_rect(rect, egui::Sense::hover());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pv(received: u64, speed: f64) -> ProgressView {
        ProgressView {
            id: 1,
            phase: rdm_ipc::api::Phase::Downloading,
            name: None,
            total: Some(10_000_000),
            received,
            durable: received,
            speed,
            eta_secs: None,
            resumable: true,
            live: 1,
            attempt: 1,
            spans: vec![],
        }
    }

    #[test]
    fn live_counter_moves_between_samples_and_never_backwards() {
        let mut l = Live::new(&pv(1_000_000, 1_000_000.0));
        let t0 = l.at;
        let mut last = 0;
        for i in 1..=6 {
            let (r, _) = l.advance(t0 + Duration::from_millis(33 * i), Some(10_000_000));
            assert!(r >= last, "went backwards");
            last = r;
        }
        assert!(last > 1_000_000 && last < 1_250_000, "{last}");
        // A sample below the shown value: hold, don't jump back.
        l.sample(&pv(1_050_000, 1_000_000.0));
        let (r, _) = l.advance(t0 + Duration::from_millis(240), Some(10_000_000));
        assert!(r >= last);
    }

    #[test]
    fn speed_eases_toward_new_samples() {
        let mut l = Live::new(&pv(0, 1_000_000.0));
        l.sample(&pv(200_000, 2_000_000.0));
        let t = l.frame;
        let (_, s1) = l.advance(t + Duration::from_millis(33), None);
        assert!(s1 > 1_000_000.0 && s1 < 1_200_000.0, "{s1}");
        // One long frame counts as at most 1 s of easing.
        let (_, s2) = l.advance(t + Duration::from_millis(1500), None);
        assert!(s2 > 1_850_000.0, "{s2}");
        let (_, s3) = l.advance(t + Duration::from_millis(2500), None);
        assert!(s3 > 1_980_000.0, "{s3}");
    }

    #[test]
    fn limit_form_round_trips() {
        assert_eq!(limit_form(Some(2_000_000)), (2, 1));
        assert_eq!(limit_form(Some(250_000)), (250, 0));
        assert_eq!(limit_form(None), (500, 0));
    }
}
