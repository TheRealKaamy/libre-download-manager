//! A title bar drawn by LDM (in renders, and when the system draws none).

use egui::{Color32, Sense, Stroke, Ui, pos2, vec2};
use egui_phosphor::regular as icon;

use crate::app::LdmApp;
use crate::list::galley;
use crate::theme;

/// A title bar drawn inside the window, for checking titles and layouts on
/// compositors that draw none (Hyprland). Debug aid: `LDM_TITLEBAR=windows|gnome|macos`
/// or `libre-download-manager --titlebar=...`. Drag moves the window; the buttons work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleStyle {
    Windows,
    Gnome,
    MacOs,
}

impl TitleStyle {
    pub fn from_key(k: &str) -> Option<Self> {
        match k.trim().to_ascii_lowercase().as_str() {
            "windows" | "win" | "1" | "on" => Some(Self::Windows),
            "gnome" | "gtk" | "linux" => Some(Self::Gnome),
            "macos" | "mac" => Some(Self::MacOs),
            _ => None,
        }
    }

    pub fn height(self) -> f32 {
        match self {
            Self::Windows => 32.0,
            Self::Gnome => 38.0,
            Self::MacOs => 28.0,
        }
    }
}

/// Draw the title bar across the top of `ui` (a whole viewport).
pub(crate) fn title_bar(ui: &mut Ui, style: TitleStyle, title: &str) {
    let pal = theme::palette(ui.ctx());
    let h = style.height();
    let full = ui.max_rect();
    let rect = egui::Rect::from_min_size(full.min, vec2(full.width(), h));
    let focused = ui.input(|i| i.viewport().focused.unwrap_or(true));
    let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
    let bg = match style {
        TitleStyle::Windows => pal.bg_app,
        TitleStyle::Gnome | TitleStyle::MacOs => theme::lerp(pal.bg_app, pal.bg_pill, 0.6),
    };
    ui.painter().rect_filled(rect, 0.0, bg);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, pal.hairline),
    );
    let drag = ui.interact(rect, ui.id().with("fake-titlebar"), Sense::click_and_drag());
    if drag.drag_started() {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    if drag.double_clicked() {
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    }
    let fg = if focused { pal.text } else { pal.text2 };
    // Buttons: (glyph, command), drawn per style.
    let cmds = [
        (
            icon::MINUS,
            egui::ViewportCommand::Minimized(true),
            "Minimize",
        ),
        (
            if maximized { icon::COPY } else { icon::SQUARE },
            egui::ViewportCommand::Maximized(!maximized),
            "Maximize",
        ),
        (icon::X, egui::ViewportCommand::Close, "Close"),
    ];
    match style {
        TitleStyle::Windows => windows_bar(ui, rect, title, fg, cmds),
        TitleStyle::Gnome => gnome_bar(ui, rect, title, fg, cmds),
        TitleStyle::MacOs => mac_bar(ui, rect, title, (fg, focused), &cmds),
    }
}

/// The window buttons: glyph, what they do, name.
type Buttons = [(&'static str, egui::ViewportCommand, &'static str); 3];

/// Title at the left, square buttons at the right.
fn windows_bar(ui: &mut Ui, rect: egui::Rect, title: &str, fg: Color32, cmds: Buttons) {
    let pal = theme::palette(ui.ctx());
    let h = rect.height();
    let g = galley(
        ui.painter(),
        title,
        theme::font(theme::SMALL + 0.5),
        fg,
        rect.width() - 160.0,
    );
    ui.painter().galley(
        pos2(rect.left() + 12.0, rect.center().y - g.size().y / 2.0),
        g,
        fg,
    );
    let bw = 46.0;
    for (i, (glyph, cmd, name)) in cmds.into_iter().enumerate() {
        let r = egui::Rect::from_min_size(
            pos2(rect.right() - bw * (3 - i) as f32, rect.top()),
            vec2(bw, h),
        );
        let resp = ui.interact(r, ui.id().with(("tb", i)), Sense::click());
        let close = i == 2;
        if resp.hovered() {
            let c = if close {
                Color32::from_rgb(0xC4, 0x2B, 0x1C)
            } else {
                pal.row_hover
            };
            ui.painter().rect_filled(r, 0.0, c);
        }
        let c = if close && resp.hovered() {
            Color32::WHITE
        } else {
            fg
        };
        let g = galley(ui.painter(), glyph, theme::font(14.0), c, bw);
        ui.painter().galley(r.center() - g.size() / 2.0, g, c);
        if resp.on_hover_text(name).clicked() {
            ui.ctx().send_viewport_cmd(cmd);
        }
    }
}

/// Title in the middle, round buttons at the right.
fn gnome_bar(ui: &mut Ui, rect: egui::Rect, title: &str, fg: Color32, cmds: Buttons) {
    let pal = theme::palette(ui.ctx());
    let g = galley(
        ui.painter(),
        title,
        theme::font_bold(theme::BODY),
        fg,
        rect.width() - 200.0,
    );
    ui.painter().galley(rect.center() - g.size() / 2.0, g, fg);
    for (i, (glyph, cmd, name)) in cmds.into_iter().enumerate() {
        let c = pos2(rect.right() - 20.0 - 32.0 * (2 - i) as f32, rect.center().y);
        let r = egui::Rect::from_center_size(c, vec2(24.0, 24.0));
        let resp = ui.interact(r, ui.id().with(("tb", i)), Sense::click());
        let bg = if resp.hovered() {
            pal.button_hover
        } else {
            pal.button
        };
        ui.painter().circle_filled(c, 12.0, bg);
        let g = galley(ui.painter(), glyph, theme::font(12.0), fg, 24.0);
        ui.painter().galley(c - g.size() / 2.0, g, fg);
        if resp.on_hover_text(name).clicked() {
            ui.ctx().send_viewport_cmd(cmd);
        }
    }
}

/// Colored dots at the left, title in the middle.
fn mac_bar(
    ui: &mut Ui,
    rect: egui::Rect,
    title: &str,
    (fg, focused): (Color32, bool),
    cmds: &Buttons,
) {
    let pal = theme::palette(ui.ctx());
    let g = galley(
        ui.painter(),
        title,
        theme::font_bold(theme::SMALL + 0.5),
        fg,
        rect.width() - 160.0,
    );
    ui.painter().galley(rect.center() - g.size() / 2.0, g, fg);
    let colors = [
        Color32::from_rgb(0xFE, 0x5F, 0x57),
        Color32::from_rgb(0xFE, 0xBC, 0x2E),
        Color32::from_rgb(0x28, 0xC8, 0x40),
    ];
    // Close, minimise, zoom from the left.
    let order = [2usize, 0, 1];
    for (slot, i) in order.into_iter().enumerate() {
        let (_, cmd, name) = cmds[i].clone();
        let c = pos2(rect.left() + 18.0 + 20.0 * slot as f32, rect.center().y);
        let r = egui::Rect::from_center_size(c, vec2(14.0, 14.0));
        let resp = ui.interact(r, ui.id().with(("tb", i)), Sense::click());
        let col = if focused { colors[slot] } else { pal.track };
        ui.painter().circle_filled(c, 6.0, col);
        if resp.on_hover_text(name).clicked() {
            ui.ctx().send_viewport_cmd(cmd);
        }
    }
}

impl LdmApp {
    /// The debug title bar as a top panel of the current viewport.
    pub(crate) fn fake_title_panel(&self, ui: &mut Ui, id: &str, title: &str) {
        fake_title_panel(self.frames.titlebar, ui, id, title);
    }
}

/// The debug title bar across the top of a window (see `Frames::titlebar`).
pub(crate) fn fake_title_panel(style: Option<TitleStyle>, ui: &mut Ui, id: &str, title: &str) {
    let Some(style) = style else {
        return;
    };
    egui::Panel::top(egui::Id::new(("fake-title", id)))
        .exact_size(style.height())
        .frame(egui::Frame::NONE)
        .show(ui, |ui| title_bar(ui, style, title));
}
