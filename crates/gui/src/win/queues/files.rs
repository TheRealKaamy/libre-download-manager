//! The Files page of a queue: its downloads in order.

use egui::{Key, Ui, vec2};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{ItemId, QueueReq, QueueView};

use crate::list::{galley, status_text};
use crate::theme;
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;
use crate::win::frame::muted;
use crate::win::{Act, QueuesWin, Shared};

impl QueuesWin {
    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    pub(super) fn files_page(
        &mut self,
        ui: &mut Ui,
        q: &QueueView,
        sh: &Shared,
        acts: &mut Vec<Act>,
    ) {
        let pal = theme::palette(ui.ctx());
        if self.file_sel.is_some_and(|f| !q.items.contains(&f)) {
            self.file_sel = None;
        }
        let file_sel = self.file_sel;
        let list_h = ui.available_height() - theme::CONTROL_H - theme::SP3;
        let mut clicked: Option<ItemId> = None;
        let mut open: Option<ItemId> = None;
        egui::Frame::NONE
            .fill(pal.bg_sunken)
            .stroke(egui::Stroke::new(1.0, pal.hairline))
            .corner_radius(theme::RADIUS_CONTROL)
            .inner_margin(egui::Margin::same(4))
            .show(ui, |ui| {
                ui.set_height(list_h - 10.0);
                ui.set_width(ui.available_width());
                if q.items.is_empty() {
                    ui.add_space(theme::SP2);
                    ui.horizontal(|ui| {
                        ui.add_space(theme::SP2);
                        muted(ui, "No files in this queue yet.");
                        form::info(
                            ui,
                            "To put a download in a queue, choose \"Download later\" \
                             when you add it. Or right-click a download in the list and \
                             choose \"Move to queue\".",
                        );
                    });
                    return;
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for (i, id) in q.items.iter().enumerate() {
                            let Some(it) = sh.store.items.get(id) else {
                                continue;
                            };
                            let (r, resp) = ui.allocate_exact_size(
                                vec2(ui.available_width(), 30.0),
                                egui::Sense::click(),
                            );
                            let on = file_sel == Some(*id);
                            if on {
                                ui.painter()
                                    .rect_filled(r, theme::RADIUS_ITEM, pal.row_selected);
                            } else if resp.hovered() {
                                ui.painter()
                                    .rect_filled(r, theme::RADIUS_ITEM, pal.row_hover);
                            }
                            let p = sh.store.progress.get(id);
                            let num = galley(
                                ui.painter(),
                                format!("{}", i + 1),
                                theme::font(theme::SMALL),
                                pal.text2,
                                28.0,
                            );
                            ui.painter().galley(
                                egui::pos2(
                                    r.left() + theme::SP2,
                                    r.center().y - num.size().y / 2.0,
                                ),
                                num,
                                pal.text2,
                            );
                            let st = status_text(it, p, pal).line_long();
                            let sg = galley(
                                ui.painter(),
                                &st,
                                theme::font(theme::SMALL),
                                pal.text2,
                                180.0,
                            );
                            let sx = r.right() - theme::SP2 - 180.0;
                            ui.painter().galley(
                                egui::pos2(sx, r.center().y - sg.size().y / 2.0),
                                sg,
                                pal.text2,
                            );
                            let ng = galley(
                                ui.painter(),
                                &it.name,
                                theme::font(theme::BODY),
                                pal.text,
                                sx - r.left() - 44.0,
                            );
                            ui.painter().galley(
                                egui::pos2(r.left() + 36.0, r.center().y - ng.size().y / 2.0),
                                ng,
                                pal.text,
                            );
                            let name = it.name.clone();
                            resp.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::WidgetType::SelectableLabel,
                                    true,
                                    on,
                                    &name,
                                )
                            });
                            if resp.clicked() {
                                clicked = Some(*id);
                            }
                            if resp.double_clicked() {
                                open = Some(*id);
                            }
                        }
                    });
            });
        if let Some(c) = clicked {
            self.file_sel = Some(c);
        }
        let pos = self
            .file_sel
            .and_then(|f| q.items.iter().position(|x| *x == f));
        let typing = ui.ctx().egui_wants_keyboard_input();
        let alt = |k: Key| !typing && ui.input_mut(|i| i.consume_key(egui::Modifiers::ALT, k));
        let mut mv: Option<isize> = None;
        let mut remove = false;
        if alt(Key::ArrowUp) {
            mv = Some(-1);
        }
        if alt(Key::ArrowDown) {
            mv = Some(1);
        }
        ui.add_space(theme::SP3);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = theme::SP2;
            let n = q.items.len();
            if controls::button(
                ui,
                &format!("{}  Move up", icon::ARROW_UP),
                Kind::Secondary,
                pos.is_some_and(|p| p > 0),
            )
            .on_hover_text("Alt+Up")
            .clicked()
            {
                mv = Some(-1);
            }
            if controls::button(
                ui,
                &format!("{}  Move down", icon::ARROW_DOWN),
                Kind::Secondary,
                pos.is_some_and(|p| p + 1 < n),
            )
            .on_hover_text("Alt+Down")
            .clicked()
            {
                mv = Some(1);
            }
            if controls::button(ui, "Remove from queue", Kind::Secondary, pos.is_some())
                .on_hover_text("The download stays in the list")
                .clicked()
            {
                remove = true;
            }
        });
        if let (Some(d), Some(p)) = (mv, pos)
            && let Some(to) = p.checked_add_signed(d).filter(|&t| t < q.items.len())
        {
            let mut order = q.items.clone();
            order.swap(p, to);
            acts.push(Act::Reorder(q.id, order));
        }
        if remove && let Some(id) = self.file_sel {
            acts.push(Act::Send(
                QueueReq::MoveItems {
                    ids: vec![id],
                    to: None,
                }
                .into(),
            ));
        }
        if let Some(id) = open {
            acts.extend(crate::win::activate(sh.store, id).map(Act::Do));
        }
    }
}
