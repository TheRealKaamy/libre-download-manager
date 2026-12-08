//! The list header: sort by a column, move and resize columns, choose which to show.

use egui::{CornerRadius, CursorIcon, Rect, Sense, Stroke, Ui, pos2, vec2};
use egui_phosphor::regular as icon;

use super::text::cell_text;
use super::{HEADER_H, MIN_COL, PAD};
use crate::app::RdmApp;
use crate::store::Col;
use crate::theme::{self, Palette};
use crate::widgets::menu::{self, Lead};

impl RdmApp {
    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    pub(super) fn header(&mut self, ui: &mut Ui, cols: &[(Col, f32, f32)], pal: &Palette) {
        let width = cols.last().map_or(0.0, |c| c.2) - cols.first().map_or(0.0, |c| c.1);
        let (rect, resp) = ui.allocate_exact_size(vec2(width, HEADER_H), Sense::click());
        let painter = ui.painter_at(rect);
        painter.line_segment(
            [
                pos2(rect.left(), rect.bottom() - 0.5),
                pos2(rect.right(), rect.bottom() - 0.5),
            ],
            Stroke::new(1.0, pal.hairline),
        );
        let sort = self.store.sort();
        let font = theme::font(theme::SMALL);
        let mut clicked = None;
        // Right-click anywhere on the header opens the column chooser; the cells sit
        // on top of the header's own response, so collect theirs too.
        let mut any = resp.clone();
        let mut resized: Option<(Col, f32)> = None;
        let mut dragging: Option<(Col, bool)> = None;
        for (i, (c, x0, x1)) in cols.iter().enumerate() {
            let cell = Rect::from_min_max(pos2(*x0, rect.top()), pos2(*x1, rect.bottom()));
            let id = ui.id().with(("hdr", *c));
            let r = ui.interact(cell.shrink2(vec2(3.0, 0.0)), id, Sense::click_and_drag());
            any = any.union(r.clone());
            if r.dragged() || r.drag_stopped() {
                dragging = Some((*c, r.drag_stopped()));
                painter.rect_filled(
                    cell.shrink2(vec2(2.0, 4.0)),
                    CornerRadius::same(theme::RADIUS_CONTROL),
                    pal.row_selected,
                );
            } else if r.hovered() {
                painter.rect_filled(
                    cell.shrink2(vec2(2.0, 4.0)),
                    CornerRadius::same(theme::RADIUS_CONTROL),
                    pal.row_hover,
                );
            }
            if r.clicked() {
                clicked = Some(*c);
            }
            let right = matches!(c, Col::Size | Col::Speed | Col::Eta);
            let mut label = c.title().to_string();
            if sort.col == *c {
                label = if right {
                    format!(
                        "{} {label}",
                        if sort.asc {
                            icon::CARET_UP
                        } else {
                            icon::CARET_DOWN
                        }
                    )
                } else {
                    format!(
                        "{label} {}",
                        if sort.asc {
                            icon::CARET_UP
                        } else {
                            icon::CARET_DOWN
                        }
                    )
                };
            }
            let color = if sort.col == *c { pal.text } else { pal.text2 };
            cell_text(
                &painter,
                cell.shrink2(vec2(PAD, 0.0)),
                label,
                font.clone(),
                color,
                right,
            );
            r.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    true,
                    format!("Sort by {}", c.title()),
                )
            });
            // Resize handle on the right edge (not for the last column).
            if i + 1 < cols.len() && *c != Col::Name {
                let h =
                    Rect::from_min_max(pos2(x1 - 3.0, rect.top()), pos2(x1 + 3.0, rect.bottom()));
                let hr = ui.interact(h, id.with("resize"), Sense::drag());
                if hr.hovered() || hr.dragged() {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                    painter.line_segment(
                        [pos2(*x1, rect.top() + 6.0), pos2(*x1, rect.bottom() - 6.0)],
                        Stroke::new(1.0, pal.accent_b),
                    );
                }
                if hr.dragged() {
                    let w = (x1 - x0 + hr.drag_delta().x).max(MIN_COL);
                    resized = Some((*c, w));
                }
            }
        }
        if let Some((c, w)) = resized {
            self.widths.insert(c, w);
            self.columns_changed();
        }
        // Drag a header to reorder: an accent line marks where it will land.
        if let Some((c, dropped)) = dragging
            && let Some(px) = ui.ctx().pointer_latest_pos()
        {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            let at = cols
                .iter()
                .filter(|x| f32::midpoint(x.1, x.2) < px.x)
                .count();
            let x = cols
                .get(at)
                .map(|x| x.1)
                .or(cols.last().map(|x| x.2))
                .unwrap_or(px.x);
            painter.vline(
                x,
                rect.y_range().shrink(theme::SP1),
                Stroke::new(2.0, pal.accent_b),
            );
            if dropped {
                self.move_column(c, cols, at);
            }
        }
        if let Some(c) = clicked {
            self.store.sort_by(c);
        }
        let mut changed = false;
        egui::Popup::context_menu(&any)
            .style(menu::style())
            .show(|ui| {
                menu::heading(ui, "Columns");
                for c in Col::ALL {
                    if c == Col::Name {
                        continue;
                    }
                    let on = self.columns.contains(&c);
                    let hidden = on && !cols.iter().any(|x| x.0 == c);
                    // Toggling keeps the menu open so several columns can be changed.
                    let r = menu::item(
                        ui,
                        Lead::Check(on),
                        c.title(),
                        hidden.then_some("no room"),
                        true,
                    );
                    if r.clicked() {
                        if on {
                            self.columns.retain(|x| *x != c);
                        } else {
                            let pos = Col::ALL.iter().position(|x| *x == c).unwrap_or(0);
                            let at = self
                                .columns
                                .iter()
                                .position(|x| {
                                    Col::ALL.iter().position(|y| y == x).unwrap_or(0) > pos
                                })
                                .unwrap_or(self.columns.len());
                            self.columns.insert(at, c);
                        }
                        changed = true;
                    }
                }
                menu::separator(ui);
                if menu::item(
                    ui,
                    Lead::Icon(icon::ARROW_COUNTER_CLOCKWISE),
                    "Reset columns",
                    None,
                    true,
                )
                .clicked()
                {
                    self.columns = crate::app::DEFAULT_COLUMNS.to_vec();
                    self.widths.clear();
                    changed = true;
                }
            });
        if changed {
            self.columns_changed();
        }
    }

    /// Move `c` to visible slot `at` (0..=len); hidden columns keep their place.
    pub(super) fn move_column(&mut self, c: Col, cols: &[(Col, f32, f32)], at: usize) {
        let mut vis: Vec<Col> = cols.iter().map(|x| x.0).collect();
        let Some(from) = vis.iter().position(|x| *x == c) else {
            return;
        };
        let to = if at > from { at - 1 } else { at };
        if to == from {
            return;
        }
        vis.remove(from);
        vis.insert(to, c);
        self.columns.retain(|x| *x != c);
        let pos = vis
            .get(to + 1)
            .and_then(|next| self.columns.iter().position(|x| x == next))
            .unwrap_or(self.columns.len());
        self.columns.insert(pos, c);
        self.columns_changed();
    }
}
