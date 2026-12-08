//! The disk map of the download window: the file as a grid
//! of blocks in file order, each showing how much of it is received and how much is
//! safely written to disk. Blocks that a connection is writing right now get an
//! outline. One mesh for all blocks; recomputed only when the window repaints
//! (on progress events).

use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{Color32, CornerRadius, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use rdm_ipc::api::Span;
use rdm_model::num;

use super::segbar::BarState;
use crate::fmt;
use crate::theme::{self, Palette};

/// Block edge and gap (logical px) at 100 %.
pub const CELL: f32 = 10.0;
pub const GAP: f32 = 2.0;

/// What a block holds, as fractions of its bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Cell {
    pub received: f32,
    pub on_disk: f32,
    /// A connection is writing inside this block.
    pub head: bool,
}

/// Byte counts behind the legend.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub on_disk: u64,
    /// Received but not yet written to disk.
    pub buffered: u64,
    pub remaining: u64,
}

fn overlap(a0: u64, a1: u64, b0: u64, b1: u64) -> u64 {
    a1.min(b1).saturating_sub(a0.max(b0))
}

/// Byte range of block `i` of `n`.
pub fn block_range(i: usize, n: usize, total: u64) -> (u64, u64) {
    let at =
        |k: usize| u64::try_from(u128::from(total) * k as u128 / n.max(1) as u128).unwrap_or(total);
    (at(i), at(i + 1))
}

fn block_of(off: u64, n: usize, total: u64) -> usize {
    ((u128::from(off) * n as u128 / u128::from(total.max(1))) as usize).min(n.saturating_sub(1))
}

/// Add `[lo, hi)` to the per-block byte sums.
fn spread(acc: &mut [u64], lo: u64, hi: u64, total: u64) {
    if hi <= lo || acc.is_empty() {
        return;
    }
    let n = acc.len();
    for (i, slot) in acc
        .iter_mut()
        .enumerate()
        .take(block_of(hi - 1, n, total) + 1)
        .skip(block_of(lo, n, total))
    {
        let (a, b) = block_range(i, n, total);
        *slot += overlap(lo, hi, a, b);
    }
}

/// Per-block state of a file of `total` bytes split into `n` blocks. Without spans
/// (a finished download) everything up to `done` counts as on disk.
pub fn cells(total: u64, spans: &[Span], done: u64, n: usize) -> (Vec<Cell>, Counts) {
    let n = n.min(usize::try_from(total).unwrap_or(usize::MAX)).max(1);
    let mut recv = vec![0u64; n];
    let mut disk = vec![0u64; n];
    let mut heads = vec![false; n];
    if spans.is_empty() {
        spread(&mut recv, 0, done.min(total), total);
        spread(&mut disk, 0, done.min(total), total);
    }
    for s in spans {
        let end = s.end.min(total);
        let cursor = s.cursor.clamp(s.start, end);
        let durable = s.durable.clamp(s.start, cursor);
        spread(&mut recv, s.start, cursor, total);
        spread(&mut disk, s.start, durable, total);
        if s.live > 0 && cursor < end {
            heads[block_of(cursor, n, total)] = true;
        }
    }
    let mut counts = Counts::default();
    let cells = (0..n)
        .map(|i| {
            let (a, b) = block_range(i, n, total);
            let len = (b - a).max(1) as f32;
            counts.on_disk += disk[i];
            counts.buffered += recv[i] - disk[i].min(recv[i]);
            Cell {
                received: (recv[i] as f32 / len).min(1.0),
                on_disk: (disk[i] as f32 / len).min(1.0),
                head: heads[i],
            }
        })
        .collect();
    counts.remaining = total.saturating_sub(counts.on_disk + counts.buffered);
    (cells, counts)
}

/// Block layout inside a rect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    pub cols: usize,
    pub rows: usize,
    /// Block width and height (the width stretches so the last column ends flush).
    pub cw: f32,
    pub ch: f32,
}

/// Smallest and largest block height.
const MIN_CELL: f32 = 6.0;
const MAX_CELL: f32 = 14.0;

/// The layout for `rect`. Rows are a power of two (32, 16, 8 and so on, the most that keep
/// blocks at least 6 px tall), so each row is 1/rows of the file and the equal
/// parts a download starts with (16, 8, 4 connections) begin at the left edge of
/// a row instead of drifting into diagonals.
pub fn layout(rect: Rect) -> Layout {
    let h = rect.height().max(1.0);
    let mut rows = 32usize;
    while rows > 1 && (h - GAP * (rows as f32 - 1.0)) / (rows as f32) < MIN_CELL {
        rows /= 2;
    }
    let ch = ((h - GAP * (rows as f32 - 1.0)) / rows as f32).clamp(1.0, MAX_CELL);
    // Near-square blocks across the width.
    let cols = num::f32_to_usize((rect.width() + GAP) / (ch + GAP)).max(1);
    let cw = ((rect.width() - GAP * (cols as f32 - 1.0)) / cols as f32).max(1.0);
    Layout { cols, rows, cw, ch }
}

/// Columns and rows that fit `rect`.
pub fn grid(rect: Rect) -> (usize, usize) {
    let l = layout(rect);
    (l.cols, l.rows)
}

fn quad(mesh: &mut Mesh, r: Rect, c: Color32) {
    let i = num::usize_to_u32(mesh.vertices.len());
    for p in [
        r.left_top(),
        r.right_top(),
        r.right_bottom(),
        r.left_bottom(),
    ] {
        mesh.vertices.push(Vertex {
            pos: p,
            uv: WHITE_UV,
            color: c,
        });
    }
    mesh.indices
        .extend_from_slice(&[i, i + 1, i + 2, i, i + 2, i + 3]);
}

/// Colours of one block's layers: (on disk, received only).
pub fn layer_colors(p: &Palette, t: f32, state: BarState) -> (Color32, Color32) {
    let full = match state {
        BarState::Done => p.done,
        BarState::Paused | BarState::Waiting => theme::desaturate(p, theme::accent_at(p, t)),
        _ => theme::accent_at(p, t),
    };
    (full, theme::lerp(p.track, full, 0.42))
}

/// Paint the map into `rect`; returns the counts for the legend. Hovering a block
/// shows its byte range and state.
pub fn show(
    ui: &mut Ui,
    rect: Rect,
    total: u64,
    spans: &[Span],
    done: u64,
    state: BarState,
) -> Counts {
    let p = theme::palette(ui.ctx());
    let Layout { cols, rows, cw, ch } = layout(rect);
    let (cells, counts) = cells(total, spans, done, cols * rows);
    let pitch_x = cw + GAP;
    let pitch_y = ch + GAP;
    let at = |i: usize| -> Rect {
        let (c, r) = (i % cols, i / cols);
        Rect::from_min_size(
            pos2(
                rect.left() + c as f32 * pitch_x,
                rect.top() + r as f32 * pitch_y,
            ),
            vec2(cw, ch),
        )
    };
    let mut mesh = Mesh::default();
    let n = cells.len().max(1) as f32;
    for (i, cell) in cells.iter().enumerate() {
        let r = at(i);
        let (full, light) = layer_colors(p, i as f32 / n, state);
        quad(&mut mesh, r, p.track);
        // Layers fill from the bottom, like a level: received first, then on disk.
        if cell.received > 0.0 {
            let h = (r.height() * cell.received).max(1.0);
            quad(
                &mut mesh,
                Rect::from_min_max(pos2(r.left(), r.bottom() - h), r.max),
                light,
            );
        }
        if cell.on_disk > 0.0 {
            let h = (r.height() * cell.on_disk).max(1.0);
            quad(
                &mut mesh,
                Rect::from_min_max(pos2(r.left(), r.bottom() - h), r.max),
                full,
            );
        }
    }
    ui.painter().add(mesh);
    if state == BarState::Active {
        let ring = Stroke::new(1.5, p.text);
        for (i, _) in cells.iter().enumerate().filter(|(_, c)| c.head) {
            ui.painter().rect_stroke(
                at(i).expand(0.5),
                CornerRadius::same(1),
                ring,
                egui::StrokeKind::Outside,
            );
        }
    }
    let used = Rect::from_min_max(
        rect.min,
        pos2(
            rect.right(),
            rect.top() + (cells.len().div_ceil(cols)) as f32 * pitch_y,
        ),
    );
    let resp = ui.interact(used, ui.id().with("diskmap"), Sense::hover());
    if let Some(pos) = resp.hover_pos() {
        let c = num::f32_to_usize((pos.x - rect.left()) / pitch_x);
        let r = num::f32_to_usize((pos.y - rect.top()) / pitch_y);
        let i = r * cols + c.min(cols - 1);
        if let Some(cell) = cells.get(i)
            && at(i).expand(GAP / 2.0).contains(pos)
        {
            let (a, b) = block_range(i, cells.len(), total);
            let what = if cell.on_disk >= 0.999 {
                "on disk".to_string()
            } else if cell.received <= 0.0 {
                "not downloaded yet".to_string()
            } else {
                format!(
                    "{:.0}% received, {:.0}% on disk",
                    cell.received * 100.0,
                    cell.on_disk * 100.0
                )
            };
            let head = if cell.head {
                "\nA connection is writing here"
            } else {
                ""
            };
            resp.show_tooltip_text(format!(
                "{} to {}\n{what}{head}",
                fmt::size(a),
                fmt::size(b)
            ));
            ui.painter().rect_stroke(
                at(i).expand(1.0),
                CornerRadius::same(2),
                Stroke::new(1.0, p.text2),
                egui::StrokeKind::Outside,
            );
        }
    }
    counts
}

/// A legend swatch: a small block in `c` (with an outline for write heads).
pub fn swatch(ui: &mut Ui, c: Color32, outline: Option<Color32>) {
    let (r, _) = ui.allocate_exact_size(vec2(CELL, CELL), Sense::hover());
    ui.painter().rect_filled(r, CornerRadius::same(1), c);
    if let Some(o) = outline {
        ui.painter().rect_stroke(
            r.expand(0.5),
            CornerRadius::same(1),
            Stroke::new(1.5, o),
            egui::StrokeKind::Outside,
        );
    }
}

/// Centre of the block that holds `off` (tests).
#[doc(hidden)]
pub fn block_center(rect: Rect, off: u64, total: u64) -> Pos2 {
    let Layout { cols, rows, cw, ch } = layout(rect);
    let n = (cols * rows)
        .min(usize::try_from(total).unwrap_or(usize::MAX))
        .max(1);
    let i = block_of(off, n, total);
    pos2(
        rect.left() + (i % cols) as f32 * (cw + GAP) + cw / 2.0,
        rect.top() + (i / cols) as f32 * (ch + GAP) + ch / 2.0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(start: u64, end: u64, cursor: u64, durable: u64, live: u8) -> Span {
        Span {
            start,
            end,
            cursor,
            durable,
            live,
        }
    }

    #[test]
    fn counts_add_up_and_heads_land_in_their_block() {
        let spans = [span(0, 500, 500, 500, 0), span(500, 1000, 750, 600, 1)];
        let (cells, c) = cells(1000, &spans, 0, 10);
        assert_eq!(cells.len(), 10);
        assert_eq!(c.on_disk, 600);
        assert_eq!(c.buffered, 150);
        assert_eq!(c.remaining, 250);
        assert!(
            cells[..5]
                .iter()
                .all(|x| (x.on_disk - 1.0).abs() < f32::EPSILON)
        );
        assert_eq!(cells[6].on_disk, 0.0);
        assert_eq!(cells[6].received, 1.0, "600..700 received, not on disk");
        assert!(cells[7].head && !cells[6].head);
        assert_eq!(cells[7].received, 0.5);
        assert!(cells[8..].iter().all(|x| x.received == 0.0));
    }

    #[test]
    fn tiny_files_get_one_block_per_byte_and_no_spans_means_done_prefix() {
        let (cells, c) = cells(3, &[], 2, 100);
        assert_eq!(cells.len(), 3);
        assert_eq!(c.on_disk, 2);
        assert_eq!(c.remaining, 1);
    }

    #[test]
    fn rows_are_a_power_of_two_so_equal_parts_start_at_the_left() {
        for h in [120.0, 200.0, 232.0, 300.0, 500.0] {
            let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(580.0, h));
            let l = layout(rect);
            assert!(l.rows.is_power_of_two(), "{h}: {l:?}");
            assert!(l.ch >= MIN_CELL || l.rows == 1, "{h}: {l:?}");
            // 16 equal parts: every part starts in column 0.
            let n = l.cols * l.rows;
            if l.rows >= 16 {
                for k in 0..16u64 {
                    let start = 1_600_000 * k;
                    assert_eq!(block_of(start, n, 25_600_000) % l.cols, 0, "{h}: part {k}");
                }
            }
        }
        let l = layout(Rect::from_min_size(pos2(0.0, 0.0), vec2(580.0, 200.0)));
        assert_eq!(l.rows, 16);
    }

    #[test]
    fn huge_files_dont_overflow() {
        let t = 80 * (1u64 << 30);
        let (cells, c) = cells(t, &[span(0, t, t / 2, t / 4, 2)], 0, 600);
        assert_eq!(cells.len(), 600);
        assert_eq!(c.on_disk + c.buffered + c.remaining, t);
        assert!(cells[299].head || cells[300].head);
    }
}
