//! Classic desktop controls for dialog windows, so they feel like a native app
//! and not like a website:
//! notebook tabs attached to a framed page, group boxes, bordered push buttons of
//! normal height, a sunken progress bar, "Label:" rows. Sizes follow desktop
//! toolkits (30 px buttons, 4 px corners, 1 px borders) rather than web pills.

use egui::{
    Align, Color32, CornerRadius, Frame, Id, Key, Layout, Margin, Rect, Response, Sense, Stroke,
    StrokeKind, Ui, UiBuilder, WidgetInfo, WidgetType, pos2, vec2,
};

use crate::list::galley;
use crate::theme::{self, Palette};

/// Push button / combo box height.
pub const BUTTON_H: f32 = 30.0;
/// Corner radius of controls and frames.
pub const RADIUS: u8 = 4;
/// Label column of [`row`].
pub const LABEL_W: f32 = 118.0;
/// Height of a [`row`].
pub const ROW_H: f32 = 24.0;
/// Tab strip height of [`notebook`].
pub const TAB_H: f32 = 30.0;

/// The frame/border colour: stronger than the list hairline so frames read.
pub fn border(p: &Palette) -> Color32 {
    theme::lerp(p.hairline, p.text2, 0.28)
}

/// Page background inside notebooks and group boxes.
pub fn page(p: &Palette) -> Color32 {
    p.bg_card
}

fn ring(ui: &Ui, r: Rect) {
    let p = theme::palette(ui.ctx());
    ui.painter().rect_stroke(
        r.expand(2.0),
        CornerRadius::same(RADIUS + 2),
        Stroke::new(2.0, p.accent_b),
        StrokeKind::Outside,
    );
}

/// A push button. `default` = the dialog's default action (accent fill).
pub fn button(ui: &mut Ui, text: &str, default: bool, enabled: bool) -> Response {
    let p = theme::palette(ui.ctx());
    let font = theme::font(theme::BODY);
    let g = galley(ui.painter(), text, font.clone(), p.text, 400.0);
    let w = (g.size().x + 2.0 * theme::SP4).max(92.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, BUTTON_H), sense);
    let hover = enabled && resp.hovered();
    let down = enabled && resp.is_pointer_button_down_on();
    let (mut fill, fg, edge) = match (default, enabled) {
        (_, false) => (p.button, p.text2.gamma_multiply(0.6), border(p)),
        (true, true) => (
            p.primary,
            Color32::WHITE,
            theme::lerp(p.primary, Color32::BLACK, 0.25),
        ),
        (false, true) => (p.button, p.text, border(p)),
    };
    if hover {
        fill = if default {
            theme::lerp(fill, Color32::WHITE, 0.10)
        } else {
            p.button_hover
        };
    }
    if down {
        fill = theme::lerp(fill, Color32::BLACK, 0.08);
    }
    let r = CornerRadius::same(RADIUS);
    ui.painter()
        .rect(rect, r, fill, Stroke::new(1.0, edge), StrokeKind::Inside);
    if resp.has_focus() {
        ring(ui, rect);
    }
    let g = galley(ui.painter(), text, font, fg, w);
    ui.painter().galley(rect.center() - g.size() / 2.0, g, fg);
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, text));
    resp
}

/// A "Label:" + value line. The value is selectable-looking primary text, elided
/// with a tooltip when it doesn't fit.
pub fn row(ui: &mut Ui, label: &str, value: &str) -> Response {
    row_colored(ui, label, value, None)
}

pub fn row_colored(ui: &mut Ui, label: &str, value: &str, color: Option<Color32>) -> Response {
    let p = theme::palette(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
    let lg = galley(
        ui.painter(),
        label,
        theme::font(theme::BODY),
        p.text2,
        LABEL_W,
    );
    ui.painter().galley(
        pos2(r.left(), r.center().y - lg.size().y / 2.0),
        lg,
        p.text2,
    );
    let x = r.left() + LABEL_W + theme::SP2;
    let c = color.unwrap_or(p.text);
    let g = galley(
        ui.painter(),
        value,
        theme::font(theme::BODY),
        c,
        r.right() - x,
    );
    let elided = g.elided;
    ui.painter()
        .galley(pos2(x, r.center().y - g.size().y / 2.0), g, c);
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, format!("{label} {value}")));
    if elided {
        resp.on_hover_text(value)
    } else {
        resp
    }
}

/// A notebook: a strip of tabs attached to a framed page. Left/Right switch tabs
/// while one has focus; Ctrl+Tab / Ctrl+Shift+Tab switch from anywhere in the
/// window when `keys` is set. `page_h` fixes the page height (`None` = content).
pub fn notebook<R>(
    ui: &mut Ui,
    id: &str,
    current: &mut usize,
    labels: &[&str],
    page_h: Option<f32>,
    keys: bool,
    body: impl FnOnce(&mut Ui, usize) -> R,
) -> R {
    let p = theme::palette(ui.ctx());
    let edge = border(p);
    let full = ui.available_width();
    let (strip, _) = ui.allocate_exact_size(vec2(full, TAB_H), Sense::hover());
    if keys {
        let (fwd, back) = ui.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::CTRL, Key::Tab),
                i.consume_key(egui::Modifiers::CTRL | egui::Modifiers::SHIFT, Key::Tab),
            )
        });
        if fwd {
            *current = (*current + 1) % labels.len();
        } else if back {
            *current = (*current + labels.len() - 1) % labels.len();
        }
    }
    let mut x = strip.left();
    let mut active_rect = None;
    let mut focus_to = None;
    for (i, label) in labels.iter().enumerate() {
        let on = i == *current;
        let font = theme::font(theme::BODY);
        let g = galley(ui.painter(), *label, font.clone(), p.text, 300.0);
        let w = g.size().x + 2.0 * theme::SP4;
        let r = if on {
            Rect::from_min_max(pos2(x, strip.top()), pos2(x + w, strip.bottom() + 1.0))
        } else {
            Rect::from_min_max(pos2(x, strip.top() + 3.0), pos2(x + w, strip.bottom()))
        };
        let resp = ui.interact(r, ui.id().with((id, i)), Sense::click());
        if resp.clicked() {
            *current = i;
        }
        if resp.has_focus() {
            let (l, rt) = ui.input(|inp| {
                (
                    inp.key_pressed(Key::ArrowLeft),
                    inp.key_pressed(Key::ArrowRight),
                )
            });
            if l && i > 0 {
                focus_to = Some(i - 1);
            } else if rt && i + 1 < labels.len() {
                focus_to = Some(i + 1);
            }
        }
        let fill = if on {
            page(p)
        } else if resp.hovered() {
            p.button_hover
        } else {
            p.button
        };
        let cr = CornerRadius {
            nw: RADIUS,
            ne: RADIUS,
            sw: 0,
            se: 0,
        };
        ui.painter().rect_filled(r, cr, fill);
        ui.painter()
            .rect_stroke(r, cr, Stroke::new(1.0, edge), StrokeKind::Inside);
        if on {
            active_rect = Some(r);
            // Accent line on top of the current tab.
            let top = Rect::from_min_max(
                pos2(r.left() + 1.0, r.top()),
                pos2(r.right() - 1.0, r.top() + 2.0),
            );
            ui.painter().rect_filled(
                top,
                CornerRadius {
                    nw: RADIUS,
                    ne: RADIUS,
                    sw: 0,
                    se: 0,
                },
                p.accent_b,
            );
        }
        let fg = if on { p.text } else { p.text2 };
        let g = galley(ui.painter(), *label, font, fg, 300.0);
        ui.painter()
            .galley(r.center() - g.size() / 2.0 + vec2(0.0, 0.5), g, fg);
        if resp.has_focus() {
            ring(ui, r.shrink(3.0));
        }
        resp.widget_info(|| WidgetInfo::selected(WidgetType::Button, true, on, *label));
        x += w - 1.0;
    }
    if let Some(i) = focus_to {
        *current = i;
        ui.memory_mut(|m| m.request_focus(ui.id().with((id, i))));
    }
    // The page: a frame whose top edge has a gap under the current tab.
    let top = ui.cursor().top();
    let inner_margin = theme::SP3;
    let current_tab = *current;
    let resp = Frame::NONE
        .fill(page(p))
        .inner_margin(Margin::same(inner_margin as i8))
        .corner_radius(CornerRadius {
            nw: 0,
            ne: RADIUS,
            sw: RADIUS,
            se: RADIUS,
        })
        .show(ui, |ui| {
            ui.set_width(full - 2.0 * inner_margin);
            if let Some(h) = page_h {
                ui.set_height(h - 2.0 * inner_margin);
            }
            body(ui, current_tab)
        });
    let page_rect = resp.response.rect;
    let pr = Rect::from_min_max(pos2(page_rect.left(), top), page_rect.max);
    ui.painter().rect_stroke(
        pr,
        CornerRadius {
            nw: 0,
            ne: RADIUS,
            sw: RADIUS,
            se: RADIUS,
        },
        Stroke::new(1.0, edge),
        StrokeKind::Inside,
    );
    if let Some(a) = active_rect {
        ui.painter().hline(
            (a.left() + 1.0)..=(a.right() - 1.0),
            pr.top() + 0.5,
            Stroke::new(1.5, page(p)),
        );
    }
    resp.inner
}

/// A group box: a 1 px frame with the title set into its top edge.
pub fn group<R>(ui: &mut Ui, title: &str, body: impl FnOnce(&mut Ui) -> R) -> R {
    let p = theme::palette(ui.ctx());
    let tg = galley(
        ui.painter(),
        title,
        theme::font_bold(theme::SMALL + 0.5),
        p.text,
        400.0,
    );
    let th = tg.size().y;
    ui.add_space(th / 2.0);
    let top = ui.cursor().top();
    let resp = Frame::NONE
        .inner_margin(Margin {
            left: theme::SP3 as i8,
            right: theme::SP3 as i8,
            top: (th / 2.0 + theme::SP2) as i8,
            bottom: theme::SP3 as i8,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui)
        });
    let r = Rect::from_min_max(pos2(resp.response.rect.left(), top), resp.response.rect.max);
    ui.painter().rect_stroke(
        r,
        CornerRadius::same(RADIUS),
        Stroke::new(1.0, border(p)),
        StrokeKind::Inside,
    );
    // Title over the top edge, on the page colour.
    let tx = r.left() + theme::SP3 - 4.0;
    let bg = Rect::from_min_size(pos2(tx, top - th / 2.0), vec2(tg.size().x + 8.0, th));
    ui.painter().rect_filled(bg, 0.0, ui.visuals().panel_fill);
    ui.painter()
        .galley(pos2(tx + 4.0, top - th / 2.0), tg, p.text);
    resp.inner
}

/// A sunken progress bar: 1 px border, inset track, solid accent fill (state
/// colours as in the segment bar). `frac` = None draws an empty track.
pub fn progress(ui: &mut Ui, rect: Rect, frac: Option<f32>, fill: Color32) {
    let p = theme::palette(ui.ctx());
    let r = CornerRadius::same(RADIUS - 1);
    ui.painter().rect(
        rect,
        r,
        p.bg_sunken,
        Stroke::new(1.0, border(p)),
        StrokeKind::Inside,
    );
    if let Some(f) = frac.filter(|f| *f > 0.0) {
        let inner = rect.shrink(2.0);
        let w = (inner.width() * f.clamp(0.0, 1.0)).max(2.0);
        let fr = Rect::from_min_size(inner.min, vec2(w, inner.height()));
        ui.painter()
            .rect_filled(fr, CornerRadius::same(RADIUS - 2), fill);
        // A soft highlight on the upper half, like a desktop progress bar.
        let hl = Rect::from_min_size(fr.min, vec2(fr.width(), fr.height() * 0.45));
        ui.painter().rect_filled(
            hl,
            CornerRadius {
                nw: RADIUS - 2,
                ne: RADIUS - 2,
                sw: 0,
                se: 0,
            },
            Color32::from_white_alpha(28),
        );
    }
}

/// A combo box `BUTTON_H` tall with a border; `add` fills the pop-up (menu items).
pub fn combo(
    ui: &mut Ui,
    id_salt: &str,
    current: &str,
    width: f32,
    enabled: bool,
    add: impl FnOnce(&mut Ui),
) {
    let p = theme::palette(ui.ctx());
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(width, BUTTON_H), sense);
    let fill = if enabled && resp.hovered() {
        p.button_hover
    } else {
        p.button
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(RADIUS),
        fill,
        Stroke::new(1.0, border(p)),
        StrokeKind::Inside,
    );
    let fg = if enabled {
        p.text
    } else {
        p.text2.gamma_multiply(0.6)
    };
    let caret = galley(
        ui.painter(),
        egui_phosphor::regular::CARET_DOWN,
        theme::font(theme::ICON_SM - 3.0),
        fg,
        20.0,
    );
    let cx = rect.right() - theme::SP2 - caret.size().x;
    ui.painter()
        .galley(pos2(cx, rect.center().y - caret.size().y / 2.0), caret, fg);
    let g = galley(
        ui.painter(),
        current,
        theme::font(theme::BODY),
        fg,
        cx - rect.left() - theme::SP3,
    );
    ui.painter().galley(
        pos2(
            rect.left() + theme::SP2 + 2.0,
            rect.center().y - g.size().y / 2.0,
        ),
        g,
        fg,
    );
    if resp.has_focus() {
        ring(ui, rect);
    }
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::ComboBox, enabled, id_salt));
    if enabled {
        egui::Popup::menu(&resp)
            .style(crate::widgets::menu::style())
            .width(width)
            .show(|ui| {
                ui.set_min_width(width - 12.0);
                add(ui)
            });
    }
}

/// A child Ui over `rect` laid out top-down.
pub fn area(ui: &mut Ui, rect: Rect) -> Ui {
    ui.new_child(
        UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::top_down(Align::Min)),
    )
}

/// Stable id helper.
pub fn id(s: &str) -> Id {
    Id::new(("native", s))
}
