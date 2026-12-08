//! The rows of the list (only the visible ones are laid out), their menu, and the empty state.

use egui::{CornerRadius, Rect, Sense, Stroke, Ui, pos2, vec2};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{ItemId, ItemStatus, ItemView, ProgressView, QueueId};

use super::text::{cell_text, two_lines};
use super::{PAD, bar_state, galley, status_text, type_icon};
use crate::app::{Action, Density, RdmApp};
use crate::fmt;
use crate::store::{Col, Shown, View, shown};
use crate::theme::{self, Palette};
use crate::widgets::menu::{self, Lead};
use crate::widgets::segbar::{self, Bar};

impl RdmApp {
    pub(super) fn rows(&mut self, ui: &mut Ui, cols: &[(Col, f32, f32)], pal: &Palette) {
        let row_h = self.row_h();
        let ids: Vec<ItemId> = self.store.index().to_vec();
        if ids.is_empty() {
            self.empty_state(ui, pal);
            return;
        }
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("list-v")
            .auto_shrink([false, false]);
        if self.scroll_to_cursor {
            self.scroll_to_cursor = false;
            if let Some(i) = self.cursor.and_then(|c| ids.iter().position(|x| *x == c)) {
                let (off, h) = self.list_viewport;
                let top = i as f32 * row_h;
                let bottom = top + row_h;
                if top < off {
                    scroll = scroll.vertical_scroll_offset(top);
                } else if h > 0.0 && bottom > off + h {
                    scroll = scroll.vertical_scroll_offset(bottom - h);
                }
            }
        }
        let width = cols.last().map_or(0.0, |c| c.2) - cols.first().map_or(0.0, |c| c.1);
        let out = scroll.show_rows(ui, row_h, ids.len(), |ui, range| {
            for i in range {
                let id = ids[i];
                let Some(it) = self.store.items.get(&id).cloned() else {
                    continue;
                };
                let p = self.store.progress.get(&id).cloned();
                self.row(ui, cols, width, row_h, &it, p.as_ref(), pal);
            }
        });
        self.list_viewport = (out.state.offset.y, out.inner_rect.height());
        // Click on empty space below the rows clears the selection.
        let below = ui.interact(
            ui.available_rect_before_wrap(),
            ui.id().with("below"),
            Sense::click(),
        );
        if below.clicked() {
            self.sel.clear();
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    pub(super) fn row(
        &mut self,
        ui: &mut Ui,
        cols: &[(Col, f32, f32)],
        width: f32,
        row_h: f32,
        it: &ItemView,
        p: Option<&ProgressView>,
        pal: &Palette,
    ) {
        let (rect, resp) = ui.allocate_exact_size(vec2(width, row_h), Sense::click());
        let selected = self.sel.contains(&it.id);
        let painter = ui.painter_at(rect);
        let card = rect.shrink2(vec2(0.0, 2.0));
        let radius = CornerRadius::same(theme::RADIUS_CARD);
        // Flat fills (a desktop list, not cards lifting off a web page).
        if selected {
            painter.rect_filled(card, radius, pal.row_selected);
        } else if resp.hovered() {
            painter.rect_filled(card, radius, pal.row_hover);
        }
        if self.cursor == Some(it.id) && ui.ctx().memory(|m| m.focused().is_none()) && selected {
            // Keyboard cursor: a thin accent edge on the left.
            painter.line_segment(
                [
                    pos2(card.left() + 1.5, card.top() + theme::SP2),
                    pos2(card.left() + 1.5, card.bottom() - theme::SP2),
                ],
                Stroke::new(3.0, pal.accent_b),
            );
        }

        let s = shown(it, p);
        let body = theme::font(theme::BODY);
        let small = theme::font(theme::SMALL);
        let comfy = self.density == Density::Comfortable;
        for (c, x0, x1) in cols {
            let cell =
                Rect::from_min_max(pos2(*x0 + PAD, rect.top()), pos2(*x1 - PAD, rect.bottom()));
            let painter = painter.with_clip_rect(cell.intersect(rect));
            match c {
                Col::Name => {
                    let tx = if comfy {
                        // Type glyph on a soft tile.
                        let tile = Rect::from_min_size(
                            pos2(cell.left(), cell.center().y - 18.0),
                            vec2(36.0, 36.0),
                        );
                        let tile_bg = if selected {
                            theme::lerp(pal.row_selected, pal.text, 0.07)
                        } else {
                            pal.bg_pill
                        };
                        painter.rect_filled(
                            tile,
                            CornerRadius::same(theme::RADIUS_CONTROL + 1),
                            tile_bg,
                        );
                        let g = galley(
                            &painter,
                            type_icon(&it.name),
                            theme::font(theme::ICON),
                            pal.text2,
                            30.0,
                        );
                        painter.galley(tile.center() - g.size() / 2.0, g, pal.text2);
                        Rect::from_min_max(pos2(tile.right() + theme::SP3, cell.top()), cell.max)
                    } else {
                        let ic = Rect::from_min_size(
                            pos2(cell.left(), cell.top()),
                            vec2(theme::ICON + theme::SP2, cell.height()),
                        );
                        cell_text(
                            &painter,
                            ic,
                            type_icon(&it.name),
                            theme::font(theme::ICON_SM),
                            pal.text2,
                            false,
                        );
                        Rect::from_min_max(pos2(ic.right(), cell.top()), cell.max)
                    };
                    if comfy {
                        let (top, bottom) = two_lines(tx);
                        cell_text(&painter, top, &it.name, body.clone(), pal.text, false);
                        let host = url::Url::parse(&it.url)
                            .ok()
                            .and_then(|u| u.host_str().map(str::to_string))
                            .unwrap_or_default();
                        let sub = match &it.category {
                            Some(c) => format!("{host} ({c})"),
                            None => host,
                        };
                        cell_text(&painter, bottom, sub, small.clone(), pal.text2, false);
                    } else {
                        cell_text(&painter, tx, &it.name, body.clone(), pal.text, false);
                    }
                }
                Col::Size => {
                    let t = p
                        .and_then(|p| p.total)
                        .or(it.total)
                        .map(fmt::size)
                        .unwrap_or_default();
                    cell_text(&painter, cell, t, body.clone(), pal.text2, true);
                }
                Col::Progress => {
                    let (done, total, spans): (u64, Option<u64>, &[rdm_ipc::api::Span]) = match p {
                        Some(p) => (p.received, p.total.or(it.total), &p.spans),
                        None => (it.done, it.total, &[]),
                    };
                    let pct = if s == Shown::Completed {
                        Some(100.0)
                    } else {
                        fmt::percent(done, total)
                    };
                    let t = pct.map(|v| format!("{v:.0}%")).unwrap_or_default();
                    let bar = if comfy {
                        // Percentage above a full-width bar.
                        let (top, bottom) = two_lines(cell);
                        cell_text(&painter, top, &t, small.clone(), pal.text2, false);
                        Rect::from_min_size(
                            pos2(cell.left(), bottom.center().y - theme::BAR_H / 2.0),
                            vec2(cell.width(), theme::BAR_H),
                        )
                    } else {
                        let pct_w = 40.0;
                        cell_text(&painter, cell, &t, small.clone(), pal.text2, true);
                        Rect::from_min_size(
                            pos2(cell.left(), cell.center().y - theme::BAR_H / 2.0),
                            vec2((cell.width() - pct_w - theme::SP2).max(10.0), theme::BAR_H),
                        )
                    };
                    segbar::paint(
                        &painter,
                        bar,
                        &Bar {
                            total: if s == Shown::Completed {
                                total.or(Some(1))
                            } else {
                                total
                            },
                            done: if s == Shown::Completed {
                                total.unwrap_or(1)
                            } else {
                                done
                            },
                            spans,
                            state: bar_state(s),
                            ticks: false,
                        },
                        pal,
                    );
                }
                Col::Speed => {
                    let t = if s.is_active() {
                        p.map(|p| fmt::speed(p.speed)).unwrap_or_default()
                    } else {
                        String::new()
                    };
                    cell_text(&painter, cell, t, body.clone(), pal.text, true);
                }
                Col::Eta => {
                    let t = if s.is_active() {
                        p.and_then(|p| p.eta_secs).map(fmt::eta).unwrap_or_default()
                    } else {
                        String::new()
                    };
                    cell_text(&painter, cell, t, body.clone(), pal.text2, true);
                }
                Col::Status => {
                    let st = status_text(it, p, pal);
                    let (line1, line2) = if comfy && st.detail.is_some() {
                        let (a, b) = two_lines(cell);
                        (a, Some(b))
                    } else {
                        (cell, None)
                    };
                    let ic = Rect::from_min_size(
                        line1.min,
                        vec2(theme::ICON_SM + theme::SP2, line1.height()),
                    );
                    cell_text(
                        &painter,
                        ic,
                        st.glyph,
                        theme::font(theme::ICON_SM),
                        st.color,
                        false,
                    );
                    let tx = Rect::from_min_max(pos2(ic.right(), line1.top()), line1.max);
                    let tc = if s == Shown::Downloading {
                        pal.text2
                    } else {
                        st.color
                    };
                    match line2 {
                        Some(l2) => {
                            cell_text(&painter, tx, &st.word, small.clone(), tc, false);
                            if let Some(d) = &st.detail {
                                let l2 = Rect::from_min_max(pos2(tx.left(), l2.top()), l2.max);
                                cell_text(&painter, l2, d, small.clone(), pal.text2, false);
                            }
                        }
                        None => cell_text(&painter, tx, st.line(), small.clone(), tc, false),
                    }
                }
                Col::Queue => {
                    let t = it
                        .queue
                        .and_then(|q| self.store.queue_name(q))
                        .unwrap_or("")
                        .to_string();
                    cell_text(&painter, cell, t, small.clone(), pal.text2, false);
                }
                Col::Added => cell_text(
                    &painter,
                    cell,
                    fmt::relative_date(it.added_unix, &self.now),
                    small.clone(),
                    pal.text2,
                    false,
                ),
                Col::LastTry => {
                    let t = it
                        .last_try_unix
                        .map(|t| fmt::relative_date(t, &self.now))
                        .unwrap_or_default();
                    cell_text(&painter, cell, t, small.clone(), pal.text2, false);
                }
                Col::Description => cell_text(
                    &painter,
                    cell,
                    it.description.clone().unwrap_or_default(),
                    small.clone(),
                    pal.text2,
                    false,
                ),
                Col::Url => cell_text(&painter, cell, &it.url, small.clone(), pal.text2, false),
            }
        }

        let name = it.name.clone();
        resp.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, &name)
        });
        if resp.clicked() {
            let m = ui.input(|i| i.modifiers);
            self.click_row(it.id, m);
        }
        if resp.double_clicked() {
            self.activate(it.id);
        }
        if resp.secondary_clicked() && !selected {
            self.select_only(it.id);
        }
        let resp = if s == Shown::Failed {
            match &it.last_error {
                Some(e) => resp.on_hover_text(e),
                None => resp,
            }
        } else {
            resp
        };
        let id = it.id;
        let finished = it.status == ItemStatus::Completed;
        let active = s.is_active();
        egui::Popup::context_menu(&resp)
            .style(menu::style())
            .show(|ui| self.row_menu(ui, id, finished, active));
    }

    pub(super) fn row_menu(&mut self, ui: &mut Ui, id: ItemId, finished: bool, active: bool) {
        if finished
            && menu::item(
                ui,
                Lead::Icon(icon::ARROW_SQUARE_OUT),
                "Open",
                Some("Enter"),
                true,
            )
            .clicked()
        {
            self.act(Action::Open(id));
        }
        if menu::item(ui, Lead::Icon(icon::FOLDER_OPEN), "Open folder", None, true).clicked() {
            self.act(Action::OpenFolder(id));
        }
        menu::separator(ui);
        if !finished
            && !active
            && menu::item(ui, Lead::Icon(icon::PLAY), "Resume", Some("Space"), true).clicked()
        {
            self.act(Action::Resume);
        }
        if active && menu::item(ui, Lead::Icon(icon::PAUSE), "Stop", Some("Space"), true).clicked()
        {
            self.act(Action::Stop);
        }
        if !finished
            && menu::item(ui, Lead::Icon(icon::GAUGE), "Show progress", None, true).clicked()
        {
            self.act(Action::ShowProgress(id));
        }
        if !finished
            && !active
            && menu::item(ui, Lead::Icon(icon::LINK), "New address...", None, true).clicked()
        {
            self.act(Action::NewAddress(id));
        }
        if !finished {
            menu::submenu(
                ui,
                Lead::Icon(icon::POWER),
                "When this download finishes",
                |ui| self.when_done_items(ui, crate::store::Holder::Item(id)),
            );
        }
        if menu::item(ui, Lead::Icon(icon::COPY), "Copy address", None, true).clicked() {
            self.act(Action::CopyUrl(id));
        }
        let queues: Vec<(QueueId, String)> = self
            .store
            .queues
            .iter()
            .map(|q| (q.id, q.name.clone()))
            .collect();
        let current = self.store.items.get(&id).and_then(|i| i.queue);
        menu::submenu(ui, Lead::Icon(icon::QUEUE), "Move to queue", |ui| {
            for (q, name) in queues {
                let label = rdm_model::queue_display_name(&name);
                if menu::item(ui, Lead::Radio(current == Some(q)), label, None, true).clicked() {
                    self.act(Action::MoveToQueue(Some(q)));
                }
            }
            menu::separator(ui);
            if menu::item(ui, Lead::Radio(current.is_none()), "No queue", None, true).clicked() {
                self.act(Action::MoveToQueue(None));
            }
        });
        menu::separator(ui);
        if menu::item(ui, Lead::Icon(icon::TRASH), "Delete...", Some("Del"), true).clicked() {
            self.act(Action::Delete);
        }
        menu::separator(ui);
        if menu::item(ui, Lead::Icon(icon::INFO), "Properties...", None, true).clicked() {
            self.act(Action::Properties(id));
        }
    }

    pub(super) fn empty_state(&mut self, ui: &mut Ui, pal: &Palette) {
        let rect = ui.available_rect_before_wrap();
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((rect.height() * 0.3).max(24.0));
                ui.label(
                    egui::RichText::new(icon::CLOUD_ARROW_DOWN)
                        .size(44.0)
                        .color(pal.text2),
                );
                ui.add_space(theme::SP3);
                let filtering = !self.store.filter().is_empty();
                let msg = if filtering {
                    "Nothing matches the filter."
                } else if !self.store.ready {
                    "Loading..."
                } else if *self.store.view() != View::All {
                    "Nothing here yet."
                } else {
                    "No downloads yet. Add an address with Ctrl+N, or paste one with Ctrl+V."
                };
                ui.label(egui::RichText::new(msg).color(pal.text2));
                if !filtering && self.store.ready {
                    ui.add_space(theme::SP4);
                    if crate::widgets::controls::button(
                        ui,
                        &format!("{}  Add URL", icon::PLUS),
                        crate::widgets::controls::Kind::Secondary,
                        true,
                    )
                    .clicked()
                    {
                        self.act(Action::AddUrl(None));
                    }
                }
            });
        });
    }
}
