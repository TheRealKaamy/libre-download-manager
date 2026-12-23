//! The app icon (window, taskbar, tray, .desktop file, Windows .exe and
//! installer, browser add-on), drawn in code so every size is crisp and there is
//! one source of truth. `cargo xtask icons` writes the PNG/ICO files under
//! `packaging/icons/` from it; the SVG files there are the same design.
//!
//! The design: three download streams (rounded bars, with dots for the gaps
//! between parts) flowing into one arrowhead, shaded with the accent gradient
//! (teal to blue) on a dark rounded tile. Below 32 px the dots would blur, so
//! the small form has three wider bars and no dots. The tray shows the symbol
//! alone: in the accent colors while downloading, grey when idle.
//!
//! Everything is laid out in a 120 by 120 design square, the SVG's viewBox.

use ldm_model::num;

/// Which icon to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    /// The app icon: the symbol on its tile.
    App,
    /// The tray icon: the symbol alone, colored while downloading.
    Tray { active: bool },
}

/// The colors of an icon (sRGB).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colors {
    pub tile: [u8; 3],
    /// A thin line around the tile, so it shows on a dark taskbar.
    pub edge: [u8; 3],
    /// Gradient start (top left) and end (bottom right).
    pub from: [u8; 3],
    pub to: [u8; 3],
    /// The tray symbol while nothing downloads.
    pub idle: [u8; 3],
}

/// The dark theme's colors: its window background and its accent gradient.
pub const COLORS: Colors = Colors {
    tile: [0x15, 0x17, 0x1C],
    edge: [0x30, 0x34, 0x3E],
    from: [0x1F, 0xA3, 0x9E],
    to: [0x5B, 0x7C, 0xF0],
    idle: [0x80, 0x85, 0x8F],
};

/// A rounded bar: left edge, top, bottom, width, opacity.
struct Bar(f32, f32, f32, f32, f32);

/// The full form: the bars of the three streams and the dots between parts.
const BARS: [Bar; 6] = [
    Bar(40.0, 22.0, 32.0, 10.0, 0.45),
    Bar(40.0, 38.0, 66.0, 10.0, 0.85),
    Bar(55.0, 12.0, 22.0, 10.0, 0.45),
    Bar(55.0, 28.0, 66.0, 10.0, 1.0),
    Bar(70.0, 28.0, 38.0, 10.0, 0.45),
    Bar(70.0, 44.0, 66.0, 10.0, 0.9),
];
const HEAD: Head = Head([(30.0, 62.0), (90.0, 62.0), (60.0, 100.0)], 3.0);

/// The small form (under 32 px): wider bars, whole pixels apart, no dots.
const SMALL_BARS: [Bar; 3] = [
    Bar(31.0, 34.0, 66.0, 14.0, 0.85),
    Bar(53.0, 18.0, 66.0, 14.0, 1.0),
    Bar(75.0, 42.0, 66.0, 14.0, 0.9),
];
const SMALL_HEAD: Head = Head([(25.0, 60.0), (95.0, 60.0), (60.0, 103.0)], 4.0);

/// Sizes under this use the small form.
const SMALL_BELOW: u32 = 32;

/// The arrowhead: a triangle with rounded corners (radius).
struct Head([(f32, f32); 3], f32);

/// The tile: the whole square, corner radius 28, and the width of its edge.
const TILE_RADIUS: f32 = 28.0;
const EDGE: f32 = 2.0;
/// The gradient runs from here to there (the SVG's gradient line).
const GRADIENT: ((f32, f32), (f32, f32)) = ((30.0, 12.0), (90.0, 100.0));

/// `icon` at `size` by `size` pixels, RGBA (windows, PNG files).
pub fn rgba(size: u32, icon: Icon) -> Vec<u8> {
    rgba_with(size, icon, &COLORS)
}

/// [`rgba`] in other colors.
pub fn rgba_with(size: u32, icon: Icon, colors: &Colors) -> Vec<u8> {
    let s = f32::from(u16::try_from(size).unwrap_or(u16::MAX));
    let small = size < SMALL_BELOW;
    // The part of the design square the picture shows: the tile fills it; the
    // tray symbol fills its own (taller than wide) box.
    let (ox, oy, span) = match icon {
        Icon::App => (0.0, 0.0, 120.0),
        Icon::Tray { .. } => (14.0, 11.0, 92.0),
    };
    let unit = span / s;
    let mut out = Vec::with_capacity(4 * num::u64_to_usize(u64::from(size) * u64::from(size)));
    for y in 0..size {
        for x in 0..size {
            let px = ox + (pixel(x) + 0.5) * unit;
            let py = oy + (pixel(y) + 0.5) * unit;
            let glyph = symbol(px, py, unit, small);
            let grad = gradient(px, py, colors);
            let (rgb, alpha) = match icon {
                Icon::App => {
                    let d = rounded_box(px, py, (60.0, 60.0), (60.0, 60.0), TILE_RADIUS);
                    let (tile, inner) = (coverage(d, unit), coverage(d + EDGE, unit));
                    let ground = mix(colors.edge, colors.tile, inner);
                    (mix(ground, grad, glyph), tile)
                }
                Icon::Tray { active } => (if active { grad } else { colors.idle }, glyph),
            };
            out.extend_from_slice(&[
                rgb[0],
                rgb[1],
                rgb[2],
                num::f32_to_u8((alpha * 255.0).round()),
            ]);
        }
    }
    out
}

/// [`rgba`] as ARGB32, big-endian (the `StatusNotifierItem` pixmap format).
pub fn argb(size: u32, icon: Icon) -> Vec<u8> {
    let mut v = rgba(size, icon);
    for px in v.as_chunks_mut::<4>().0 {
        // swaybar shows the color of a transparent pixel too.
        if px[3] == 0 {
            *px = [0; 4];
        }
        px.rotate_right(1);
    }
    v
}

fn pixel(i: u32) -> f32 {
    f32::from(u16::try_from(i).unwrap_or(u16::MAX))
}

/// How much of the symbol covers the point (0 to 1): the shapes stacked, each
/// with its opacity, all in the same gradient.
fn symbol(x: f32, y: f32, unit: f32, small: bool) -> f32 {
    let (bars, head): (&[Bar], &Head) = if small {
        (&SMALL_BARS, &SMALL_HEAD)
    } else {
        (&BARS, &HEAD)
    };
    let mut clear = 1.0;
    for Bar(left, top, bottom, w, opacity) in bars {
        let r = w / 2.0;
        let center = (left + r, (top + bottom) / 2.0);
        let d = rounded_box(x, y, center, (r, (bottom - top) / 2.0), r);
        clear *= 1.0 - coverage(d, unit) * opacity;
    }
    let Head([a, b, c], round) = head;
    clear *= 1.0 - coverage(triangle(x, y, *a, *b, *c) - round, unit);
    1.0 - clear
}

/// Pixel coverage from a signed distance (negative inside), one pixel of
/// smoothing at the edge.
fn coverage(d: f32, unit: f32) -> f32 {
    (0.5 - d / unit).clamp(0.0, 1.0)
}

/// Signed distance to a box: center, half size and corner radius.
fn rounded_box(x: f32, y: f32, (cx, cy): (f32, f32), (hw, hh): (f32, f32), r: f32) -> f32 {
    let qx = (x - cx).abs() - (hw - r);
    let qy = (y - cy).abs() - (hh - r);
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    outside + qx.max(qy).min(0.0) - r
}

/// Signed distance to the triangle abc.
fn triangle(x: f32, y: f32, a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
    let edges = [(a, b), (b, c), (c, a)];
    let mut dist = f32::MAX;
    let mut inside = true;
    // The winding decides which side of each edge is inside.
    let wind = ((b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)).signum();
    for (p, q) in edges {
        let (ex, ey) = (q.0 - p.0, q.1 - p.1);
        let (vx, vy) = (x - p.0, y - p.1);
        let t = ((vx * ex + vy * ey) / (ex * ex + ey * ey)).clamp(0.0, 1.0);
        dist = dist.min((vx - ex * t).hypot(vy - ey * t));
        if (ex * vy - ey * vx) * wind < 0.0 {
            inside = false;
        }
    }
    if inside { -dist } else { dist }
}

/// The accent gradient at a point.
fn gradient(x: f32, y: f32, colors: &Colors) -> [u8; 3] {
    let ((x0, y0), (x1, y1)) = GRADIENT;
    let (dx, dy) = (x1 - x0, y1 - y0);
    let t = (((x - x0) * dx + (y - y0) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    mix(colors.from, colors.to, t)
}

fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let m =
        |a: u8, b: u8| num::f32_to_u8((f32::from(a) + (f32::from(b) - f32::from(a)) * t).round());
    [m(a[0], b[0]), m(a[1], b[1]), m(a[2], b[2])]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(px: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
        let i = num::u64_to_usize(4 * (u64::from(y) * u64::from(size) + u64::from(x)));
        [px[i], px[i + 1], px[i + 2], px[i + 3]]
    }

    #[test]
    fn the_app_icon_is_a_tile_with_round_corners() {
        let px = rgba(64, Icon::App);
        assert_eq!(px.len(), 64 * 64 * 4);
        assert_eq!(at(&px, 64, 0, 0)[3], 0, "corner is transparent");
        assert_eq!(
            at(&px, 64, 4, 32),
            [0x15, 0x17, 0x1C, 255],
            "tile at the left edge"
        );
        // The middle stream, near its top: teal-ish, opaque.
        let p = at(&px, 64, 32, 18);
        assert_eq!(p[3], 255);
        assert!(p[1] > p[0] + 40, "green over red: the teal end {p:?}");
        // The arrowhead tip, bottom: the blue end.
        let p = at(&px, 64, 32, 51);
        assert!(p[2] > p[1] && p[2] > p[0], "blue {p:?}");
    }

    #[test]
    fn the_tray_icon_is_the_symbol_alone_grey_when_idle() {
        let on = rgba(22, Icon::Tray { active: true });
        let off = rgba(22, Icon::Tray { active: false });
        assert_eq!(at(&on, 22, 0, 0)[3], 0);
        let (a, b) = (at(&on, 22, 11, 16), at(&off, 22, 11, 16));
        assert_eq!(a[3], 255, "the arrowhead is solid");
        assert_eq!(b, [0x80, 0x85, 0x8F, 255]);
        assert_ne!(a, b);
    }

    #[test]
    fn transparent_tray_pixels_have_no_color() {
        let px = argb(22, Icon::Tray { active: true });
        let clear: Vec<_> = px.as_chunks::<4>().0.iter().filter(|p| p[0] == 0).collect();
        assert!(clear.len() > 100, "most of the icon is empty");
        assert!(clear.iter().all(|p| **p == [0; 4]));
    }

    #[test]
    fn small_sizes_use_the_small_form() {
        // The dot above the middle stream (y 12 to 22) is there at 64 px; at 16 px
        // the middle bar starts lower and that spot is plain tile.
        let big = rgba(120, Icon::App);
        let small = rgba(16, Icon::App);
        assert!(at(&big, 120, 60, 16)[1] > 0x40, "dot at 120 px");
        assert_eq!(at(&small, 16, 8, 1), [0x15, 0x17, 0x1C, 255]);
    }

    #[test]
    fn argb_moves_alpha_first() {
        let (a, r) = (argb(16, Icon::App), rgba(16, Icon::App));
        // In the middle, where the icon is solid.
        let i = 4 * (8 * 16 + 8);
        assert_eq!(a[i], 255);
        assert_eq!(a[i..i + 4], [r[i + 3], r[i], r[i + 1], r[i + 2]]);
    }

    #[test]
    fn triangle_distance_is_negative_inside() {
        let (a, b, c) = ((0.0, 0.0), (10.0, 0.0), (5.0, 10.0));
        assert!(triangle(5.0, 3.0, a, b, c) < 0.0);
        assert!((triangle(5.0, -2.0, a, b, c) - 2.0).abs() < 1e-4);
    }
}
