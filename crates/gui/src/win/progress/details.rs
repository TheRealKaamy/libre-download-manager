//! The details under the progress bar: disk map, connections and speed.

use egui::{Align, Layout, RichText, Ui, vec2};
use ldm_ipc::api::{DetailView, Span};
use ldm_model::num;

use super::GRAPH_SPAN;
use crate::list::galley;
use crate::widgets::segbar::BarState;
use crate::widgets::{diskmap, graph};
use crate::win::frame::muted;
use crate::{fmt, theme};

/// Disk map tab: the grid plus a legend with byte counts.
pub(super) fn disk_map(
    ui: &mut Ui,
    total: Option<u64>,
    detail: Option<&DetailView>,
    live_spans: Option<&[Span]>,
    done: u64,
    state: BarState,
) {
    let pal = theme::palette(ui.ctx());
    let Some(total) = total.filter(|t| *t > 0) else {
        muted(ui, "Unknown file size, so there's no map.");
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
                .on_hover_text("Downloaded, not saved to disk yet");
            ui.add_space(theme::SP2);
            diskmap::swatch(ui, pal.track, None);
            ui.label(small(format!("To go {}", fmt::size(counts.remaining))));
            ui.add_space(theme::SP2);
            diskmap::swatch(ui, pal.track, Some(pal.text));
            ui.label(small("Writing".into()));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(small(format!("Each block is {}", fmt::size(block.max(1)))));
        });
    });
}

/// Per-connection table, with a bar comparing each connection's speed.
pub(super) fn connection_table(ui: &mut Ui, detail: Option<&DetailView>, active: bool) {
    let pal = theme::palette(ui.ctx());
    let w = ui.available_width();
    let fixed = [36.0, 0.0, 104.0, 168.0];
    let flex = w - fixed.iter().sum::<f32>();
    let widths = fixed.map(|x| if x == 0.0 { flex } else { x });
    let max_speed = detail.map_or(1.0, |d| {
        d.connections.iter().map(|c| c.speed).fold(1.0, f64::max)
    });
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
                fill.set_width((bw * num::f64_to_f32(v / max_speed)).max(1.0));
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
            muted(ui, "Not downloading right now.");
        }
        Some(_) => {
            ui.add_space(theme::SP2);
            muted(ui, "No open connections right now.");
        }
        None => {
            ui.add_space(theme::SP2);
            muted(ui, "Waiting for connection info.");
        }
    }
}

pub(super) fn speed_page(
    ui: &mut Ui,
    hist: &[(f32, f64)],
    detail: Option<&DetailView>,
    active: bool,
) {
    let rect = ui.available_rect_before_wrap();
    if hist.len() < 2 {
        muted(
            ui,
            if active {
                "The graph fills in as the download runs."
            } else {
                "Start the download to see its speed."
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
