//! The segmented progress bar: received bytes per segment in
//! the accent gradient, a darker band where bytes are durable, a tick at each
//! connection's write head. One mesh per bar.

use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{Color32, CornerRadius, Painter, Pos2, Rect, Stroke, pos2};
use rdm_ipc::api::Span;
use rdm_model::num;

use crate::theme::{self, Palette};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarState {
    Active,
    Waiting,
    Paused,
    Failed,
    Done,
}

#[derive(Debug, Clone, Copy)]
pub struct Bar<'a> {
    pub total: Option<u64>,
    /// Used when there are no spans (items that aren't running).
    pub done: u64,
    pub spans: &'a [Span],
    pub state: BarState,
    /// Draw write-head ticks (the detail view); the list keeps it calm.
    pub ticks: bool,
}

fn quad(mesh: &mut Mesh, r: Rect, left: Color32, right: Color32) {
    let i = num::usize_to_u32(mesh.vertices.len());
    let v = |pos: Pos2, color| Vertex {
        pos,
        uv: WHITE_UV,
        color,
    };
    mesh.vertices.push(v(r.left_top(), left));
    mesh.vertices.push(v(r.right_top(), right));
    mesh.vertices.push(v(r.right_bottom(), right));
    mesh.vertices.push(v(r.left_bottom(), left));
    mesh.indices
        .extend_from_slice(&[i, i + 1, i + 2, i, i + 2, i + 3]);
}

fn darken(c: Color32, f: f32) -> Color32 {
    let m = |x: u8| num::f32_to_u8(f32::from(x) * f);
    Color32::from_rgb(m(c.r()), m(c.g()), m(c.b()))
}

/// Paint the bar into `rect`.
pub fn paint(painter: &Painter, rect: Rect, bar: &Bar<'_>, p: &Palette) {
    let radius = CornerRadius::same(theme::RADIUS_BAR);
    painter.rect_filled(rect, radius, p.track);
    let w = rect.width().max(1.0);
    let x_of = |off: u64, total: u64| {
        rect.left() + num::f64_to_f32(off as f64 / total as f64 * f64::from(w))
    };
    let color_at = |x: f32| {
        let c = theme::accent_at(p, (x - rect.left()) / w);
        match bar.state {
            BarState::Paused | BarState::Waiting => theme::desaturate(p, c),
            BarState::Done => p.done,
            _ => c,
        }
    };

    if bar.state == BarState::Done {
        painter.rect_filled(rect, radius, p.done);
        return;
    }
    let Some(total) = bar.total.filter(|t| *t > 0) else {
        // Unknown size: a soft wash once bytes flow (no fake percentage).
        if bar.state == BarState::Active && bar.done > 0 {
            painter.rect_filled(rect, radius, theme::lerp(p.track, p.accent_a, 0.35));
        }
        return;
    };

    // At most one span per ~10 px: narrow bars read as progress, not a barcode.
    let merged;
    let max_spans = num::f32_to_usize(rect.width() / 10.0).max(1);
    let bar_spans: &[Span] = if bar.spans.len() > max_spans {
        merged = coalesce(bar.spans, max_spans);
        &merged
    } else {
        bar.spans
    };
    let own;
    let spans: &[Span] = if bar_spans.is_empty() {
        own = [Span {
            start: 0,
            end: total,
            cursor: bar.done.min(total),
            durable: bar.done.min(total),
            live: 0,
        }];
        &own
    } else {
        bar_spans
    };

    // Inset by the corner radius' worth on the ends so square quads don't poke out.
    let clip = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    let mut mesh = Mesh::default();
    let band = (rect.height() * 0.25).clamp(1.0, 3.0);
    let mut stall_x: Option<f32> = None;
    for s in spans {
        if s.cursor <= s.start {
            continue;
        }
        let (x0, x1) = (
            x_of(s.start, total).round(),
            x_of(s.cursor.min(total), total).round(),
        );
        if x1 - x0 < 1.0 {
            continue;
        }
        let r = Rect::from_min_max(pos2(x0, rect.top()), pos2(x1, rect.bottom()));
        quad(&mut mesh, r, color_at(x0), color_at(x1));
        stall_x = Some(stall_x.map_or(x1, |m: f32| m.max(x1)));
        // Durable band ("safe on disk") along the bottom edge.
        let xd = x_of(s.durable.min(s.cursor).min(total), total).round();
        if xd - x0 >= 0.5 && bar.state != BarState::Done {
            let rb = Rect::from_min_max(pos2(x0, rect.bottom() - band), pos2(xd, rect.bottom()));
            quad(
                &mut mesh,
                rb,
                darken(color_at(x0), 0.72),
                darken(color_at(xd), 0.72),
            );
        }
    }
    clip.add(mesh);

    if bar.ticks && bar.state == BarState::Active {
        let tick = Stroke::new(1.0, p.text.gamma_multiply(0.7));
        for s in spans.iter().filter(|s| s.live > 0 && s.cursor < s.end) {
            let x = x_of(s.cursor, total).round() + 0.5;
            clip.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], tick);
        }
    }
    if bar.state == BarState::Failed {
        let x = stall_x.unwrap_or(rect.left());
        let r = Rect::from_min_max(
            pos2(x, rect.top()),
            pos2((x + 6.0).min(rect.right()), rect.bottom()),
        );
        clip.rect_filled(r, 0.0, p.error);
    }
}

/// Merge neighbouring spans down to `max`, keeping received/durable byte counts
/// (packed to the left of each merged span).
pub fn coalesce(spans: &[Span], max: usize) -> Vec<Span> {
    let mut v = spans.to_vec();
    v.sort_by_key(|s| s.start);
    if v.len() <= max || max == 0 {
        return v;
    }
    let per = v.len().div_ceil(max);
    v.chunks(per)
        .filter_map(|g| {
            let (first, last) = (g.first()?, g.last()?);
            let recv: u64 = g.iter().map(|s| s.cursor.saturating_sub(s.start)).sum();
            let dur: u64 = g.iter().map(|s| s.durable.saturating_sub(s.start)).sum();
            Some(Span {
                start: first.start,
                end: last.end,
                cursor: (first.start + recv).min(last.end),
                durable: (first.start + dur).min(last.end),
                live: g.iter().map(|s| s.live).fold(0u8, u8::saturating_add),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paints_without_panicking_on_edge_inputs() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter().clone();
            let r = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(200.0, 8.0));
            let spans = [
                Span {
                    start: 0,
                    end: 50,
                    cursor: 50,
                    durable: 40,
                    live: 0,
                },
                Span {
                    start: 50,
                    end: 100,
                    cursor: 60,
                    durable: 50,
                    live: 2,
                },
                Span {
                    start: 100,
                    end: 100,
                    cursor: 100,
                    durable: 100,
                    live: 0,
                },
            ];
            for state in [
                BarState::Active,
                BarState::Paused,
                BarState::Failed,
                BarState::Done,
                BarState::Waiting,
            ] {
                for total in [None, Some(0), Some(100), Some(u64::MAX)] {
                    paint(
                        &painter,
                        r,
                        &Bar {
                            total,
                            done: 30,
                            spans: &spans,
                            state,
                            ticks: true,
                        },
                        &theme::DARK,
                    );
                    paint(
                        &painter,
                        r,
                        &Bar {
                            total,
                            done: 30,
                            spans: &[],
                            state,
                            ticks: false,
                        },
                        &theme::LIGHT,
                    );
                }
            }
        });
        out.textures_delta.clear();
    }
}
