//! The menu bar at the top of the window.
//!
//! Works like a desktop menu bar: a click on a title opens its menu, and
//! while a menu is open, moving the pointer to another title opens that one
//! instead. The highlight behind the titles slides to the new title, and a
//! menu that opens from nothing drops into place by a few pixels as it fades
//! in. Switching between open menus doesn't drop, so it stays quick.
//!
//! The menus are egui popups with the menu config, so submenus, keyboard use
//! and "close on click" work as in any egui menu. Escape closes the open menu.

use egui::containers::menu::MenuConfig;
use egui::{
    Button, Color32, Context, Id, Popup, PopupCloseBehavior, Rect, Response, Shape, Ui,
    UiStackInfo, emath::easing, layers::ShapeIdx,
};

use super::menu;

/// How long the highlight takes to slide to another title, in seconds.
const SLIDE: f32 = 0.12;
/// How long a menu takes to drop into place, in seconds.
const DROP: f32 = 0.14;
/// How far above its place a menu starts, in points.
const DROP_BY: f32 = 5.0;

/// What the bar remembers between frames.
#[derive(Debug, Clone, Copy, Default)]
struct Memory {
    /// The menu open at the end of the last frame.
    open: Option<Id>,
    /// When a menu opened while none was open (seconds, egui time).
    dropped_at: f64,
}

/// One frame of the menu bar: call [`Bar::menu`] for each title, then
/// [`Bar::end`].
#[derive(Debug)]
pub struct Bar {
    id: Id,
    last: Memory,
    now: Memory,
    /// Where the highlight goes, painted below the titles.
    highlight: ShapeIdx,
    /// The open title's rect, else the hovered one's.
    open_rect: Option<Rect>,
    hovered_rect: Option<Rect>,
}

impl Bar {
    pub fn begin(ui: &mut Ui, id_salt: &str) -> Self {
        let id = ui.id().with(id_salt);
        let last: Memory = ui.ctx().data(|d| d.get_temp(id)).unwrap_or_default();
        // A menu closed by a click elsewhere or Escape: forget it.
        let mut last = Memory {
            open: last.open.filter(|p| Popup::is_id_open(ui.ctx(), *p)),
            ..last
        };
        // Escape closes the open menu (and does nothing else).
        if let Some(open) = last.open
            && ui
                .ctx()
                .input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            Popup::close_id(ui.ctx(), open);
            last.open = None;
        }
        Self {
            id,
            last,
            now: Memory {
                open: None,
                dropped_at: last.dropped_at,
            },
            highlight: ui.painter().add(Shape::Noop),
            open_rect: None,
            hovered_rect: None,
        }
    }

    /// A title and its menu.
    pub fn menu(&mut self, ui: &mut Ui, title: &str, content: impl FnOnce(&mut Ui)) {
        // A framed button keeps its padding; its own backgrounds are cleared,
        // since the sliding highlight paints the hover and the open title.
        let response = ui
            .scope(|ui| {
                let w = &mut ui.visuals_mut().widgets;
                for v in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
                    v.weak_bg_fill = Color32::TRANSPARENT;
                    v.bg_fill = Color32::TRANSPARENT;
                    v.bg_stroke = egui::Stroke::NONE;
                }
                ui.add(Button::new(title))
            })
            .inner;
        let ctx = ui.ctx().clone();
        let popup = Popup::default_response_id(&response);
        if self.last.open.is_some_and(|p| p != popup)
            && response.hovered()
            && !Popup::is_id_open(&ctx, popup)
        {
            // Another menu is open: this one takes its place.
            Popup::open_id(&ctx, popup);
        }
        let was_open = Popup::is_id_open(&ctx, popup);
        let config = MenuConfig::new()
            .style(menu::style())
            .close_behavior(PopupCloseBehavior::CloseOnClick);
        let gap = self.drop_gap(&ctx, popup, was_open, &response);
        Popup::menu(&response)
            .close_behavior(config.close_behavior)
            .style(config.style.clone())
            .info(
                UiStackInfo::new(egui::UiKind::Menu)
                    .with_tag_value(MenuConfig::MENU_CONFIG_TAG, config),
            )
            .gap(gap)
            .show(content);
        if Popup::is_id_open(&ctx, popup) {
            self.now.open = Some(popup);
            self.open_rect = Some(response.rect);
        } else if response.hovered() {
            self.hovered_rect = Some(response.rect);
        }
    }

    /// The gap below the title: from `-DROP_BY` to 0 while a menu drops in.
    fn drop_gap(&mut self, ctx: &Context, popup: Id, open: bool, response: &Response) -> f32 {
        let now = ctx.input(|i| i.time);
        // Opened from nothing this frame (by a click): start the drop.
        if self.last.open.is_none() && (open || response.clicked()) {
            self.now.dropped_at = now;
        }
        let age = rdm_model::num::f64_to_f32(now - self.now.dropped_at);
        if self.last.open.is_some_and(|p| p != popup) || age >= DROP {
            return 0.0;
        }
        ctx.request_repaint();
        -DROP_BY * (1.0 - easing::cubic_out(age / DROP))
    }

    /// Paint the highlight and remember the open menu.
    pub fn end(self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let visuals = &ui.visuals().widgets;
        let target = self.open_rect.or(self.hovered_rect);
        let (fill, radius) = (visuals.hovered.weak_bg_fill, visuals.hovered.corner_radius);
        // Slide only from one open menu to the next; elsewhere it jumps, as
        // a plain hover does.
        let switching = self.last.open.is_some() && self.now.open.is_some();
        let time = if switching { SLIDE } else { 0.0 };
        if let Some(r) = target {
            let left = ctx.animate_value_with_time(self.id.with("left"), r.left(), time);
            let right = ctx.animate_value_with_time(self.id.with("right"), r.right(), time);
            let rect = Rect::from_x_y_ranges(left..=right, r.y_range());
            ui.painter()
                .set(self.highlight, Shape::rect_filled(rect, radius, fill));
        }
        ctx.data_mut(|d| d.insert_temp(self.id, self.now));
    }
}
