//! The menu bar: the menus and the filter pill.

use egui::{Align, Color32, CornerRadius, Layout, Sense, Stroke, Ui, pos2, vec2};
use egui_phosphor::regular as icon;
use ldm_ipc::api::QueueId;

use super::{shortcut, shortcut_sym};
use crate::app::{Action, Density, LdmApp};
use crate::fmt;
use crate::list::galley;
use crate::theme::{self, Palette};
use crate::widgets::menu::{self, Lead};

impl LdmApp {
    /// The "when done" choices for one download or queue (radio items), plus a
    /// note when another holder has it now (choosing moves it).
    pub(crate) fn when_done_items(&mut self, ui: &mut Ui, holder: crate::store::Holder) {
        let armed = self.store.armed();
        let current = armed
            .as_ref()
            .filter(|a| a.holder == holder)
            .map(|a| a.action);
        let tip = crate::win::queues::when_done_tip(armed, holder);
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

    fn menus(&mut self, ui: &mut Ui) {
        let mut bar = crate::widgets::menubar::Bar::begin(ui, "titles");
        bar.menu(ui, "File", |ui| self.file_menu(ui));
        bar.menu(ui, "Downloads", |ui| self.downloads_menu(ui));
        bar.menu(ui, "Queues", |ui| self.queues_menu(ui));
        bar.menu(ui, "View", |ui| self.view_menu(ui));
        bar.menu(ui, "Help", |ui| {
            if self.store.info.as_ref().is_some_and(|i| i.updates) {
                self.entry(
                    ui,
                    Lead::Icon(icon::ARROW_CIRCLE_UP),
                    "Check for updates",
                    None,
                    true,
                    Action::CheckUpdates,
                );
                ui.separator();
            }
            menu::note(ui, &format!("LDM {}", env!("CARGO_PKG_VERSION")));
            menu::note(ui, "MIT license");
        });
        bar.end(ui);
    }

    /// A menu item that does `a` when clicked.
    fn entry(
        &mut self,
        ui: &mut Ui,
        lead: Lead<'_>,
        label: &str,
        keys: Option<&str>,
        on: bool,
        a: Action,
    ) {
        if menu::item(ui, lead, label, keys, on).clicked() {
            self.act(a);
        }
    }

    fn file_menu(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let n = shortcut(&ctx, egui::Key::N);
        let many = ctx.format_shortcut(&egui::KeyboardShortcut::new(
            egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
            egui::Key::N,
        ));
        let options = shortcut_sym(&ctx, ",");
        let quit = shortcut(&ctx, egui::Key::Q);
        self.entry(
            ui,
            Lead::Icon(icon::PLUS),
            "Add URL...",
            Some(&n),
            true,
            Action::AddUrl(None),
        );
        self.entry(
            ui,
            Lead::Icon(icon::LIST_PLUS),
            "Add many downloads...",
            Some(&many),
            true,
            Action::Batch(None),
        );
        menu::separator(ui);
        self.entry(
            ui,
            Lead::Icon(icon::GEAR_SIX),
            "Options...",
            Some(&options),
            true,
            Action::Options,
        );
        menu::separator(ui);
        self.entry(
            ui,
            Lead::Icon(icon::SIGN_OUT),
            "Exit",
            Some(&quit),
            true,
            Action::Quit,
        );
    }

    fn downloads_menu(&mut self, ui: &mut Ui) {
        let sel = !self.sel.is_empty();
        let all = shortcut(ui.ctx(), egui::Key::A);
        let (resume, stop, any) = (self.can_resume(), self.can_stop(), self.any_active());
        self.entry(
            ui,
            Lead::Icon(icon::PLAY),
            "Resume",
            Some("Space"),
            resume,
            Action::Resume,
        );
        self.entry(
            ui,
            Lead::Icon(icon::PAUSE),
            "Stop",
            None,
            stop,
            Action::Stop,
        );
        self.entry(
            ui,
            Lead::Icon(icon::STOP),
            "Stop all",
            None,
            any,
            Action::StopAll,
        );
        menu::separator(ui);
        self.entry(
            ui,
            Lead::Icon(icon::TRASH),
            "Delete...",
            Some("Del"),
            sel,
            Action::Delete,
        );
        let done = self.any_completed();
        self.entry(
            ui,
            Lead::Icon(icon::BROOM),
            "Delete completed",
            None,
            done,
            Action::DeleteCompleted,
        );
        menu::separator(ui);
        self.entry(
            ui,
            Lead::Icon(icon::SELECTION_ALL),
            "Select all",
            Some(&all),
            true,
            Action::SelectAll,
        );
    }

    fn queues_menu(&mut self, ui: &mut Ui) {
        let focused = Action::Queues(self.focused_queue());
        self.entry(
            ui,
            Lead::Icon(icon::CALENDAR_DOTS),
            "Queues and scheduler...",
            None,
            true,
            focused,
        );
        menu::separator(ui);
        let queues: Vec<(QueueId, String, bool)> = self
            .store
            .queues
            .iter()
            .map(|q| (q.id, q.name.clone(), q.running))
            .collect();
        for (id, name, running) in queues {
            let name = ldm_model::queue_display_name(&name);
            if running {
                let label = format!("Stop {name}");
                self.entry(
                    ui,
                    Lead::Icon(icon::STOP_CIRCLE),
                    &label,
                    None,
                    true,
                    Action::StopQueue(id),
                );
            } else {
                let label = format!("Start {name}");
                self.entry(
                    ui,
                    Lead::Icon(icon::PLAY_CIRCLE),
                    &label,
                    None,
                    true,
                    Action::StartQueue(id),
                );
            }
        }
    }

    fn view_menu(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let pref = ctx.options(|o| o.theme_preference);
        menu::heading(ui, "Theme");
        for (p, l) in [
            (egui::ThemePreference::System, "Follow the system"),
            (egui::ThemePreference::Light, "Light"),
            (egui::ThemePreference::Dark, "Dark"),
        ] {
            if menu::item(ui, Lead::Radio(pref == p), l, None, true).clicked() {
                self.set_theme(p);
            }
        }
        menu::separator(ui);
        menu::heading(ui, "Rows");
        for (d, l) in [
            (Density::Comfortable, "Comfortable (two lines)"),
            (Density::Compact, "Compact"),
        ] {
            if menu::item(ui, Lead::Radio(self.density == d), l, None, true).clicked() {
                self.set_density(d);
            }
        }
        menu::separator(ui);
        let b = shortcut(&ctx, egui::Key::B);
        let open = self.sidebar_open;
        self.entry(
            ui,
            Lead::Check(open),
            "Sidebar",
            Some(&b),
            true,
            Action::ToggleSidebar,
        );
        menu::separator(ui);
        let z = ctx.zoom_factor();
        let (plus, minus) = (shortcut_sym(&ctx, "+"), shortcut_sym(&ctx, "\u{2212}"));
        let actual = format!("Actual size ({:.0}%)", z * 100.0);
        let zero = shortcut(&ctx, egui::Key::Num0);
        self.entry(
            ui,
            Lead::Icon(icon::MAGNIFYING_GLASS_PLUS),
            "Zoom in",
            Some(&plus),
            z < 3.0,
            Action::Zoom(1),
        );
        self.entry(
            ui,
            Lead::Icon(icon::MAGNIFYING_GLASS_MINUS),
            "Zoom out",
            Some(&minus),
            z > 0.5,
            Action::Zoom(-1),
        );
        self.entry(
            ui,
            Lead::None,
            &actual,
            Some(&zero),
            (z - 1.0).abs() > 0.01,
            Action::Zoom(0),
        );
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
}
