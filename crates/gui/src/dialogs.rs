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
    AddRequest, ChecksumSource, DuplicateChoice, ItemId, ItemPatch, ProbeView, QueueId,
};
use rdm_ipc::api::{AppReq, ItemReq, QueueReq};

use crate::app::{Action, Pending, RdmApp};
use crate::fmt;
use crate::list::status_text;
use crate::theme;
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;
use crate::widgets::menu::{self, Lead};

/// Where dialog windows go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    /// Separate OS windows (embedded `egui::Window`s where the backend has none).
    Native,
    /// The topmost dialog fills the main window instead (offscreen renders).
    Inline,
}

pub(crate) const MARGIN: f32 = controls::DIALOG_MARGIN;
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
    /// From the browser: its cookies, User-Agent and file name (not shown).
    pub browser: Option<BrowserContext>,
    focused: bool,
}

/// What the browser knew about a download it handed over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrowserContext {
    pub cookies: Option<String>,
    pub user_agent: Option<String>,
    pub file_name: Option<String>,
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
    pub checksum: String,
    /// The checksum the server offered (hex) and from where, filled into
    /// `checksum`; left unchanged, the engine finds it again itself.
    pub server_checksum: Option<(String, ChecksumSource)>,
    pub remember_folder: bool,
    pub queue: Option<QueueId>,
    pub browser: Option<BrowserContext>,
    pub busy: bool,
    pub error: Option<String>,
    picking: Option<mpsc::Receiver<Option<PathBuf>>>,
    focused: bool,
}

impl FileInfo {
    pub fn new(a: &AddUrl, probe: Option<ProbeView>, default_dir: &str) -> Self {
        let browser_name = a
            .browser
            .as_ref()
            .and_then(|b| b.file_name.as_deref())
            .map(|n| {
                // Browsers give a full path; keep the name.
                n.rsplit(['/', '\\']).next().unwrap_or(n).to_string()
            });
        let name = probe
            .as_ref()
            .map(|p| p.file_name.clone())
            .or(browser_name.filter(|n| !n.is_empty()))
            .or_else(|| {
                url::Url::parse(a.url.trim()).ok().and_then(|u| {
                    u.path_segments()
                        .and_then(|mut s| s.next_back().map(str::to_string))
                        .filter(|s| !s.is_empty())
                })
            })
            .unwrap_or_else(|| "download".into());
        let server_checksum = probe.as_ref().and_then(|p| {
            let c = p.checksum.as_deref()?;
            Some((
                form::checksum_hex(c).to_string(),
                p.checksum_source.unwrap_or(ChecksumSource::Server),
            ))
        });
        Self {
            source: a.url.trim().to_string(),
            referer: Some(a.referer.trim().to_string()).filter(|r| !r.is_empty()),
            browser: a.browser.clone(),
            category: probe.as_ref().and_then(|p| p.category.clone()),
            dest_dir: probe
                .as_ref()
                .map_or_else(|| default_dir.to_string(), |p| p.dest_dir.clone()),
            probe,
            name,
            description: String::new(),
            checksum: server_checksum
                .as_ref()
                .map(|(h, _)| h.clone())
                .unwrap_or_default(),
            server_checksum,
            remember_folder: false,
            queue: a.queue,
            busy: false,
            error: None,
            picking: None,
            focused: false,
        }
    }

    /// The checksum field still holds the server's checksum.
    fn is_server_checksum(&self) -> bool {
        self.server_checksum
            .as_ref()
            .is_some_and(|(h, _)| self.checksum.trim().eq_ignore_ascii_case(h))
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
            // The server's own checksum, unchanged, isn't sent as the user's: the
            // engine reads it from the server again and records where it came from.
            checksum: Some(self.checksum.trim().to_string())
                .filter(|c| !c.is_empty() && !self.is_server_checksum()),
            cookies: self.browser.as_ref().and_then(|b| b.cookies.clone()),
            user_agent: self.browser.as_ref().and_then(|b| b.user_agent.clone()),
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
    pub checksum: String,
    pub error: Option<String>,
    pub busy: bool,
}

/// "New address" for a download whose link expired or broke.
#[derive(Debug, Clone)]
pub struct NewAddress {
    pub id: ItemId,
    pub url: String,
    pub error: Option<String>,
    pub busy: bool,
    pub focused: bool,
}

impl NewAddress {
    pub fn new(id: ItemId) -> Self {
        Self {
            id,
            url: String::new(),
            error: None,
            busy: false,
            focused: false,
        }
    }
}

/// What a dialog window asks for.
pub(crate) struct Spec {
    pub id: ViewportId,
    pub title: String,
    pub size: Vec2,
    pub resizable: bool,
    /// The body ends with a [`footer`] button bar (fixed-size windows reserve room
    /// for it when they measure their height).
    pub footer: bool,
}

impl Spec {
    pub(crate) fn new(
        key: impl std::hash::Hash + std::fmt::Debug,
        title: impl Into<String>,
        (w, h): (f32, f32),
    ) -> Self {
        Self {
            id: dialog_id(key),
            title: title.into(),
            size: vec2(w, h),
            resizable: false,
            footer: true,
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
    pub const FILE_INFO: (f32, f32) = (600.0, 510.0);
    pub const DUPLICATE: (f32, f32) = (620.0, 190.0);
    pub const DELETE: (f32, f32) = (480.0, 190.0);
    pub const QUIT: (f32, f32) = (480.0, 190.0);
    pub const COMPLETE: (f32, f32) = (540.0, 300.0);
    pub const PROPERTIES: (f32, f32) = (600.0, 610.0);
    pub const COUNTDOWN: (f32, f32) = (460.0, 170.0);
    pub const NEW_ADDRESS: (f32, f32) = (560.0, 150.0);
}

/// Draw a dialog body; returns the window height it needs (content, gap, button
/// bar, margins).
fn body<F: FnOnce(&mut RdmApp, &mut Ui)>(
    app: &mut RdmApp,
    ui: &mut Ui,
    f: &mut Option<F>,
    footer: bool,
) -> f32 {
    let top = ui.max_rect().top();
    if let Some(f) = f.take() {
        f(app, ui);
    }
    // The layout cursor, not min_rect: panels size their Ui to the whole window.
    let used = ui.cursor().top() - ui.spacing().item_spacing.y - top;
    let bar = if footer {
        theme::SP4 + MARGIN + theme::CONTROL_H
    } else {
        0.0
    };
    used + bar + 2.0 * MARGIN
}

pub(crate) use controls::{disclosure, footer, heading, muted};

pub(crate) fn pressed(ui: &Ui, k: Key) -> bool {
    ui.input(|i| i.key_pressed(k))
}

pub(crate) fn close_requested(ui: &Ui) -> bool {
    ui.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape))
}

fn folder_of(it: &rdm_ipc::api::ItemView) -> String {
    it.path
        .as_deref()
        .and_then(|p| std::path::Path::new(p).parent())
        .map_or_else(|| it.dest_dir.clone(), |p| p.to_string_lossy().into_owned())
}

impl RdmApp {
    /// Show one dialog window; `content` draws into its body. Fixed-size windows
    /// take the height their content needs (measured each frame; the size in `spec`
    /// is the first guess), so text never runs into the button bar.
    pub(crate) fn window(
        &mut self,
        ctx: &egui::Context,
        inline: &mut Option<&mut Ui>,
        spec: Spec,
        content: impl FnOnce(&mut Self, &mut Ui),
    ) {
        let pal = theme::palette(ctx);
        let frame = egui::Frame::NONE
            .fill(pal.bg_app)
            .inner_margin(egui::Margin::same(theme::margin(MARGIN)));
        let mut size = spec.size;
        if !spec.resizable
            && let Some(h) = self.win_heights.get(&spec.id)
        {
            size.y = *h;
        }
        let id = spec.id;
        let fit = !spec.resizable;
        let has_footer = spec.footer;
        let mut content = Some(content);
        let title_h = self
            .fake_titlebar
            .map_or(0.0, super::chrome::TitleStyle::height);
        let title = spec.title.clone();
        let needed = if self.window_mode == WindowMode::Inline {
            let Some(ui) = inline.take() else {
                return;
            };
            self.inline_size = Some(size);
            self.fake_title_panel(ui, &format!("{id:?}"), &title);
            egui::CentralPanel::default()
                .frame(frame)
                .show(ui, |ui| body(self, ui, &mut content, has_footer))
                .inner
                + title_h
        } else {
            let builder = egui::ViewportBuilder::default()
                .with_title(spec.title)
                .with_app_id("rdm")
                .with_inner_size(size)
                .with_min_inner_size(if fit { size } else { spec.size });
            // Fixed-size windows pin min = max = size (that is also what makes
            // tiling compositors float them).
            let builder = if fit {
                builder.with_max_inner_size(size)
            } else {
                builder
            };
            let builder = builder
                .with_resizable(spec.resizable)
                .with_maximize_button(spec.resizable)
                // The debug title bar replaces the system's (where there is one).
                .with_decorations(self.fake_titlebar.is_none());
            let embedded = ctx.embed_viewports();
            ctx.show_viewport_immediate(id, builder, |ui, _| {
                if embedded {
                    // In-window fallback (tests): lay out at the window's size, and
                    // fit the height to the content like a real window.
                    frame
                        .show(ui, |ui| {
                            ui.set_width(size.x - 2.0 * MARGIN);
                            ui.set_height(size.y - 2.0 * MARGIN);
                            body(self, ui, &mut content, has_footer)
                        })
                        .inner
                } else {
                    self.fake_title_panel(ui, &format!("{id:?}"), &title);
                    egui::CentralPanel::default()
                        .frame(frame)
                        .show(ui, |ui| body(self, ui, &mut content, has_footer))
                        .inner
                        + title_h
                }
            })
        };
        let needed = needed.round();
        if fit && (needed - size.y).abs() >= 1.0 {
            self.win_heights.insert(id, needed);
            if self.window_mode == WindowMode::Native && !ctx.embed_viewports() {
                // Resize in an order the size limits allow: on Wayland a fixed
                // window's min and max equal its size, and a resize outside them is
                // ignored (egui's own patch sends the size before the limits).
                let new = vec2(size.x, needed);
                let cmds = if needed < size.y {
                    [
                        ViewportCommand::MinInnerSize(new),
                        ViewportCommand::InnerSize(new),
                        ViewportCommand::MaxInnerSize(new),
                    ]
                } else {
                    [
                        ViewportCommand::MaxInnerSize(new),
                        ViewportCommand::InnerSize(new),
                        ViewportCommand::MinInnerSize(new),
                    ]
                };
                for c in cmds {
                    ctx.send_viewport_cmd_to(id, c);
                }
            }
            ctx.request_repaint();
        }
    }

    pub(crate) fn any_dialog(&self) -> bool {
        self.add_url.is_some()
            || self.batch.is_some()
            || self.file_info.is_some()
            || self.duplicate.is_some()
            || self.confirm_delete.is_some()
            || self.confirm_quit.is_some()
            || self.properties.is_some()
            || !self.progress_wins.is_empty()
            || !self.complete_wins.is_empty()
            || self.queues_win.is_some()
            || self.options_win.is_some()
            || self.store.countdown.is_some()
            || self.new_address.is_some()
    }

    /// Draw every open dialog. In [`WindowMode::Inline`] only the topmost one is
    /// drawn, into `root`.
    pub(crate) fn dialogs(&mut self, ctx: &egui::Context, root: Option<&mut Ui>) {
        let mut inline = root;
        if self.duplicate.is_some() {
            self.duplicate_dialog(ctx, &mut inline);
        }
        if self.options_win.is_some() {
            self.options_dialog(ctx, &mut inline);
        }
        if self.queues_win.is_some() {
            self.queues_dialog(ctx, &mut inline);
        }
        if self.file_info.is_some() {
            self.file_info_dialog(ctx, &mut inline);
        }
        if self.add_url.is_some() {
            self.add_url_dialog(ctx, &mut inline);
        }
        if self.batch.is_some() {
            self.batch_dialog(ctx, &mut inline);
        }
        if self.confirm_delete.is_some() {
            self.delete_dialog(ctx, &mut inline);
        }
        if self.properties.is_some() {
            self.properties_dialog(ctx, &mut inline);
        }
        if self.confirm_quit.is_some() {
            self.quit_dialog(ctx, &mut inline);
        }
        if self.new_address.is_some() {
            self.new_address_dialog(ctx, &mut inline);
        }
        for w in self.complete_wins.clone().iter().rev() {
            self.complete_dialog(ctx, &mut inline, w);
        }
        for w in self.progress_wins.clone().iter().rev() {
            self.progress_dialog(ctx, &mut inline, w);
        }
        // Last, so it is drawn on top (inline) and rises above the others.
        if self.store.countdown.is_some() {
            self.countdown_dialog(ctx, &mut inline);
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

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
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
                        controls::field(
                            ui,
                            egui::Id::new("add-url-field"),
                            &mut a.url,
                            "https://...",
                        )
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
                        if controls::flat_button(ui, icon::TRASH, "Clear history").clicked() {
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
            // Several links pasted at once: they go to the batch list.
            let several = r.changed() && crate::batch::links_in(&a.url).len() > 1;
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
                        RichText::new("Checking the address...")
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
            if several && let Some(a) = app.add_url.take() {
                app.open_batch(Some(&a.url));
            } else if cancel {
                app.add_url = None;
            } else if ok {
                app.probe_add_url();
            } else if anyway {
                app.open_file_info(None);
            }
        });
    }

    pub(crate) fn probe_add_url(&mut self) {
        let file_info = self.flow.file_info;
        let Some(a) = self.add_url.as_mut() else {
            return;
        };
        a.probing = true;
        a.error = None;
        let url = a.url.trim().to_string();
        let referer = Some(a.referer.trim().to_string()).filter(|r| !r.is_empty());
        let b = a.browser.clone().unwrap_or_default();
        if file_info {
            self.request(
                ItemReq::Probe {
                    url,
                    referer,
                    cookies: b.cookies,
                    user_agent: b.user_agent,
                },
                Pending::Probe,
            );
        } else {
            // File Info switched off: add and start with the defaults.
            self.send_add(AddRequest {
                url,
                referer,
                file_name: b
                    .file_name
                    .map(|n| n.rsplit(['/', '\\']).next().unwrap_or(&n).to_string()),
                cookies: b.cookies,
                user_agent: b.user_agent,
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

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn file_info_dialog(&mut self, ctx: &egui::Context, inline: &mut Option<&mut Ui>) {
        let spec = Spec::new("file-info", "Download file info", size::FILE_INFO);
        let queues: Vec<(QueueId, String)> = self
            .store
            .queues
            .iter()
            .map(|q| (q.id, rdm_model::queue_display_name(&q.name).to_string()))
            .collect();
        let main_queue = self.store.queues.iter().find(|q| q.is_main()).map(|q| q.id);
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
                .map_or_else(|| f.source.clone(), |p| p.final_url.clone());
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
                    let mut v = vec![p.size.map_or_else(|| "Size unknown".into(), fmt::size)];
                    if let Some(t) = &p.content_type {
                        v.push(t.clone());
                    }
                    v.push(if p.resumable {
                        "resumable".into()
                    } else {
                        "can't be resumed".into()
                    });
                    v.join(", ")
                }
                None => "Size unknown until the download starts".into(),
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
            let can_browse = f.picking.is_none();
            let (_, browse) = crate::widgets::form::folder_row(
                ui,
                "Save to",
                egui::Id::new("fi-dir"),
                &mut f.dest_dir,
                "folder",
                can_browse,
                None,
            );
            if browse {
                f.picking = Some(pick_folder(&repaint, f.dest_dir.trim()));
            }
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
            let sum_info = f
                .server_checksum
                .as_ref()
                .filter(|_| f.is_server_checksum())
                .map_or(form::CHECKSUM_INFO, |(_, src)| {
                    form::server_checksum_info(*src)
                });
            form::field_info_row(
                ui,
                "Checksum",
                egui::Id::new("fi-sum"),
                &mut f.checksum,
                "optional",
                sum_info,
            );
            controls::row(ui, "Later into", |ui| {
                let cur = f
                    .queue
                    .and_then(|q| queues.iter().find(|x| x.0 == q))
                    .map_or_else(|| "No queue".into(), |x| x.1.clone());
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
                    QueueReq::SetCategory(c),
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
                    Some(n) => muted(ui, &format!("Same address as {n}.")),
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
                        .on_hover_text("The old file is kept until the new one finishes")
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
                    "What it downloaded so far will be deleted.".to_string()
                } else {
                    format!(
                        "What {} unfinished downloads got so far will be deleted.",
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
                    ItemReq::Remove {
                        ids: c.ids,
                        delete_files: false,
                    },
                    Pending::Other("Couldn't remove"),
                );
            }
        });
    }

    // -- Quit ----------------------------------------------------------------------

    /// "Quit rdm?" while downloads run. They stop and continue at the next start.
    fn quit_dialog(&mut self, ctx: &egui::Context, inline: &mut Option<&mut Ui>) {
        let spec = Spec::new("quit", "Quit rdm", size::QUIT);
        self.window(ctx, inline, spec, |app, ui| {
            let Some(n) = app.confirm_quit else {
                return;
            };
            let mut decided: Option<bool> = None;
            if close_requested(ui) {
                decided = Some(false);
            }
            ui.spacing_mut().item_spacing.y = theme::SP1 + 2.0;
            heading(ui, "Quit rdm?");
            ui.label(if n == 1 {
                "1 download is running. It stops now and continues from the same \
                 point when you open rdm again."
                    .to_string()
            } else {
                format!(
                    "{n} downloads are running. They stop now and continue from the \
                     same point when you open rdm again."
                )
            });
            footer(ui, |ui| {
                if controls::button(ui, "Quit", Kind::Danger, true).clicked() {
                    decided = Some(true);
                }
                if controls::button(ui, "Cancel", Kind::Secondary, true).clicked() {
                    decided = Some(false);
                }
            });
            if pressed(ui, Key::Enter) {
                decided = Some(true);
            }
            if let Some(yes) = decided {
                app.confirm_quit = None;
                if yes {
                    app.confirm_quit_now();
                }
            }
        });
    }

    // -- Countdown -----------------------------------------------------------------

    /// "The computer shuts down in 42 s" with Cancel (the default) and "now".
    /// Closing the window cancels too: the safe answer when in doubt.
    fn new_address_dialog(&mut self, ctx: &egui::Context, inline: &mut Option<&mut Ui>) {
        let Some(id) = self.new_address.as_ref().map(|n| n.id) else {
            return;
        };
        let Some(it) = self.store.items.get(&id).cloned() else {
            self.new_address = None;
            return;
        };
        let spec = Spec::new(
            "new-address",
            format!("New address for {}", it.name),
            size::NEW_ADDRESS,
        );
        self.window(ctx, inline, spec, |app, ui| {
            let Some(n) = app.new_address.as_mut() else {
                return;
            };
            let pal = theme::palette(ui.ctx());
            let mut cancel = close_requested(ui);
            let mut ok = false;
            let r = controls::row_with_id(ui, "New address", |ui, lid| {
                let w = ui.available_width() - theme::ICON_SM - theme::SP2 * 2.0;
                let r = ui
                    .allocate_ui(vec2(w, theme::CONTROL_H + 4.0), |ui| {
                        controls::field(ui, egui::Id::new("na-url"), &mut n.url, "https://...")
                            .labelled_by(lid)
                    })
                    .inner;
                crate::widgets::form::info(
                    ui,
                    "If the old link stopped working (for example, it expired), get a \
                     new link to the same file from the website and paste it here. rdm \
                     makes sure it is the same file and goes on from where it stopped. \
                     Nothing is downloaded twice.",
                );
                r
            });
            if !n.focused {
                n.focused = true;
                r.request_focus();
            }
            if r.changed() {
                n.error = None;
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                ok = true;
            }
            if let Some(e) = &n.error {
                controls::message(ui, icon::WARNING_CIRCLE, e, pal.error);
            }
            let usable = !n.busy && !n.url.trim().is_empty() && n.url.trim() != it.url;
            footer(ui, |ui| {
                if controls::button(ui, "Use it and resume", Kind::Primary, usable).clicked() {
                    ok = true;
                }
                if controls::button(ui, "Cancel", Kind::Secondary, true).clicked() {
                    cancel = true;
                }
            });
            if ok && usable {
                n.busy = true;
                let url = n.url.trim().to_string();
                app.request(
                    ItemReq::Update {
                        id,
                        patch: ItemPatch {
                            url: Some(url),
                            ..Default::default()
                        },
                    },
                    Pending::NewAddress(id),
                );
            } else if cancel {
                app.new_address = None;
            }
        });
    }

    fn countdown_dialog(&mut self, ctx: &egui::Context, inline: &mut Option<&mut Ui>) {
        let Some(c) = self.store.countdown.clone() else {
            return;
        };
        let title = fmt::when_done(c.action);
        let spec = Spec::new("countdown", title, size::COUNTDOWN);
        if self.countdown_seen != Some(c.deadline_unix) {
            self.countdown_seen = Some(c.deadline_unix);
            ctx.send_viewport_cmd_to(spec.id, ViewportCommand::Focus);
            ctx.send_viewport_cmd_to(
                spec.id,
                ViewportCommand::RequestUserAttention(egui::UserAttentionType::Critical),
            );
        }
        let left = (c.deadline_unix - jiff::Timestamp::now().as_second()).max(0);
        self.window(ctx, inline, spec, |app, ui| {
            let pal = theme::palette(ui.ctx());
            let mut verdict: Option<bool> = None;
            if close_requested(ui) || pressed(ui, Key::Enter) {
                verdict = Some(false);
            }
            ui.spacing_mut().item_spacing.y = theme::SP1 + 2.0;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(icon::POWER)
                        .size(theme::ICON_TOOL + 2.0)
                        .color(pal.paused),
                );
                heading(ui, &format!("{} {left} s", fmt::countdown_lead(c.action)));
            });
            muted(ui, &format!("{}.", c.reason));
            footer(ui, |ui| {
                if controls::button(ui, "Cancel", Kind::Primary, true).clicked() {
                    verdict = Some(false);
                }
                if controls::button(
                    ui,
                    &format!("{} now", fmt::when_done(c.action)),
                    Kind::Secondary,
                    true,
                )
                .clicked()
                {
                    verdict = Some(true);
                }
            });
            match verdict {
                Some(true) => {
                    app.store.countdown = None;
                    app.request(AppReq::RunCountdownNow, Pending::Other("Couldn't do that"));
                }
                Some(false) => {
                    app.store.countdown = None;
                    app.request(AppReq::CancelCountdown, Pending::Other("Couldn't cancel"));
                }
                None => {}
            }
        });
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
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
        w: &CompleteWin,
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
            let size = it.total.map_or_else(|| fmt::size(it.done), fmt::size);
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
                    app.update_settings(rdm_ipc::api::SettingsPatch {
                        show_complete: Some(false),
                        ..Default::default()
                    });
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
            checksum: it
                .checksum
                .as_deref()
                .map(form::checksum_hex)
                .unwrap_or_default()
                .to_string(),
            error: None,
            busy: false,
        });
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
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
                "https://...",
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
            let pr_info = it
                .checksum_source
                .filter(|_| {
                    it.checksum
                        .as_deref()
                        .map(form::checksum_hex)
                        .is_some_and(|h| pr.checksum.trim().eq_ignore_ascii_case(h))
                })
                .map_or(form::CHECKSUM_INFO, form::server_checksum_info);
            form::field_info_row(
                ui,
                "Checksum",
                egui::Id::new("pr-sum"),
                &mut pr.checksum,
                "optional",
                pr_info,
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
            let size = it.total.map_or_else(|| "Unknown".into(), fmt::size);
            controls::fact(ui, "Size", &size);
            controls::fact(ui, "Added", &fmt::full_date(it.added_unix, &now));
            let st = status_text(&it, progress.as_ref(), pal).line_long();
            controls::fact(ui, "Status", &st);
            controls::fact(ui, "Can resume", if it.resumable { "Yes" } else { "No" });
            if let Some(c) = form::checksum_state(&it) {
                controls::fact(ui, "Checked", &c);
            }
            if let Some(e) = &pr.error {
                controls::message(ui, icon::WARNING_CIRCLE, e, pal.error);
            }
            let changed = pr.url.trim() != it.url
                || pr.referer.trim() != it.referer.as_deref().unwrap_or_default()
                || pr.description.trim() != it.description.as_deref().unwrap_or_default()
                || pr.category != it.category
                || !pr.checksum.trim().eq_ignore_ascii_case(
                    it.checksum
                        .as_deref()
                        .map(form::checksum_hex)
                        .unwrap_or_default(),
                );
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
                    checksum: (!pr.checksum.trim().eq_ignore_ascii_case(
                        it.checksum
                            .as_deref()
                            .map(form::checksum_hex)
                            .unwrap_or_default(),
                    ))
                    .then(|| pr.checksum.trim().to_string()),
                };
                pr.busy = true;
                pr.error = None;
                app.request(ItemReq::Update { id, patch }, Pending::Update);
            }
            if open_folder {
                app.act(Action::OpenFolder(id));
            }
        });
    }
}

/// Folder picker on a helper thread (the portal call blocks); the answer arrives on
/// the returned channel and wakes the UI.
pub(crate) fn pick_folder(ctx: &egui::Context, start: &str) -> mpsc::Receiver<Option<PathBuf>> {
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
