//! The download window: one per download.
//!
//! Laid out like the classic download-progress window: tabs on top ("Download",
//! "When done"), the facts in two columns, the segment bar, then the buttons with
//! the details below them, so showing details never moves the buttons. Details
//! are tabs too: a **disk map** (the default: the file as a grid of blocks, showing
//! received vs. written-to-disk bytes and where connections write), the
//! connection table, and a speed graph.

use std::time::{Duration, Instant};

use egui::{Align, Key, Layout, RichText, Ui, vec2};
use rdm_ipc::api::{DetailView, ItemId, Request, Span};

use crate::app::{Action, Pending, RdmApp};
use crate::dialogs::{MARGIN, Spec, close_requested, disclosure, heading, muted};
use crate::fmt;
use crate::list::{bar_state, galley, status_text};
use crate::store::{Shown, shown};
use crate::theme;
use crate::widgets::controls::{self, Kind};
use crate::widgets::diskmap;
use crate::widgets::form;
use crate::widgets::graph;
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
    /// 0 = Download, 1 = When done.
    pub tab: usize,
    /// 0 = Disk map, 1 = Connections, 2 = Speed.
    pub detail_tab: usize,
    pub on_done: OnDone,
}

pub mod size {
    pub const PROGRESS: (f32, f32) = (600.0, 400.0);
    pub const PROGRESS_DETAILS: (f32, f32) = (600.0, 660.0);
}

/// Seconds of speed history the graph shows.
pub const GRAPH_SPAN: f32 = 120.0;

impl RdmApp {
    /// Open (or bring forward) the download window of `id`.
    pub(crate) fn show_progress(&mut self, id: ItemId) {
        if self.progress_wins.iter().any(|w| w.id == id) {
            self.focus_dialog(("progress", id));
        } else {
            self.progress_wins.push(ProgressWin {
                id,
                details: false,
                tab: 0,
                detail_tab: 0,
                on_done: if self.flow.complete {
                    OnDone::ShowWindow
                } else {
                    OnDone::Nothing
                },
            });
        }
    }

    /// A download finished: close its window and do what it was told to.
    pub(crate) fn progress_finished(&mut self, id: ItemId, by_queue: bool) {
        let win = self.progress_wins.iter().find(|w| w.id == id).cloned();
        self.progress_wins.retain(|w| w.id != id);
        self.dl_hist.remove(&id);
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

    /// Record speed samples for downloads with an open window (graph tab).
    pub(crate) fn sample_download_speeds(&mut self, ps: &[rdm_ipc::api::ProgressView]) {
        let now = Instant::now();
        for p in ps {
            if !self.progress_wins.iter().any(|w| w.id == p.id) {
                continue;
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
        self.dl_hist
            .retain(|id, _| self.progress_wins.iter().any(|w| w.id == *id));
        let want = self
            .progress_wins
            .iter()
            .rev()
            .find(|w| w.details)
            .map(|w| w.id);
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
        // Numbers from the detail when it is newer (it carries all spans).
        let p = match (&p, &detail) {
            (Some(_), Some(d)) => Some(d.progress.clone()),
            _ => p,
        };
        let finished = s == Shown::Completed;
        let total = p.as_ref().and_then(|p| p.total).or(it.total);
        let done = if finished {
            total.unwrap_or(it.done)
        } else {
            p.as_ref().map(|p| p.received).unwrap_or(it.done)
        };
        let pct = fmt::percent(done, total);
        let title = match pct {
            Some(v) if s.is_active() => format!("{v:.0}% {}", it.name),
            _ => it.name.clone(),
        };
        let sz = if w.details {
            size::PROGRESS_DETAILS
        } else {
            size::PROGRESS
        };
        let mut spec = Spec::new(("progress", w.id), title, sz);
        spec.resizable = w.details;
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
        self.window(ctx, inline, spec, |app, ui| {
            let pal = theme::palette(ui.ctx());
            let mut close = close_requested(ui);
            let mut next = w.clone();
            ui.spacing_mut().item_spacing.y = theme::SP1 + 2.0;
            form::tabs(ui, "pw-tabs", &mut next.tab, &["Download", "When done"]);
            ui.add_space(theme::SP3);
            // Both pages take the height of the Download page, so switching tabs
            // doesn't resize the window.
            let page_h_id = egui::Id::new(("pw-page-h", w.id));
            let top = ui.cursor().top();
            let active = s.is_active();
            if next.tab == 0 {
                heading(ui, &it.name);
                ui.add(
                    egui::Label::new(RichText::new(&it.url).size(theme::SMALL).color(pal.text2))
                        .truncate(),
                );
                ui.add_space(theme::SP2);
                let rate = match &p {
                    Some(p) if active => fmt::speed(p.speed),
                    _ => "—".into(),
                };
                let avg = match &detail {
                    Some(d) if active && d.avg_speed > 0.0 => fmt::speed(d.avg_speed),
                    _ => "—".into(),
                };
                let eta = p
                    .as_ref()
                    .filter(|_| active)
                    .and_then(|p| p.eta_secs)
                    .map(fmt::eta)
                    .unwrap_or_else(|| "—".into());
                let got = match pct {
                    Some(v) => format!("{}  ({v:.1}%)", fmt::size(done)),
                    None => fmt::size(done),
                };
                let on_disk = if finished {
                    done
                } else {
                    p.as_ref().map(|p| p.durable).unwrap_or(it.done)
                };
                let resumable = p.as_ref().map(|p| p.resumable).unwrap_or(it.resumable);
                let status = status_text(&it, p.as_ref(), pal).line_long();
                let size = total.map(fmt::size).unwrap_or_else(|| "Unknown".into());
                // Left column wider: the status line is the longest value.
                let full = ui.available_width();
                let lw = (full * 0.58).round();
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    ui.vertical(|ui| {
                        ui.set_width(lw);
                        controls::fact_w(ui, "Status", &status, 96.0);
                        controls::fact_w(ui, "File size", &size, 96.0);
                        controls::fact_w(ui, "Downloaded", &got, 96.0);
                        controls::fact_w(
                            ui,
                            "Can resume",
                            if resumable { "Yes" } else { "No" },
                            96.0,
                        );
                    });
                    ui.add_space(theme::SP4);
                    ui.vertical(|ui| {
                        ui.set_width(full - lw - theme::SP4);
                        controls::fact_w(ui, "Time left", &eta, 76.0);
                        controls::fact_w(ui, "Speed", &rate, 76.0);
                        controls::fact_w(ui, "Average", &avg, 76.0);
                        controls::fact_w(ui, "On disk", &fmt::size(on_disk), 76.0);
                    });
                });
                ui.add_space(theme::SP3);
                let (bar, resp) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 16.0), egui::Sense::hover());
                let spans: Vec<Span> = match (&detail, &p) {
                    (Some(d), _) => d.progress.spans.clone(),
                    (None, Some(p)) => p.spans.clone(),
                    _ => Vec::new(),
                };
                segbar::paint(
                    ui.painter(),
                    bar,
                    &Bar {
                        total: if finished { total.or(Some(1)) } else { total },
                        done,
                        spans: &spans,
                        state: bar_state(s),
                        ticks: true,
                    },
                    pal,
                );
                if let Some(v) = pct {
                    resp.on_hover_text(format!("{v:.1}% received"));
                }
                let h = ui.cursor().top() - top;
                ui.ctx().data_mut(|d| d.insert_temp(page_h_id, h));
            } else {
                when_done(ui, &mut next.on_done);
                let want: f32 = ui.ctx().data(|d| d.get_temp(page_h_id)).unwrap_or(0.0);
                let used = ui.cursor().top() - top;
                if want > used {
                    ui.add_space(want - used - ui.spacing().item_spacing.y);
                }
            }
            // Buttons under the bar (details open below them).
            ui.add_space(theme::SP4);
            let (row, _) = ui.allocate_exact_size(
                vec2(ui.available_width(), theme::CONTROL_H),
                egui::Sense::hover(),
            );
            let mut buttons = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(row)
                    .layout(Layout::right_to_left(Align::Center)),
            );
            buttons.spacing_mut().item_spacing.x = theme::SP2;
            {
                let ui = &mut buttons;
                if active {
                    if controls::button(ui, "Pause", Kind::Secondary, true).clicked() {
                        app.request(
                            Request::Pause { ids: vec![w.id] },
                            Pending::Other("Couldn't pause"),
                        );
                    }
                } else if !finished && controls::button(ui, "Resume", Kind::Primary, true).clicked()
                {
                    app.request(
                        Request::Start { ids: vec![w.id] },
                        Pending::Other("Couldn't resume"),
                    );
                }
                if controls::button(ui, "Cancel", Kind::Secondary, true)
                    .on_hover_text("Stop the download and close this window")
                    .clicked()
                {
                    if active || s == Shown::Queued {
                        app.request(
                            Request::Pause { ids: vec![w.id] },
                            Pending::Other("Couldn't stop"),
                        );
                    }
                    close = true;
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    if disclosure(ui, w.details, "Hide details", "Show details") {
                        next.details = !next.details;
                    }
                });
            }
            if w.details {
                ui.add_space(theme::SP3);
                form::tabs(
                    ui,
                    "pw-detail-tabs",
                    &mut next.detail_tab,
                    &["Disk map", "Connections", "Speed"],
                );
                ui.add_space(theme::SP3);
                let h = (ui.available_height() - MARGIN).max(150.0);
                let (area, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), h), egui::Sense::hover());
                let mut page = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(area)
                        .layout(Layout::top_down(Align::Min)),
                );
                match next.detail_tab {
                    0 => disk_map(
                        &mut page,
                        total,
                        &detail,
                        p.as_ref().map(|p| p.spans.as_slice()),
                        if finished { done } else { it.done },
                        bar_state(s),
                    ),
                    1 => connection_table(&mut page, detail.as_ref(), active),
                    _ => speed_page(&mut page, &hist, detail.as_ref(), active),
                }
            }
            if !active && !finished && pressed_space(ui) {
                app.request(
                    Request::Start { ids: vec![w.id] },
                    Pending::Other("Couldn't resume"),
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
    }
}

fn pressed_space(ui: &Ui) -> bool {
    !ui.ctx().egui_wants_keyboard_input() && ui.input(|i| i.key_pressed(Key::Space))
}

fn when_done(ui: &mut Ui, on_done: &mut OnDone) {
    form::group(ui, "When this download finishes");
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
    ui.add_space(theme::SP1);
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
    let legend_h = 22.0;
    let area = ui.available_rect_before_wrap();
    let grid = egui::Rect::from_min_max(
        area.min,
        egui::pos2(area.right(), area.bottom() - legend_h - theme::SP3),
    );
    let counts = diskmap::show(ui, grid, total, spans, done, state);
    let (cols, rows) = diskmap::grid(grid);
    let blocks = (cols * rows)
        .min(usize::try_from(total).unwrap_or(usize::MAX))
        .max(1);
    let block = total / blocks as u64;
    ui.allocate_rect(grid, egui::Sense::hover());
    ui.add_space(theme::SP3);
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
        let (r, _) = ui.allocate_exact_size(vec2(w, 26.0), egui::Sense::hover());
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
        egui::Stroke::new(1.0, pal.hairline),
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
