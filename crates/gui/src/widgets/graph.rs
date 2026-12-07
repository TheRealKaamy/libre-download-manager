//! Speed-over-time graph of the download window: an area under the line in the
//! accent colour, three quiet grid lines with labels, and the average as a dashed
//! line. Static: it changes only when a new sample arrives.

use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{Align2, Color32, Pos2, Rect, Shape, Stroke, Ui, pos2};
use rdm_model::num;

use crate::fmt;
use crate::theme;

/// `samples` = (seconds before now, bytes/s), oldest first; `span` = seconds shown.
pub fn paint(ui: &Ui, rect: Rect, samples: &[(f32, f64)], span: f32, avg: Option<f64>) {
    let p = theme::palette(ui.ctx());
    let painter = ui.painter_at(rect);
    let label_w = 72.0;
    let plot = Rect::from_min_max(
        pos2(rect.left(), rect.top() + 10.0),
        pos2(rect.right() - label_w, rect.bottom() - 22.0),
    );
    let peak = samples
        .iter()
        .map(|s| s.1)
        .chain(avg)
        .fold(0.0f64, f64::max);
    let top = nice_ceiling(peak.max(1024.0));
    let y_of = |v: f64| plot.bottom() - num::f64_to_f32((v / top).clamp(0.0, 1.0)) * plot.height();
    let x_of = |ago: f32| plot.right() - (ago / span).clamp(0.0, 1.0) * plot.width();
    // Grid: 0, ½, top.
    for f in [0.0, 0.5, 1.0] {
        let y = y_of(top * f);
        painter.hline(plot.x_range(), y, Stroke::new(1.0, p.hairline));
        painter.text(
            pos2(rect.right(), y),
            Align2::RIGHT_CENTER,
            if f == 0.0 {
                "0".to_string()
            } else {
                fmt::speed(top * f)
            },
            theme::font(theme::SMALL),
            p.text2,
        );
    }
    painter.text(
        pos2(plot.left(), rect.bottom()),
        Align2::LEFT_BOTTOM,
        format!("{} s ago", num::f32_to_usize(span)),
        theme::font(theme::SMALL),
        p.text2,
    );
    painter.text(
        pos2(plot.right(), rect.bottom()),
        Align2::RIGHT_BOTTOM,
        "now",
        theme::font(theme::SMALL),
        p.text2,
    );
    let pts: Vec<Pos2> = samples
        .iter()
        .filter(|s| s.0 <= span && s.1.is_finite())
        .map(|s| pos2(x_of(s.0), y_of(s.1)))
        .collect();
    if pts.len() >= 2 {
        let mut mesh = Mesh::default();
        let fill = |x: f32| {
            theme::accent_at(p, (x - plot.left()) / plot.width().max(1.0)).gamma_multiply(0.28)
        };
        for w in pts.windows(2) {
            let (a, b) = (w[0], w[1]);
            let i = num::usize_to_u32(mesh.vertices.len());
            for (pos, c) in [
                (a, fill(a.x)),
                (b, fill(b.x)),
                (pos2(b.x, plot.bottom()), Color32::TRANSPARENT),
                (pos2(a.x, plot.bottom()), Color32::TRANSPARENT),
            ] {
                mesh.vertices.push(Vertex {
                    pos,
                    uv: WHITE_UV,
                    color: c,
                });
            }
            mesh.indices
                .extend_from_slice(&[i, i + 1, i + 2, i, i + 2, i + 3]);
        }
        painter.add(mesh);
        painter.add(Shape::line(pts, Stroke::new(1.75, p.accent_b)));
    }
    if let Some(a) = avg.filter(|a| *a > 0.0) {
        let y = y_of(a);
        painter.extend(Shape::dashed_line(
            &[pos2(plot.left(), y), pos2(plot.right(), y)],
            Stroke::new(1.0, p.text2),
            6.0,
            4.0,
        ));
    }
}

/// A round number (1, 1.5, 2, 2.5, 3, 4, 5, 6 or 8, times a power of ten) at or
/// above `v`.
fn nice_ceiling(v: f64) -> f64 {
    let mag = 10f64.powf(v.log10().floor());
    for m in [1.0, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0] {
        if m * mag >= v {
            return m * mag;
        }
    }
    10.0 * mag
}

#[cfg(test)]
mod tests {
    #[test]
    fn nice_ceilings() {
        assert_eq!(super::nice_ceiling(1_750_000.0), 2_000_000.0);
        assert_eq!(super::nice_ceiling(2_000_000.0), 2_000_000.0);
        assert_eq!(super::nice_ceiling(2_070_000.0), 2_500_000.0);
        assert_eq!(super::nice_ceiling(3_100.0), 4_000.0);
        assert_eq!(super::nice_ceiling(9_100.0), 10_000.0);
    }
}
