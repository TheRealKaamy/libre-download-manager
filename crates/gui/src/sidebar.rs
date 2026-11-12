//! Sidebar: views with counts inside an
//! inset rounded card.

use egui::{CornerRadius, FontId, Sense, Stroke, Ui, pos2, vec2};
use egui_phosphor::regular as icon;

use crate::app::{Action, RdmApp};
use crate::list::galley;
use crate::store::View;
use crate::theme::{self, Palette};

const NODE_H: f32 = 28.0;

impl RdmApp {
    pub(crate) fn sidebar(&mut self, ui: &mut Ui) {
        let pal = theme::palette(ui.ctx());
        egui::Panel::left("sidebar")
            .resizable(true)
            .default_size(208.0)
            .size_range(160.0..=360.0)
            .frame(
                egui::Frame::NONE
                    .fill(pal.bg_app)
                    .inner_margin(egui::Margin {
                        left: 8,
                        right: 4,
                        top: 6,
                        bottom: 8,
                    }),
            )
            .show(ui, |ui| {
                egui::Frame::NONE
                    .fill(pal.bg_sunken)
                    .stroke(Stroke::new(1.0, pal.hairline))
                    .corner_radius(CornerRadius::same(theme::RADIUS_PANEL))
                    .inner_margin(egui::Margin::same(6))
                    .show(ui, |ui| {
                        ui.set_min_height(ui.available_height());
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| self.sidebar_nodes(ui, pal));
                    });
            });
    }

    fn sidebar_nodes(&mut self, ui: &mut Ui, pal: &Palette) {
        ui.spacing_mut().item_spacing.y = 1.0;
        self.node(ui, pal, View::All, icon::TRAY, "All downloads", 0, None);
        let cats: Vec<String> = self
            .store
            .categories
            .iter()
            .map(|c| c.name.clone())
            .collect();
        for c in cats {
            let glyph = match c.as_str() {
                "Compressed" => icon::FILE_ZIP,
                "Documents" => icon::FILE_TEXT,
                "Music" => icon::MUSIC_NOTES,
                "Video" => icon::FILM_STRIP,
                "Programs" => icon::PACKAGE,
                _ => icon::FOLDER_SIMPLE,
            };
            self.node(ui, pal, View::Category(c.clone()), glyph, &c, 1, None);
        }
        ui.add_space(6.0);
        self.node(
            ui,
            pal,
            View::Unfinished,
            icon::DOWNLOAD_SIMPLE,
            "Unfinished",
            0,
            None,
        );
        self.node(
            ui,
            pal,
            View::Finished,
            icon::CHECK_CIRCLE,
            "Finished",
            0,
            None,
        );
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new("QUEUES")
                    .size(theme::SMALL - 1.0)
                    .color(pal.text2),
            );
        });
        let queues: Vec<(i64, String, bool, bool, bool)> = self
            .store
            .queues
            .iter()
            .map(|q| {
                (
                    q.id,
                    q.name.clone(),
                    q.running,
                    q.schedule.as_ref().is_some_and(|s| !s.is_null()),
                    q.kind == rdm_ipc::api::QueueKind::Sync,
                )
            })
            .collect();
        for (id, name, running, scheduled, sync) in queues {
            let glyph = if sync {
                icon::ARROWS_CLOCKWISE
            } else {
                icon::QUEUE
            };
            let badge = match (running, scheduled) {
                (true, _) => Some((icon::PLAY, pal.done, "Running")),
                (false, true) => Some((icon::CLOCK, pal.text2, "Scheduled")),
                _ => None,
            };
            let label = display_queue_name(&name);
            let r = self.node(ui, pal, View::Queue(id), glyph, &label, 0, badge);
            r.context_menu(|ui| {
                if running {
                    if ui.button(format!("{}  Stop queue", icon::STOP)).clicked() {
                        self.act(Action::StopQueue(id));
                        ui.close();
                    }
                } else if ui.button(format!("{}  Start queue", icon::PLAY)).clicked() {
                    self.act(Action::StartQueue(id));
                    ui.close();
                }
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn node(
        &mut self,
        ui: &mut Ui,
        pal: &Palette,
        view: View,
        glyph: &str,
        label: &str,
        indent: u8,
        badge: Option<(&str, egui::Color32, &str)>,
    ) -> egui::Response {
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(vec2(w, NODE_H), Sense::click());
        let selected = *self.store.view() == view;
        let radius = CornerRadius::same(theme::RADIUS_CONTROL);
        let painter = ui.painter_at(rect);
        if selected {
            painter.rect_filled(rect, radius, pal.row_selected);
        } else if resp.hovered() {
            painter.rect_filled(rect, radius, pal.row_hover);
        }
        let x = rect.left() + 8.0 + f32::from(indent) * 14.0;
        let color = if selected { pal.text } else { pal.text2 };
        let g = galley(
            &painter,
            glyph,
            FontId::proportional(theme::ICON),
            color,
            20.0,
        );
        painter.galley(pos2(x, rect.center().y - g.size().y / 2.0), g, color);
        let count = self.store.count(&view);
        let cg = galley(
            &painter,
            count.to_string(),
            FontId::proportional(theme::SMALL),
            pal.text2,
            60.0,
        );
        let cx = rect.right() - 8.0 - cg.size().x;
        let mut right_edge = cx - 6.0;
        if let Some((b, bc, _)) = badge {
            let bg = galley(&painter, b, FontId::proportional(theme::SMALL), bc, 20.0);
            let bx = cx - 6.0 - bg.size().x;
            painter.galley(pos2(bx, rect.center().y - bg.size().y / 2.0), bg, bc);
            right_edge = bx - 4.0;
        }
        if count > 0 {
            painter.galley(pos2(cx, rect.center().y - cg.size().y / 2.0), cg, pal.text2);
        }
        let tx = x + theme::ICON + 8.0;
        let text_color = pal.text;
        let tg = galley(
            &painter,
            label,
            FontId::proportional(theme::BODY),
            text_color,
            right_edge - tx,
        );
        painter.galley(
            pos2(tx, rect.center().y - tg.size().y / 2.0),
            tg,
            text_color,
        );
        let label_owned = match badge {
            Some((_, _, why)) => format!("{label} ({count}, {why})"),
            None => format!("{label} ({count})"),
        };
        resp.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::SelectableLabel,
                true,
                selected,
                &label_owned,
            )
        });
        if resp.clicked() {
            self.store.set_view(view);
            self.sel.clear();
            self.cursor = None;
        }
        resp
    }
}

/// Built-in queues are stored as `main`/`sync`; show them as words.
pub(crate) fn display_queue_name(name: &str) -> String {
    match name {
        "main" => "Main queue".into(),
        "sync" => "Synchronization".into(),
        n => n.to_string(),
    }
}
