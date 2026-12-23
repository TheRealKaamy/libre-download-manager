//! The frame around every window: its OS window (an egui immediate viewport) with
//! the title in the title bar, the window background and margins, a height that
//! fits the content, and the small helpers the windows share (Enter, Esc, the
//! folder picker).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc;

use egui::{Key, Ui, Vec2, ViewportCommand, ViewportId, vec2};

use crate::chrome::TitleStyle;
use crate::theme;
use crate::widgets::controls;

pub(crate) use controls::{disclosure, footer, heading, muted};

/// Where windows go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    /// Separate OS windows (embedded `egui::Window`s where the backend has none).
    Native,
    /// The topmost window fills the main window instead (offscreen renders).
    Inline,
}

pub(crate) const MARGIN: f32 = controls::DIALOG_MARGIN;
/// Indent that lines hints up with the fields of [`controls::row`].
pub(crate) const FIELD_X: f32 = controls::FACT_LABEL_W + theme::SP2;

/// What a window asks for.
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
            id: viewport_id(key),
            title: title.into(),
            size: vec2(w, h),
            resizable: false,
            footer: true,
        }
    }

    pub(crate) fn resizable(self) -> Self {
        Self {
            resizable: true,
            ..self
        }
    }
}

/// The OS window of the window with this key.
pub(crate) fn viewport_id(key: impl std::hash::Hash + std::fmt::Debug) -> ViewportId {
    ViewportId::from_hash_of(("ldm-dialog", key))
}

/// Window sizes (logical px). Heights are first guesses: fixed-size windows take
/// the height their content needs.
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
    pub const UPDATE: (f32, f32) = (480.0, 220.0);
}

/// How windows are framed, and what the frames measured.
#[derive(Debug)]
pub(crate) struct Frames {
    pub mode: WindowMode,
    /// Measured heights of fixed-size windows.
    heights: HashMap<ViewportId, f32>,
    /// Window size of the window last drawn inline.
    pub inline_size: Option<Vec2>,
    /// The window that has the focus, among those drawn in this frame.
    pub focused: Option<ViewportId>,
    /// Draw a title bar inside every window (debugging on compositors without
    /// server-side decorations, like Hyprland): `LDM_TITLEBAR` / `--titlebar`.
    pub titlebar: Option<TitleStyle>,
}

impl Frames {
    pub(crate) fn new() -> Self {
        Self {
            mode: WindowMode::Native,
            heights: HashMap::new(),
            inline_size: None,
            focused: None,
            titlebar: std::env::var("LDM_TITLEBAR")
                .ok()
                .as_deref()
                .and_then(TitleStyle::from_key),
        }
    }

    /// Show one window; `content` draws into its body. Fixed-size windows take the
    /// height their content needs (measured each frame; the size in `spec` is the
    /// first guess), so text never runs into the button bar. In
    /// [`WindowMode::Inline`] only the first window of a frame is drawn, into
    /// `inline`.
    pub(crate) fn show(
        &mut self,
        ctx: &egui::Context,
        inline: &mut Option<&mut Ui>,
        spec: &Spec,
        content: impl FnOnce(&mut Ui),
    ) {
        let mut size = spec.size;
        if !spec.resizable
            && let Some(h) = self.heights.get(&spec.id)
        {
            size.y = *h;
        }
        let id = spec.id;
        let fit = !spec.resizable;
        let mut content = Some(content);
        let needed = if self.mode == WindowMode::Inline {
            let Some(ui) = inline.take() else {
                return;
            };
            self.inline_size = Some(size);
            self.inline(ui, spec, &mut content)
        } else {
            self.native(ctx, spec, size, &mut content)
        };
        let needed = needed.round();
        if fit && (needed - size.y).abs() >= 1.0 {
            self.heights.insert(id, needed);
            if self.mode == WindowMode::Native && !ctx.embed_viewports() {
                resize(ctx, id, size, needed);
            }
            ctx.request_repaint();
        }
    }

    fn inline<F: FnOnce(&mut Ui)>(&self, ui: &mut Ui, spec: &Spec, content: &mut Option<F>) -> f32 {
        let title_h = self.titlebar.map_or(0.0, TitleStyle::height);
        crate::chrome::fake_title_panel(self.titlebar, ui, &format!("{:?}", spec.id), &spec.title);
        egui::CentralPanel::default()
            .frame(frame(ui.ctx()))
            .show(ui, |ui| body(ui, content, spec.footer))
            .inner
            + title_h
    }

    fn native<F: FnOnce(&mut Ui)>(
        &mut self,
        ctx: &egui::Context,
        spec: &Spec,
        size: Vec2,
        content: &mut Option<F>,
    ) -> f32 {
        let fit = !spec.resizable;
        let builder = egui::ViewportBuilder::default()
            .with_title(spec.title.clone())
            .with_app_id("libre-download-manager")
            .with_inner_size(size)
            .with_min_inner_size(if fit { size } else { spec.size });
        // Fixed-size windows pin min = max = size (that is also what makes tiling
        // compositors float them).
        let builder = if fit {
            builder.with_max_inner_size(size)
        } else {
            builder
        };
        let builder = builder
            .with_resizable(spec.resizable)
            .with_maximize_button(spec.resizable)
            // The debug title bar replaces the system's (where there is one).
            .with_decorations(self.titlebar.is_none());
        let embedded = ctx.embed_viewports();
        let title_h = self.titlebar.map_or(0.0, TitleStyle::height);
        ctx.show_viewport_immediate(spec.id, builder, |ui, _| {
            if ui.input(|i| i.viewport().focused) == Some(true) {
                self.focused = Some(spec.id);
            }
            if embedded {
                // In-window fallback (tests): lay out at the window's size, and fit
                // the height to the content like a real window.
                frame(ui.ctx())
                    .show(ui, |ui| {
                        ui.set_width(size.x - 2.0 * MARGIN);
                        ui.set_height(size.y - 2.0 * MARGIN);
                        body(ui, content, spec.footer)
                    })
                    .inner
            } else {
                crate::chrome::fake_title_panel(
                    self.titlebar,
                    ui,
                    &format!("{:?}", spec.id),
                    &spec.title,
                );
                egui::CentralPanel::default()
                    .frame(frame(ui.ctx()))
                    .show(ui, |ui| body(ui, content, spec.footer))
                    .inner
                    + title_h
            }
        })
    }
}

fn frame(ctx: &egui::Context) -> egui::Frame {
    egui::Frame::NONE
        .fill(theme::palette(ctx).bg_app)
        .inner_margin(egui::Margin::same(theme::margin(MARGIN)))
}

/// Resize in an order the size limits allow: on Wayland a fixed window's min and
/// max equal its size, and a resize outside them is ignored (egui's own patch
/// sends the size before the limits).
fn resize(ctx: &egui::Context, id: ViewportId, size: Vec2, needed: f32) {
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

/// Draw a window body; returns the window height it needs (content, gap, button
/// bar, margins).
fn body<F: FnOnce(&mut Ui)>(ui: &mut Ui, f: &mut Option<F>, footer: bool) -> f32 {
    let top = ui.max_rect().top();
    if let Some(f) = f.take() {
        f(ui);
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

pub(crate) fn pressed(ui: &Ui, k: Key) -> bool {
    ui.input(|i| i.key_pressed(k))
}

pub(crate) fn close_requested(ui: &Ui) -> bool {
    ui.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape))
}

/// The folder a download is (or will be) saved in.
pub(crate) fn folder_of(it: &ldm_ipc::api::ItemView) -> String {
    it.path
        .as_deref()
        .and_then(|p| std::path::Path::new(p).parent())
        .map_or_else(|| it.dest_dir.clone(), |p| p.to_string_lossy().into_owned())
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

/// A folder picked with Browse, once it arrives.
pub(crate) fn picked(rx: &mut Option<mpsc::Receiver<Option<PathBuf>>>) -> Option<String> {
    let got = rx.as_ref()?.try_recv().ok()?;
    *rx = None;
    got.map(|p| p.to_string_lossy().into_owned())
}
