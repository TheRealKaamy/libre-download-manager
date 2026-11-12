//! Buttons, text fields and the dialog frame. Painted from
//! theme tokens so dialogs share one look with the main window.

use egui::{
    Align, Color32, CornerRadius, Frame, Id, Layout, Margin, Response, Sense, Stroke, Ui,
    UiBuilder, WidgetInfo, WidgetType, vec2,
};

use crate::list::galley;
use crate::theme::{self, Palette};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The dialog's main action: solid accent.
    Primary,
    Secondary,
    /// Irreversible: solid red.
    Danger,
}

/// A text button `CONTROL_H` tall.
pub fn button(ui: &mut Ui, text: &str, kind: Kind, enabled: bool) -> Response {
    let pal = theme::palette(ui.ctx());
    let font = if kind == Kind::Secondary {
        theme::font(theme::BODY)
    } else {
        theme::font_bold(theme::BODY)
    };
    let g = galley(ui.painter(), text, font.clone(), pal.text, 400.0);
    let w = (g.size().x + 2.0 * theme::SP4 + 4.0).max(88.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, theme::CONTROL_H), sense);
    let hover = enabled && resp.hovered();
    let (fill, fg) = match (kind, enabled) {
        (_, false) => (pal.button, pal.text2.gamma_multiply(0.6)),
        (Kind::Primary, true) => (pal.primary, Color32::WHITE),
        (Kind::Danger, true) => (pal.danger, Color32::WHITE),
        (Kind::Secondary, true) => (pal.button, pal.text),
    };
    let fill = match (hover, kind) {
        (false, _) => fill,
        (true, Kind::Secondary) => pal.button_hover,
        (true, _) => theme::lerp(fill, Color32::WHITE, 0.10),
    };
    let radius = CornerRadius::same(theme::RADIUS_CONTROL);
    let painter = ui.painter_at(rect.expand(3.0));
    painter.rect_filled(rect, radius, fill);
    if resp.has_focus() {
        painter.rect_stroke(
            rect.expand(1.5),
            CornerRadius::same(theme::RADIUS_CONTROL + 2),
            Stroke::new(2.0, pal.accent_b),
            egui::StrokeKind::Outside,
        );
    }
    let g = galley(&painter, text, font, fg, w);
    painter.galley(rect.center() - g.size() / 2.0, g, fg);
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, text));
    resp
}

/// A single-line text field `CONTROL_H + 4` tall with a sunken fill and an accent
/// outline while focused.
pub fn field(ui: &mut Ui, id: Id, text: &mut String, hint: &str) -> Response {
    let pal = theme::palette(ui.ctx());
    let h = theme::CONTROL_H + 4.0;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let focused = ui.ctx().memory(|m| m.has_focus(id));
    let radius = CornerRadius::same(theme::RADIUS_CONTROL);
    ui.painter().rect(
        rect,
        radius,
        pal.bg_sunken,
        if focused {
            Stroke::new(1.5, pal.accent_b)
        } else {
            Stroke::new(1.0, pal.hairline)
        },
        egui::StrokeKind::Inside,
    );
    let inner = rect.shrink2(vec2(theme::SP3, 0.0));
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.add(
        egui::TextEdit::singleline(text)
            .id(id)
            .hint_text(egui::RichText::new(hint).color(pal.text2))
            .font(theme::font(theme::BODY))
            .frame(Frame::NONE)
            .margin(Margin::ZERO)
            .vertical_align(Align::Center)
            .desired_width(inner.width()),
    )
}

/// The frame every dialog uses.
pub fn dialog_frame(pal: &Palette, ctx: &egui::Context) -> Frame {
    Frame::NONE
        .fill(pal.bg_raised)
        .stroke(Stroke::new(1.0, pal.hairline))
        .corner_radius(CornerRadius::same(theme::RADIUS_PANEL))
        .shadow(ctx.global_style().visuals.window_shadow)
        .inner_margin(Margin::same(theme::SP6 as i8))
}

/// Dialog header: a tinted icon tile, a bold title and an optional subtitle.
pub fn dialog_title(ui: &mut Ui, glyph: &str, tint: Color32, title: &str, sub: Option<&str>) {
    let pal = theme::palette(ui.ctx());
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = theme::SP3;
        let (tile, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
        ui.painter().rect_filled(
            tile,
            CornerRadius::same(theme::RADIUS_CARD),
            tint.gamma_multiply(0.16),
        );
        let g = galley(
            ui.painter(),
            glyph,
            theme::font(theme::ICON_TOOL),
            tint,
            30.0,
        );
        ui.painter().galley(tile.center() - g.size() / 2.0, g, tint);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            if sub.is_none() {
                ui.add_space(9.0);
            }
            ui.label(
                egui::RichText::new(title)
                    .font(theme::font_bold(theme::TITLE))
                    .color(pal.text),
            );
            if let Some(s) = sub {
                ui.label(egui::RichText::new(s).size(theme::SMALL).color(pal.text2));
            }
        });
    });
    ui.add_space(theme::SP5);
}

/// A field caption.
pub fn caption(ui: &mut Ui, text: &str) {
    let pal = theme::palette(ui.ctx());
    ui.label(
        egui::RichText::new(text)
            .size(theme::SMALL)
            .color(pal.text2),
    );
    ui.add_space(2.0);
}

/// Right-aligned button row with the standard gap above it.
pub fn footer(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.add_space(theme::SP6);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = theme::SP2;
        add(ui)
    });
}

/// Painted inline message (error/info) with a glyph.
pub fn message(ui: &mut Ui, glyph: &str, text: &str, color: Color32) {
    ui.add_space(theme::SP2);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = theme::SP1 + 2.0;
        ui.label(egui::RichText::new(glyph).size(theme::ICON_SM).color(color));
        ui.label(
            egui::RichText::new(text)
                .size(theme::SMALL + 0.5)
                .color(color),
        );
    });
}
