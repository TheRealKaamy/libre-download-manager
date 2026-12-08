//! The app icon (tray, window, .desktop file, Windows .exe), drawn in code so every
//! size is crisp and there is one source of truth. `cargo xtask icons` writes the
//! PNG/ICO files under `packaging/icons/` from it.

use rdm_model::num;

/// The app icon, drawn here (no image files): a disc with a down arrow over a
/// base line, accent-colored while downloading, grey when idle. ARGB32, big-endian
/// (the `StatusNotifierItem` pixmap format), `size` by `size` pixels.
pub fn argb(size: u32, active: bool) -> Vec<u8> {
    // 4x4 supersampling for smooth edges.
    const N: u32 = 4;
    let (r, g, b) = if active {
        (0x3a, 0x6e, 0xf0)
    } else {
        (0x6b, 0x72, 0x80)
    };
    let s = size as f32;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (mut disc, mut glyph) = (0u32, 0u32);
            for sy in 0..N {
                for sx in 0..N {
                    let px = (x as f32 + (sx as f32 + 0.5) / N as f32) / s;
                    let py = (y as f32 + (sy as f32 + 0.5) / N as f32) / s;
                    let (dx, dy) = (px - 0.5, py - 0.5);
                    if dx * dx + dy * dy <= 0.47 * 0.47 {
                        disc += 1;
                        if in_arrow(px, py) {
                            glyph += 1;
                        }
                    }
                }
            }
            let total = (N * N) as f32;
            let a = disc as f32 / total;
            let w = glyph as f32 / total;
            // White glyph over the colored disc.
            let mix = |c: u8| {
                if a == 0.0 {
                    0
                } else {
                    let wa = w / a;
                    num::f32_to_u8((f32::from(c) * (1.0 - wa) + 255.0 * wa).round())
                }
            };
            out.extend_from_slice(&[num::f32_to_u8((a * 255.0).round()), mix(r), mix(g), mix(b)]);
        }
    }
    out
}

/// The arrow and base line, in unit coordinates.
fn in_arrow(x: f32, y: f32) -> bool {
    let shaft = (x - 0.5).abs() <= 0.06 && (0.22..=0.52).contains(&y);
    // Head: a triangle from y 0.42 (half width 0.2) to its tip at y 0.66.
    let head = (0.42..=0.66).contains(&y) && (x - 0.5).abs() <= 0.2 * (0.66 - y) / 0.24;
    let base = (0.74..=0.80).contains(&y) && (x - 0.5).abs() <= 0.2;
    shaft || head || base
}

/// [`argb`] as RGBA (for windows and PNG files).
pub fn rgba(size: u32, active: bool) -> Vec<u8> {
    let mut v = argb(size, active);
    for px in v.as_chunks_mut::<4>().0 {
        px.rotate_left(1);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_moves_alpha_last() {
        let a = argb(16, true);
        let r = rgba(16, true);
        assert_eq!(r[3], a[0]);
        assert_eq!(r[0], a[1]);
    }

    #[test]
    fn icon_is_argb_with_a_transparent_corner_and_an_opaque_white_arrow() {
        let px = argb(32, true);
        assert_eq!(px.len(), 32 * 32 * 4);
        assert_eq!(px[0], 0, "corner is transparent");
        // A pixel on the shaft is opaque and near white.
        let i = ((10 * 32 + 16) * 4) as usize;
        assert!(px[i] > 250 && px[i + 1] > 200 && px[i + 2] > 200 && px[i + 3] > 200);
        assert_ne!(argb(32, false), px, "idle and active differ");
    }
}
