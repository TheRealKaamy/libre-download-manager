//! Menu bar with the filter pill, the toolbar (the Add URL pill and buttons with
//! an icon over a label), and the status strip.

use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{Align, Color32, CornerRadius, Layout, Painter, Pos2, Sense, Stroke, Ui, pos2, vec2};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{NoticeLevel, QueueId};
use rdm_model::num;

use crate::app::{Action, Density, RdmApp};
use crate::fmt;
use crate::list::galley;
use crate::store::Shown;
use crate::theme::{self, Palette};
use crate::widgets::menu;

/// A filled rounded square shaded with the accent gradient (left to right).
fn gradient_rect(painter: &Painter, r: egui::Rect, radius: f32, p: &Palette) {
    let mut path = Vec::new();
    egui::epaint::tessellator::path::rounded_rectangle(
        &mut path,
        r,
        egui::epaint::CornerRadiusF32::same(radius),
    );
    let color = |x: f32| theme::accent_at(p, (x - r.left()) / r.width());
    let mut mesh = Mesh::default();
    mesh.vertices.push(Vertex {
        pos: r.center(),
        uv: WHITE_UV,
        color: color(r.center().x),
    });
    // A raw mesh gets no anti-aliasing, so the edge is feathered by hand like
    // egui's own shapes: the fill stops half a pixel inside the outline and fades
    // out over one pixel (an outer ring with transparent vertices).
    let feather = 1.0 / painter.pixels_per_point();
    let n = path.len();
    let normal = |i: usize| {
        let prev = path[(i + n - 1) % n];
        let next = path[(i + 1) % n];
        let d = (next - prev).normalized();
        egui::vec2(d.y, -d.x)
    };
    // Outward = away from the centre (the path's winding is not assumed).
    let outward = |i: usize| {
        let nv = normal(i);
        if (path[i] - r.center()).dot(nv) < 0.0 {
            -nv
        } else {
            nv
        }
    };
    for (i, pos) in path.iter().enumerate() {
        let o = outward(i) * (feather * 0.5);
        let c = color(pos.x);
        mesh.vertices.push(Vertex {
            pos: *pos - o,
            uv: WHITE_UV,
            color: c,
        });
        mesh.vertices.push(Vertex {
            pos: *pos + o,
            uv: WHITE_UV,
            color: egui::Color32::TRANSPARENT,
        });
    }
    let n = num::usize_to_u32(n);
    for i in 0..n {
        let j = (i + 1) % n;
        let (ii, io, ji, jo) = (1 + 2 * i, 2 + 2 * i, 1 + 2 * j, 2 + 2 * j);
        mesh.indices.extend_from_slice(&[0, ii, ji]);
        mesh.indices.extend_from_slice(&[ii, io, jo, ii, jo, ji]);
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
        vec2(theme::PILL_H, theme::PILL_H)
    } else {
        vec2(TOOL_W, 56.0)
    };
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    let painter = ui.painter_at(rect.expand(2.0));
    let radius = CornerRadius::same(theme::RADIUS_CARD);
    if enabled && resp.hovered() {
        painter.rect_filled(rect, radius, pal.row_hover);
    }
    if resp.has_focus() {
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(2.0, pal.accent_b),
            egui::StrokeKind::Inside,
        );
    }
    let fg = if enabled {
        pal.text
    } else {
        pal.text2.gamma_multiply(0.5)
    };
    let lc = if enabled {
        pal.text2
    } else {
        pal.text2.gamma_multiply(0.5)
    };
    let ig = galley(&painter, glyph, theme::font(theme::ICON_TOOL), fg, 30.0);
    if compact {
        painter.galley(rect.center() - ig.size() / 2.0, ig, fg);
    } else {
        let lg = galley(&painter, label, theme::font(theme::SMALL), lc, size.x);
        // Icon and label as one block, centred vertically.
        let gap = 5.0;
        let h = ig.size().y + gap + lg.size().y;
        let top = rect.center().y - h / 2.0;
        painter.galley(
            pos2(rect.center().x - ig.size().x / 2.0, top),
            ig.clone(),
            fg,
        );
        painter.galley(
            pos2(rect.center().x - lg.size().x / 2.0, top + ig.size().y + gap),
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

const TOOL_W: f32 = 76.0;
const DIVIDER_W: f32 = theme::SP4 + 1.0;

/// One toolbar command.
struct Tool {
    glyph: &'static str,
    label: &'static str,
    enabled: bool,
    /// `None`: not available yet (shown disabled).
    action: Option<Action>,
}

fn divider(ui: &mut Ui, pal: &Palette, h: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(DIVIDER_W, h), Sense::hover());
    ui.painter().vline(
        rect.center().x,
        rect.y_range().shrink(theme::SP3),
        Stroke::new(1.0, pal.hairline),
    );
}

fn shortcut(ctx: &egui::Context, k: egui::Key) -> String {
    ctx.format_shortcut(&egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, k))
}

/// "Ctrl++" rather than egui's "Ctrl+Plus".
fn shortcut_sym(ctx: &egui::Context, sym: &str) -> String {
    let base = shortcut(ctx, egui::Key::Num0);
    format!("{}{sym}", base.strip_suffix('0').unwrap_or(&base))
}

impl RdmApp {
    /// The "when done" choices for one download or queue (radio items), plus a
    /// note when another holder has it now (choosing moves it).
    pub(crate) fn when_done_items(&mut self, ui: &mut Ui, holder: crate::store::Holder) {
        let armed = self.store.armed();
        let current = armed
            .as_ref()
            .filter(|a| a.holder == holder)
            .map(|a| a.action);
        let tip = crate::queues_win::when_done_tip(armed, holder);
        for (c, label) in fmt::WHEN_DONE_CHOICES {
            let r = menu::item(ui, menu::Lead::Radio(current == c), label, None, true);
            let r = if c.is_some() {
                r.on_hover_text(&tip)
            } else {
                r
            };
            if r.clicked() && current != c {
                self.act(Action::SetWhenDone(holder, c));
            }
        }
    }

    pub(crate) fn menu_bar(&mut self, ui: &mut Ui) {
        let pal = theme::palette(ui.ctx());
        egui::Panel::top("menubar")
            .exact_size(theme::TOPBAR_H)
            .frame(
                egui::Frame::NONE
                    .fill(pal.bg_app)
                    .inner_margin(egui::Margin::symmetric(theme::margin(theme::GUTTER) - 6, 0)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    egui::MenuBar::new()
                        .style(egui::style::StyleModifier::from(|s: &mut egui::Style| {
                            s.spacing.button_padding = vec2(theme::SP3 - 2.0, theme::SP1 + 2.0);
                            s.spacing.item_spacing.x = 2.0;
                            s.visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
                            s.visuals.widgets.inactive.bg_fill = Color32::TRANSPARENT;
                        }))
                        .config(egui::containers::menu::MenuConfig::new().style(menu::style()))
                        .ui(ui, |ui| self.menus(ui));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_space(6.0);
                        self.filter_pill(ui, pal);
                    });
                });
            });
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn menus(&mut self, ui: &mut Ui) {
        use menu::{Lead, item};
        let sel = !self.sel.is_empty();
        let ctx = ui.ctx().clone();
        ui.menu_button("File", |ui| {
            if item(
                ui,
                Lead::Icon(icon::PLUS),
                "Add URL...",
                Some(&shortcut(&ctx, egui::Key::N)),
                true,
            )
            .clicked()
            {
                self.act(Action::AddUrl(None));
            }
            if item(
                ui,
                Lead::Icon(icon::LIST_PLUS),
                "Add many downloads...",
                Some(&ctx.format_shortcut(&egui::KeyboardShortcut::new(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::N,
                ))),
                true,
            )
            .clicked()
            {
                self.act(Action::Batch(None));
            }
            menu::separator(ui);
            if item(
                ui,
                Lead::Icon(icon::GEAR_SIX),
                "Options...",
                Some(&shortcut_sym(&ctx, ",")),
                true,
            )
            .clicked()
            {
                self.act(Action::Options);
            }
            menu::separator(ui);
            if item(
                ui,
                Lead::Icon(icon::SIGN_OUT),
                "Exit",
                Some(&shortcut(&ctx, egui::Key::Q)),
                true,
            )
            .clicked()
            {
                self.act(Action::Quit);
            }
        });
        ui.menu_button("Downloads", |ui| {
            if item(
                ui,
                Lead::Icon(icon::PLAY),
                "Resume",
                Some("Space"),
                self.can_resume(),
            )
            .clicked()
            {
                self.act(Action::Resume);
            }
            if item(ui, Lead::Icon(icon::PAUSE), "Stop", None, self.can_stop()).clicked() {
                self.act(Action::Stop);
            }
            if item(
                ui,
                Lead::Icon(icon::STOP),
                "Stop all",
                None,
                self.any_active(),
            )
            .clicked()
            {
                self.act(Action::StopAll);
            }
            menu::separator(ui);
            if item(ui, Lead::Icon(icon::TRASH), "Delete...", Some("Del"), sel).clicked() {
                self.act(Action::Delete);
            }
            if item(
                ui,
                Lead::Icon(icon::BROOM),
                "Delete completed",
                None,
                self.any_completed(),
            )
            .clicked()
            {
                self.act(Action::DeleteCompleted);
            }
            menu::separator(ui);
            if item(
                ui,
                Lead::Icon(icon::SELECTION_ALL),
                "Select all",
                Some(&shortcut(&ctx, egui::Key::A)),
                true,
            )
            .clicked()
            {
                self.act(Action::SelectAll);
            }
        });
        ui.menu_button("Queues", |ui| {
            if item(
                ui,
                Lead::Icon(icon::CALENDAR_DOTS),
                "Queues and scheduler...",
                None,
                true,
            )
            .clicked()
            {
                self.act(Action::Queues(self.focused_queue()));
            }
            menu::separator(ui);
            let queues: Vec<(QueueId, String, bool)> = self
                .store
                .queues
                .iter()
                .map(|q| (q.id, q.name.clone(), q.running))
                .collect();
            for (id, name, running) in queues {
                let name = rdm_model::queue_display_name(&name);
                if running {
                    if item(
                        ui,
                        Lead::Icon(icon::STOP_CIRCLE),
                        &format!("Stop {name}"),
                        None,
                        true,
                    )
                    .clicked()
                    {
                        self.act(Action::StopQueue(id));
                    }
                } else if item(
                    ui,
                    Lead::Icon(icon::PLAY_CIRCLE),
                    &format!("Start {name}"),
                    None,
                    true,
                )
                .clicked()
                {
                    self.act(Action::StartQueue(id));
                }
            }
        });
        ui.menu_button("View", |ui| {
            let pref = ui.ctx().options(|o| o.theme_preference);
            menu::heading(ui, "Theme");
            for (p, l) in [
                (egui::ThemePreference::System, "Follow the system"),
                (egui::ThemePreference::Light, "Light"),
                (egui::ThemePreference::Dark, "Dark"),
            ] {
                if item(ui, Lead::Radio(pref == p), l, None, true).clicked() {
                    self.set_theme(p);
                }
            }
            menu::separator(ui);
            menu::heading(ui, "Rows");
            for (d, l) in [
                (Density::Comfortable, "Comfortable (two lines)"),
                (Density::Compact, "Compact"),
            ] {
                if item(ui, Lead::Radio(self.density == d), l, None, true).clicked() {
                    self.set_density(d);
                }
            }
            menu::separator(ui);
            if item(
                ui,
                Lead::Check(self.sidebar_open),
                "Sidebar",
                Some(&shortcut(&ctx, egui::Key::B)),
                true,
            )
            .clicked()
            {
                self.act(Action::ToggleSidebar);
            }
            menu::separator(ui);
            let z = ui.ctx().zoom_factor();
            if item(
                ui,
                Lead::Icon(icon::MAGNIFYING_GLASS_PLUS),
                "Zoom in",
                Some(&shortcut_sym(&ctx, "+")),
                z < 3.0,
            )
            .clicked()
            {
                self.act(Action::Zoom(1));
            }
            if item(
                ui,
                Lead::Icon(icon::MAGNIFYING_GLASS_MINUS),
                "Zoom out",
                Some(&shortcut_sym(&ctx, "−")),
                z > 0.5,
            )
            .clicked()
            {
                self.act(Action::Zoom(-1));
            }
            if item(
                ui,
                Lead::None,
                &format!("Actual size ({:.0}%)", z * 100.0),
                Some(&shortcut(&ctx, egui::Key::Num0)),
                (z - 1.0).abs() > 0.01,
            )
            .clicked()
            {
                self.act(Action::Zoom(0));
            }
        });
        ui.menu_button("Help", |ui| {
            menu::note(ui, &format!("rdm {}", env!("CARGO_PKG_VERSION")));
            menu::note(ui, "MIT license");
        });
    }

    fn filter_pill(&mut self, ui: &mut Ui, pal: &Palette) {
        let w = (ui.available_width() * 0.4).clamp(180.0, 320.0);
        let (rect, _) = ui.allocate_exact_size(vec2(w, theme::CONTROL_H), Sense::hover());
        let id = egui::Id::new("filter-field");
        let focused = ui.ctx().memory(|m| m.has_focus(id));
        let radius = CornerRadius::same(theme::RADIUS_CONTROL + 2);
        ui.painter().rect(
            rect,
            radius,
            pal.bg_pill,
            if focused {
                Stroke::new(1.5, pal.accent_b)
            } else {
                Stroke::NONE
            },
            egui::StrokeKind::Inside,
        );
        let ig = galley(
            ui.painter(),
            icon::MAGNIFYING_GLASS,
            theme::font(theme::ICON_SM),
            pal.text2,
            20.0,
        );
        ui.painter().galley(
            pos2(
                rect.left() + theme::SP3,
                rect.center().y - ig.size().y / 2.0,
            ),
            ig,
            pal.text2,
        );
        let field = egui::Rect::from_min_max(
            pos2(
                rect.left() + theme::SP3 + theme::ICON_SM + theme::SP2,
                rect.top(),
            ),
            pos2(rect.right() - theme::SP3, rect.bottom()),
        );
        let hint = if self.store.filter_all() {
            "Filter all downloads"
        } else {
            "Filter"
        };
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(field)
                .layout(Layout::left_to_right(Align::Center)),
        );
        let te = egui::TextEdit::singleline(&mut self.filter_text)
            .id(id)
            .hint_text(
                egui::RichText::new(format!("{hint}  ({})", shortcut(ui.ctx(), egui::Key::F)))
                    .color(pal.text2),
            )
            .frame(egui::Frame::NONE)
            .margin(egui::Margin::ZERO)
            .vertical_align(Align::Center)
            .desired_width(field.width());
        let r = child.add(te);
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
    }

    /// The toolbar's buttons in order; `None` marks a group divider.
    fn tools(&self) -> Vec<Option<Tool>> {
        let q = self.focused_queue();
        let running = q
            .and_then(|q| self.store.queues.iter().find(|x| x.id == q))
            .is_some_and(|x| x.running);
        let t = |glyph, label, enabled, action| {
            Some(Tool {
                glyph,
                label,
                enabled,
                action,
            })
        };
        let mut v = vec![
            t(
                icon::PLAY,
                "Resume",
                self.can_resume(),
                Some(Action::Resume),
            ),
            t(icon::PAUSE, "Stop", self.can_stop(), Some(Action::Stop)),
            t(
                icon::STOP,
                "Stop all",
                self.any_active(),
                Some(Action::StopAll),
            ),
            None,
            t(
                icon::TRASH,
                "Delete",
                !self.sel.is_empty(),
                Some(Action::Delete),
            ),
            t(
                icon::BROOM,
                "Clear done",
                self.any_completed(),
                Some(Action::DeleteCompleted),
            ),
        ];
        if let Some(q) = q {
            v.extend([
                None,
                t(
                    icon::PLAY_CIRCLE,
                    "Start queue",
                    !running,
                    Some(Action::StartQueue(q)),
                ),
                t(
                    icon::STOP_CIRCLE,
                    "Stop queue",
                    running,
                    Some(Action::StopQueue(q)),
                ),
            ]);
        }
        v.extend([
            None,
            t(
                icon::CALENDAR_DOTS,
                "Scheduler",
                true,
                Some(Action::Queues(q)),
            ),
            t(icon::GEAR_SIX, "Options", true, Some(Action::Options)),
        ]);
        v
    }

    pub(crate) fn toolbar(&mut self, ui: &mut Ui) {
        let pal = theme::palette(ui.ctx());
        egui::Panel::top("toolbar")
            .exact_size(theme::TOOLBAR_H)
            .frame(
                egui::Frame::NONE
                    .fill(pal.bg_app)
                    .inner_margin(egui::Margin::symmetric(theme::margin(theme::GUTTER), 0)),
            )
            .show(ui, |ui| {
                let tools = self.tools();
                let gap = 2.0;
                let width = |compact: bool, items: &[Option<Tool>]| -> f32 {
                    let pill = if compact { 148.0 } else { 168.0 };
                    let b = if compact { theme::PILL_H } else { TOOL_W };
                    pill + theme::SP2
                        + DIVIDER_W
                        + items
                            .iter()
                            .map(|t| if t.is_some() { b } else { DIVIDER_W } + gap)
                            .sum::<f32>()
                };
                let avail = ui.available_width();
                let compact = width(false, &tools) > avail;
                // Still too wide: trailing buttons move into a "More" menu.
                let mut shown = tools.len();
                if width(compact, &tools) > avail {
                    while shown > 0 && width(compact, &tools[..shown]) + theme::PILL_H + gap > avail
                    {
                        shown -= 1;
                    }
                }
                while shown > 0 && tools[shown - 1].is_none() {
                    shown -= 1;
                }
                let h = if compact { theme::PILL_H } else { 56.0 };
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    self.add_pill(ui, pal, compact);
                    ui.add_space(theme::SP2);
                    divider(ui, pal, h);
                    for t in &tools[..shown] {
                        match t {
                            None => divider(ui, pal, h),
                            Some(t) => {
                                let r = tool(ui, pal, t.glyph, t.label, t.enabled, compact);
                                if t.action.is_none() {
                                    r.on_disabled_hover_text(format!(
                                        "{}: not available yet",
                                        t.label
                                    ));
                                } else if r.clicked()
                                    && let Some(a) = t.action.clone()
                                {
                                    self.act(a);
                                }
                            }
                        }
                    }
                    let rest: Vec<&Tool> = tools[shown..].iter().flatten().collect();
                    if !rest.is_empty() {
                        let r = tool(ui, pal, icon::DOTS_THREE, "More", true, true);
                        egui::Popup::menu(&r).style(menu::style()).show(|ui| {
                            for t in rest {
                                let r = menu::item(
                                    ui,
                                    menu::Lead::Icon(t.glyph),
                                    t.label,
                                    None,
                                    t.enabled && t.action.is_some(),
                                );
                                if r.clicked()
                                    && let Some(a) = t.action.clone()
                                {
                                    self.act(a);
                                }
                            }
                        });
                    }
                });
            });
    }

    /// "Add URL" pill with the one accent-gradient control (the primary action).
    fn add_pill(&mut self, ui: &mut Ui, pal: &Palette, compact: bool) {
        let size = vec2(if compact { 148.0 } else { 168.0 }, theme::PILL_H);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        let painter = ui.painter_at(rect.expand(2.0));
        let radius = CornerRadius::same(theme::RADIUS_CARD + 2);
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
        let ig = galley(
            &painter,
            icon::LINK_SIMPLE,
            theme::font(theme::ICON_SM),
            pal.text2,
            20.0,
        );
        let x = rect.left() + theme::SP3 + 2.0;
        painter.galley(pos2(x, rect.center().y - ig.size().y / 2.0), ig, pal.text2);
        let tg = galley(
            &painter,
            "Add URL",
            theme::font(theme::BODY),
            pal.text,
            100.0,
        );
        painter.galley(
            pos2(
                x + theme::ICON_SM + theme::SP2,
                rect.center().y - tg.size().y / 2.0,
            ),
            tg,
            pal.text,
        );
        let sq = theme::PILL_H - 2.0 * theme::SP1 - 2.0;
        let b = egui::Rect::from_center_size(
            pos2(rect.right() - theme::SP1 - 1.0 - sq / 2.0, rect.center().y),
            vec2(sq, sq),
        );
        gradient_rect(&painter, b, f32::from(theme::RADIUS_CONTROL + 1), pal);
        let ig = galley(
            &painter,
            icon::DOWNLOAD_SIMPLE,
            theme::font(theme::ICON_TOOL - 2.0),
            Color32::WHITE,
            24.0,
        );
        painter.galley(b.center() - ig.size() / 2.0, ig, Color32::WHITE);
        if resp.has_focus() {
            painter.rect_stroke(
                rect,
                radius,
                Stroke::new(2.0, pal.accent_b),
                egui::StrokeKind::Outside,
            );
        }
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Add URL"));
        let sc = shortcut(ui.ctx(), egui::Key::N);
        if resp
            .on_hover_text(format!("Add a download ({sc})"))
            .clicked()
        {
            self.act(Action::AddUrl(None));
        }
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    pub(crate) fn status_bar(&mut self, ui: &mut Ui) {
        let pal = theme::palette(ui.ctx());
        egui::Panel::bottom("status")
            .exact_size(theme::STATUS_H)
            .frame(
                egui::Frame::NONE
                    .fill(pal.bg_app)
                    .inner_margin(egui::Margin::symmetric(theme::margin(theme::GUTTER) + 4, 0)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = theme::SP2;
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
                    let (g, gc) = if active > 0 {
                        (icon::ARROW_DOWN, pal.accent_a)
                    } else {
                        (icon::ARROW_DOWN, pal.text2)
                    };
                    ui.label(egui::RichText::new(g).size(theme::ICON_SM).color(gc));
                    ui.label(
                        egui::RichText::new(if active > 0 {
                            fmt::speed(speed)
                        } else {
                            "Idle".into()
                        })
                        .font(theme::font_bold(theme::BODY))
                        .color(if active > 0 {
                            pal.text
                        } else {
                            pal.text2
                        }),
                    );
                    if active > 0 {
                        self.sparkline(ui, pal);
                    }
                    let mut parts = vec![format!("{active} active")];
                    if waiting > 0 {
                        parts.push(format!("{waiting} waiting"));
                    }
                    parts.push(format!("{queued} queued"));
                    ui.add_space(theme::SP2);
                    ui.label(small(parts.join(", "), pal.text2));
                    if let Some(r) = self.store.global_limit {
                        ui.add_space(theme::SP2);
                        let r = ui
                            .add(
                                egui::Label::new(small(
                                    format!("{}  Limit {}", icon::GAUGE, fmt::speed(r as f64)),
                                    pal.text2,
                                ))
                                .sense(Sense::click()),
                            )
                            .on_hover_text("Total speed limit. Click to change it.");
                        if r.clicked() {
                            self.open_options(Some(crate::options_win::LIMITS_PAGE));
                        }
                    }
                    if self.store.offline {
                        ui.add_space(theme::SP2);
                        ui.label(small(
                            format!("{}  No network", icon::WIFI_SLASH),
                            pal.paused,
                        ));
                        crate::widgets::form::info(
                            ui,
                            "Your internet connection is down, so rdm paused the \
                             downloads. They start again by themselves when the \
                             connection is back.",
                        );
                    }
                    if let Some(armed) = self.store.armed() {
                        ui.add_space(theme::SP2);
                        let r = ui
                            .add(
                                egui::Label::new(small(
                                    format!(
                                        "{}  {} after {}",
                                        icon::POWER,
                                        fmt::when_done(armed.action),
                                        armed.what
                                    ),
                                    pal.accent_a,
                                ))
                                .truncate()
                                .sense(Sense::click()),
                            )
                            .on_hover_text("Click to change or turn off");
                        egui::Popup::menu(&r).style(menu::style()).show(|ui| {
                            self.when_done_items(ui, armed.holder);
                        });
                    }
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
                            ui.label(small(format!("{g}  {}", n.text), c));
                        } else if let Some(info) = &self.store.info {
                            ui.label(small(
                                format!("{}  {}", icon::FOLDER_SIMPLE, info.default_dir),
                                pal.text2,
                            ));
                        }
                    });
                });
            });
    }

    fn sparkline(&self, ui: &mut Ui, pal: &Palette) {
        let (rect, _) = ui.allocate_exact_size(vec2(72.0, 18.0), Sense::hover());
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
                rect.bottom() - num::f64_to_f32(v / max) * rect.height(),
            )
        };
        let line: Vec<Pos2> = pts.into_iter().map(to).collect();
        ui.painter()
            .add(egui::Shape::line(line, Stroke::new(1.5, pal.accent_a)));
    }
}

/// A title bar drawn inside the window, for checking titles and layouts on
/// compositors that draw none (Hyprland). Debug aid: `RDM_TITLEBAR=windows|gnome|macos`
/// or `rdm --titlebar=...`. Drag moves the window; the buttons work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleStyle {
    Windows,
    Gnome,
    MacOs,
}

impl TitleStyle {
    pub fn from_key(k: &str) -> Option<Self> {
        match k.trim().to_ascii_lowercase().as_str() {
            "windows" | "win" | "1" | "on" => Some(Self::Windows),
            "gnome" | "gtk" | "linux" => Some(Self::Gnome),
            "macos" | "mac" => Some(Self::MacOs),
            _ => None,
        }
    }

    pub fn height(self) -> f32 {
        match self {
            Self::Windows => 32.0,
            Self::Gnome => 38.0,
            Self::MacOs => 28.0,
        }
    }
}

/// Draw the title bar across the top of `ui` (a whole viewport).
#[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
pub(crate) fn title_bar(ui: &mut Ui, style: TitleStyle, title: &str) {
    let pal = theme::palette(ui.ctx());
    let h = style.height();
    let full = ui.max_rect();
    let rect = egui::Rect::from_min_size(full.min, vec2(full.width(), h));
    let focused = ui.input(|i| i.viewport().focused.unwrap_or(true));
    let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
    let bg = match style {
        TitleStyle::Windows => pal.bg_app,
        TitleStyle::Gnome | TitleStyle::MacOs => theme::lerp(pal.bg_app, pal.bg_pill, 0.6),
    };
    ui.painter().rect_filled(rect, 0.0, bg);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, pal.hairline),
    );
    let drag = ui.interact(rect, ui.id().with("fake-titlebar"), Sense::click_and_drag());
    if drag.drag_started() {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    if drag.double_clicked() {
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    }
    let fg = if focused { pal.text } else { pal.text2 };
    // Buttons: (glyph, command), drawn per style.
    let cmds = [
        (
            icon::MINUS,
            egui::ViewportCommand::Minimized(true),
            "Minimize",
        ),
        (
            if maximized { icon::COPY } else { icon::SQUARE },
            egui::ViewportCommand::Maximized(!maximized),
            "Maximize",
        ),
        (icon::X, egui::ViewportCommand::Close, "Close"),
    ];
    match style {
        TitleStyle::Windows => {
            let g = galley(
                ui.painter(),
                title,
                theme::font(theme::SMALL + 0.5),
                fg,
                rect.width() - 160.0,
            );
            ui.painter().galley(
                pos2(rect.left() + 12.0, rect.center().y - g.size().y / 2.0),
                g,
                fg,
            );
            let bw = 46.0;
            for (i, (glyph, cmd, name)) in cmds.into_iter().enumerate() {
                let r = egui::Rect::from_min_size(
                    pos2(rect.right() - bw * (3 - i) as f32, rect.top()),
                    vec2(bw, h),
                );
                let resp = ui.interact(r, ui.id().with(("tb", i)), Sense::click());
                let close = i == 2;
                if resp.hovered() {
                    let c = if close {
                        Color32::from_rgb(0xC4, 0x2B, 0x1C)
                    } else {
                        pal.row_hover
                    };
                    ui.painter().rect_filled(r, 0.0, c);
                }
                let c = if close && resp.hovered() {
                    Color32::WHITE
                } else {
                    fg
                };
                let g = galley(ui.painter(), glyph, theme::font(14.0), c, bw);
                ui.painter().galley(r.center() - g.size() / 2.0, g, c);
                if resp.on_hover_text(name).clicked() {
                    ui.ctx().send_viewport_cmd(cmd);
                }
            }
        }
        TitleStyle::Gnome => {
            let g = galley(
                ui.painter(),
                title,
                theme::font_bold(theme::BODY),
                fg,
                rect.width() - 200.0,
            );
            ui.painter().galley(rect.center() - g.size() / 2.0, g, fg);
            for (i, (glyph, cmd, name)) in cmds.into_iter().enumerate() {
                let c = pos2(rect.right() - 20.0 - 32.0 * (2 - i) as f32, rect.center().y);
                let r = egui::Rect::from_center_size(c, vec2(24.0, 24.0));
                let resp = ui.interact(r, ui.id().with(("tb", i)), Sense::click());
                let bg = if resp.hovered() {
                    pal.button_hover
                } else {
                    pal.button
                };
                ui.painter().circle_filled(c, 12.0, bg);
                let g = galley(ui.painter(), glyph, theme::font(12.0), fg, 24.0);
                ui.painter().galley(c - g.size() / 2.0, g, fg);
                if resp.on_hover_text(name).clicked() {
                    ui.ctx().send_viewport_cmd(cmd);
                }
            }
        }
        TitleStyle::MacOs => {
            let g = galley(
                ui.painter(),
                title,
                theme::font_bold(theme::SMALL + 0.5),
                fg,
                rect.width() - 160.0,
            );
            ui.painter().galley(rect.center() - g.size() / 2.0, g, fg);
            let colors = [
                Color32::from_rgb(0xFE, 0x5F, 0x57),
                Color32::from_rgb(0xFE, 0xBC, 0x2E),
                Color32::from_rgb(0x28, 0xC8, 0x40),
            ];
            // Close, minimise, zoom from the left.
            let order = [2usize, 0, 1];
            for (slot, i) in order.into_iter().enumerate() {
                let (_, cmd, name) = cmds[i].clone();
                let c = pos2(rect.left() + 18.0 + 20.0 * slot as f32, rect.center().y);
                let r = egui::Rect::from_center_size(c, vec2(14.0, 14.0));
                let resp = ui.interact(r, ui.id().with(("tb", i)), Sense::click());
                let col = if focused { colors[slot] } else { pal.track };
                ui.painter().circle_filled(c, 6.0, col);
                if resp.on_hover_text(name).clicked() {
                    ui.ctx().send_viewport_cmd(cmd);
                }
            }
        }
    }
}

impl RdmApp {
    /// The debug title bar as a top panel of the current viewport.
    pub(crate) fn fake_title_panel(&self, ui: &mut Ui, id: &str, title: &str) {
        fake_title_panel(self.frames.titlebar, ui, id, title);
    }
}

/// The debug title bar across the top of a window (see `Frames::titlebar`).
pub(crate) fn fake_title_panel(style: Option<TitleStyle>, ui: &mut Ui, id: &str, title: &str) {
    let Some(style) = style else {
        return;
    };
    egui::Panel::top(egui::Id::new(("fake-title", id)))
        .exact_size(style.height())
        .frame(egui::Frame::NONE)
        .show(ui, |ui| title_bar(ui, style, title));
}
