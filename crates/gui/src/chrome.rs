//! Menu bar with the filter pill, the toolbar (the Add URL pill and buttons with
//! an icon over a label), and the status strip.

use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{
    Align, Color32, CornerRadius, FontId, Layout, Painter, Pos2, Sense, Stroke, Ui, pos2, vec2,
};
use egui_phosphor::regular as icon;
use rdm_ipc::api::NoticeLevel;

use crate::app::{Action, Density, RdmApp};
use crate::fmt;
use crate::list::galley;
use crate::sidebar::display_queue_name;
use crate::store::Shown;
use crate::theme::{self, Palette};

/// A filled circle shaded with the accent gradient (left → right).
fn gradient_circle(painter: &Painter, c: Pos2, r: f32, p: &Palette) {
    let mut mesh = Mesh::default();
    let color = |x: f32| theme::accent_at(p, (x - (c.x - r)) / (2.0 * r));
    mesh.vertices.push(Vertex {
        pos: c,
        uv: WHITE_UV,
        color: color(c.x),
    });
    const N: u32 = 32;
    for i in 0..=N {
        let a = i as f32 / N as f32 * std::f32::consts::TAU;
        let pos = pos2(c.x + r * a.cos(), c.y + r * a.sin());
        mesh.vertices.push(Vertex {
            pos,
            uv: WHITE_UV,
            color: color(pos.x),
        });
        if i > 0 {
            mesh.indices.extend_from_slice(&[0, i, i + 1]);
        }
    }
    painter.add(mesh);
}

/// Icon-over-label toolbar button (icon only when `compact`).
fn tool(
    ui: &mut Ui,
    pal: &Palette,
    glyph: &str,
    label: &str,
    enabled: bool,
    compact: bool,
) -> egui::Response {
    let size = if compact {
        vec2(34.0, 34.0)
    } else {
        vec2(68.0, 46.0)
    };
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    let painter = ui.painter_at(rect);
    if enabled && resp.hovered() {
        painter.rect_filled(
            rect,
            CornerRadius::same(theme::RADIUS_CONTROL + 2),
            pal.row_hover,
        );
    }
    if resp.has_focus() {
        painter.rect_stroke(
            rect.shrink(1.0),
            CornerRadius::same(theme::RADIUS_CONTROL + 2),
            Stroke::new(2.0, pal.accent_b),
            egui::StrokeKind::Inside,
        );
    }
    let fg = if enabled {
        pal.text
    } else {
        pal.text2.gamma_multiply(0.55)
    };
    let lc = if enabled {
        pal.text2
    } else {
        pal.text2.gamma_multiply(0.55)
    };
    let ig = galley(&painter, glyph, FontId::proportional(19.0), fg, 30.0);
    if compact {
        painter.galley(rect.center() - ig.size() / 2.0, ig, fg);
    } else {
        painter.galley(
            pos2(rect.center().x - ig.size().x / 2.0, rect.top() + 5.0),
            ig,
            fg,
        );
        let lg = galley(
            &painter,
            label,
            FontId::proportional(theme::SMALL - 0.5),
            lc,
            size.x,
        );
        painter.galley(
            pos2(
                rect.center().x - lg.size().x / 2.0,
                rect.bottom() - lg.size().y - 4.0,
            ),
            lg,
            lc,
        );
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    if compact || !enabled {
        resp.on_hover_text(label)
    } else {
        resp
    }
}

fn divider(ui: &mut Ui, pal: &Palette, h: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(9.0, h), Sense::hover());
    ui.painter().line_segment(
        [
            pos2(rect.center().x, rect.top() + 8.0),
            pos2(rect.center().x, rect.bottom() - 8.0),
        ],
        Stroke::new(1.0, pal.hairline),
    );
}

impl RdmApp {
    pub(crate) fn menu_bar(&mut self, ui: &mut Ui) {
        let pal = theme::palette(ui.ctx());
        egui::Panel::top("menubar")
            .frame(
                egui::Frame::NONE
                    .fill(pal.bg_app)
                    .inner_margin(egui::Margin {
                        left: 10,
                        right: 10,
                        top: 6,
                        bottom: 4,
                    }),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    egui::MenuBar::new().ui(ui, |ui| self.menus(ui));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.filter_pill(ui, pal)
                    });
                });
            });
    }

    fn menus(&mut self, ui: &mut Ui) {
        let sel = !self.sel.is_empty();
        ui.menu_button("File", |ui| {
            if ui
                .add(
                    egui::Button::new("Add URL…").shortcut_text(ui.ctx().format_shortcut(
                        &egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::N),
                    )),
                )
                .clicked()
            {
                self.act(Action::AddUrl(None));
            }
            ui.separator();
            if ui
                .add(
                    egui::Button::new("Exit").shortcut_text(ui.ctx().format_shortcut(
                        &egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Q),
                    )),
                )
                .clicked()
            {
                self.act(Action::Quit);
            }
        });
        ui.menu_button("Downloads", |ui| {
            if ui
                .add_enabled(
                    self.can_resume(),
                    egui::Button::new("Resume").shortcut_text("Space"),
                )
                .clicked()
            {
                self.act(Action::Resume);
            }
            if ui
                .add_enabled(self.can_stop(), egui::Button::new("Stop"))
                .clicked()
            {
                self.act(Action::Stop);
            }
            if ui
                .add_enabled(self.any_active(), egui::Button::new("Stop all"))
                .clicked()
            {
                self.act(Action::StopAll);
            }
            ui.separator();
            if ui
                .add_enabled(sel, egui::Button::new("Delete…").shortcut_text("Del"))
                .clicked()
            {
                self.act(Action::Delete);
            }
            if ui.button("Delete completed").clicked() {
                self.act(Action::DeleteCompleted);
            }
            ui.separator();
            if ui
                .add(
                    egui::Button::new("Select all").shortcut_text(ui.ctx().format_shortcut(
                        &egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::A),
                    )),
                )
                .clicked()
            {
                self.act(Action::SelectAll);
            }
        });
        ui.menu_button("Queues", |ui| {
            let queues: Vec<(i64, String, bool)> = self
                .store
                .queues
                .iter()
                .map(|q| (q.id, q.name.clone(), q.running))
                .collect();
            for (id, name, running) in queues {
                let name = display_queue_name(&name);
                if running {
                    if ui.button(format!("Stop {name}")).clicked() {
                        self.act(Action::StopQueue(id));
                    }
                } else if ui.button(format!("Start {name}")).clicked() {
                    self.act(Action::StartQueue(id));
                }
            }
        });
        ui.menu_button("View", |ui| {
            let mut pref = ui.ctx().options(|o| o.theme_preference);
            ui.label(egui::RichText::new("Theme").small());
            for (p, l) in [
                (egui::ThemePreference::System, "Follow the system"),
                (egui::ThemePreference::Light, "Light"),
                (egui::ThemePreference::Dark, "Dark"),
            ] {
                if ui.radio_value(&mut pref, p, l).clicked() {
                    ui.ctx().set_theme(pref);
                    self.save_setting(crate::app::THEME_KEY, crate::app::theme_str(pref));
                }
            }
            ui.separator();
            ui.label(egui::RichText::new("Rows").small());
            ui.radio_value(&mut self.density, Density::Compact, "Compact");
            ui.radio_value(
                &mut self.density,
                Density::Comfortable,
                "Comfortable (two lines)",
            );
            ui.separator();
            let mut open = self.sidebar_open;
            if ui.checkbox(&mut open, "Sidebar").changed() {
                self.act(Action::ToggleSidebar);
            }
            ui.separator();
            let z = ui.ctx().zoom_factor();
            ui.horizontal(|ui| {
                ui.label(format!("Zoom {:.0}%", z * 100.0));
                if ui.small_button("−").clicked() {
                    ui.ctx().set_zoom_factor((z - 0.1).max(0.5));
                }
                if ui.small_button("+").clicked() {
                    ui.ctx().set_zoom_factor((z + 0.1).min(3.0));
                }
                if ui.small_button("100%").clicked() {
                    ui.ctx().set_zoom_factor(1.0);
                }
            });
        });
        ui.menu_button("Help", |ui| {
            ui.label(format!("rdm {}", env!("CARGO_PKG_VERSION")));
            ui.label(egui::RichText::new("MIT license").small());
        });
    }

    fn filter_pill(&mut self, ui: &mut Ui, pal: &Palette) {
        // Content width; the frame adds 16 px of margins around it.
        let w = (ui.available_width() * 0.45).clamp(150.0, 300.0) - 16.0;
        egui::Frame::NONE
            .fill(pal.bg_pill)
            .corner_radius(CornerRadius::same(14))
            .inner_margin(egui::Margin {
                left: 10,
                right: 6,
                top: 3,
                bottom: 3,
            })
            .show(ui, |ui| {
                ui.set_width(w);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.label(egui::RichText::new(icon::MAGNIFYING_GLASS).color(pal.text2));
                    let hint = if self.store.filter_all() {
                        "Filter all downloads"
                    } else {
                        "Filter"
                    };
                    let te = egui::TextEdit::singleline(&mut self.filter_text)
                        .hint_text(format!(
                            "{hint}  ({})",
                            ui.ctx().format_shortcut(&egui::KeyboardShortcut::new(
                                egui::Modifiers::COMMAND,
                                egui::Key::F
                            ))
                        ))
                        .frame(egui::Frame::NONE)
                        .desired_width(f32::INFINITY);
                    let r = ui.add(te);
                    if self.focus_filter {
                        self.focus_filter = false;
                        r.request_focus();
                    }
                    if r.changed() {
                        let all = self.store.filter_all();
                        let f = self.filter_text.clone();
                        self.store.set_filter(&f, all && !f.is_empty());
                    }
                    if r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        self.filter_text.clear();
                        self.store.set_filter("", false);
                        r.surrender_focus();
                    }
                });
            });
    }

    pub(crate) fn toolbar(&mut self, ui: &mut Ui) {
        let pal = theme::palette(ui.ctx());
        egui::Panel::top("toolbar")
            .frame(
                egui::Frame::NONE
                    .fill(pal.bg_app)
                    .inner_margin(egui::Margin {
                        left: 12,
                        right: 12,
                        top: 6,
                        bottom: 8,
                    }),
            )
            .show(ui, |ui| {
                let compact = ui.available_width() < 900.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    self.add_pill(ui, pal);
                    ui.add_space(10.0);
                    let h = if compact { 34.0 } else { 46.0 };
                    if tool(ui, pal, icon::PLAY, "Resume", self.can_resume(), compact).clicked() {
                        self.act(Action::Resume);
                    }
                    if tool(ui, pal, icon::PAUSE, "Stop", self.can_stop(), compact).clicked() {
                        self.act(Action::Stop);
                    }
                    if tool(ui, pal, icon::STOP, "Stop all", self.any_active(), compact).clicked() {
                        self.act(Action::StopAll);
                    }
                    divider(ui, pal, h);
                    if tool(
                        ui,
                        pal,
                        icon::TRASH,
                        "Delete",
                        !self.sel.is_empty(),
                        compact,
                    )
                    .clicked()
                    {
                        self.act(Action::Delete);
                    }
                    let any_done = self
                        .store
                        .items
                        .values()
                        .any(|i| i.status == rdm_ipc::api::ItemStatus::Completed);
                    if tool(ui, pal, icon::BROOM, "Clear done", any_done, compact).clicked() {
                        self.act(Action::DeleteCompleted);
                    }
                    divider(ui, pal, h);
                    let q = self.focused_queue();
                    let running = q
                        .and_then(|q| self.store.queues.iter().find(|x| x.id == q))
                        .is_some_and(|x| x.running);
                    if let Some(q) = q {
                        if tool(ui, pal, icon::PLAY_CIRCLE, "Start queue", !running, compact)
                            .clicked()
                        {
                            self.act(Action::StartQueue(q));
                        }
                        if tool(ui, pal, icon::STOP_CIRCLE, "Stop queue", running, compact)
                            .clicked()
                        {
                            self.act(Action::StopQueue(q));
                        }
                    }
                    divider(ui, pal, h);
                    tool(ui, pal, icon::CALENDAR_DOTS, "Scheduler", false, compact)
                        .on_disabled_hover_text("Scheduler: coming in the next step");
                    tool(ui, pal, icon::GEAR_SIX, "Options", false, compact)
                        .on_disabled_hover_text("Options: coming in the next step");
                });
            });
    }

    /// "Add URL" pill with the one accent-gradient control (the primary action).
    fn add_pill(&mut self, ui: &mut Ui, pal: &Palette) {
        let size = vec2(148.0, 38.0);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        let painter = ui.painter_at(rect.expand(1.0));
        let radius = CornerRadius::same(19);
        let fill = if resp.hovered() {
            pal.row_hover
        } else {
            pal.bg_pill
        };
        painter.rect(
            rect,
            radius,
            fill,
            Stroke::new(1.0, pal.hairline),
            egui::StrokeKind::Inside,
        );
        let tg = galley(
            &painter,
            "Add URL",
            FontId::proportional(theme::BODY),
            pal.text,
            100.0,
        );
        painter.galley(
            pos2(rect.left() + 16.0, rect.center().y - tg.size().y / 2.0),
            tg,
            pal.text,
        );
        let c = pos2(rect.right() - 19.0, rect.center().y);
        gradient_circle(&painter, c, 14.0, pal);
        let ig = galley(
            &painter,
            icon::PLUS,
            FontId::proportional(16.0),
            Color32::WHITE,
            20.0,
        );
        painter.galley(c - ig.size() / 2.0, ig, Color32::WHITE);
        if resp.has_focus() {
            painter.rect_stroke(
                rect,
                radius,
                Stroke::new(2.0, pal.accent_b),
                egui::StrokeKind::Outside,
            );
        }
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Add URL"));
        let shortcut = ui.ctx().format_shortcut(&egui::KeyboardShortcut::new(
            egui::Modifiers::COMMAND,
            egui::Key::N,
        ));
        if resp
            .on_hover_text(format!("Add a download ({shortcut})"))
            .clicked()
        {
            self.act(Action::AddUrl(None));
        }
    }

    pub(crate) fn status_bar(&mut self, ui: &mut Ui) {
        let pal = theme::palette(ui.ctx());
        egui::Panel::bottom("status")
            .exact_size(30.0)
            .frame(
                egui::Frame::NONE
                    .fill(pal.bg_app)
                    .inner_margin(egui::Margin {
                        left: 14,
                        right: 14,
                        top: 0,
                        bottom: 0,
                    }),
            )
            .show(ui, |ui| {
                let r = ui.max_rect();
                ui.painter().line_segment(
                    [
                        pos2(r.left() - 14.0, r.top() + 0.5),
                        pos2(r.right() + 14.0, r.top() + 0.5),
                    ],
                    Stroke::new(1.0, pal.hairline),
                );
                ui.horizontal_centered(|ui| {
                    let mut active = 0;
                    let mut waiting = 0;
                    for (id, p) in &self.store.progress {
                        if let Some(it) = self.store.items.get(id) {
                            match crate::store::shown(it, Some(p)) {
                                Shown::Waiting => waiting += 1,
                                s if s.is_active() => active += 1,
                                _ => {}
                            }
                        }
                    }
                    let queued = self
                        .store
                        .items
                        .values()
                        .filter(|i| i.status == rdm_ipc::api::ItemStatus::Queued)
                        .count();
                    let speed = self.store.total_speed();
                    let small = |t: String, c| egui::RichText::new(t).size(theme::SMALL).color(c);
                    ui.label(small(
                        format!(
                            "{} {}",
                            icon::ARROW_DOWN,
                            if active > 0 {
                                fmt::speed(speed)
                            } else {
                                "idle".into()
                            }
                        ),
                        if active > 0 { pal.text } else { pal.text2 },
                    ));
                    if active > 0 {
                        self.sparkline(ui, pal);
                    }
                    ui.label(small(format!("· {active} active"), pal.text2));
                    if waiting > 0 {
                        ui.label(small(format!("· {waiting} waiting"), pal.text2));
                    }
                    ui.label(small(format!("· {queued} queued"), pal.text2));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(n) = self.notices.back() {
                            let c = match n.level {
                                NoticeLevel::Error => pal.error,
                                NoticeLevel::Warning => pal.paused,
                                NoticeLevel::Info => pal.text2,
                            };
                            let g = match n.level {
                                NoticeLevel::Error => icon::WARNING_CIRCLE,
                                NoticeLevel::Warning => icon::WARNING,
                                NoticeLevel::Info => icon::INFO,
                            };
                            ui.label(small(format!("{g} {}", n.text), c));
                        } else if let Some(info) = &self.store.info {
                            ui.label(small(
                                format!("{} {}", icon::FOLDER_SIMPLE, info.default_dir),
                                pal.text2,
                            ));
                        }
                    });
                });
            });
    }

    fn sparkline(&self, ui: &mut Ui, pal: &Palette) {
        let (rect, _) = ui.allocate_exact_size(vec2(72.0, 16.0), Sense::hover());
        let pts: Vec<(f32, f64)> = {
            let now = std::time::Instant::now();
            self.speed_hist
                .iter()
                .filter(|(_, v)| v.is_finite())
                .map(|(t, v)| (60.0 - now.duration_since(*t).as_secs_f32(), *v))
                .collect()
        };
        if pts.len() < 2 {
            return;
        }
        let max = pts.iter().map(|p| p.1).fold(1.0, f64::max);
        let to = |(t, v): (f32, f64)| -> Pos2 {
            pos2(
                rect.left() + (t / 60.0).clamp(0.0, 1.0) * rect.width(),
                rect.bottom() - (v / max) as f32 * rect.height(),
            )
        };
        let line: Vec<Pos2> = pts.into_iter().map(to).collect();
        ui.painter()
            .add(egui::Shape::line(line, Stroke::new(1.5, pal.accent_a)));
    }
}
