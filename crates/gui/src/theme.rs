//! Design tokens. Widgets read these; no literal colours or
//! sizes elsewhere.

use egui::{
    Color32, CornerRadius, FontFamily, FontId, Margin, Shadow, Stroke, Style, TextStyle, Theme,
    Visuals,
};
use ldm_model::num;

/// Colour tokens of one theme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub bg_app: Color32,
    pub bg_card: Color32,
    pub bg_sunken: Color32,
    pub bg_pill: Color32,
    pub bg_raised: Color32,
    pub menu_hover: Color32,
    pub row_hover: Color32,
    pub row_selected: Color32,
    pub hairline: Color32,
    pub text: Color32,
    pub text2: Color32,
    pub accent_a: Color32,
    pub accent_b: Color32,
    /// Fill of primary buttons (white text on it).
    pub primary: Color32,
    /// Fill of destructive buttons (white text on it).
    pub danger: Color32,
    /// Fill of secondary buttons, and their hover.
    pub button: Color32,
    pub button_hover: Color32,
    pub track: Color32,
    pub done: Color32,
    pub paused: Color32,
    pub error: Color32,
    pub queued: Color32,
    pub backdrop: Color32,
}

const fn hex(v: u32) -> Color32 {
    let [_, r, g, b] = v.to_be_bytes();
    Color32::from_rgb(r, g, b)
}

#[expect(clippy::unreadable_literal, reason = "colors are written as 0xRRGGBB")]
pub const DARK: Palette = Palette {
    bg_app: hex(0x15171C),
    bg_card: hex(0x1A1D23),
    bg_sunken: hex(0x111317),
    bg_pill: hex(0x20232A),
    bg_raised: hex(0x1F222A),
    menu_hover: hex(0x2B2F39),
    row_hover: hex(0x242830),
    row_selected: hex(0x1D3240),
    hairline: hex(0x282B33),
    text: hex(0xD8DBE1),
    text2: hex(0x9DA1AA),
    accent_a: hex(0x1FA39E),
    accent_b: hex(0x5B7CF0),
    primary: hex(0x3E63DD),
    danger: hex(0xC43A3A),
    button: hex(0x2A2E37),
    button_hover: hex(0x30343D),
    track: hex(0x2F333D),
    done: hex(0x45B886),
    paused: hex(0xD9A441),
    error: hex(0xF47C7C),
    queued: hex(0x9DA1AA),
    backdrop: Color32::from_black_alpha(140),
};

#[expect(clippy::unreadable_literal, reason = "colors are written as 0xRRGGBB")]
pub const LIGHT: Palette = Palette {
    bg_app: hex(0xF4F5F7),
    bg_card: hex(0xFFFFFF),
    bg_sunken: hex(0xF0F2F5),
    bg_pill: hex(0xE9ECF0),
    bg_raised: hex(0xFFFFFF),
    menu_hover: hex(0xEDF0F4),
    row_hover: hex(0xE9ECF1),
    row_selected: hex(0xDBEAF5),
    hairline: hex(0xE1E4E9),
    text: hex(0x171A20),
    text2: hex(0x59606B),
    accent_a: hex(0x0F8580),
    accent_b: hex(0x3B5BDB),
    primary: hex(0x3B5BDB),
    danger: hex(0xC42828),
    button: hex(0xE9ECF0),
    button_hover: hex(0xDDE1E7),
    track: hex(0xDFE3E8),
    done: hex(0x19754C),
    paused: hex(0x8E5B00),
    error: hex(0xC42828),
    queued: hex(0x5E6773),
    backdrop: Color32::from_black_alpha(40),
};

// Spacing scale (logical px). Every gap, margin and padding is one of these.
pub const SP1: f32 = 4.0;
pub const SP2: f32 = 8.0;
pub const SP3: f32 = 12.0;
pub const SP4: f32 = 16.0;
pub const SP5: f32 = 20.0;
pub const SP6: f32 = 24.0;
/// Window edge and region gutter.
pub const GUTTER: f32 = SP4;

/// A spacing value as egui's whole-pixel margin type.
#[expect(
    clippy::cast_possible_truncation,
    reason = "spacing values are small whole numbers"
)]
pub const fn margin(v: f32) -> i8 {
    v as i8
}

// Radii.
pub const RADIUS_PANEL: u8 = 14;
pub const RADIUS_CARD: u8 = 10;
pub const RADIUS_CONTROL: u8 = 8;
pub const RADIUS_ITEM: u8 = 6;
pub const RADIUS_BAR: u8 = 3;

// Fixed heights.
pub const TOPBAR_H: f32 = 56.0;
pub const TOOLBAR_H: f32 = 76.0;
pub const STATUS_H: f32 = 40.0;
pub const HEADER_H: f32 = 40.0;
pub const NODE_H: f32 = 36.0;
pub const CONTROL_H: f32 = 36.0;
pub const PILL_H: f32 = 44.0;
pub const MENU_ITEM_H: f32 = 32.0;
pub const MENU_MIN_W: f32 = 220.0;
pub const ROW_H: f32 = 36.0;
pub const ROW_H_COMFY: f32 = 56.0;
pub const BAR_H: f32 = 6.0;
pub const SIDEBAR_W: f32 = 236.0;

// Icons and type.
pub const ICON: f32 = 18.0;
pub const ICON_SM: f32 = 16.0;
pub const ICON_TOOL: f32 = 20.0;
pub const BODY: f32 = 14.0;
pub const SMALL: f32 = 12.5;
pub const HEADING: f32 = 16.0;
pub const TITLE: f32 = 18.0;

/// Font family for headings and emphasis (the UI font's bold/semibold).
pub fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

pub fn font(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn font_bold(size: f32) -> FontId {
    FontId::new(size, bold())
}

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
    let m =
        |x: u8, y: u8| num::f32_to_u8((f32::from(x) + (f32::from(y) - f32::from(x)) * t).round());
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// Grey-out for paused progress: mix toward the track colour.
pub fn desaturate(p: &Palette, c: Color32) -> Color32 {
    let l =
        num::f32_to_u8(f32::from(c.r()) * 0.3 + f32::from(c.g()) * 0.59 + f32::from(c.b()) * 0.11);
    lerp(Color32::from_rgb(l, l, l), p.track, 0.25)
}

/// WCAG 2.x contrast ratio.
pub fn contrast(a: Color32, b: Color32) -> f32 {
    fn lum(c: Color32) -> f32 {
        let ch = |v: u8| {
            let x = f32::from(v) / 255.0;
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
    v.menu_corner_radius = CornerRadius::same(RADIUS_CARD);
    v.window_shadow = Shadow {
        offset: [0, 8],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 110 } else { 30 }),
    };
    v.popup_shadow = Shadow {
        offset: [0, 4],
        blur: 16,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 90 } else { 24 }),
    };
    v.hyperlink_color = p.accent_b;
    v.warn_fg_color = p.paused;
    v.error_fg_color = p.error;
    v.weak_text_color = Some(p.text2);
    v.override_text_color = None;
    v.selection.bg_fill = p.row_selected;
    // Also the focus outline of text fields.
    v.selection.stroke = Stroke::new(1.5, p.accent_b);
    v.text_cursor.stroke = Stroke::new(1.5, p.accent_b);
    v.striped = false;
    v.indent_has_left_vline = false;
    v.collapsing_header_frame = false;
    v.button_frame = true;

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
    w.hovered.bg_fill = p.menu_hover;
    w.hovered.weak_bg_fill = p.menu_hover;
    w.hovered.bg_stroke = Stroke::NONE;
    w.hovered.fg_stroke = Stroke::new(1.5, p.text);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;
    w.active.bg_fill = p.row_selected;
    w.active.weak_bg_fill = p.row_selected;
    w.active.bg_stroke = Stroke::NONE;
    w.active.fg_stroke = Stroke::new(1.5, p.text);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;
    w.open.bg_fill = p.menu_hover;
    w.open.weak_bg_fill = p.menu_hover;
    w.open.bg_stroke = Stroke::NONE;
    w.open.fg_stroke = Stroke::new(1.0, p.text);
    w.open.corner_radius = r;
    s.visuals = v;

    s.text_styles = [
        (TextStyle::Small, font(SMALL)),
        (TextStyle::Body, font(BODY)),
        (TextStyle::Button, font(BODY)),
        (TextStyle::Heading, font_bold(TITLE)),
        (
            TextStyle::Monospace,
            FontId::new(SMALL, FontFamily::Monospace),
        ),
    ]
    .into();
    s.spacing.item_spacing = egui::vec2(SP2, SP2);
    s.spacing.button_padding = egui::vec2(SP3, SP1 + 2.0);
    s.spacing.window_margin = Margin::same(margin(SP6));
    s.spacing.menu_margin = Margin::same(margin(SP1) + 2);
    s.spacing.menu_spacing = 2.0;
    s.spacing.interact_size = egui::vec2(24.0, MENU_ITEM_H);
    s.spacing.icon_width = ICON_SM;
    s.spacing.icon_width_inner = 8.0;
    s.spacing.icon_spacing = SP2;
    s.spacing.tooltip_width = 360.0;
    s.interaction.selectable_labels = false;
    s
}

/// The UI font (Options > Interface > Font; settings key `ui.font`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UiFont {
    /// Inter (SIL OFL 1.1, `assets/fonts/OFL-Inter.txt`): wide, made for screens.
    #[default]
    Inter,
    /// Fira Sans (SIL OFL 1.1, `assets/fonts/OFL-FiraSans.txt`): the first default.
    FiraSans,
    /// The desktop's UI font when it ships static Regular + Bold files (Segoe UI on
    /// Windows; fontconfig's `sans-serif` on Linux); otherwise Inter.
    System,
}

impl UiFont {
    pub const ALL: [UiFont; 3] = [UiFont::Inter, UiFont::FiraSans, UiFont::System];

    pub fn key(self) -> &'static str {
        match self {
            UiFont::Inter => "inter",
            UiFont::FiraSans => "fira",
            UiFont::System => "system",
        }
    }

    pub fn from_key(k: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.key() == k)
    }

    pub fn label(self) -> &'static str {
        match self {
            UiFont::Inter => "Inter",
            UiFont::FiraSans => "Fira Sans",
            UiFont::System => "System font",
        }
    }
}

const INTER_REGULAR: &[u8] = include_bytes!("../assets/fonts/Inter-Regular.ttf");
const INTER_BOLD: &[u8] = include_bytes!("../assets/fonts/Inter-SemiBold.ttf");
const FIRA_REGULAR: &[u8] = include_bytes!("../assets/fonts/FiraSans-Regular.ttf");
const FIRA_BOLD: &[u8] = include_bytes!("../assets/fonts/FiraSans-Bold.ttf");

/// True for variable fonts (an `fvar` table): egui draws only their default
/// instance, so bold would look regular.
fn is_variable(data: &[u8]) -> bool {
    let n = data
        .get(4..6)
        .map_or(0, |b| u16::from_be_bytes([b[0], b[1]]) as usize);
    (0..n).any(|i| data.get(12 + 16 * i..16 + 16 * i) == Some(b"fvar".as_slice()))
}

/// Static regular + bold files of the desktop's UI font, if there are any.
fn system_font() -> Option<(Vec<u8>, Vec<u8>)> {
    let read = |p: &std::path::Path| std::fs::read(p).ok().filter(|d| !is_variable(d));
    #[cfg(windows)]
    {
        let dir = std::path::PathBuf::from(std::env::var_os("WINDIR")?).join("Fonts");
        return Some((
            read(&dir.join("segoeui.ttf"))?,
            read(&dir.join("segoeuisb.ttf")).or_else(|| read(&dir.join("segoeuib.ttf")))?,
        ));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let ask = |pattern: &str| -> Option<std::path::PathBuf> {
            let out = std::process::Command::new("fc-match")
                .args(["-f", "%{file}", pattern])
                .output()
                .ok()?;
            let p = String::from_utf8(out.stdout).ok()?;
            (!p.is_empty()).then(|| p.into())
        };
        let r = ask("sans-serif:weight=regular")?;
        let b = ask("sans-serif:weight=semibold").or_else(|| ask("sans-serif:bold"))?;
        if r == b {
            return None;
        }
        return Some((read(&r)?, read(&b)?));
    }
    #[allow(unreachable_code)]
    None
}

/// Fonts: the chosen UI font for text, Phosphor for icons, egui's bundled fonts as
/// fallback for other scripts.
pub fn fonts(choice: UiFont) -> egui::FontDefinitions {
    use egui::FontData;
    let mut fonts = egui::FontDefinitions::default();
    let (regular, bold_data): (FontData, FontData) = match choice {
        UiFont::FiraSans => (
            FontData::from_static(FIRA_REGULAR),
            FontData::from_static(FIRA_BOLD),
        ),
        UiFont::System => match system_font() {
            Some((r, b)) => (FontData::from_owned(r), FontData::from_owned(b)),
            None => (
                FontData::from_static(INTER_REGULAR),
                FontData::from_static(INTER_BOLD),
            ),
        },
        UiFont::Inter => (
            FontData::from_static(INTER_REGULAR),
            FontData::from_static(INTER_BOLD),
        ),
    };
    fonts
        .font_data
        .insert("ui".into(), std::sync::Arc::new(regular));
    fonts
        .font_data
        .insert("ui-bold".into(), std::sync::Arc::new(bold_data));
    let fallback: Vec<String> = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut prop = vec!["ui".to_string()];
    prop.extend(fallback.iter().cloned());
    fonts.families.insert(FontFamily::Proportional, prop);
    let mut b = vec!["ui-bold".to_string()];
    b.extend(fallback);
    fonts.families.insert(bold(), b);
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    // The bundled Inter has no private-use glyphs (removed when it was
    // instanced), so Phosphor's icons there aren't shadowed.
    if let Some(b) = fonts.families.get_mut(&bold()) {
        b.insert(1, "phosphor".into());
    }
    fonts
}

fn installed_id() -> egui::Id {
    egui::Id::new("ldm-theme-installed")
}

pub fn is_installed(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(installed_id()).unwrap_or(false))
}

/// Install fonts and both themes. Call before the first frame (the root `Ui` copies
/// the style when the frame starts).
pub fn install(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(installed_id(), true));
    // The app handles Ctrl +/−/0 itself (fixed steps, remembered across restarts).
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
    ctx.set_fonts(fonts(UiFont::default()));
    ctx.set_style_of(Theme::Dark, style(&DARK, true));
    ctx.set_style_of(Theme::Light, style(&LIGHT, false));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(p: &Palette) -> [Color32; 6] {
        [
            p.bg_app,
            p.bg_card,
            p.row_hover,
            p.row_selected,
            p.bg_raised,
            p.menu_hover,
        ]
    }

    #[test]
    fn bundled_fonts_are_static() {
        assert!(!is_variable(INTER_REGULAR) && !is_variable(INTER_BOLD));
        assert!(!is_variable(FIRA_REGULAR));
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
    fn button_labels_meet_wcag_aa() {
        for p in [&DARK, &LIGHT] {
            for bg in [p.button, p.button_hover] {
                assert!(contrast(p.text, bg) >= 7.0);
                assert!(contrast(p.text2, bg) >= 4.5);
            }
        }
    }

    #[test]
    fn white_text_reads_on_solid_buttons() {
        for p in [&DARK, &LIGHT] {
            for fill in [p.primary, p.danger] {
                let r = contrast(Color32::WHITE, fill);
                assert!(r >= 4.5, "white on {fill:?}: {r:.2}");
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
