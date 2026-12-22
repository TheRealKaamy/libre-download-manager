//! The toolbar: the Add pill and buttons with an icon over a label.

use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{Color32, CornerRadius, Painter, Sense, Stroke, Ui, pos2, vec2};
use egui_phosphor::regular as icon;
use ldm_model::num;

use super::shortcut;
use crate::app::{Action, LdmApp};
use crate::list::galley;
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

impl LdmApp {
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
}
