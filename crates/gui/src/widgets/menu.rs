//! Menu building blocks: one item height, one icon column,
//! shortcuts right-aligned, a rounded hover fill. Used by the menu bar, context
//! menus and the column chooser so every popup looks and measures the same.

use egui::{
    Color32, CornerRadius, Response, Sense, Stroke, Ui, Vec2, WidgetInfo, WidgetType, pos2, vec2,
};
use egui_phosphor::regular as icon;

use crate::list::galley;
use crate::theme;

/// Leading column: what sits left of the label.
#[derive(Debug, Clone, Copy)]
pub enum Lead<'a> {
    None,
    Icon(&'a str),
    /// A check mark when true, blank when false (toggles).
    Check(bool),
    /// A dot when true (one-of-many choices).
    Radio(bool),
}

const ICON_COL: f32 = 28.0;
const SHORTCUT_GAP: f32 = 28.0;
const MENU_MAX_W: f32 = 460.0;

/// Style for menu popups (and the menu bar's own titles).
pub fn style() -> egui::style::StyleModifier {
    egui::style::StyleModifier::from(|s: &mut egui::Style| {
        s.spacing.item_spacing = vec2(0.0, 2.0);
        s.spacing.button_padding = vec2(theme::SP3, theme::SP1 + 2.0);
        s.visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        s.visuals.widgets.inactive.bg_fill = Color32::TRANSPARENT;
    })
}

fn paint_item(
    ui: &Ui,
    rect: egui::Rect,
    resp: &Response,
    enabled: bool,
    lead: Lead<'_>,
    label: &str,
    trailing: Option<&str>,
) {
    let pal = theme::palette(ui.ctx());
    let painter = ui.painter_at(rect);
    let hot = enabled && (resp.hovered() || resp.has_focus());
    if hot {
        painter.rect_filled(rect, CornerRadius::same(theme::RADIUS_ITEM), pal.menu_hover);
    }
    let fg = if enabled {
        pal.text
    } else {
        pal.text2.gamma_multiply(0.6)
    };
    let dim = if enabled {
        pal.text2
    } else {
        pal.text2.gamma_multiply(0.6)
    };
    let cy = rect.center().y;
    let ix = rect.left() + theme::SP2 + 2.0;
    match lead {
        Lead::None => {}
        Lead::Icon(g) => {
            let gg = galley(&painter, g, theme::font(theme::ICON_SM), dim, ICON_COL);
            painter.galley(pos2(ix, cy - gg.size().y / 2.0), gg, dim);
        }
        Lead::Check(true) => {
            let gg = galley(
                &painter,
                icon::CHECK,
                theme::font(theme::ICON_SM),
                pal.accent_b,
                ICON_COL,
            );
            painter.galley(pos2(ix, cy - gg.size().y / 2.0), gg, pal.accent_b);
        }
        Lead::Radio(true) => {
            painter.circle_filled(pos2(ix + theme::ICON_SM / 2.0, cy), 3.5, pal.accent_b);
        }
        Lead::Check(false) | Lead::Radio(false) => {}
    }
    let lx = rect.left() + theme::SP2 + 2.0 + ICON_COL;
    let lg = galley(
        &painter,
        label,
        theme::font(theme::BODY),
        fg,
        rect.right() - lx,
    );
    painter.galley(pos2(lx, cy - lg.size().y / 2.0), lg, fg);
    if let Some(t) = trailing {
        let tg = galley(&painter, t, theme::font(theme::SMALL), dim, 160.0);
        painter.galley(
            pos2(
                rect.right() - theme::SP3 - tg.size().x,
                cy - tg.size().y / 2.0,
            ),
            tg,
            dim,
        );
    }
}

fn measure(ui: &Ui, label: &str, trailing: Option<&str>) -> f32 {
    let w = |t: &str, size| {
        ui.fonts_mut(|f| {
            f.layout_no_wrap(t.to_string(), theme::font(size), Color32::WHITE)
                .size()
                .x
        })
    };
    let mut x = theme::SP2 + 2.0 + ICON_COL + w(label, theme::BODY) + theme::SP3;
    if let Some(t) = trailing {
        x += SHORTCUT_GAP + w(t, theme::SMALL);
    }
    // Long labels (addresses) are elided rather than widening the menu without end.
    x.clamp(theme::MENU_MIN_W, MENU_MAX_W)
}

fn allocate(ui: &mut Ui, width: f32, enabled: bool) -> (egui::Rect, Response) {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    // Popups lay out top-down justified: asking for our own width lets the widest
    // entry size the menu and the others stretch to it. (Asking for the available
    // width would take the whole screen during the sizing pass.)
    let resp = ui.allocate_response(Vec2::new(width, theme::MENU_ITEM_H), sense);
    (resp.rect, resp)
}

/// A menu entry. Clicking closes the menu (except for check toggles).
pub fn item(
    ui: &mut Ui,
    lead: Lead<'_>,
    label: &str,
    shortcut: Option<&str>,
    enabled: bool,
) -> Response {
    let w = measure(ui, label, shortcut);
    let (rect, resp) = allocate(ui, w, enabled);
    paint_item(ui, rect, &resp, enabled, lead, label, shortcut);
    let kind = match lead {
        Lead::Check(on) | Lead::Radio(on) => {
            let t = if matches!(lead, Lead::Radio(_)) {
                WidgetType::RadioButton
            } else {
                WidgetType::Checkbox
            };
            WidgetInfo::selected(t, enabled, on, label)
        }
        _ => WidgetInfo::labeled(WidgetType::Button, enabled, label),
    };
    resp.widget_info(|| kind.clone());
    // Toggles keep the menu open so several can be flipped in one go.
    if resp.clicked() && !matches!(lead, Lead::Check(_)) {
        ui.close();
    }
    resp
}

/// An entry that opens a submenu to the right on hover/click.
pub fn submenu(ui: &mut Ui, lead: Lead<'_>, label: &str, add: impl FnOnce(&mut Ui)) {
    let w = measure(ui, label, Some(icon::CARET_RIGHT));
    let (rect, resp) = allocate(ui, w, true);
    paint_item(ui, rect, &resp, true, lead, label, Some(icon::CARET_RIGHT));
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, label));
    egui::containers::menu::SubMenu::new()
        .config(egui::containers::menu::MenuConfig::new().style(style()))
        .show(ui, &resp, |ui| {
            ui.set_min_width(theme::MENU_MIN_W);
            add(ui);
        });
}

/// A small caption above a group of entries.
pub fn heading(ui: &mut Ui, text: &str) {
    let pal = theme::palette(ui.ctx());
    let rect = ui.allocate_response(vec2(0.0, 26.0), Sense::hover()).rect;
    let g = galley(
        ui.painter(),
        text.to_uppercase(),
        theme::font(theme::SMALL - 1.0),
        pal.text2,
        rect.width(),
    );
    ui.painter().galley(
        pos2(rect.left() + theme::SP3, rect.bottom() - g.size().y - 4.0),
        g,
        pal.text2,
    );
}

/// A hairline between groups, with even space above and below.
pub fn separator(ui: &mut Ui) {
    let pal = theme::palette(ui.ctx());
    let rect = ui.allocate_response(vec2(0.0, 9.0), Sense::hover()).rect;
    ui.painter().hline(
        rect.x_range().shrink(theme::SP1),
        rect.center().y,
        Stroke::new(1.0, pal.hairline),
    );
}

/// A non-interactive line (like the version in Help).
pub fn note(ui: &mut Ui, text: &str) {
    let pal = theme::palette(ui.ctx());
    let w = measure(ui, text, None);
    let rect = ui.allocate_response(vec2(w, 26.0), Sense::hover()).rect;
    let g = galley(
        ui.painter(),
        text,
        theme::font(theme::SMALL),
        pal.text2,
        rect.width(),
    );
    ui.painter().galley(
        pos2(rect.left() + theme::SP3, rect.center().y - g.size().y / 2.0),
        g,
        pal.text2,
    );
}
