//! `LdmApp`: the client, the store, the open windows and the main window. The
//! main window's panels live in sibling modules as `impl LdmApp`; the other
//! windows are components ([`crate::win`]) that the app draws and whose acts it
//! carries out ([`router`]).

mod actions;
mod copied;
mod router;
mod select;
mod settings;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::time::{Duration, Instant};

use ldm_ipc::api::{
    AppReq, BrowserReq, Client, ItemId, NoticeLevel, QueueId, Settings, SettingsReq,
};

pub(crate) use router::From;

use crate::store::{Col, Store};
use crate::win::{Frames, Open, Win, WindowMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Density {
    Compact,
    Comfortable,
}

/// Something the user asked for; executed after the frame's UI pass.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    AddUrl(Option<String>),
    /// The batch window, optionally with pasted links.
    Batch(Option<String>),
    Resume,
    Stop,
    StopAll,
    Delete,
    DeleteCompleted,
    StartQueue(QueueId),
    StopQueue(QueueId),
    Open(ItemId),
    OpenFolder(ItemId),
    ShowProgress(ItemId),
    Properties(ItemId),
    /// Give a download a new address (its link expired) and resume it.
    NewAddress(ItemId),
    CopyUrl(ItemId),
    MoveToQueue(Option<QueueId>),
    /// The Queues & scheduler window, with this queue selected.
    Queues(Option<QueueId>),
    Options,
    SelectAll,
    ToggleSidebar,
    /// +1 in, -1 out, 0 back to 100 %.
    Zoom(i8),
    FocusFilter {
        all: bool,
    },
    /// Set (or clear) the "when done" action of a download or a queue; the host
    /// takes it away from wherever else it was.
    SetWhenDone(crate::store::Holder, Option<ldm_ipc::api::WhenDone>),
    /// Help > Check for updates.
    CheckUpdates,
    /// The update window, for the newer version found.
    ShowUpdate,
    /// Don't offer this version again.
    SkipUpdate(String),
    /// Quit LDM (the host too, not only this window).
    Quit,
    /// Close the window (the host is quitting).
    CloseWindow,
}

/// Which windows the add flow shows (settings `downloads.show_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Flow {
    pub file_info: bool,
    pub progress: bool,
    pub complete: bool,
}

impl Flow {
    pub(crate) fn of(s: &Settings) -> Self {
        Self {
            file_info: s.show_file_info,
            progress: s.show_progress,
            complete: s.show_complete,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Notice {
    pub level: NoticeLevel,
    pub text: String,
    pub until: Instant,
}

pub struct LdmApp {
    pub(crate) client: Box<dyn Client>,
    pub(crate) store: Store,
    next_tag: u64,
    /// Requests not answered yet: who sent them, and what they were.
    pending: HashMap<u64, (From, ldm_ipc::api::Request)>,
    // selection
    pub(crate) sel: BTreeSet<ItemId>,
    pub(crate) anchor: Option<ItemId>,
    pub(crate) cursor: Option<ItemId>,
    pub(crate) scroll_to_cursor: bool,
    // view state
    pub(crate) density: Density,
    pub(crate) sidebar_open: bool,
    pub(crate) columns: Vec<Col>,
    pub(crate) widths: HashMap<Col, f32>,
    pub(crate) filter_text: String,
    pub(crate) focus_filter: bool,
    pub(crate) list_viewport: (f32, f32),
    /// Downloads taken from the browser, shown one at a time (File Info).
    pub(crate) captures: VecDeque<ldm_ipc::api::Capture>,
    /// Link lists selected in the browser, shown one at a time (batch window).
    pub(crate) link_batches: VecDeque<ldm_ipc::api::LinkBatch>,
    /// The other windows, in the order they opened.
    pub(crate) wins: Vec<Open>,
    next_win: u64,
    pub(crate) frames: Frames,
    /// The user agreed to quit (or the host is quitting): don't ask again.
    quit_confirmed: bool,
    /// Closing the main window quits LDM (no tray to keep it in).
    quit_on_close: bool,
    /// The main window is closing: no other window may be open any more.
    closing: bool,
    presence: copied::Presence,
    /// The download whose connection detail the host sends.
    watched: Option<ItemId>,
    pub(crate) ctx: Option<egui::Context>,
    pub(crate) notices: VecDeque<Notice>,
    pub(crate) speed_hist: VecDeque<(Instant, f64)>,
    /// UI font (settings `ui.font`).
    pub(crate) font: crate::theme::UiFont,
    pending_font: Option<crate::theme::UiFont>,
    /// The GPU the window draws with; `None` in tests and offscreen renders.
    pub(crate) graphics: Option<crate::win::GraphicsInfo>,
    pub(crate) actions: Vec<Action>,
    pub(crate) now: jiff::Zoned,
    pub(crate) pending_theme: Option<egui::ThemePreference>,
    pending_zoom: Option<f32>,
    columns_dirty: Option<Instant>,
    installed: bool,
}

impl std::fmt::Debug for LdmApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LdmApp").finish_non_exhaustive()
    }
}

pub const DEFAULT_COLUMNS: [Col; 8] = [
    Col::Name,
    Col::Size,
    Col::Progress,
    Col::Speed,
    Col::Eta,
    Col::Status,
    Col::Queue,
    Col::Added,
];

pub fn default_width(c: Col) -> f32 {
    match c {
        Col::Name => 260.0,
        Col::Size | Col::Queue => 84.0,
        Col::Progress | Col::Description => 180.0,
        Col::Speed => 98.0,
        Col::Eta => 78.0,
        Col::Status => 150.0,
        Col::Added | Col::LastTry => 128.0,
        Col::Url => 240.0,
    }
}

const NOTICE_FOR: Duration = Duration::from_secs(6);

pub(crate) fn theme_from_str(s: &str) -> Option<egui::ThemePreference> {
    match s {
        "system" => Some(egui::ThemePreference::System),
        "light" => Some(egui::ThemePreference::Light),
        "dark" => Some(egui::ThemePreference::Dark),
        _ => None,
    }
}

pub(crate) fn theme_str(t: egui::ThemePreference) -> &'static str {
    match t {
        egui::ThemePreference::System => "system",
        egui::ThemePreference::Light => "light",
        egui::ThemePreference::Dark => "dark",
    }
}

impl LdmApp {
    /// Create the app. Theme and repaint waker are installed on the first frame.
    pub fn new(client: Box<dyn Client>) -> Self {
        let mut app = Self {
            client,
            store: Store::new(),
            next_tag: 1,
            pending: HashMap::new(),
            sel: BTreeSet::new(),
            anchor: None,
            cursor: None,
            scroll_to_cursor: false,
            density: Density::Comfortable,
            sidebar_open: true,
            columns: DEFAULT_COLUMNS.to_vec(),
            widths: HashMap::new(),
            filter_text: String::new(),
            focus_filter: false,
            list_viewport: (0.0, 0.0),
            captures: VecDeque::new(),
            link_batches: VecDeque::new(),
            wins: Vec::new(),
            next_win: 1,
            frames: Frames::new(),
            quit_confirmed: false,
            quit_on_close: false,
            closing: false,
            presence: copied::Presence::new(),
            watched: None,
            ctx: None,
            notices: VecDeque::new(),
            speed_hist: VecDeque::new(),
            font: crate::theme::UiFont::default(),
            pending_font: None,
            graphics: None,
            actions: Vec::new(),
            now: jiff::Zoned::now(),
            pending_theme: None,
            pending_zoom: None,
            columns_dirty: None,
            installed: false,
        };
        app.request(AppReq::Snapshot);
        app.request(BrowserReq::Take);
        app.request(BrowserReq::TakeLinks);
        app.request(SettingsReq::Get);
        app.pending_theme = std::env::var("LDM_THEME")
            .ok()
            .as_deref()
            .and_then(theme_from_str);
        app
    }

    /// Fonts, styles and the repaint waker. [`crate::run`] installs the theme before
    /// the first frame; this is the fallback for other hosts (tests).
    /// Returns true when it had to install the theme now: fonts and styles take
    /// effect on the next pass, so the caller draws nothing this pass.
    fn install(&mut self, ctx: &egui::Context) -> bool {
        if self.installed {
            return false;
        }
        self.installed = true;
        self.ctx = Some(ctx.clone());
        let late = !crate::theme::is_installed(ctx);
        if late {
            crate::theme::install(ctx);
            ctx.request_discard("theme installed");
        }
        let c2 = ctx.clone();
        self.client
            .set_waker(Box::new(move || c2.request_repaint()));
        late
    }

    /// The GPU the window draws with (the About page in Options).
    pub fn set_graphics(&mut self, g: Option<crate::win::GraphicsInfo>) {
        self.graphics = g;
    }

    /// Show a title bar inside every window (see `Frames::titlebar`).
    pub fn set_fake_titlebar(&mut self, style: Option<crate::chrome::TitleStyle>) {
        self.frames.titlebar = style;
    }

    /// Closing the main window quits LDM (there is no tray to keep it in), so it
    /// asks first when downloads are running.
    pub fn set_quit_on_close(&mut self, yes: bool) {
        self.quit_on_close = yes;
    }

    /// Downloads transferring now (what quitting would stop).
    pub(crate) fn running_count(&self) -> usize {
        self.store
            .items
            .values()
            .filter(|i| i.status == ldm_ipc::api::ItemStatus::Downloading)
            .count()
    }

    pub(crate) fn any_completed(&self) -> bool {
        self.store
            .items
            .values()
            .any(|i| i.status == ldm_ipc::api::ItemStatus::Completed)
    }

    pub(crate) fn notify(&mut self, level: NoticeLevel, text: impl Into<String>) {
        self.notices.push_back(Notice {
            level,
            text: text.into(),
            until: Instant::now() + NOTICE_FOR,
        });
        while self.notices.len() > 3 {
            self.notices.pop_front();
        }
    }

    pub fn columns(&self) -> &[Col] {
        &self.columns
    }

    pub fn density(&self) -> Density {
        self.density
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn selection(&self) -> &BTreeSet<ItemId> {
        &self.sel
    }

    /// Window size of the dialog last drawn inline (see [`Self::set_inline_dialogs`]).
    #[doc(hidden)]
    pub fn inline_dialog_size(&self) -> Option<egui::Vec2> {
        self.frames.inline_size
    }

    /// Items whose progress window is open.
    #[doc(hidden)]
    pub fn progress_windows(&self) -> Vec<ItemId> {
        self.wins
            .iter()
            .filter_map(|w| match &w.win {
                Win::Progress(p) => Some(p.id),
                _ => None,
            })
            .collect()
    }

    /// Replace a download's speed history with (seconds ago, bytes/s) samples
    /// (renders of the Speed tab).
    #[doc(hidden)]
    pub fn inject_speed_history(&mut self, id: ItemId, samples: &[(f32, f64)]) {
        let now = Instant::now();
        let mut h: VecDeque<(Instant, f64)> = samples
            .iter()
            .filter_map(|(ago, v)| {
                now.checked_sub(Duration::from_secs_f32(*ago))
                    .map(|t| (t, *v))
            })
            .collect();
        h.make_contiguous().sort_by_key(|x| x.0);
        for w in &mut self.wins {
            if let Win::Progress(p) = &mut w.win
                && p.id == id
            {
                p.hist.clone_from(&h);
            }
        }
    }

    /// Draw dialogs in the main window instead of their own windows (for offscreen
    /// renders of a single dialog).
    #[doc(hidden)]
    pub fn set_inline_dialogs(&mut self, on: bool) {
        self.frames.mode = if on {
            WindowMode::Inline
        } else {
            WindowMode::Native
        };
    }

    pub(crate) fn row_h(&self) -> f32 {
        match self.density {
            Density::Compact => crate::theme::ROW_H,
            Density::Comfortable => crate::theme::ROW_H_COMFY,
        }
    }

    /// Runs before each frame, and also while the window is minimized. No frame is
    /// drawn then, but "Quit" and "Open LDM" must still get through.
    pub fn logic(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().visible()) == Some(false) {
            self.intake();
            self.run_actions(ctx);
            // If no window is drawn, none has the focus.
            self.frames.focused = None;
            self.watch_focus(ctx);
        }
    }

    /// One frame of the main window.
    pub fn frame(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.install(&ctx) {
            return;
        }
        self.intake();
        self.next_capture();
        self.apply_pending_style(&ctx);
        self.fill_speed_sample();
        self.now = jiff::Zoned::now();
        self.keyboard(&ctx);
        self.notices.retain(|n| n.until > Instant::now());
        self.close_requested(&ctx);
        if self.frames.mode == WindowMode::Inline && self.any_dialog() {
            self.draw_windows(&ctx, Some(ui));
        } else {
            // Menu row across the top; the sidebar runs down the left; toolbar, list
            // and status strip share the rest.
            self.fake_title_panel(ui, "main", "Libre Download Manager");
            self.menu_bar(ui);
            if self.sidebar_open {
                self.sidebar(ui);
            }
            self.toolbar(ui);
            self.status_bar(ui);
            self.list(ui);
            self.draw_windows(&ctx, None);
        }
        self.run_actions(&ctx);
        self.watch_focus(&ctx);
        self.save_columns_if_settled(&ctx);

        // Timed UI only: notice expiry and a deferred live re-sort. Nothing when idle.
        let mut next: Option<Duration> = self
            .notices
            .iter()
            .map(|n| n.until.saturating_duration_since(Instant::now()))
            .min();
        if let Some(d) = self.store.resort_due_in() {
            next = Some(next.map_or(d, |n| n.min(d)));
        }
        if let Some(d) = next {
            ctx.request_repaint_after(d + Duration::from_millis(20));
        }
    }

    /// Style changes apply to the next pass: this pass's root Ui already copied
    /// the old style, and drawing it would mix themes until the next repaint.
    fn apply_pending_style(&mut self, ctx: &egui::Context) {
        if let Some(t) = self.pending_theme.take() {
            ctx.set_theme(t);
            ctx.request_discard("theme changed");
        }
        if let Some(z) = self.pending_zoom.take() {
            ctx.set_zoom_factor(z);
        }
        if let Some(f) = self.pending_font.take() {
            ctx.set_fonts(crate::fallback::with_found(ctx, crate::theme::fonts(f)));
            ctx.request_discard("font changed");
        }
    }

    /// The main window was asked to close. Without a tray that quits LDM: ask
    /// first while downloads run.
    ///
    /// The other windows close first, and the main window one frame later. eframe
    /// leaves its event loop as soon as one window is destroyed. If more were open,
    /// the main window could stay on screen and not respond.
    fn close_requested(&mut self, ctx: &egui::Context) {
        if self.closing || !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if self.quit_on_close && !self.quit_confirmed {
            let running = self.running_count();
            if running > 0 {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.open(Win::Quit(crate::win::Quit { running }));
                return;
            }
        }
        self.closing = true;
        if !self.wins.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            // Asks again in the next frame.
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}
