//! Form controls for the settings-style windows: a tab strip,
//! a spin box, radio buttons, toggle chips and a side-pane navigation list. Painted
//! from theme tokens like [`super::controls`]; every control is focusable and works
//! from the keyboard.

use std::ops::RangeInclusive;

use egui::{
    Align, Color32, CornerRadius, Id, Key, Layout, Rect, Response, Sense, Stroke, Ui, UiBuilder,
    WidgetInfo, WidgetType, pos2, vec2,
};
use rdm_ipc::api::ChecksumSource;
use rdm_model::num;

use crate::list::galley;
use crate::theme;

fn focus_ring(ui: &Ui, r: Rect, radius: u8) {
    let pal = theme::palette(ui.ctx());
    ui.painter().rect_stroke(
        r.expand(1.5),
        CornerRadius::same(radius + 2),
        Stroke::new(2.0, pal.accent_b),
        egui::StrokeKind::Outside,
    );
}

/// Height of a [`tabs`] strip.
pub const TABS_H: f32 = 36.0;

/// A tab strip: labels with an accent underline under the current one and a
/// hairline across the width. Left/Right switch tabs while one has focus. Returns
/// true when the tab changed.
pub fn tabs(ui: &mut Ui, id: &str, current: &mut usize, labels: &[&str]) -> bool {
    let pal = theme::palette(ui.ctx());
    let (strip, _) = ui.allocate_exact_size(vec2(ui.available_width(), TABS_H), Sense::hover());
    ui.painter().hline(
        strip.x_range(),
        strip.bottom() - 0.5,
        Stroke::new(1.0, pal.hairline),
    );
    let mut x = strip.left();
    let mut changed = false;
    let mut focus_moved = None;
    for (i, label) in labels.iter().enumerate() {
        let on = i == *current;
        let font = if on {
            theme::font_bold(theme::BODY)
        } else {
            theme::font(theme::BODY)
        };
        let g = galley(ui.painter(), *label, font.clone(), pal.text, 300.0);
        let r = Rect::from_min_size(
            pos2(x, strip.top()),
            vec2(g.size().x + 2.0 * theme::SP3, TABS_H),
        );
        let resp = ui.interact(r, ui.id().with((id, i)), Sense::click());
        if resp.clicked() && !on {
            *current = i;
            changed = true;
        }
        if resp.has_focus() {
            let left = ui.input(|inp| inp.key_pressed(Key::ArrowLeft));
            let right = ui.input(|inp| inp.key_pressed(Key::ArrowRight));
            if left && i > 0 {
                focus_moved = Some(i - 1);
            } else if right && i + 1 < labels.len() {
                focus_moved = Some(i + 1);
            }
        }
        let color = if on || resp.hovered() {
            pal.text
        } else {
            pal.text2
        };
        let g = galley(ui.painter(), *label, font, color, 300.0);
        ui.painter().galley(
            pos2(
                r.center().x - g.size().x / 2.0,
                r.center().y - g.size().y / 2.0 - 1.0,
            ),
            g,
            color,
        );
        if on {
            let u = Rect::from_min_max(
                pos2(r.left() + theme::SP2, r.bottom() - 2.5),
                pos2(r.right() - theme::SP2, r.bottom()),
            );
            ui.painter()
                .rect_filled(u, CornerRadius::same(1), pal.accent_b);
        }
        if resp.has_focus() {
            focus_ring(ui, r.shrink2(vec2(2.0, 5.0)), theme::RADIUS_ITEM);
        }
        resp.widget_info(|| WidgetInfo::selected(WidgetType::Button, true, on, *label));
        x = r.right() + theme::SP1;
    }
    if let Some(i) = focus_moved {
        *current = i;
        changed = true;
        ui.memory_mut(|m| m.request_focus(ui.id().with((id, i))));
    }
    changed
}

/// A round radio button with a label; the whole row is clickable.
pub fn radio(ui: &mut Ui, on: bool, label: &str) -> Response {
    let pal = theme::palette(ui.ctx());
    let g = galley(
        ui.painter(),
        label,
        theme::font(theme::BODY),
        pal.text,
        600.0,
    );
    let d = 18.0;
    let (rect, resp) = ui.allocate_exact_size(
        vec2(d + theme::SP2 + g.size().x, d.max(g.size().y) + 6.0),
        Sense::click(),
    );
    let c = pos2(rect.left() + d / 2.0, rect.center().y);
    if on {
        ui.painter().circle_filled(c, d / 2.0, pal.primary);
        ui.painter().circle_filled(c, d / 2.0 - 5.0, Color32::WHITE);
    } else {
        let fill = if resp.hovered() {
            pal.button_hover
        } else {
            pal.bg_sunken
        };
        ui.painter().circle(
            c,
            d / 2.0 - 0.5,
            fill,
            Stroke::new(1.0, pal.text2.gamma_multiply(0.7)),
        );
    }
    if resp.has_focus() {
        ui.painter()
            .circle_stroke(c, d / 2.0 + 2.5, Stroke::new(2.0, pal.accent_b));
    }
    ui.painter().galley(
        pos2(
            c.x + d / 2.0 + theme::SP2,
            rect.center().y - g.size().y / 2.0,
        ),
        g,
        pal.text,
    );
    resp.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, true, on, label));
    resp
}

/// A small toggle button (like a weekday) that shows its on/off state.
pub fn chip(ui: &mut Ui, on: bool, label: &str, enabled: bool) -> Response {
    let pal = theme::palette(ui.ctx());
    let font = theme::font(theme::BODY);
    let g = galley(ui.painter(), label, font.clone(), pal.text, 200.0);
    let w = (g.size().x + 2.0 * theme::SP3).max(48.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, theme::CONTROL_H - 4.0), sense);
    let (fill, fg) = match (on, enabled) {
        (_, false) => (pal.button, pal.text2.gamma_multiply(0.6)),
        (true, true) => (pal.primary, Color32::WHITE),
        (false, true) if resp.hovered() => (pal.button_hover, pal.text),
        (false, true) => (pal.button, pal.text),
    };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(theme::RADIUS_CONTROL), fill);
    let g = galley(ui.painter(), label, font, fg, w);
    ui.painter().galley(rect.center() - g.size() / 2.0, g, fg);
    if resp.has_focus() {
        focus_ring(ui, rect, theme::RADIUS_CONTROL);
    }
    resp.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, enabled, on, label));
    resp
}

/// A number field with − and + buttons (a spin button). Up/Down step while the
/// field has focus; typed values are clamped when the field loses focus or on
/// Enter. `pad` shows two digits (times of day). Returns true when the value
/// changed.
pub fn spin(
    ui: &mut Ui,
    id: Id,
    value: &mut u32,
    range: RangeInclusive<u32>,
    pad: bool,
    enabled: bool,
) -> bool {
    spin_h(ui, id, value, range, pad, enabled, theme::CONTROL_H + 4.0)
}

/// [`spin`] with a custom height (native dialogs use push-button height).
pub fn spin_h(
    ui: &mut Ui,
    id: Id,
    value: &mut u32,
    range: RangeInclusive<u32>,
    pad: bool,
    enabled: bool,
    h: f32,
) -> bool {
    let pal = theme::palette(ui.ctx());
    let digits = spin_shown(*range.end(), pad).len().max(2) as f32;
    let field_w = 20.0 + digits * 9.0;
    let btn = h - 4.0;
    let (rect, _) = ui.allocate_exact_size(vec2(field_w + 2.0 * btn, h), Sense::hover());
    let radius = CornerRadius::same(theme::RADIUS_CONTROL);
    let focused = ui.ctx().memory(|m| m.has_focus(id));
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
    let before = *value;
    // Minus and plus on the right, like a GTK spin button.
    let minus = Rect::from_min_size(pos2(rect.right() - 2.0 * btn, rect.top()), vec2(btn, h));
    let plus = Rect::from_min_size(pos2(rect.right() - btn, rect.top()), vec2(btn, h));
    for (r, glyph, delta, name) in [
        (minus, egui_phosphor::regular::MINUS, -1i64, "Decrease"),
        (plus, egui_phosphor::regular::PLUS, 1, "Increase"),
    ] {
        let can = enabled
            && if delta < 0 {
                *value > *range.start()
            } else {
                *value < *range.end()
            };
        if spin_button(ui, r, id.with(name), glyph, name, can) {
            spin_step(value, delta, &range);
        }
    }
    ui.painter().vline(
        minus.left(),
        rect.y_range().shrink(8.0),
        Stroke::new(1.0, pal.hairline),
    );
    let inner = Rect::from_min_max(rect.min, pos2(minus.left(), rect.bottom()))
        .shrink2(vec2(theme::SP2, 0.0));
    spin_text(ui, id, inner, (focused, enabled), value, &range, pad);
    *value != before
}

/// How a spin box writes its number.
fn spin_shown(v: u32, pad: bool) -> String {
    if pad {
        format!("{v:02}")
    } else {
        v.to_string()
    }
}

/// Add `delta`, staying in `range`.
fn spin_step(value: &mut u32, delta: i64, range: &RangeInclusive<u32>) {
    let v = (i64::from(*value) + delta).clamp(i64::from(*range.start()), i64::from(*range.end()));
    *value = num::i64_to_u32(v);
}

/// The minus or plus button of a spin box. Returns whether it was clicked.
fn spin_button(ui: &mut Ui, r: Rect, id: Id, glyph: &str, name: &str, can: bool) -> bool {
    let pal = theme::palette(ui.ctx());
    let radius = CornerRadius::same(theme::RADIUS_CONTROL);
    let resp = ui.interact(r, id, if can { Sense::click() } else { Sense::hover() });
    if can && resp.hovered() {
        ui.painter()
            .rect_filled(r.shrink(3.0), radius, pal.button_hover);
    }
    let c = if can {
        pal.text
    } else {
        pal.text2.gamma_multiply(0.5)
    };
    let g = galley(
        ui.painter(),
        glyph,
        theme::font(theme::ICON_SM),
        c,
        r.width(),
    );
    ui.painter().galley(r.center() - g.size() / 2.0, g, c);
    let clicked = resp.clicked();
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, can, name));
    clicked
}

/// The number of a spin box as text. What is typed waits in memory while the
/// field has focus, and counts when you leave it or press Enter.
fn spin_text(
    ui: &mut Ui,
    id: Id,
    inner: Rect,
    (focused, enabled): (bool, bool),
    value: &mut u32,
    range: &RangeInclusive<u32>,
    pad: bool,
) {
    let buf_id = id.with("buf");
    let mut text: String = if focused {
        ui.ctx()
            .data(|d| d.get_temp::<String>(buf_id))
            .unwrap_or_else(|| spin_shown(*value, pad))
    } else {
        spin_shown(*value, pad)
    };
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    if !enabled {
        child.disable();
    }
    let resp = child.add(
        egui::TextEdit::singleline(&mut text)
            .id(id)
            .font(theme::font(theme::BODY))
            .frame(egui::Frame::NONE)
            .margin(egui::Margin::ZERO)
            .horizontal_align(Align::Center)
            .vertical_align(Align::Center)
            .char_limit(6)
            .desired_width(inner.width()),
    );
    if resp.has_focus() {
        let (up, down) = ui.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown)));
        if up || down {
            spin_step(value, if up { 1 } else { -1 }, range);
            text = spin_shown(*value, pad);
        }
        ui.ctx().data_mut(|d| d.insert_temp(buf_id, text.clone()));
    }
    if resp.lost_focus() || (resp.has_focus() && ui.input(|i| i.key_pressed(Key::Enter))) {
        if let Ok(v) = text.trim().parse::<u32>() {
            *value = v.clamp(*range.start(), *range.end());
        }
        ui.ctx().data_mut(|d| d.remove::<String>(buf_id));
    }
}

/// A time of day as two spin boxes (hours : minutes). Returns true when changed.
pub fn time(ui: &mut Ui, id: Id, hm: &mut (u32, u32), enabled: bool) -> bool {
    let pal = theme::palette(ui.ctx());
    let mut changed = spin(ui, id.with("h"), &mut hm.0, 0..=23, true, enabled);
    ui.label(egui::RichText::new(":").color(pal.text2));
    changed |= spin(ui, id.with("m"), &mut hm.1, 0..=59, true, enabled);
    changed
}

/// Row height of [`nav_item`].
pub const NAV_H: f32 = 34.0;

/// One entry of a side-pane list (Options pages, queues). `badge` is a small glyph
/// drawn on the right.
pub fn nav_item(
    ui: &mut Ui,
    glyph: &str,
    label: &str,
    selected: bool,
    badge: Option<(&str, Color32)>,
) -> Response {
    let pal = theme::palette(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), NAV_H), Sense::click());
    let fill = if selected {
        Some(pal.row_selected)
    } else if resp.hovered() {
        Some(pal.row_hover)
    } else {
        None
    };
    if let Some(f) = fill {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(theme::RADIUS_ITEM), f);
    }
    let fg = if selected { pal.text } else { pal.text2 };
    let gi = galley(ui.painter(), glyph, theme::font(theme::ICON_SM), fg, 30.0);
    ui.painter().galley(
        pos2(
            rect.left() + theme::SP2,
            rect.center().y - gi.size().y / 2.0,
        ),
        gi,
        fg,
    );
    let bw = if badge.is_some() { 22.0 } else { 0.0 };
    let tx = rect.left() + theme::SP2 + 22.0 + theme::SP1;
    let font = if selected {
        theme::font_bold(theme::BODY)
    } else {
        theme::font(theme::BODY)
    };
    let g = galley(
        ui.painter(),
        label,
        font,
        pal.text,
        rect.right() - tx - bw - theme::SP2,
    );
    ui.painter()
        .galley(pos2(tx, rect.center().y - g.size().y / 2.0), g, pal.text);
    if let Some((b, c)) = badge {
        let gb = galley(ui.painter(), b, theme::font(theme::ICON_SM - 2.0), c, 30.0);
        ui.painter().galley(
            pos2(
                rect.right() - theme::SP2 - gb.size().x,
                rect.center().y - gb.size().y / 2.0,
            ),
            gb,
            c,
        );
    }
    if resp.has_focus() {
        focus_ring(ui, rect.shrink(1.0), theme::RADIUS_ITEM);
    }
    resp.widget_info(|| WidgetInfo::selected(WidgetType::SelectableLabel, true, selected, label));
    resp
}

/// A bold group heading inside a settings page.
pub fn group(ui: &mut Ui, text: &str) {
    let pal = theme::palette(ui.ctx());
    ui.add_space(theme::SP1);
    ui.label(
        egui::RichText::new(text)
            .font(theme::font_bold(theme::BODY))
            .color(pal.text),
    );
    ui.add_space(theme::SP1);
}

/// A short problem with what was typed (like a bad date), under the control.
pub fn problem(ui: &mut Ui, indent: f32, text: &str) {
    let pal = theme::palette(ui.ctx());
    ui.horizontal(|ui| {
        ui.add_space(indent);
        ui.label(
            egui::RichText::new(text)
                .size(theme::SMALL)
                .color(pal.error),
        );
    });
}

/// A small "i" icon that explains the control next to it in a tooltip (the one
/// way to explain things in the UI: no loose hint text). Keep `text` short and
/// plain.
pub fn info(ui: &mut Ui, text: &str) -> Response {
    let pal = theme::palette(ui.ctx());
    let r = ui.add(
        egui::Label::new(
            egui::RichText::new(egui_phosphor::regular::INFO)
                .size(theme::ICON_SM)
                .color(pal.text2),
        )
        .selectable(false)
        .sense(Sense::hover()),
    );
    let t = text.to_string();
    r.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, format!("Info: {t}")));
    r.on_hover_ui(|ui| {
        ui.set_max_width(320.0);
        ui.label(text);
    })
}

/// A horizontal row as tall as a text field from the start, so short items
/// (labels, check boxes) placed before a spin box or field line up with it.
pub fn line<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.horizontal(|ui| {
        let gap = ui.spacing().item_spacing.x;
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.allocate_exact_size(vec2(0.0, theme::CONTROL_H + 4.0), Sense::hover());
        ui.spacing_mut().item_spacing.x = gap;
        add(ui)
    })
    .inner
}

/// A form row with a folder field and a Browse button at its right edge. Returns
/// the field's response and whether Browse was clicked.
/// A labelled text field with an "i" icon after it.
pub fn field_info_row(
    ui: &mut Ui,
    label: &str,
    id: Id,
    text: &mut String,
    hint: &str,
    info_text: &str,
) -> Response {
    super::controls::row_with_id(ui, label, |ui, lid| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            info(ui, info_text);
            super::controls::field(ui, id, text, hint).labelled_by(lid)
        })
        .inner
    })
}

/// The info text for a checksum field that holds a checksum the server offered
/// (`source` "server" or "checksum-file").
pub fn server_checksum_info(source: ChecksumSource) -> &'static str {
    if source == ChecksumSource::ChecksumFile {
        "rdm found this checksum in a checksum file next to the download on the \
         server. When the download finishes, rdm checks the file with it.\n\n\
         If the website shows a different checksum, paste that one here instead."
    } else {
        "The server sent this checksum with the file. When the download finishes, \
         rdm checks the file with it.\n\n\
         If the website shows a different checksum, paste that one here instead."
    }
}

/// What to say about a download's checksum, if it has one.
pub fn checksum_state(it: &rdm_ipc::api::ItemView) -> Option<String> {
    let c = it.checksum.as_deref()?;
    let kind = rdm_ipc::text::checksum_kind(c).unwrap_or("Checksum");
    let kind = match it.checksum_source {
        Some(ChecksumSource::ChecksumFile) => format!("{kind} from a checksum file"),
        Some(ChecksumSource::Server) => format!("{kind} from the server"),
        None => kind.to_string(),
    };
    Some(match it.verified {
        Some(true) => format!("{kind}: the file matches"),
        Some(false) => format!("{kind}: the file doesn't match"),
        None if it.status == rdm_ipc::api::ItemStatus::Completed => {
            format!("{kind}: checking...")
        }
        None => format!("{kind}: checked when the download finishes"),
    })
}

/// The hex part of a stored checksum ("sha-256:9f0a" gives "9f0a").
pub fn checksum_hex(stored: &str) -> &str {
    stored.split_once(':').map_or(stored, |(_, h)| h)
}

/// The info text for checksum fields.
pub const CHECKSUM_INFO: &str = "Some download pages show a code next to the file, \
     called MD5, SHA-1 or SHA-256. Paste it here. When the download finishes, rdm uses it \
     to make sure the file is complete and not damaged.";

pub fn folder_row(
    ui: &mut Ui,
    label: &str,
    id: Id,
    text: &mut String,
    hint: &str,
    can_browse: bool,
    info_text: Option<&str>,
) -> (Response, bool) {
    super::controls::row_with_id(ui, label, |ui, lid| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some(t) = info_text {
                info(ui, t);
            }
            let browse = super::controls::button(
                ui,
                "Browse...",
                super::controls::Kind::Secondary,
                can_browse,
            )
            .clicked();
            let r = super::controls::field(ui, id, text, hint).labelled_by(lid);
            (r, browse)
        })
        .inner
    })
}
