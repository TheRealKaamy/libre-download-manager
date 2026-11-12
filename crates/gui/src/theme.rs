//! Design tokens. Widgets read these; no literal colours or
//! sizes elsewhere.

use egui::{
    Color32, CornerRadius, FontFamily, FontId, Margin, Shadow, Stroke, Style, TextStyle, Theme,
    Visuals,
};

/// Colour tokens of one theme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub bg_app: Color32,
    pub bg_sunken: Color32,
    pub bg_pill: Color32,
    pub bg_raised: Color32,
    pub row_hover: Color32,
    pub row_selected: Color32,
    pub hairline: Color32,
    pub text: Color32,
    pub text2: Color32,
    pub accent_a: Color32,
    pub accent_b: Color32,
    pub track: Color32,
    pub done: Color32,
    pub paused: Color32,
    pub error: Color32,
    pub queued: Color32,
}

const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

pub const DARK: Palette = Palette {
    bg_app: hex(0x15171C),
    bg_sunken: hex(0x111317),
    bg_pill: hex(0x20232A),
    bg_raised: hex(0x23262E),
    row_hover: hex(0x272B33),
    row_selected: hex(0x1D3240),
    hairline: hex(0x262931),
    text: hex(0xD5D8DE),
    text2: hex(0x9599A2),
    accent_a: hex(0x1FA39E),
    accent_b: hex(0x5B7CF0),
    track: hex(0x1E2127),
    done: hex(0x3FB27F),
    paused: hex(0xD9A441),
    error: hex(0xF17171),
    queued: hex(0x9499A2),
};

pub const LIGHT: Palette = Palette {
    bg_app: hex(0xF5F6F8),
    bg_sunken: hex(0xECEEF1),
    bg_pill: hex(0xE8EBEF),
    bg_raised: hex(0xFFFFFF),
    row_hover: hex(0xEDF0F4),
    row_selected: hex(0xDBEAF5),
    hairline: hex(0xE0E4E9),
    text: hex(0x171A20),
    text2: hex(0x59606B),
    accent_a: hex(0x0F8580),
    accent_b: hex(0x3B5BDB),
    track: hex(0xE2E6EB),
    done: hex(0x19754C),
    paused: hex(0x8E5B00),
    error: hex(0xC42828),
    queued: hex(0x5E6773),
};

/// Spacing scale (logical px).
pub const SP1: f32 = 4.0;
pub const SP2: f32 = 8.0;
pub const SP3: f32 = 12.0;
pub const SP4: f32 = 16.0;
pub const SP5: f32 = 24.0;
pub const RADIUS_PANEL: u8 = 10;
pub const RADIUS_CONTROL: u8 = 6;
pub const RADIUS_BAR: u8 = 3;
pub const ROW_H: f32 = 28.0;
pub const ROW_H_COMFY: f32 = 44.0;
pub const BAR_H: f32 = 8.0;
pub const ICON: f32 = 16.0;
pub const BODY: f32 = 13.5;
pub const SMALL: f32 = 12.0;
pub const HEADING: f32 = 16.0;
pub const TITLE: f32 = 20.0;

pub fn palette_for(dark: bool) -> &'static Palette {
    if dark { &DARK } else { &LIGHT }
}

/// The palette of the theme egui is currently drawing with.
pub fn palette(ctx: &egui::Context) -> &'static Palette {
    palette_for(ctx.global_style().visuals.dark_mode)
}

/// The accent gradient at `t` ∈ [0, 1].
pub fn accent_at(p: &Palette, t: f32) -> Color32 {
    lerp(p.accent_a, p.accent_b, t.clamp(0.0, 1.0))
}

pub fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// Grey-out for paused progress: mix toward the track colour.
pub fn desaturate(p: &Palette, c: Color32) -> Color32 {
    let l = (c.r() as f32 * 0.3 + c.g() as f32 * 0.59 + c.b() as f32 * 0.11) as u8;
    lerp(Color32::from_rgb(l, l, l), p.track, 0.25)
}

/// WCAG 2.x contrast ratio.
pub fn contrast(a: Color32, b: Color32) -> f32 {
    fn lum(c: Color32) -> f32 {
        let ch = |v: u8| {
            let x = v as f32 / 255.0;
            if x <= 0.039_28 {
                x / 12.92
            } else {
                ((x + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
    }
    let (x, y) = (lum(a), lum(b));
    let (hi, lo) = if x > y { (x, y) } else { (y, x) };
    (hi + 0.05) / (lo + 0.05)
}

fn style(p: &Palette, dark: bool) -> Style {
    let mut s = Style::default();
    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    v.panel_fill = p.bg_app;
    v.window_fill = p.bg_raised;
    v.extreme_bg_color = p.bg_sunken;
    v.faint_bg_color = p.bg_pill;
    v.code_bg_color = p.bg_pill;
    v.text_edit_bg_color = Some(p.bg_sunken);
    v.window_stroke = Stroke::new(1.0, p.hairline);
    v.window_corner_radius = CornerRadius::same(RADIUS_PANEL);
    v.menu_corner_radius = CornerRadius::same(RADIUS_CONTROL + 2);
    v.window_shadow = Shadow {
        offset: [0, 4],
        blur: 16,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 96 } else { 28 }),
    };
    v.popup_shadow = Shadow {
        offset: [0, 2],
        blur: 10,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 80 } else { 22 }),
    };
    v.hyperlink_color = p.accent_b;
    v.warn_fg_color = p.paused;
    v.error_fg_color = p.error;
    v.override_text_color = None;
    v.selection.bg_fill = p.row_selected;
    v.selection.stroke = Stroke::new(1.0, p.text);
    v.striped = false;
    v.indent_has_left_vline = false;
    v.collapsing_header_frame = false;

    let r = CornerRadius::same(RADIUS_CONTROL);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.bg_app;
    w.noninteractive.weak_bg_fill = p.bg_app;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.hairline);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    w.noninteractive.corner_radius = r;
    w.inactive.bg_fill = p.bg_pill;
    w.inactive.weak_bg_fill = p.bg_pill;
    w.inactive.bg_stroke = Stroke::NONE;
    w.inactive.fg_stroke = Stroke::new(1.0, p.text);
    w.inactive.corner_radius = r;
    w.hovered.bg_fill = p.row_hover;
    w.hovered.weak_bg_fill = p.row_hover;
    w.hovered.bg_stroke = Stroke::new(1.0, p.hairline);
    w.hovered.fg_stroke = Stroke::new(1.5, p.text);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;
    w.active.bg_fill = p.row_selected;
    w.active.weak_bg_fill = p.row_selected;
    w.active.bg_stroke = Stroke::new(1.0, p.accent_b);
    w.active.fg_stroke = Stroke::new(1.5, p.text);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;
    w.open.bg_fill = p.bg_pill;
    w.open.weak_bg_fill = p.bg_pill;
    w.open.bg_stroke = Stroke::new(1.0, p.hairline);
    w.open.fg_stroke = Stroke::new(1.0, p.text);
    w.open.corner_radius = r;
    s.visuals = v;

    s.text_styles = [
        (
            TextStyle::Small,
            FontId::new(SMALL, FontFamily::Proportional),
        ),
        (TextStyle::Body, FontId::new(BODY, FontFamily::Proportional)),
        (
            TextStyle::Button,
            FontId::new(BODY, FontFamily::Proportional),
        ),
        (
            TextStyle::Heading,
            FontId::new(HEADING, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new(SMALL, FontFamily::Monospace),
        ),
    ]
    .into();
    s.spacing.item_spacing = egui::vec2(SP2, SP1 + 2.0);
    s.spacing.button_padding = egui::vec2(SP2 + 2.0, SP1);
    s.spacing.window_margin = Margin::same(SP4 as i8);
    s.spacing.menu_margin = Margin::same(SP1 as i8 + 2);
    s.spacing.interact_size = egui::vec2(24.0, 24.0);
    s.interaction.selectable_labels = false;
    s
}

/// Install fonts (Phosphor icons) and both themes; follow the OS theme.
pub fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);
    ctx.set_style_of(Theme::Dark, style(&DARK, true));
    ctx.set_style_of(Theme::Light, style(&LIGHT, false));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(p: &Palette) -> [Color32; 4] {
        [p.bg_app, p.row_hover, p.row_selected, p.bg_raised]
    }

    #[test]
    fn text_meets_wcag_aa_on_every_row_background() {
        for (name, p) in [("dark", &DARK), ("light", &LIGHT)] {
            for bg in rows(p) {
                assert!(contrast(p.text, bg) >= 7.0, "{name} text on {bg:?}");
                for (t, c) in [
                    ("text2", p.text2),
                    ("done", p.done),
                    ("paused", p.paused),
                    ("error", p.error),
                    ("queued", p.queued),
                ] {
                    let r = contrast(c, bg);
                    assert!(r >= 4.5, "{name} {t} on {bg:?}: {r:.2}");
                }
            }
        }
    }

    #[test]
    fn progress_fill_stands_out_from_track() {
        for p in [&DARK, &LIGHT] {
            assert!(contrast(p.accent_a, p.track) >= 3.0);
            assert!(contrast(p.accent_b, p.track) >= 3.0);
        }
    }
}
