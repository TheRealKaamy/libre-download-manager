//! Buttons, text fields and the dialog frame. Painted from
//! theme tokens so dialogs share one look with the main window.

use egui::{
    Align, Color32, CornerRadius, Frame, Id, Layout, Margin, Response, Sense, Stroke, Ui,
    UiBuilder, WidgetInfo, WidgetType, vec2,
};

use crate::list::galley;
use crate::theme;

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
    // Typed or pasted text in any script gets a font.
    crate::fallback::note(ui.ctx(), text);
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

/// Margin around a dialog window's body.
pub const DIALOG_MARGIN: f32 = theme::SP5;

/// Bottom button bar of a dialog: a hairline across the window, then the buttons.
/// They are added right to left, default button first so it ends up rightmost
/// (GNOME/macOS order); `ui.with_layout(left_to_right)` inside puts secondary
/// actions at the far left.
pub fn footer(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let pal = theme::palette(ui.ctx());
    let rect = ui.max_rect();
    let top = rect.bottom() - theme::CONTROL_H - DIALOG_MARGIN;
    ui.painter().hline(
        egui::Rangef::new(rect.left() - DIALOG_MARGIN, rect.right() + DIALOG_MARGIN),
        top,
        Stroke::new(1.0, pal.hairline),
    );
    let inner = egui::Rect::from_min_max(
        egui::pos2(rect.left(), rect.bottom() - theme::CONTROL_H),
        rect.max,
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::right_to_left(Align::Center)),
    );
    child.spacing_mut().item_spacing.x = theme::SP2;
    add(&mut child);
}

/// A frameless text button with a leading glyph (secondary actions such as
/// "Clear history"); hover shows a soft fill.
pub fn flat_button(ui: &mut Ui, glyph: &str, text: &str) -> Response {
    let pal = theme::palette(ui.ctx());
    let label = format!("{glyph}  {text}");
    let g = galley(
        ui.painter(),
        &label,
        theme::font(theme::BODY),
        pal.text,
        600.0,
    );
    let (rect, resp) = ui.allocate_exact_size(
        vec2(g.size().x + 2.0 * theme::SP2, theme::CONTROL_H - 4.0),
        Sense::click(),
    );
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(theme::RADIUS_ITEM), pal.menu_hover);
    }
    let fg = if resp.hovered() { pal.text } else { pal.text2 };
    let g = galley(ui.painter(), &label, theme::font(theme::BODY), fg, 600.0);
    ui.painter().galley(
        egui::pos2(rect.left() + theme::SP2, rect.center().y - g.size().y / 2.0),
        g,
        fg,
    );
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(1.5),
            CornerRadius::same(theme::RADIUS_ITEM + 2),
            Stroke::new(2.0, pal.accent_b),
            egui::StrokeKind::Outside,
        );
    }
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, &label));
    resp
}

/// A [`flat_button`] that shows or hides a section ("More options", "Show details").
/// Returns true when clicked.
pub fn disclosure(ui: &mut Ui, open: bool, open_text: &str, closed_text: &str) -> bool {
    let (t, g) = if open {
        (open_text, egui_phosphor::regular::CARET_DOWN)
    } else {
        (closed_text, egui_phosphor::regular::CARET_RIGHT)
    };
    flat_button(ui, g, t).clicked()
}

/// A dialog's one-line question or a page heading.
pub fn heading(ui: &mut Ui, text: &str) {
    let pal = theme::palette(ui.ctx());
    crate::fallback::note(ui.ctx(), text);
    ui.label(crate::bidi::label(
        text,
        theme::font_bold(theme::HEADING),
        pal.text,
    ));
}

/// Secondary body text.
pub fn muted(ui: &mut Ui, text: &str) {
    let pal = theme::palette(ui.ctx());
    crate::fallback::note(ui.ctx(), text);
    ui.label(crate::bidi::label(
        text,
        theme::font(theme::BODY),
        pal.text2,
    ));
}

/// Painted inline message (error/info) with a glyph.
pub fn message(ui: &mut Ui, glyph: &str, text: &str, color: Color32) {
    ui.add_space(theme::SP2);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = theme::SP1 + 2.0;
        ui.label(egui::RichText::new(glyph).size(theme::ICON_SM).color(color));
        crate::fallback::note(ui.ctx(), text);
        ui.label(crate::bidi::label(
            text,
            theme::font(theme::SMALL + 0.5),
            color,
        ));
    });
}

/// A drop-down field: shows `current`, opens a menu built by `add` (use
/// `menu::item` entries; a click closes it).
pub fn dropdown(ui: &mut Ui, id_salt: &str, current: &str, width: f32, add: impl FnOnce(&mut Ui)) {
    let pal = theme::palette(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(vec2(width, theme::CONTROL_H), Sense::click());
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
    let fill = if resp.hovered() || open {
        pal.button_hover
    } else {
        pal.button
    };
    let radius = CornerRadius::same(theme::RADIUS_CONTROL);
    ui.painter().rect_filled(rect, radius, fill);
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(1.5),
            CornerRadius::same(theme::RADIUS_CONTROL + 2),
            Stroke::new(2.0, pal.accent_b),
            egui::StrokeKind::Outside,
        );
    }
    let caret = galley(
        ui.painter(),
        egui_phosphor::regular::CARET_DOWN,
        theme::font(theme::ICON_SM - 2.0),
        pal.text2,
        20.0,
    );
    let cx = rect.right() - theme::SP3 - caret.size().x;
    ui.painter().galley(
        egui::pos2(cx, rect.center().y - caret.size().y / 2.0),
        caret,
        pal.text2,
    );
    let g = galley(
        ui.painter(),
        current,
        theme::font(theme::BODY),
        pal.text,
        cx - rect.left() - theme::SP3 - theme::SP2,
    );
    ui.painter().galley(
        egui::pos2(rect.left() + theme::SP3, rect.center().y - g.size().y / 2.0),
        g,
        pal.text,
    );
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::ComboBox, true, id_salt));
    egui::Popup::menu(&resp)
        .style(crate::widgets::menu::style())
        .width(width)
        .show(|ui| {
            ui.set_min_width(width - 12.0);
            add(ui);
        });
}

/// A check box with a label; the whole row toggles.
pub fn checkbox(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let pal = theme::palette(ui.ctx());
    let g = galley(
        ui.painter(),
        label,
        theme::font(theme::BODY),
        pal.text,
        600.0,
    );
    let box_s = 18.0;
    let w = box_s + theme::SP2 + g.size().x;
    let (rect, mut resp) =
        ui.allocate_exact_size(vec2(w, box_s.max(g.size().y) + 4.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let b = egui::Rect::from_min_size(
        egui::pos2(rect.left(), rect.center().y - box_s / 2.0),
        vec2(box_s, box_s),
    );
    let radius = CornerRadius::same(theme::RADIUS_ITEM - 1);
    if *on {
        ui.painter().rect_filled(b, radius, pal.primary);
        let c = galley(
            ui.painter(),
            egui_phosphor::regular::CHECK,
            theme::font_bold(13.0),
            Color32::WHITE,
            20.0,
        );
        ui.painter()
            .galley(b.center() - c.size() / 2.0, c, Color32::WHITE);
    } else {
        let fill = if resp.hovered() {
            pal.button_hover
        } else {
            pal.bg_sunken
        };
        ui.painter().rect(
            b,
            radius,
            fill,
            Stroke::new(1.0, pal.text2.gamma_multiply(0.7)),
            egui::StrokeKind::Inside,
        );
    }
    if resp.has_focus() {
        ui.painter().rect_stroke(
            b.expand(2.0),
            CornerRadius::same(theme::RADIUS_ITEM + 1),
            Stroke::new(2.0, pal.accent_b),
            egui::StrokeKind::Outside,
        );
    }
    ui.painter().galley(
        egui::pos2(b.right() + theme::SP2, rect.center().y - g.size().y / 2.0),
        g,
        pal.text,
    );
    let checked = *on;
    resp.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, true, checked, label));
    resp
}

/// Label column width of [`fact`] rows.
pub const FACT_LABEL_W: f32 = 116.0;

/// One "label: value" line of a details block (secondary label, primary value),
/// 24 px tall; the value is elided with a tooltip when it doesn't fit.
pub fn fact(ui: &mut Ui, label: &str, value: &str) {
    fact_w(ui, label, value, FACT_LABEL_W);
}

/// [`fact`] with a custom label column width.
pub fn fact_w(ui: &mut Ui, label: &str, value: &str, label_w: f32) {
    let pal = theme::palette(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
    let lg = galley(
        ui.painter(),
        label,
        theme::font(theme::BODY),
        pal.text2,
        label_w,
    );
    ui.painter().galley(
        egui::pos2(r.left(), r.center().y - lg.size().y / 2.0),
        lg,
        pal.text2,
    );
    let x = r.left() + label_w + theme::SP2;
    let g = galley(
        ui.painter(),
        value,
        theme::font(theme::BODY),
        pal.text,
        r.right() - x,
    );
    let elided = g.elided;
    ui.painter()
        .galley(egui::pos2(x, r.center().y - g.size().y / 2.0), g, pal.text);
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, format!("{label}: {value}")));
    if elided {
        resp.on_hover_text(value);
    }
}

/// A part of a [`fact_slots`] row: its text, and the sample text whose width the
/// slot reserves (`None` = the rest of the row). Secondary parts are drawn muted.
#[derive(Debug, Clone, Copy)]
pub struct Slot<'a> {
    pub text: &'a str,
    pub reserve: Option<&'a str>,
    pub muted: bool,
}

/// A [`fact`] row whose value is split into fixed-width slots, so a live number
/// changing width never moves what follows it (like the speed, then the average).
pub fn fact_slots(ui: &mut Ui, label: &str, slots: &[Slot<'_>]) {
    let pal = theme::palette(ui.ctx());
    let font = theme::font(theme::BODY);
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
    let lg = galley(ui.painter(), label, font.clone(), pal.text2, FACT_LABEL_W);
    ui.painter().galley(
        egui::pos2(r.left(), r.center().y - lg.size().y / 2.0),
        lg,
        pal.text2,
    );
    let mut x = r.left() + FACT_LABEL_W + theme::SP2;
    for s in slots {
        let c = if s.muted { pal.text2 } else { pal.text };
        let room = r.right() - x;
        let g = galley(ui.painter(), s.text, font.clone(), c, room.max(1.0));
        let w = match s.reserve {
            Some(sample) => {
                let sg = galley(ui.painter(), sample, font.clone(), c, 1000.0);
                sg.size().x.max(g.size().x) + theme::SP3
            }
            None => g.size().x,
        };
        ui.painter()
            .galley(egui::pos2(x, r.center().y - g.size().y / 2.0), g, c);
        x += w;
    }
    let all: Vec<&str> = slots.iter().map(|s| s.text).collect();
    resp.widget_info(|| {
        WidgetInfo::labeled(
            WidgetType::Label,
            true,
            format!("{label}: {}", all.join(" ")),
        )
    });
}

/// A labelled row for forms: caption on the left, the control fills the rest.
pub fn row<R>(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    row_with_id(ui, label, |ui, _| add(ui))
}

/// [`row`] that also hands the caption's id to `add` (for `labelled_by`).
pub fn row_with_id<R>(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui, Id) -> R) -> R {
    let pal = theme::palette(ui.ctx());
    ui.horizontal(|ui| {
        let (r, resp) =
            ui.allocate_exact_size(vec2(FACT_LABEL_W, theme::CONTROL_H + 4.0), Sense::hover());
        let g = galley(
            ui.painter(),
            label,
            theme::font(theme::BODY),
            pal.text2,
            r.width(),
        );
        ui.painter().galley(
            egui::pos2(r.left(), r.center().y - g.size().y / 2.0),
            g,
            pal.text2,
        );
        resp.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, label));
        add(ui, resp.id)
    })
    .inner
}

/// A form row with a text field named by its caption (for screen readers).
pub fn field_row(ui: &mut Ui, label: &str, id: Id, text: &mut String, hint: &str) -> Response {
    row_with_id(ui, label, |ui, lid| {
        field(ui, id, text, hint).labelled_by(lid)
    })
}

/// A square icon button the height of a text field; `on` shows it pressed.
pub fn icon_button(ui: &mut Ui, glyph: &str, label: &str, on: bool, enabled: bool) -> Response {
    let pal = theme::palette(ui.ctx());
    let s = theme::CONTROL_H + 4.0;
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(s, s), sense);
    let fill = if on {
        pal.row_selected
    } else if enabled && resp.hovered() {
        pal.button_hover
    } else {
        pal.button
    };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(theme::RADIUS_CONTROL), fill);
    let c = if enabled {
        pal.text
    } else {
        pal.text2.gamma_multiply(0.6)
    };
    let g = galley(ui.painter(), glyph, theme::font(theme::ICON), c, s);
    ui.painter().galley(rect.center() - g.size() / 2.0, g, c);
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(1.5),
            CornerRadius::same(theme::RADIUS_CONTROL + 2),
            Stroke::new(2.0, pal.accent_b),
            egui::StrokeKind::Outside,
        );
    }
    resp.widget_info(|| WidgetInfo::selected(WidgetType::Button, enabled, on, label));
    resp.on_hover_text(label)
}

/// One clickable line of an inline list (elided, hover fill).
pub fn list_entry(ui: &mut Ui, text: &str) -> Response {
    let pal = theme::palette(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(
        vec2(ui.available_width(), theme::MENU_ITEM_H - 4.0),
        Sense::click(),
    );
    if resp.hovered() || resp.has_focus() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(theme::RADIUS_ITEM), pal.menu_hover);
    }
    let g = galley(
        ui.painter(),
        text,
        theme::font(theme::BODY),
        pal.text,
        rect.width() - 2.0 * theme::SP2,
    );
    ui.painter().galley(
        egui::pos2(rect.left() + theme::SP2, rect.center().y - g.size().y / 2.0),
        g,
        pal.text,
    );
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, text));
    resp
}
