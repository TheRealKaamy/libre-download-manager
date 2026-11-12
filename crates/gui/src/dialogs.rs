//! Dialog windows. Each dialog is its own OS window (an egui
//! immediate viewport) with the title in the title bar, the window background, the
//! default button on Enter and Esc to cancel; no overlay over the main window. Where
//! the backend can't open windows (tests), egui embeds them in the main window.
//!
//! Flow (each step can be turned off in settings): Add URL, then the probe, then
//! File Info, then Start (the download window, then Download complete) or
//! Download later.

use std::path::PathBuf;
use std::sync::mpsc;

use egui::{Key, RichText, Ui, Vec2, ViewportCommand, ViewportId, vec2};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{
    AddRequest, DetailView, DuplicateChoice, ItemId, ItemPatch, ProbeView, QueueId, Request, Span,
};

use crate::app::{Action, Pending, RdmApp};
use crate::fmt;
use crate::list::{bar_state, galley, status_text};
use crate::store::{Shown, shown};
use crate::theme;
use crate::widgets::controls::{self, Kind};
use crate::widgets::menu::{self, Lead};
use crate::widgets::segbar::{self, Bar};

/// Where dialog windows go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    /// Separate OS windows (embedded `egui::Window`s where the backend has none).
    Native,
    /// The topmost dialog fills the main window instead (offscreen renders).
    Inline,
}

const MARGIN: f32 = theme::SP5;
/// Indent that lines hints up with the fields of [`controls::row`].
const FIELD_X: f32 = controls::FACT_LABEL_W + theme::SP2;

#[derive(Debug, Default)]
pub struct AddUrl {
    pub url: String,
    pub referer: String,
    pub more: bool,
    /// "Download later" target suggested by the view the user came from.
    pub queue: Option<QueueId>,
    pub error: Option<String>,
    pub probing: bool,
    pub show_history: bool,
    focused: bool,
}

/// Recent addresses listed under the Add URL field.
const HISTORY_SHOWN: usize = 8;

impl AddUrl {
    pub fn new(url: String, queue: Option<QueueId>) -> Self {
        Self {
            url,
            queue,
            ..Self::default()
        }
    }

    fn valid(&self) -> bool {
        let t = self.url.trim();
        (t.starts_with("http://") || t.starts_with("https://")) && t.len() > 8
    }
}

#[derive(Debug)]
pub struct FileInfo {
    /// The address as entered.
    pub source: String,
    pub referer: Option<String>,
    /// `None` when added without checking the address.
    pub probe: Option<ProbeView>,
    pub name: String,
    pub category: Option<String>,
    pub dest_dir: String,
    pub description: String,
    pub remember_folder: bool,
    pub queue: Option<QueueId>,
    pub busy: bool,
    pub error: Option<String>,
    picking: Option<mpsc::Receiver<Option<PathBuf>>>,
    focused: bool,
}

impl FileInfo {
    pub fn new(a: &AddUrl, probe: Option<ProbeView>, default_dir: &str) -> Self {
        let name = probe
            .as_ref()
            .map(|p| p.file_name.clone())
            .or_else(|| {
                url::Url::parse(a.url.trim()).ok().and_then(|u| {
                    u.path_segments()
                        .and_then(|mut s| s.next_back().map(str::to_string))
                        .filter(|s| !s.is_empty())
                })
            })
            .unwrap_or_else(|| "download".into());
        Self {
            source: a.url.trim().to_string(),
            referer: Some(a.referer.trim().to_string()).filter(|r| !r.is_empty()),
            category: probe.as_ref().and_then(|p| p.category.clone()),
            dest_dir: probe
                .as_ref()
                .map(|p| p.dest_dir.clone())
                .unwrap_or_else(|| default_dir.to_string()),
            probe,
            name,
            description: String::new(),
            remember_folder: false,
            queue: a.queue,
            busy: false,
            error: None,
            picking: None,
            focused: false,
        }
    }

    fn request(&self, start: bool) -> AddRequest {
        AddRequest {
            url: self.source.clone(),
            dest_dir: Some(self.dest_dir.trim().to_string()).filter(|d| !d.is_empty()),
            file_name: Some(self.name.trim().to_string()).filter(|n| !n.is_empty()),
            description: Some(self.description.trim().to_string()).filter(|d| !d.is_empty()),
            referer: self.referer.clone(),
            category: self.category.clone(),
            queue: if start { None } else { self.queue },
            start,
            on_duplicate: None,
        }
    }
}

#[derive(Debug)]
pub struct Duplicate {
    pub request: AddRequest,
    pub existing: Option<ItemId>,
    pub existing_name: Option<String>,
    pub path_exists: Option<String>,
}

impl Duplicate {
    pub fn new(
        request: AddRequest,
        existing: Option<ItemId>,
        existing_name: Option<String>,
        path_exists: Option<String>,
    ) -> Self {
        Self {
            request,
            existing,
            existing_name,
            path_exists,
        }
    }
}

#[derive(Debug)]
pub struct Confirm {
    pub ids: Vec<ItemId>,
    pub unfinished: usize,
}

impl Confirm {
    pub fn delete(ids: Vec<ItemId>, unfinished: usize) -> Self {
        Self { ids, unfinished }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProgressWin {
    pub id: ItemId,
    pub details: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompleteWin {
    pub id: ItemId,
    pub dont_show: bool,
}

#[derive(Debug)]
pub struct Properties {
    pub id: ItemId,
    pub url: String,
    pub referer: String,
    pub description: String,
    pub category: Option<String>,
    pub error: Option<String>,
    pub busy: bool,
}

/// What a dialog window asks for.
struct Spec {
    id: ViewportId,
    title: String,
    size: Vec2,
    resizable: bool,
}

impl Spec {
    fn new(
        key: impl std::hash::Hash + std::fmt::Debug,
        title: impl Into<String>,
        (w, h): (f32, f32),
    ) -> Self {
        Self {
            id: dialog_id(key),
            title: title.into(),
            size: vec2(w, h),
            resizable: false,
        }
    }
}

fn dialog_id(key: impl std::hash::Hash + std::fmt::Debug) -> ViewportId {
    ViewportId::from_hash_of(("rdm-dialog", key))
}

/// Dialog window sizes (logical px). Heights are first guesses: fixed-size windows
/// take the height their content needs.
pub mod size {
    pub const ADD_URL: (f32, f32) = (540.0, 150.0);
    pub const FILE_INFO: (f32, f32) = (600.0, 470.0);
    pub const DUPLICATE: (f32, f32) = (620.0, 190.0);
    pub const DELETE: (f32, f32) = (480.0, 190.0);
    pub const PROGRESS: (f32, f32) = (560.0, 380.0);
    pub const PROGRESS_DETAILS: (f32, f32) = (560.0, 600.0);
    pub const COMPLETE: (f32, f32) = (540.0, 300.0);
    pub const PROPERTIES: (f32, f32) = (600.0, 540.0);
}

/// Bottom button bar under a hairline. Buttons are added right to left, default
/// button first so it ends up rightmost (GNOME/macOS order).
fn footer(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let pal = theme::palette(ui.ctx());
    let rect = ui.max_rect();
    let top = rect.bottom() - theme::CONTROL_H - MARGIN;
    ui.painter().hline(
        egui::Rangef::new(rect.left() - MARGIN, rect.right() + MARGIN),
        top,
        egui::Stroke::new(1.0, pal.hairline),
    );
    let inner = egui::Rect::from_min_max(
        egui::pos2(rect.left(), rect.bottom() - theme::CONTROL_H),
        rect.max,
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    child.spacing_mut().item_spacing.x = theme::SP2;
    add(&mut child);
}

/// Draw a dialog body; returns the window height it needs (content, gap, button
/// bar, margins).
fn body<F: FnOnce(&mut RdmApp, &mut Ui)>(app: &mut RdmApp, ui: &mut Ui, f: &mut Option<F>) -> f32 {
    let top = ui.max_rect().top();
    if let Some(f) = f.take() {
        f(app, ui);
    }
    // The layout cursor, not min_rect: panels size their Ui to the whole window.
    let used = ui.cursor().top() - ui.spacing().item_spacing.y - top;
    used + theme::SP4 + MARGIN + theme::CONTROL_H + 2.0 * MARGIN
}

/// A flat text button for disclosure toggles ("More options").
fn disclosure(ui: &mut Ui, open: bool, open_text: &str, closed_text: &str) -> bool {
    let (t, g) = if open {
        (open_text, icon::CARET_DOWN)
    } else {
        (closed_text, icon::CARET_RIGHT)
    };
    ui.add(egui::Button::new(format!("{g}  {t}")).frame(false))
        .clicked()
}

fn heading(ui: &mut Ui, text: &str) {
    let pal = theme::palette(ui.ctx());
    ui.label(
        RichText::new(text)
            .font(theme::font_bold(theme::HEADING))
            .color(pal.text),
    );
}

fn muted(ui: &mut Ui, text: &str) {
    let pal = theme::palette(ui.ctx());
    ui.label(RichText::new(text).color(pal.text2));
}

fn pressed(ui: &Ui, k: Key) -> bool {
    ui.input(|i| i.key_pressed(k))
}

fn close_requested(ui: &Ui) -> bool {
    ui.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape))
}

fn folder_of(it: &rdm_ipc::api::ItemView) -> String {
    it.path
        .as_deref()
        .and_then(|p| std::path::Path::new(p).parent())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| it.dest_dir.clone())
}

impl RdmApp {
    /// Show one dialog window; `content` draws into its body. Fixed-size windows
    /// take the height their content needs (measured each frame; the size in `spec`
    /// is the first guess), so text never runs into the button bar.
    fn window(
        &mut self,
        ctx: &egui::Context,
        inline: &mut Option<&mut Ui>,
        spec: Spec,
        content: impl FnOnce(&mut Self, &mut Ui),
    ) {
        let pal = theme::palette(ctx);
        let frame = egui::Frame::NONE
            .fill(pal.bg_app)
            .inner_margin(egui::Margin::same(MARGIN as i8));
        let mut size = spec.size;
        if !spec.resizable
            && let Some(h) = self.win_heights.get(&spec.id)
        {
            size.y = *h;
        }
        let id = spec.id;
        let fit = !spec.resizable;
        let mut content = Some(content);
        let needed = if self.window_mode == WindowMode::Inline {
            let Some(ui) = inline.take() else {
                return;
            };
            self.inline_size = Some(size);
            egui::CentralPanel::default()
                .frame(frame)
                .show(ui, |ui| body(self, ui, &mut content))
                .inner
        } else {
            let builder = egui::ViewportBuilder::default()
                .with_title(spec.title)
                .with_app_id("rdm")
                .with_inner_size(size)
                .with_min_inner_size(if fit { size } else { spec.size })
                .with_resizable(spec.resizable)
                .with_maximize_button(spec.resizable);
            let embedded = ctx.embed_viewports();
            ctx.show_viewport_immediate(id, builder, |ui, _| {
                if embedded {
                    // In-window fallback (tests): lay out at the window's size.
                    frame.show(ui, |ui| {
                        ui.set_width(size.x - 2.0 * MARGIN);
                        ui.set_height(size.y - 2.0 * MARGIN);
                        body(self, ui, &mut content);
                    });
                    size.y
                } else {
                    egui::CentralPanel::default()
                        .frame(frame)
                        .show(ui, |ui| body(self, ui, &mut content))
                        .inner
                }
            })
        };
        let needed = needed.round();
        if fit && (needed - size.y).abs() >= 1.0 {
            self.win_heights.insert(id, needed);
            ctx.request_repaint();
        }
    }

    pub(crate) fn any_dialog(&self) -> bool {
        self.add_url.is_some()
            || self.file_info.is_some()
            || self.duplicate.is_some()
            || self.confirm_delete.is_some()
            || self.properties.is_some()
            || !self.progress_wins.is_empty()
            || !self.complete_wins.is_empty()
    }

    /// Draw every open dialog. In [`WindowMode::Inline`] only the topmost one is
    /// drawn, into `root`.
    pub(crate) fn dialogs(&mut self, ctx: &egui::Context, root: Option<&mut Ui>) {
        let mut inline = root;
        if self.duplicate.is_some() {
            self.duplicate_dialog(ctx, &mut inline);
        }
        if self.file_info.is_some() {
            self.file_info_dialog(ctx, &mut inline);
        }
        if self.add_url.is_some() {
            self.add_url_dialog(ctx, &mut inline);
        }
        if self.confirm_delete.is_some() {
            self.delete_dialog(ctx, &mut inline);
        }
        if self.properties.is_some() {
            self.properties_dialog(ctx, &mut inline);
        }
        for w in self.complete_wins.clone().into_iter().rev() {
            self.complete_dialog(ctx, &mut inline, w);
        }
        for w in self.progress_wins.clone().into_iter().rev() {
            self.progress_dialog(ctx, &mut inline, w);
        }
        self.update_watch();
    }

    /// Bring an open dialog window to the front.
    pub(crate) fn focus_dialog(&self, key: impl std::hash::Hash + std::fmt::Debug) {
        if let Some(ctx) = &self.ctx {
            ctx.send_viewport_cmd_to(dialog_id(key), ViewportCommand::Focus);
        }
    }

    // -- Add URL -------------------------------------------------------------------

    fn add_url_dialog(&mut self, ctx: &egui::Context, inline: &mut Option<&mut Ui>) {
        let spec = Spec::new("add-url", "Add a download", size::ADD_URL);
        self.window(ctx, inline, spec, |app, ui| {
            let Some(a) = app.add_url.as_mut() else {
                return;
            };
            let mut ok = false;
            let mut anyway = false;
            let mut cancel = close_requested(ui);
            let history = app.url_history.clone();
            let mut pick: Option<String> = None;
            let mut clear = false;
            let r = controls::row_with_id(ui, "Address", |ui, lid| {
                let hist_w = theme::CONTROL_H + 4.0;
                let field_w = ui.available_width() - hist_w - theme::SP2;
                let r = ui
                    .allocate_ui(vec2(field_w, theme::CONTROL_H + 4.0), |ui| {
                        controls::field(ui, egui::Id::new("add-url-field"), &mut a.url, "https://…")
                            .labelled_by(lid)
                    })
                    .inner;
                if controls::icon_button(
                    ui,
                    icon::CLOCK_COUNTER_CLOCKWISE,
                    "Recent addresses",
                    a.show_history,
                    !history.is_empty(),
                )
                .clicked()
                {
                    a.show_history = !a.show_history;
                }
                r
            });
            // Inline, not a popup: popups can't leave this small window, and the
            // window grows to fit the list.
            if a.show_history && !history.is_empty() {
                ui.add_space(theme::SP1);
                ui.horizontal(|ui| {
                    ui.add_space(FIELD_X);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for u in history.iter().take(HISTORY_SHOWN) {
                            if controls::list_entry(ui, u).clicked() {
                                pick = Some(u.clone());
                            }
                        }
                        ui.add_space(theme::SP1);
                        if ui
                            .add(
                                egui::Button::new(format!("{}  Clear history", icon::TRASH))
                                    .frame(false),
                            )
                            .clicked()
                        {
                            clear = true;
                        }
                    });
                });
            }
            if !a.focused {
                a.focused = true;
                r.request_focus();
            }
            if r.changed() {
                a.error = None;
            }
            if let Some(u) = pick {
                a.url = u;
                a.error = None;
                a.show_history = false;
            }
            if clear {
                a.show_history = false;
            }
            if a.more {
                ui.add_space(theme::SP2);
                controls::field_row(
                    ui,
                    "Referer",
                    egui::Id::new("add-url-referer"),
                    &mut a.referer,
                    "Page the link came from (optional)",
                );
            }
            let pal = theme::palette(ui.ctx());
            if a.probing {
                ui.add_space(theme::SP2);
                ui.horizontal(|ui| {
                    ui.add_space(FIELD_X);
                    ui.add(egui::Spinner::new().size(14.0).color(pal.text2));
                    ui.label(
                        RichText::new("Checking the address…")
                            .size(theme::SMALL + 0.5)
                            .color(pal.text2),
                    );
                });
            } else if let Some(e) = &a.error {
                ui.horizontal(|ui| {
                    ui.add_space(FIELD_X);
                    controls::message(ui, icon::WARNING_CIRCLE, e, pal.error);
                });
            }
            let valid = a.valid() && !a.probing;
            footer(ui, |ui| {
                let primary = if a.error.is_some() { "Try again" } else { "OK" };
                if controls::button(ui, primary, Kind::Primary, valid).clicked() {
                    ok = true;
                }
                if a.error.is_some()
                    && controls::button(ui, "Add anyway", Kind::Secondary, valid)
                        .on_hover_text("Fill in the details yourself")
                        .clicked()
                {
                    anyway = true;
                }
                if controls::button(ui, "Cancel", Kind::Secondary, true).clicked() {
                    cancel = true;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if disclosure(ui, a.more, "Fewer options", "More options") {
                        a.more = !a.more;
                    }
                });
            });
            if valid && pressed(ui, Key::Enter) {
                ok = true;
            }
            if clear {
                app.clear_url_history();
            }
            if cancel {
                app.add_url = None;
            } else if ok {
                app.probe_add_url();
            } else if anyway {
                app.open_file_info(None);
            }
        });
    }

    fn probe_add_url(&mut self) {
        let file_info = self.flow.file_info;
        let Some(a) = self.add_url.as_mut() else {
            return;
        };
        a.probing = true;
        a.error = None;
        let url = a.url.trim().to_string();
        let referer = Some(a.referer.trim().to_string()).filter(|r| !r.is_empty());
        if file_info {
            self.request(Request::Probe { url, referer }, Pending::Probe);
        } else {
            // File Info switched off: add and start with the defaults.
            self.send_add(AddRequest {
                url,
                referer,
                start: true,
                ..AddRequest::default()
            });
        }
    }

    pub(crate) fn open_file_info(&mut self, probe: Option<ProbeView>) {
        let Some(a) = self.add_url.take() else {
            return;
        };
        let dir = self
            .store
            .info
            .as_ref()
            .map(|i| i.default_dir.clone())
            .unwrap_or_default();
        self.file_info = Some(FileInfo::new(&a, probe, &dir));
    }

    // -- File Info -----------------------------------------------------------------

    fn file_info_dialog(&mut self, ctx: &egui::Context, inline: &mut Option<&mut Ui>) {
        let spec = Spec::new("file-info", "Download file info", size::FILE_INFO);
        let queues: Vec<(QueueId, String)> = self
            .store
            .queues
            .iter()
            .map(|q| (q.id, crate::sidebar::display_queue_name(&q.name)))
            .collect();
        let main_queue = self
            .store
            .queues
            .iter()
            .find(|q| q.builtin && q.name == "main")
            .map(|q| q.id);
        let cats: Vec<String> = self
            .store
            .categories
            .iter()
            .map(|c| c.name.clone())
            .collect();
        let repaint = ctx.clone();
        self.window(ctx, inline, spec, |app, ui| {
            let Some(f) = app.file_info.as_mut() else {
                return;
            };
            if let Some(rx) = &f.picking
                && let Ok(pick) = rx.try_recv()
            {
                if let Some(p) = pick {
                    f.dest_dir = p.to_string_lossy().into_owned();
                }
                f.picking = None;
            }
            if f.queue.is_none() {
                f.queue = main_queue;
            }
            let pal = theme::palette(ui.ctx());
            let mut start: Option<bool> = None;
            let mut cancel = close_requested(ui);
            ui.spacing_mut().item_spacing.y = theme::SP2;

            let shown_url = f
                .probe
                .as_ref()
                .map(|p| p.final_url.clone())
                .unwrap_or_else(|| f.source.clone());
            controls::fact(ui, "Address", &shown_url);
            ui.add_space(theme::SP1);
            let r = controls::field_row(
                ui,
                "File name",
                egui::Id::new("fi-name"),
                &mut f.name,
                "file name",
            );
            if !f.focused {
                f.focused = true;
                r.request_focus();
            }
            let facts = match &f.probe {
                Some(p) => {
                    let mut v = vec![
                        p.size
                            .map(fmt::size)
                            .unwrap_or_else(|| "Size unknown".into()),
                    ];
                    if let Some(t) = &p.content_type {
                        v.push(t.clone());
                    }
                    v.push(if p.resumable {
                        "can resume".into()
                    } else {
                        "can't resume if interrupted".into()
                    });
                    v.join("  ·  ")
                }
                None => "Not checked yet: size and type are known once it starts".into(),
            };
            ui.horizontal(|ui| {
                ui.add_space(FIELD_X);
                ui.label(RichText::new(facts).size(theme::SMALL).color(pal.text2));
            });
            ui.add_space(theme::SP1);
            controls::row(ui, "Category", |ui| {
                let cur = f.category.clone().unwrap_or_else(|| "None".into());
                controls::dropdown(ui, "Category", &cur, 220.0, |ui| {
                    if menu::item(ui, Lead::Radio(f.category.is_none()), "None", None, true)
                        .clicked()
                    {
                        f.category = None;
                    }
                    menu::separator(ui);
                    for c in &cats {
                        let on = f.category.as_ref() == Some(c);
                        if menu::item(ui, Lead::Radio(on), c, None, true).clicked() {
                            f.category = Some(c.clone());
                        }
                    }
                });
            });
            controls::row_with_id(ui, "Save to", |ui, lid| {
                let browse_w = 104.0;
                let field_w = ui.available_width() - browse_w - theme::SP2;
                ui.allocate_ui(vec2(field_w, theme::CONTROL_H + 4.0), |ui| {
                    controls::field(ui, egui::Id::new("fi-dir"), &mut f.dest_dir, "folder")
                        .labelled_by(lid)
                });
                if controls::button(ui, "Browse…", Kind::Secondary, f.picking.is_none()).clicked()
                {
                    f.picking = Some(pick_folder(&repaint, f.dest_dir.trim()));
                }
            });
            if let Some(c) = f.category.clone() {
                ui.horizontal(|ui| {
                    ui.add_space(FIELD_X);
                    controls::checkbox(
                        ui,
                        &mut f.remember_folder,
                        &format!("Use this folder for {c} from now on"),
                    );
                });
            }
            controls::field_row(
                ui,
                "Description",
                egui::Id::new("fi-desc"),
                &mut f.description,
                "optional",
            );
            controls::row(ui, "Later into", |ui| {
                let cur = f
                    .queue
                    .and_then(|q| queues.iter().find(|x| x.0 == q))
                    .map(|x| x.1.clone())
                    .unwrap_or_else(|| "No queue".into());
                controls::dropdown(ui, "Queue", &cur, 220.0, |ui| {
                    for (id, name) in &queues {
                        if menu::item(ui, Lead::Radio(f.queue == Some(*id)), name, None, true)
                            .clicked()
                        {
                            f.queue = Some(*id);
                        }
                    }
                });
            });
            if let Some(e) = &f.error {
                ui.horizontal(|ui| {
                    ui.add_space(FIELD_X);
                    controls::message(ui, icon::WARNING_CIRCLE, e, pal.error);
                });
            }
            let can = !f.busy && !f.name.trim().is_empty() && !f.dest_dir.trim().is_empty();
            footer(ui, |ui| {
                if controls::button(ui, "Start download", Kind::Primary, can).clicked() {
                    start = Some(true);
                }
                if controls::button(ui, "Download later", Kind::Secondary, can).clicked() {
                    start = Some(false);
                }
                if controls::button(ui, "Cancel", Kind::Secondary, true).clicked() {
                    cancel = true;
                }
            });
            if can && pressed(ui, Key::Enter) {
                start = Some(true);
            }
            if cancel {
                app.file_info = None;
                return;
            }
            let Some(s) = start else {
                return;
            };
            f.busy = true;
            f.error = None;
            let req = f.request(s);
            let remember = match (&f.category, f.remember_folder) {
                (Some(c), true) => Some((c.clone(), f.dest_dir.trim().to_string())),
                _ => None,
            };
            if let Some((cat, dir)) = remember
                && let Some(mut c) = app.store.categories.iter().find(|c| c.name == cat).cloned()
            {
                c.folder = Some(dir);
                app.request(
                    Request::SetCategory(c),
                    Pending::Other("Couldn't save the category folder"),
                );
            }
            app.send_add(req);
        });
    }

    // -- Duplicate -----------------------------------------------------------------

    fn duplicate_dialog(&mut self, ctx: &egui::Context, inline: &mut Option<&mut Ui>) {
        let spec = Spec::new("duplicate", "Already downloaded", size::DUPLICATE);
        self.window(ctx, inline, spec, |app, ui| {
            let Some(d) = app.duplicate.as_ref() else {
                return;
            };
            let mut choice: Option<Option<DuplicateChoice>> = None;
            if close_requested(ui) {
                choice = Some(None);
            }
            ui.spacing_mut().item_spacing.y = theme::SP1 + 2.0;
            if d.existing.is_some() {
                heading(ui, "This address is already in your list");
                match &d.existing_name {
                    Some(n) => muted(ui, &format!("\u{201c}{n}\u{201d} has the same address.")),
                    None => muted(ui, "A download with the same address exists."),
                }
            } else {
                heading(ui, "A file with this name already exists");
            }
            if let Some(p) = &d.path_exists {
                muted(ui, &format!("On disk: {p}"));
            }
            let (existing, on_disk) = (d.existing.is_some(), d.path_exists.is_some());
            footer(ui, |ui| {
                if controls::button(ui, "Add with a new name", Kind::Primary, true).clicked() {
                    choice = Some(Some(DuplicateChoice::Rename));
                }
                if on_disk
                    && controls::button(ui, "Replace the file", Kind::Secondary, true)
                        .on_hover_text("The old file stays until the new one is complete")
                        .clicked()
                {
                    choice = Some(Some(DuplicateChoice::Overwrite));
                }
                if existing
                    && controls::button(ui, "Show existing", Kind::Secondary, true).clicked()
                {
                    choice = Some(Some(DuplicateChoice::ShowExisting));
                }
                if controls::button(ui, "Cancel", Kind::Secondary, true).clicked() {
                    choice = Some(None);
                }
            });
            if pressed(ui, Key::Enter) {
                choice = Some(Some(DuplicateChoice::Rename));
            }
            if let Some(c) = choice {
                app.resolve_duplicate(c);
            }
        });
    }

    // -- Delete --------------------------------------------------------------------

    fn delete_dialog(&mut self, ctx: &egui::Context, inline: &mut Option<&mut Ui>) {
        let spec = Spec::new("delete", "Remove downloads", size::DELETE);
        self.window(ctx, inline, spec, |app, ui| {
            let Some(c) = app.confirm_delete.as_ref() else {
                return;
            };
            let mut decided: Option<bool> = None;
            if close_requested(ui) {
                decided = Some(false);
            }
            let n = c.ids.len();
            let what = if n == 1 {
                "this download".to_string()
            } else {
                format!("{n} downloads")
            };
            ui.spacing_mut().item_spacing.y = theme::SP1 + 2.0;
            heading(ui, &format!("Remove {what} from the list?"));
            if c.unfinished > 0 {
                let t = if c.unfinished == 1 {
                    "The unfinished download's partial data will be deleted.".to_string()
                } else {
                    format!(
                        "Partial data of {} unfinished downloads will be deleted.",
                        c.unfinished
                    )
                };
                ui.label(t);
            }
            muted(ui, "Finished files stay on disk.");
            footer(ui, |ui| {
                if controls::button(ui, "Remove", Kind::Danger, true).clicked() {
                    decided = Some(true);
                }
                if controls::button(ui, "Cancel", Kind::Secondary, true).clicked() {
                    decided = Some(false);
                }
            });
            if pressed(ui, Key::Enter) {
                decided = Some(true);
            }
            if let Some(yes) = decided
                && let Some(c) = app.confirm_delete.take()
                && yes
            {
                app.progress_wins.retain(|w| !c.ids.contains(&w.id));
                app.request(
                    Request::Remove {
                        ids: c.ids,
                        delete_files: false,
                    },
                    Pending::Other("Couldn't remove"),
                );
            }
        });
    }

    // -- Progress ------------------------------------------------------------------

    /// Open (or bring forward) the progress window of `id`.
    pub(crate) fn show_progress(&mut self, id: ItemId) {
        if self.progress_wins.iter().any(|w| w.id == id) {
            self.focus_dialog(("progress", id));
        } else {
            self.progress_wins.push(ProgressWin { id, details: false });
        }
    }

    /// Ask the host for connection detail of the newest window showing details.
    fn update_watch(&mut self) {
        let want = self
            .progress_wins
            .iter()
            .rev()
            .find(|w| w.details)
            .map(|w| w.id);
        if want != self.watched {
            self.watched = want;
            self.request(
                Request::WatchDetail { id: want },
                Pending::Other("Couldn't read download details"),
            );
        }
    }

    fn progress_dialog(
        &mut self,
        ctx: &egui::Context,
        inline: &mut Option<&mut Ui>,
        w: ProgressWin,
    ) {
        // The item may not have arrived yet (the Add reply can beat its event);
        // the window goes away on ItemRemoved.
        let Some(it) = self.store.items.get(&w.id).cloned() else {
            return;
        };
        let p = self.store.progress.get(&w.id).cloned();
        let s = shown(&it, p.as_ref());
        let finished = s == Shown::Completed;
        let total = p.as_ref().and_then(|p| p.total).or(it.total);
        let done = if finished {
            total.unwrap_or(it.done)
        } else {
            p.as_ref().map(|p| p.received).unwrap_or(it.done)
        };
        let pct = fmt::percent(done, total);
        let title = match pct {
            Some(v) if s.is_active() => format!("{v:.0}% {}", it.name),
            _ => it.name.clone(),
        };
        let sz = if w.details {
            size::PROGRESS_DETAILS
        } else {
            size::PROGRESS
        };
        let mut spec = Spec::new(("progress", w.id), title, sz);
        spec.resizable = w.details;
        self.window(ctx, inline, spec, |app, ui| {
            let pal = theme::palette(ui.ctx());
            let mut close = close_requested(ui);
            let mut toggle = false;
            ui.spacing_mut().item_spacing.y = theme::SP1 + 2.0;
            heading(ui, &it.name);
            ui.add(
                egui::Label::new(RichText::new(&it.url).size(theme::SMALL).color(pal.text2))
                    .truncate(),
            );
            ui.add_space(theme::SP3);
            controls::fact(ui, "Status", &status_text(&it, p.as_ref(), pal).line_long());
            controls::fact(
                ui,
                "File size",
                &total.map(fmt::size).unwrap_or_else(|| "Unknown".into()),
            );
            let got = match pct {
                Some(v) => format!("{}  ({v:.1}%)", fmt::size(done)),
                None => fmt::size(done),
            };
            controls::fact(ui, "Downloaded", &got);
            let detail = app
                .store
                .detail
                .as_ref()
                .filter(|d| d.progress.id == w.id && w.details)
                .cloned();
            let rate = match (&p, &detail) {
                (Some(p), Some(d)) if s.is_active() => format!(
                    "{}  (average {})",
                    fmt::speed(p.speed),
                    fmt::speed(d.avg_speed)
                ),
                (Some(p), _) if s.is_active() => fmt::speed(p.speed),
                _ => "—".into(),
            };
            controls::fact(ui, "Transfer rate", &rate);
            let eta = p
                .as_ref()
                .filter(|_| s.is_active())
                .and_then(|p| p.eta_secs)
                .map(fmt::eta)
                .unwrap_or_else(|| "—".into());
            controls::fact(ui, "Time left", &eta);
            let resumable = p.as_ref().map(|p| p.resumable).unwrap_or(it.resumable);
            controls::fact(ui, "Can resume", if resumable { "Yes" } else { "No" });
            ui.add_space(theme::SP3);
            let (bar, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), 14.0), egui::Sense::hover());
            let spans: Vec<Span> = match (&detail, &p) {
                (Some(d), _) => d.progress.spans.clone(),
                (None, Some(p)) => p.spans.clone(),
                _ => Vec::new(),
            };
            segbar::paint(
                ui.painter(),
                bar,
                &Bar {
                    total: if finished { total.or(Some(1)) } else { total },
                    done,
                    spans: &spans,
                    state: bar_state(s),
                    ticks: true,
                },
                pal,
            );
            if w.details {
                ui.add_space(theme::SP4);
                connection_table(ui, detail.as_ref());
            }
            let active = s.is_active();
            footer(ui, |ui| {
                if active {
                    if controls::button(ui, "Pause", Kind::Secondary, true).clicked() {
                        app.request(
                            Request::Pause { ids: vec![w.id] },
                            Pending::Other("Couldn't pause"),
                        );
                    }
                } else if !finished && controls::button(ui, "Resume", Kind::Primary, true).clicked()
                {
                    app.request(
                        Request::Start { ids: vec![w.id] },
                        Pending::Other("Couldn't resume"),
                    );
                }
                if controls::button(ui, "Cancel", Kind::Secondary, true)
                    .on_hover_text("Stop the download and close this window")
                    .clicked()
                {
                    if active || s == Shown::Queued {
                        app.request(
                            Request::Pause { ids: vec![w.id] },
                            Pending::Other("Couldn't stop"),
                        );
                    }
                    close = true;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if disclosure(ui, w.details, "Hide details", "Show details") {
                        toggle = true;
                    }
                });
            });
            if close {
                app.progress_wins.retain(|x| x.id != w.id);
            } else if toggle && let Some(x) = app.progress_wins.iter_mut().find(|x| x.id == w.id) {
                x.details = !x.details;
            }
        });
    }

    // -- Download complete ---------------------------------------------------------

    pub(crate) fn show_complete(&mut self, id: ItemId) {
        if !self.complete_wins.iter().any(|w| w.id == id) {
            self.complete_wins.push(CompleteWin {
                id,
                dont_show: false,
            });
        }
    }

    fn complete_dialog(
        &mut self,
        ctx: &egui::Context,
        inline: &mut Option<&mut Ui>,
        w: CompleteWin,
    ) {
        let Some(it) = self.store.items.get(&w.id).cloned() else {
            self.complete_wins.retain(|x| x.id != w.id);
            return;
        };
        let spec = Spec::new(("complete", w.id), "Download complete", size::COMPLETE);
        self.window(ctx, inline, spec, |app, ui| {
            let pal = theme::palette(ui.ctx());
            let mut close = close_requested(ui);
            let mut dont_show = w.dont_show;
            ui.spacing_mut().item_spacing.y = theme::SP1 + 2.0;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(icon::CHECK_CIRCLE)
                        .size(theme::ICON_TOOL + 2.0)
                        .color(pal.done),
                );
                heading(ui, "Download complete");
            });
            ui.add_space(theme::SP2);
            controls::fact(ui, "File", &it.name);
            let size = it
                .total
                .map(fmt::size)
                .unwrap_or_else(|| fmt::size(it.done));
            controls::fact(ui, "Size", &size);
            controls::fact(ui, "Saved in", &folder_of(&it));
            controls::fact(ui, "Address", &it.url);
            ui.add_space(theme::SP3);
            controls::checkbox(ui, &mut dont_show, "Don't show this window again");
            let can_open = it.path.is_some();
            footer(ui, |ui| {
                if controls::button(ui, "Open", Kind::Primary, can_open).clicked() {
                    app.act(Action::Open(w.id));
                    close = true;
                }
                if controls::button(ui, "Close", Kind::Secondary, true).clicked() {
                    close = true;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if controls::button(ui, "Open folder", Kind::Secondary, true).clicked() {
                        app.act(Action::OpenFolder(w.id));
                        close = true;
                    }
                });
            });
            if can_open && pressed(ui, Key::Enter) {
                app.act(Action::Open(w.id));
                close = true;
            }
            if let Some(x) = app.complete_wins.iter_mut().find(|x| x.id == w.id) {
                x.dont_show = dont_show;
            }
            if close {
                if dont_show {
                    app.flow.complete = false;
                    app.save_value(crate::app::SHOW_COMPLETE_KEY, serde_json::json!(false));
                }
                app.complete_wins.retain(|x| x.id != w.id);
            }
        });
    }

    // -- Properties ----------------------------------------------------------------

    pub(crate) fn show_properties(&mut self, id: ItemId) {
        let Some(it) = self.store.items.get(&id) else {
            return;
        };
        self.properties = Some(Properties {
            id,
            url: it.url.clone(),
            referer: it.referer.clone().unwrap_or_default(),
            description: it.description.clone().unwrap_or_default(),
            category: it.category.clone(),
            error: None,
            busy: false,
        });
    }

    fn properties_dialog(&mut self, ctx: &egui::Context, inline: &mut Option<&mut Ui>) {
        let Some(id) = self.properties.as_ref().map(|p| p.id) else {
            return;
        };
        let Some(it) = self.store.items.get(&id).cloned() else {
            self.properties = None;
            return;
        };
        let spec = Spec::new(
            "properties",
            format!("Properties of {}", it.name),
            size::PROPERTIES,
        );
        let cats: Vec<String> = self
            .store
            .categories
            .iter()
            .map(|c| c.name.clone())
            .collect();
        let now = self.now.clone();
        let progress = self.store.progress.get(&id).cloned();
        self.window(ctx, inline, spec, |app, ui| {
            let Some(pr) = app.properties.as_mut() else {
                return;
            };
            let pal = theme::palette(ui.ctx());
            let mut cancel = close_requested(ui);
            let mut save = false;
            let mut open_folder = false;
            ui.spacing_mut().item_spacing.y = theme::SP2;
            controls::fact(ui, "File name", &it.name);
            controls::fact(ui, "Saved in", &folder_of(&it));
            ui.add_space(theme::SP1);
            controls::field_row(
                ui,
                "Address",
                egui::Id::new("pr-url"),
                &mut pr.url,
                "https://…",
            );
            controls::field_row(
                ui,
                "Referer",
                egui::Id::new("pr-ref"),
                &mut pr.referer,
                "optional",
            );
            controls::field_row(
                ui,
                "Description",
                egui::Id::new("pr-desc"),
                &mut pr.description,
                "optional",
            );
            controls::row(ui, "Category", |ui| {
                let cur = pr.category.clone().unwrap_or_else(|| "None".into());
                controls::dropdown(ui, "Category", &cur, 220.0, |ui| {
                    if menu::item(ui, Lead::Radio(pr.category.is_none()), "None", None, true)
                        .clicked()
                    {
                        pr.category = None;
                    }
                    menu::separator(ui);
                    for c in &cats {
                        let on = pr.category.as_ref() == Some(c);
                        if menu::item(ui, Lead::Radio(on), c, None, true).clicked() {
                            pr.category = Some(c.clone());
                        }
                    }
                });
            });
            ui.add_space(theme::SP2);
            let size = it.total.map(fmt::size).unwrap_or_else(|| "Unknown".into());
            controls::fact(ui, "Size", &size);
            controls::fact(ui, "Added", &fmt::full_date(it.added_unix, &now));
            let st = status_text(&it, progress.as_ref(), pal).line_long();
            controls::fact(ui, "Status", &st);
            controls::fact(ui, "Can resume", if it.resumable { "Yes" } else { "No" });
            if let Some(e) = &pr.error {
                controls::message(ui, icon::WARNING_CIRCLE, e, pal.error);
            }
            let changed = pr.url.trim() != it.url
                || pr.referer.trim() != it.referer.as_deref().unwrap_or_default()
                || pr.description.trim() != it.description.as_deref().unwrap_or_default()
                || pr.category != it.category;
            footer(ui, |ui| {
                if controls::button(ui, "Save", Kind::Primary, changed && !pr.busy).clicked() {
                    save = true;
                }
                if controls::button(ui, "Cancel", Kind::Secondary, true).clicked() {
                    cancel = true;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if controls::button(ui, "Open folder", Kind::Secondary, true).clicked() {
                        open_folder = true;
                    }
                });
            });
            if changed && !pr.busy && pressed(ui, Key::Enter) {
                save = true;
            }
            if cancel {
                app.properties = None;
            } else if save {
                let opt = |new: &str, old: Option<&str>| {
                    let new = new.trim();
                    (new != old.unwrap_or_default()).then(|| new.to_string())
                };
                let patch = ItemPatch {
                    url: opt(&pr.url, Some(&it.url)),
                    referer: opt(&pr.referer, it.referer.as_deref()),
                    description: opt(&pr.description, it.description.as_deref()),
                    category: (pr.category != it.category)
                        .then(|| pr.category.clone().unwrap_or_default()),
                };
                pr.busy = true;
                pr.error = None;
                app.request(Request::Update { id, patch }, Pending::Update);
            }
            if open_folder {
                app.act(Action::OpenFolder(id));
            }
        });
    }
}

/// Folder picker on a helper thread (the portal call blocks); the answer arrives on
/// the returned channel and wakes the UI.
fn pick_folder(ctx: &egui::Context, start: &str) -> mpsc::Receiver<Option<PathBuf>> {
    let (tx, rx) = mpsc::channel();
    let start = PathBuf::from(start);
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let mut d = rfd::FileDialog::new().set_title("Save to");
        if start.is_dir() {
            d = d.set_directory(&start);
        }
        let _ = tx.send(d.pick_folder());
        ctx.request_repaint();
    });
    rx
}

/// Per-connection table of the progress window.
fn connection_table(ui: &mut Ui, detail: Option<&DetailView>) {
    let pal = theme::palette(ui.ctx());
    let w = ui.available_width();
    let fixed = [36.0, 0.0, 116.0, 104.0];
    let flex = w - fixed.iter().sum::<f32>();
    let widths = fixed.map(|x| if x == 0.0 { flex } else { x });
    let line = |ui: &mut Ui, cells: [String; 4], color: egui::Color32, font: egui::FontId| {
        let (r, _) = ui.allocate_exact_size(vec2(w, 26.0), egui::Sense::hover());
        let mut x = r.left();
        for (i, t) in cells.iter().enumerate() {
            let g = galley(ui.painter(), t, font.clone(), color, widths[i] - theme::SP2);
            let gx = if i >= 2 {
                x + widths[i] - g.size().x
            } else {
                x
            };
            ui.painter()
                .galley(egui::pos2(gx, r.center().y - g.size().y / 2.0), g, color);
            x += widths[i];
        }
    };
    line(
        ui,
        ["#", "Server", "Downloaded", "Speed"].map(str::to_string),
        pal.text2,
        theme::font(theme::SMALL),
    );
    let y = ui.cursor().top();
    ui.painter().hline(
        egui::Rangef::new(ui.cursor().left(), ui.cursor().left() + w),
        y,
        egui::Stroke::new(1.0, pal.hairline),
    );
    match detail {
        Some(d) if !d.connections.is_empty() => {
            egui::ScrollArea::vertical()
                .max_height((ui.available_height() - theme::CONTROL_H - 2.0 * MARGIN).max(60.0))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for c in &d.connections {
                        line(
                            ui,
                            [
                                c.id.to_string(),
                                c.peer.clone(),
                                fmt::size(c.bytes),
                                fmt::speed(c.speed),
                            ],
                            pal.text,
                            theme::font(theme::BODY),
                        );
                    }
                });
        }
        Some(_) => muted(ui, "No open connections."),
        None => muted(ui, "Connection details appear while the download runs."),
    }
}
