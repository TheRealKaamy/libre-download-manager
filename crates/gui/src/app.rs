//! `RdmApp`: event intake, actions, keyboard, and the main window layout
//! Panels live in sibling modules as `impl RdmApp`.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::time::{Duration, Instant};

use egui::{Key, Modifiers};
use rdm_ipc::api::{
    AddOutcome, AddRequest, ApiError, Client, DuplicateChoice, Event, Incoming, ItemId,
    NoticeLevel, QueueId, Reply, Request,
};
use rdm_model::num;

use crate::dialogs::{AddUrl, CompleteWin, Confirm, Duplicate, FileInfo, Properties, WindowMode};
use crate::options_win::OptionsWin;
use crate::progress_win::ProgressWin;
use crate::queues_win::QueuesWin;
use crate::store::{Col, Store, View, shown};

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
    SetWhenDone(crate::store::Holder, Option<rdm_ipc::api::WhenDone>),
    /// Quit rdm (the host too, not only this window).
    Quit,
    /// Close the window (the host is quitting).
    CloseWindow,
}

/// What a pending request was for.
#[derive(Debug)]
pub(crate) enum Pending {
    List,
    Setting(&'static str),
    Probe,
    /// Downloads taken from the browser.
    Captures,
    /// Link lists from the browser.
    LinkBatches,
    /// The new queue a batch goes into.
    BatchQueue,
    /// Whether rdm starts at sign-in (Options).
    Autostart,
    /// Starting at sign-in was switched to this.
    AutostartSet(bool),
    /// The Options window's list of browsers.
    Browsers,
    /// The About page in Options.
    Diagnostics,
    BrowserSetup,
    Add(Box<AddRequest>),
    /// One address of a batch.
    /// Index in the batch list.
    BatchAdd(usize),
    /// The size of one address in the batch list.
    BatchProbe(String),
    /// Free space in a folder the batch saves to.
    BatchFree(String),
    Update,
    /// The address of this download was replaced: resume it.
    NewAddress(ItemId),
    /// A queue change from the Queues window (errors show there).
    Queue(&'static str),
    QueueCreated,
    /// A setting the Options window asked for.
    OptionValue(&'static str),
    Other(&'static str),
}

/// Which dialogs the add/download flow shows (settings `downloads.show_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Flow {
    pub file_info: bool,
    pub progress: bool,
    pub complete: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct Notice {
    pub level: NoticeLevel,
    pub text: String,
    pub until: Instant,
}

pub struct RdmApp {
    pub(crate) client: Box<dyn Client>,
    pub(crate) store: Store,
    next_tag: u64,
    pending: HashMap<u64, Pending>,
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
    // dialogs and feedback
    pub(crate) add_url: Option<AddUrl>,
    /// Downloads taken from the browser, shown one at a time (File Info).
    pub(crate) captures: std::collections::VecDeque<rdm_ipc::api::Capture>,
    /// Link lists selected in the browser, shown one at a time (batch window).
    pub(crate) link_batches: std::collections::VecDeque<rdm_ipc::api::LinkBatch>,
    pub(crate) batch: Option<crate::batch::Batch>,
    pub(crate) file_info: Option<FileInfo>,
    pub(crate) duplicate: Option<Duplicate>,
    pub(crate) confirm_delete: Option<Confirm>,
    /// "Quit rdm?" is open (downloads running at the time).
    pub(crate) confirm_quit: Option<usize>,
    /// The user agreed to quit (or the host is quitting): don't ask again.
    quit_confirmed: bool,
    /// Closing the main window quits rdm (no tray to keep it in).
    quit_on_close: bool,
    pub(crate) properties: Option<Properties>,
    pub(crate) new_address: Option<crate::dialogs::NewAddress>,
    pub(crate) progress_wins: Vec<ProgressWin>,
    pub(crate) complete_wins: Vec<CompleteWin>,
    pub(crate) queues_win: Option<QueuesWin>,
    pub(crate) options_win: Option<OptionsWin>,
    pub(crate) window_mode: WindowMode,
    pub(crate) watched: Option<ItemId>,
    pub(crate) flow: Flow,
    pub(crate) ctx: Option<egui::Context>,
    pub(crate) inline_size: Option<egui::Vec2>,
    /// Addresses added through Add URL, newest first.
    pub(crate) url_history: Vec<String>,
    /// Measured heights of fixed-size dialog windows.
    pub(crate) win_heights: HashMap<egui::ViewportId, f32>,
    pub(crate) notices: VecDeque<Notice>,
    pub(crate) speed_hist: VecDeque<(Instant, f64)>,
    /// Speed samples of downloads with an open window (its Speed tab).
    pub(crate) dl_hist: HashMap<ItemId, VecDeque<(Instant, f64)>>,
    /// Eased live numbers of downloads with an open window.
    pub(crate) live: HashMap<ItemId, crate::progress_win::Live>,
    /// UI font (settings `ui.font`).
    pub(crate) font: crate::theme::UiFont,
    pending_font: Option<crate::theme::UiFont>,
    /// Draw a title bar inside every window (debugging on compositors without
    /// server-side decorations, like Hyprland): `RDM_TITLEBAR` / `--titlebar`.
    pub(crate) fake_titlebar: Option<crate::chrome::TitleStyle>,
    /// The GPU the window draws with; `None` in tests and offscreen renders.
    pub(crate) graphics: Option<crate::about::GraphicsInfo>,
    pub(crate) actions: Vec<Action>,
    /// Deadline of the countdown whose window was last brought forward.
    pub(crate) countdown_seen: Option<i64>,
    pub(crate) now: jiff::Zoned,
    pub(crate) pending_theme: Option<egui::ThemePreference>,
    pending_zoom: Option<f32>,
    columns_dirty: Option<Instant>,
    installed: bool,
}

impl std::fmt::Debug for RdmApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RdmApp").finish_non_exhaustive()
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
pub(crate) const THEME_KEY: &str = "ui.theme";
pub(crate) const DENSITY_KEY: &str = "ui.density";
pub(crate) const ZOOM_KEY: &str = "ui.zoom";
pub(crate) const COLUMNS_KEY: &str = "ui.columns";
pub(crate) const SHOW_FILE_INFO_KEY: &str = "downloads.show_file_info";
pub(crate) const SHOW_PROGRESS_KEY: &str = "downloads.show_progress";
pub(crate) const SHOW_COMPLETE_KEY: &str = "downloads.show_complete";
pub(crate) const URL_HISTORY_KEY: &str = "ui.add_url_history";
pub(crate) const FONT_KEY: &str = "ui.font";
const URL_HISTORY_MAX: usize = 50;
const ZOOM_STEPS: [f32; 9] = [0.75, 0.85, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5];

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

fn what_of_queue(p: &Pending) -> &'static str {
    match p {
        Pending::Queue(w) => w,
        _ => "Couldn't create the queue",
    }
}

impl RdmApp {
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
            add_url: None,
            captures: std::collections::VecDeque::new(),
            link_batches: std::collections::VecDeque::new(),
            batch: None,
            file_info: None,
            duplicate: None,
            confirm_delete: None,
            confirm_quit: None,
            quit_confirmed: false,
            quit_on_close: false,
            properties: None,
            new_address: None,
            progress_wins: Vec::new(),
            complete_wins: Vec::new(),
            queues_win: None,
            options_win: None,
            window_mode: WindowMode::Native,
            watched: None,
            flow: Flow {
                file_info: true,
                progress: true,
                complete: true,
            },
            ctx: None,
            inline_size: None,
            url_history: Vec::new(),
            win_heights: HashMap::new(),
            notices: VecDeque::new(),
            speed_hist: VecDeque::new(),
            dl_hist: HashMap::new(),
            live: HashMap::new(),
            font: crate::theme::UiFont::default(),
            pending_font: None,
            fake_titlebar: std::env::var("RDM_TITLEBAR")
                .ok()
                .as_deref()
                .and_then(crate::chrome::TitleStyle::from_key),
            graphics: None,
            actions: Vec::new(),
            countdown_seen: None,
            now: jiff::Zoned::now(),
            pending_theme: None,
            pending_zoom: None,
            columns_dirty: None,
            installed: false,
        };
        app.request(Request::List, Pending::List);
        app.request(Request::TakeCaptures, Pending::Captures);
        app.request(Request::TakeLinkBatches, Pending::LinkBatches);
        for key in [
            THEME_KEY,
            DENSITY_KEY,
            ZOOM_KEY,
            COLUMNS_KEY,
            SHOW_FILE_INFO_KEY,
            SHOW_PROGRESS_KEY,
            SHOW_COMPLETE_KEY,
            URL_HISTORY_KEY,
            FONT_KEY,
        ] {
            app.request(
                Request::GetSetting { key: key.into() },
                Pending::Setting(key),
            );
        }
        app.pending_theme = std::env::var("RDM_THEME")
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

    /// Save a UI preference.
    pub(crate) fn save_setting(&mut self, key: &'static str, value: &str) {
        self.save_value(key, serde_json::Value::String(value.into()));
    }

    pub(crate) fn save_value(&mut self, key: &'static str, value: serde_json::Value) {
        self.request(
            Request::SetSetting {
                key: key.into(),
                value,
            },
            Pending::Other("Couldn't save the setting"),
        );
    }

    pub(crate) fn set_theme(&mut self, t: egui::ThemePreference) {
        self.pending_theme = Some(t);
        self.save_setting(THEME_KEY, theme_str(t));
    }

    pub(crate) fn set_font(&mut self, f: crate::theme::UiFont) {
        if f != self.font {
            self.font = f;
            self.pending_font = Some(f);
            self.save_setting(FONT_KEY, f.key());
        }
    }

    /// The GPU the window draws with (the About page in Options).
    pub fn set_graphics(&mut self, g: Option<crate::about::GraphicsInfo>) {
        self.graphics = g;
    }

    /// Show a title bar inside every window (see [`Self::fake_titlebar`]).
    pub fn set_fake_titlebar(&mut self, style: Option<crate::chrome::TitleStyle>) {
        self.fake_titlebar = style;
    }

    /// Closing the main window quits rdm (there is no tray to keep it in), so it
    /// asks first when downloads are running.
    pub fn set_quit_on_close(&mut self, yes: bool) {
        self.quit_on_close = yes;
    }

    /// The user said yes to "Quit rdm?".
    pub(crate) fn confirm_quit_now(&mut self) {
        self.quit_confirmed = true;
        self.act(Action::Quit);
    }

    /// Downloads transferring now (what quitting would stop).
    pub(crate) fn running_count(&self) -> usize {
        self.store
            .items
            .values()
            .filter(|i| i.status == rdm_ipc::api::ItemStatus::Downloading)
            .count()
    }

    pub(crate) fn set_density(&mut self, d: Density) {
        self.density = d;
        self.save_setting(
            DENSITY_KEY,
            match d {
                Density::Comfortable => "comfortable",
                Density::Compact => "compact",
            },
        );
    }

    /// Columns and widths, saved after a change settles (not on every drag frame).
    pub(crate) fn columns_changed(&mut self) {
        self.columns_dirty = Some(Instant::now());
    }

    fn save_columns_if_settled(&mut self, ctx: &egui::Context) {
        let Some(t) = self.columns_dirty else {
            return;
        };
        if ctx.input(|i| i.pointer.any_down()) || t.elapsed() < Duration::from_millis(400) {
            ctx.request_repaint_after(Duration::from_millis(450));
            return;
        }
        self.columns_dirty = None;
        let cols: Vec<&str> = self.columns.iter().map(|c| c.key()).collect();
        let widths: serde_json::Map<String, serde_json::Value> = self
            .widths
            .iter()
            .map(|(c, w)| (c.key().to_string(), serde_json::json!(w.round())))
            .collect();
        self.save_value(
            COLUMNS_KEY,
            serde_json::json!({ "visible": cols, "widths": widths }),
        );
    }

    fn load_columns(&mut self, v: &serde_json::Value) {
        if let Some(vis) = v.get("visible").and_then(|x| x.as_array()) {
            let cols: Vec<Col> = vis
                .iter()
                .filter_map(|x| x.as_str().and_then(Col::from_key))
                .collect();
            if cols.contains(&Col::Name) {
                self.columns = cols;
            }
        }
        if let Some(w) = v.get("widths").and_then(|x| x.as_object()) {
            for (k, x) in w {
                if let (Some(c), Some(x)) = (Col::from_key(k), x.as_f64()) {
                    self.widths
                        .insert(c, num::f64_to_f32(x).clamp(40.0, 1200.0));
                }
            }
        }
    }

    fn zoom(&mut self, ctx: &egui::Context, dir: i8) {
        let z = ctx.zoom_factor();
        let next = match dir {
            0 => 1.0,
            d if d > 0 => ZOOM_STEPS
                .iter()
                .copied()
                .find(|s| *s > z + 0.01)
                .unwrap_or(z),
            _ => ZOOM_STEPS
                .iter()
                .rev()
                .copied()
                .find(|s| *s < z - 0.01)
                .unwrap_or(z),
        };
        ctx.set_zoom_factor(next);
        self.save_value(ZOOM_KEY, serde_json::json!(next));
    }

    fn remember_url(&mut self, url: &str) {
        let url = url.trim();
        if url.is_empty() {
            return;
        }
        self.url_history.retain(|u| u != url);
        self.url_history.insert(0, url.to_string());
        self.url_history.truncate(URL_HISTORY_MAX);
        let v = serde_json::json!(self.url_history);
        self.save_value(URL_HISTORY_KEY, v);
    }

    pub(crate) fn clear_url_history(&mut self) {
        self.url_history.clear();
        self.save_value(URL_HISTORY_KEY, serde_json::json!([]));
    }

    pub(crate) fn any_completed(&self) -> bool {
        self.store
            .items
            .values()
            .any(|i| i.status == rdm_ipc::api::ItemStatus::Completed)
    }

    pub(crate) fn request(&mut self, req: Request, what: Pending) {
        let tag = self.next_tag;
        self.next_tag += 1;
        self.pending.insert(tag, what);
        self.client.send(tag, req);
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

    /// Drain everything the host sent since the last frame.
    pub fn intake(&mut self) {
        while let Some(m) = self.client.try_recv() {
            match m {
                Incoming::Event(e) => {
                    if let Event::Progress(ps) = &e.event {
                        self.sample_speed();
                        self.sample_download_speeds(ps);
                    }
                    match &e.event {
                        Event::Notice { level, text, .. } => self.notify(*level, text.clone()),
                        Event::Finished { id, by_queue } => {
                            self.progress_finished(*id, *by_queue);
                        }
                        // The watched download stopped: watch again to get its
                        // saved map instead of live detail.
                        Event::Idle(id) if self.watched == Some(*id) => self.watched = None,
                        Event::Captured => {
                            if let Some(ctx) = &self.ctx {
                                ctx.send_viewport_cmd_to(
                                    egui::ViewportId::ROOT,
                                    egui::ViewportCommand::Focus,
                                );
                            }
                            self.request(Request::TakeCaptures, Pending::Captures);
                            self.request(Request::TakeLinkBatches, Pending::LinkBatches);
                        }
                        Event::Quitting => {
                            self.quit_confirmed = true;
                            self.act(Action::CloseWindow);
                        }
                        Event::ShowUi {
                            add_url,
                            batch,
                            quit,
                        } => {
                            if let Some(ctx) = &self.ctx {
                                ctx.send_viewport_cmd_to(
                                    egui::ViewportId::ROOT,
                                    egui::ViewportCommand::Focus,
                                );
                            }
                            self.show_requested(add_url.clone(), *batch, *quit);
                        }
                        Event::ItemRemoved(id) => {
                            self.progress_wins.retain(|w| w.id != *id);
                            self.complete_wins.retain(|w| w.id != *id);
                            if self.properties.as_ref().is_some_and(|p| p.id == *id) {
                                self.properties = None;
                            }
                            self.sel.remove(id);
                            if self.cursor == Some(*id) {
                                self.cursor = None;
                            }
                        }
                        _ => {}
                    }
                    if self.store.apply(&e) {
                        self.request(Request::List, Pending::List);
                    }
                }
                Incoming::Reply { tag, result } => {
                    let what = self.pending.remove(&tag);
                    self.on_reply(what, result);
                }
            }
        }
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn on_reply(&mut self, what: Option<Pending>, result: Result<Reply, ApiError>) {
        match (what, result) {
            (Some(Pending::Setting(key)), Ok(Reply::Value(raw))) => {
                if key == ZOOM_KEY
                    && let Some(z) = raw.as_f64()
                {
                    self.pending_zoom = Some(num::f64_to_f32(z).clamp(0.5, 3.0));
                }
                if key == COLUMNS_KEY {
                    self.load_columns(&raw);
                }
                if key == URL_HISTORY_KEY
                    && let Some(a) = raw.as_array()
                {
                    self.url_history = a
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .take(URL_HISTORY_MAX)
                        .collect();
                }
                if let Some(b) = raw.as_bool() {
                    match key {
                        SHOW_FILE_INFO_KEY => self.flow.file_info = b,
                        SHOW_PROGRESS_KEY => self.flow.progress = b,
                        SHOW_COMPLETE_KEY => self.flow.complete = b,
                        _ => {}
                    }
                }
                let v = raw.as_str().unwrap_or_default();
                if key == FONT_KEY
                    && let Some(f) = crate::theme::UiFont::from_key(v)
                    && f != self.font
                {
                    self.font = f;
                    self.pending_font = Some(f);
                }
                if key == THEME_KEY
                    && std::env::var_os("RDM_THEME").is_none()
                    && let Some(t) = theme_from_str(v)
                {
                    self.pending_theme = Some(t);
                }
                if key == DENSITY_KEY {
                    self.density = if v == "compact" {
                        Density::Compact
                    } else {
                        Density::Comfortable
                    };
                }
            }
            (Some(Pending::List), Ok(Reply::Snapshot(s))) => {
                self.store.apply_snapshot(*s);
                let items = &self.store.items;
                self.sel.retain(|id| items.contains_key(id));
            }
            (Some(Pending::Probe), Ok(Reply::Probed(p))) => {
                if self.add_url.as_ref().is_some_and(|a| a.probing) {
                    self.open_file_info(Some(p));
                }
            }
            (Some(Pending::Captures), Ok(Reply::Captures(c))) => self.captures.extend(c),
            (Some(Pending::LinkBatches), Ok(Reply::LinkBatches(b))) => self.link_batches.extend(b),
            (Some(Pending::BatchQueue), Ok(Reply::QueueCreated(id))) => {
                self.batch_queue_made(Ok(id));
            }
            (Some(Pending::BatchQueue), Err(e)) => self.batch_queue_made(Err(e.message)),
            (Some(Pending::Autostart), Ok(Reply::Value(v))) => {
                if let Some(o) = &mut self.options_win {
                    let supported =
                        v.get("supported").and_then(serde_json::Value::as_bool) == Some(true);
                    o.autostart = supported.then(|| {
                        v.get("on")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false)
                    });
                }
            }
            (Some(Pending::AutostartSet(on)), Err(e)) => {
                // It didn't change: show what is true, and why.
                if let Some(o) = &mut self.options_win {
                    o.autostart = Some(!on);
                }
                self.notify(NoticeLevel::Error, e.message);
            }
            (Some(Pending::Diagnostics), Ok(Reply::Diagnostics(d))) => {
                if let Some(o) = &mut self.options_win {
                    o.diagnostics = Some(d);
                }
            }
            (Some(Pending::Browsers), Ok(Reply::Browsers(b))) => {
                if let Some(o) = &mut self.options_win {
                    o.browsers = b;
                }
            }
            (Some(Pending::BrowserSetup), r) => {
                if let Some(o) = &mut self.options_win {
                    o.setting_up = None;
                    match r {
                        Ok(Reply::BrowserSetup(s)) => {
                            if let Some(b) = o.browsers.iter_mut().find(|b| b.id == s.browser.id) {
                                *b = s.browser.clone();
                            }
                            o.setup = Some(s);
                        }
                        Ok(_) => {}
                        Err(e) => o.setup_error = Some(e.message),
                    }
                }
            }
            (Some(Pending::Probe), Err(e)) => {
                if let Some(a) = &mut self.add_url {
                    a.probing = false;
                    a.error = Some(e.message);
                }
            }
            (Some(Pending::NewAddress(id)), Ok(_)) => {
                self.new_address = None;
                self.request(
                    Request::Start { ids: vec![id] },
                    Pending::Other("Couldn't resume"),
                );
            }
            (Some(Pending::NewAddress(_)), Err(e)) => {
                if let Some(n) = &mut self.new_address {
                    n.busy = false;
                    n.error = Some(e.message);
                } else {
                    self.notify(NoticeLevel::Error, e.message);
                }
            }
            (Some(Pending::Update), Ok(_)) => self.properties = None,
            (Some(Pending::Update), Err(e)) => {
                if let Some(p) = &mut self.properties {
                    p.busy = false;
                    p.error = Some(e.message);
                } else {
                    self.notify(NoticeLevel::Error, e.message);
                }
            }
            (Some(Pending::Add(req)), Ok(Reply::Added(out))) => match out {
                AddOutcome::Added(id) | AddOutcome::Existing(id) => {
                    self.remember_url(&req.url);
                    self.add_url = None;
                    self.file_info = None;
                    self.duplicate = None;
                    self.select_only(id);
                    if req.start && self.flow.progress {
                        self.show_progress(id);
                    }
                }
                AddOutcome::Duplicate {
                    existing,
                    path_exists,
                } => {
                    let name = existing
                        .and_then(|id| self.store.items.get(&id))
                        .map(|i| i.name.clone());
                    self.duplicate = Some(Duplicate::new(*req, existing, name, path_exists));
                }
            },
            (Some(Pending::BatchAdd(i)), Ok(Reply::Added(out))) => {
                let (added, id) = match out {
                    AddOutcome::Added(id) => (true, Some(id)),
                    AddOutcome::Existing(id) => (false, Some(id)),
                    AddOutcome::Duplicate { existing, .. } => (false, existing),
                };
                self.batch_reply(i, id, Ok(added));
            }
            (Some(Pending::BatchAdd(i)), Err(e)) => self.batch_reply(i, None, Err(e.message)),
            (Some(Pending::BatchProbe(url)), r) => {
                let size = match r {
                    Ok(Reply::Probed(p)) => crate::batch::Size::Known {
                        bytes: p.size,
                        dir: p.dest_dir,
                    },
                    _ => crate::batch::Size::Failed,
                };
                if let Some(b) = self.batch.as_mut() {
                    b.probing = b.probing.saturating_sub(1);
                    b.sizes.insert(url, size);
                }
            }
            (Some(Pending::BatchFree(dir)), r) => {
                if let Some(b) = self.batch.as_mut() {
                    let free = match r {
                        Ok(Reply::Value(v)) => v.as_u64(),
                        _ => None,
                    };
                    b.free.insert(dir, free);
                }
            }
            (Some(Pending::Add(_)), Err(e)) => {
                if let Some(f) = &mut self.file_info {
                    f.error = Some(e.message);
                    f.busy = false;
                } else if let Some(a) = &mut self.add_url {
                    a.error = Some(e.message);
                    a.probing = false;
                } else {
                    self.notify(NoticeLevel::Error, e.message);
                }
                self.duplicate = None;
            }
            (Some(Pending::OptionValue(key)), Ok(Reply::Value(v))) => {
                if let Some(o) = &mut self.options_win {
                    o.loaded(key, &v);
                }
            }
            (Some(Pending::QueueCreated), Ok(Reply::QueueCreated(id))) => {
                if let Some(w) = &mut self.queues_win {
                    w.sel = Some(id);
                    w.tab = 2;
                    w.focus_name = true;
                    w.error = None;
                }
            }
            (Some(Pending::Queue(_)), Ok(_)) => {
                if let Some(w) = &mut self.queues_win {
                    w.error = None;
                }
            }
            (Some(p @ (Pending::Queue(_) | Pending::QueueCreated)), Err(e)) => {
                let what = what_of_queue(&p);
                match &mut self.queues_win {
                    Some(w) => w.error = Some(format!("{what}: {}", e.message)),
                    None => self.notify(NoticeLevel::Error, format!("{what}: {}", e.message)),
                }
                // The form showed the change before the host refused it.
                self.request(Request::List, Pending::List);
            }
            (Some(Pending::Other(what)), Err(e)) => {
                self.notify(NoticeLevel::Error, format!("{what}: {}", e.message));
            }
            (_, Err(e)) => self.notify(NoticeLevel::Error, e.message),
            _ => {}
        }
    }

    fn sample_speed(&mut self) {
        let now = Instant::now();
        if self
            .speed_hist
            .back()
            .is_some_and(|(t, _)| now.duration_since(*t) < Duration::from_millis(900))
        {
            return;
        }
        // Progress events arrive before the store applies them; sample next frame's
        // total instead of this partial one by reading after apply in `ui`.
        self.speed_hist.push_back((now, f64::NAN));
        while self
            .speed_hist
            .front()
            .is_some_and(|(t, _)| now.duration_since(*t) > Duration::from_secs(60))
        {
            self.speed_hist.pop_front();
        }
    }

    pub(crate) fn fill_speed_sample(&mut self) {
        let total = self.store.total_speed();
        if let Some(last) = self.speed_hist.back_mut()
            && last.1.is_nan()
        {
            last.1 = total;
        }
        if self.store.progress.is_empty() {
            self.speed_hist.clear();
        }
    }

    // -- selection -----------------------------------------------------------------

    pub(crate) fn select_only(&mut self, id: ItemId) {
        self.sel.clear();
        self.sel.insert(id);
        self.anchor = Some(id);
        self.cursor = Some(id);
        self.scroll_to_cursor = true;
    }

    /// Click semantics: plain = only this; command = toggle; shift = range from anchor.
    pub(crate) fn click_row(&mut self, id: ItemId, m: Modifiers) {
        if m.shift {
            let rows = self.store.index().to_vec();
            let a = self.anchor.and_then(|a| rows.iter().position(|x| *x == a));
            let b = rows.iter().position(|x| *x == id);
            if let (Some(a), Some(b)) = (a, b) {
                if !m.command {
                    self.sel.clear();
                }
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                self.sel.extend(rows[lo..=hi].iter().copied());
                self.cursor = Some(id);
                return;
            }
        }
        if m.command {
            if !self.sel.remove(&id) {
                self.sel.insert(id);
            }
            self.anchor = Some(id);
            self.cursor = Some(id);
            return;
        }
        self.select_only(id);
    }

    /// Arrow/Page/Home/End movement; `extend` keeps the anchor (Shift).
    pub(crate) fn move_cursor(&mut self, delta: isize, extend: bool) {
        let rows = self.store.index().to_vec();
        if rows.is_empty() {
            return;
        }
        let cur = self.cursor.and_then(|c| rows.iter().position(|x| *x == c));
        let next = match cur {
            None if delta >= 0 => 0,
            None => rows.len() - 1,
            Some(i) => i.saturating_add_signed(delta).min(rows.len() - 1),
        };
        let id = rows[next];
        if extend {
            let anchor = self.anchor.unwrap_or(id);
            self.anchor = Some(anchor);
            self.click_row(id, Modifiers::SHIFT);
        } else {
            self.select_only(id);
        }
        self.scroll_to_cursor = true;
    }

    pub(crate) fn selected_shown(
        &self,
    ) -> impl Iterator<Item = (ItemId, crate::store::Shown)> + '_ {
        self.sel.iter().filter_map(|id| {
            let it = self.store.items.get(id)?;
            Some((*id, shown(it, self.store.progress.get(id))))
        })
    }

    pub(crate) fn can_resume(&self) -> bool {
        self.selected_shown()
            .any(|(_, s)| !s.is_active() && s != crate::store::Shown::Completed)
    }

    pub(crate) fn can_stop(&self) -> bool {
        self.selected_shown()
            .any(|(_, s)| s.is_active() || s == crate::store::Shown::Queued)
    }

    pub(crate) fn any_active(&self) -> bool {
        !self.store.progress.is_empty()
    }

    /// The queue the toolbar's Start/Stop queue buttons act on.
    pub(crate) fn focused_queue(&self) -> Option<QueueId> {
        match self.store.view() {
            View::Queue(q) => Some(*q),
            _ => self
                .store
                .queues
                .iter()
                .find(|q| q.builtin && q.name == "main")
                .map(|q| q.id),
        }
    }

    // -- actions -------------------------------------------------------------------

    /// Something outside the window asked for it (tray, second launch): open Add
    /// URL (`Some("")`: blank) or the batch window.
    /// Start the add flow for the next download from the browser once nothing else
    /// is being added.
    fn next_capture(&mut self) {
        // Link lists open the batch window, one at a time.
        if self.batch.is_none()
            && let Some(b) = self.link_batches.pop_front()
        {
            let queue = self.default_batch_queue();
            self.batch = Some(crate::batch::Batch::from_browser(b, queue));
            self.focus_dialog("batch");
        }
        if self.add_url.is_some() || self.file_info.is_some() || self.duplicate.is_some() {
            return;
        }
        let Some(c) = self.captures.pop_front() else {
            return;
        };
        let mut a = AddUrl::new(c.url, None);
        a.referer = c.referer.unwrap_or_default();
        a.browser = Some(crate::dialogs::BrowserContext {
            cookies: c.cookies,
            user_agent: c.user_agent,
            file_name: c.file_name,
        });
        self.add_url = Some(a);
        self.probe_add_url();
    }

    pub fn show_requested(&mut self, add_url: Option<String>, batch: bool, quit: bool) {
        if quit {
            self.act(Action::Quit);
        }
        if batch {
            self.act(Action::Batch(None));
        }
        if let Some(t) = add_url {
            self.act(Action::AddUrl(Some(t).filter(|t| !t.trim().is_empty())));
        }
    }

    /// Queue an action for the end of the frame.
    pub fn act(&mut self, a: Action) {
        self.actions.push(a);
    }

    pub(crate) fn run_actions(&mut self, ctx: &egui::Context) {
        let actions = std::mem::take(&mut self.actions);
        if !actions.is_empty() {
            // Actions run after drawing: show what they opened or changed.
            ctx.request_repaint();
        }
        for a in actions {
            self.run_action(a, ctx);
        }
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn run_action(&mut self, a: Action, ctx: &egui::Context) {
        match a {
            Action::AddUrl(Some(t)) if crate::batch::links_in(&t).len() > 1 => {
                self.open_batch(Some(&t));
            }
            Action::Batch(links) => self.open_batch(links.as_deref()),
            Action::AddUrl(prefill) => {
                if self.add_url.is_some() {
                    if let (Some(a), Some(t)) = (self.add_url.as_mut(), prefill) {
                        a.url = t;
                        a.error = None;
                    }
                    self.focus_dialog("add-url");
                } else if self.file_info.is_some() {
                    self.focus_dialog("file-info");
                } else {
                    let queue = match self.store.view() {
                        View::Queue(q) => Some(*q),
                        _ => None,
                    };
                    self.add_url = Some(AddUrl::new(prefill.unwrap_or_default(), queue));
                }
            }
            Action::ShowProgress(id) => self.show_progress(id),
            Action::Properties(id) => {
                self.show_properties(id);
                self.focus_dialog("properties");
            }
            Action::NewAddress(id) => {
                self.new_address = Some(crate::dialogs::NewAddress {
                    id,
                    ..Default::default()
                });
                self.focus_dialog("new-address");
            }
            Action::Resume => {
                let ids: Vec<ItemId> = self
                    .selected_shown()
                    .filter(|(_, s)| !s.is_active() && *s != crate::store::Shown::Completed)
                    .map(|(id, _)| id)
                    .collect();
                if !ids.is_empty() {
                    self.request(Request::Start { ids }, Pending::Other("Couldn't resume"));
                }
            }
            Action::Stop => {
                let ids: Vec<ItemId> = self.sel.iter().copied().collect();
                if !ids.is_empty() {
                    self.request(Request::Pause { ids }, Pending::Other("Couldn't stop"));
                }
            }
            Action::StopAll => self.request(Request::PauseAll, Pending::Other("Couldn't stop")),
            Action::Delete => {
                if !self.sel.is_empty() {
                    let ids: Vec<ItemId> = self.sel.iter().copied().collect();
                    let unfinished = ids
                        .iter()
                        .filter_map(|id| self.store.items.get(id))
                        .filter(|i| i.status != rdm_ipc::api::ItemStatus::Completed)
                        .count();
                    self.confirm_delete = Some(Confirm::delete(ids, unfinished));
                }
            }
            Action::DeleteCompleted => self.request(
                Request::RemoveCompleted,
                Pending::Other("Couldn't remove finished downloads"),
            ),
            Action::StartQueue(id) => self.request(
                Request::StartQueue { id },
                Pending::Other("Couldn't start the queue"),
            ),
            Action::StopQueue(id) => self.request(
                Request::StopQueue { id },
                Pending::Other("Couldn't stop the queue"),
            ),
            Action::Open(id) => {
                if let Some(p) = self.store.items.get(&id).and_then(|i| i.path.clone())
                    && let Err(e) = open::that_detached(&p)
                {
                    self.notify(NoticeLevel::Error, format!("Couldn't open {p}: {e}"));
                }
            }
            Action::OpenFolder(id) => {
                if let Some(it) = self.store.items.get(&id) {
                    let dir = it
                        .path
                        .as_deref()
                        .and_then(|p| std::path::Path::new(p).parent())
                        .map_or_else(|| it.dest_dir.clone().into(), std::path::Path::to_path_buf);
                    if let Err(e) = open::that_detached(&dir) {
                        self.notify(
                            NoticeLevel::Error,
                            format!("Couldn't open {}: {e}", dir.display()),
                        );
                    }
                }
            }
            Action::CopyUrl(id) => {
                if let Some(it) = self.store.items.get(&id) {
                    ctx.copy_text(it.url.clone());
                }
            }
            Action::MoveToQueue(to) => {
                let ids: Vec<ItemId> = self.sel.iter().copied().collect();
                if !ids.is_empty() {
                    self.request(
                        Request::MoveToQueue { ids, to },
                        Pending::Other("Couldn't move to the queue"),
                    );
                }
            }
            Action::Queues(q) => self.open_queues(q),
            Action::Options => self.open_options(),
            Action::SelectAll => {
                self.sel = self.store.index().iter().copied().collect();
            }
            Action::ToggleSidebar => self.sidebar_open = !self.sidebar_open,
            Action::Zoom(d) => self.zoom(ctx, d),
            Action::FocusFilter { all } => {
                self.focus_filter = true;
                if all {
                    let f = self.filter_text.clone();
                    self.store.set_filter(&f, true);
                }
            }
            Action::SetWhenDone(holder, action) => self.set_when_done(holder, action),
            Action::Quit => {
                let running = self.running_count();
                if running > 0 && !self.quit_confirmed {
                    self.confirm_quit = Some(running);
                    return;
                }
                self.quit_confirmed = true;
                self.request(Request::Quit, Pending::Other("Couldn't quit"));
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Action::CloseWindow => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    pub(crate) fn send_add(&mut self, req: AddRequest) {
        self.request(Request::Add(req.clone()), Pending::Add(Box::new(req)));
    }

    pub(crate) fn resolve_duplicate(&mut self, choice: Option<DuplicateChoice>) {
        let Some(d) = self.duplicate.take() else {
            return;
        };
        if let Some(c) = choice {
            self.send_add(AddRequest {
                on_duplicate: Some(c),
                ..d.request
            });
        } else {
            if let Some(f) = &mut self.file_info {
                f.busy = false;
            }
            if let Some(a) = &mut self.add_url {
                a.probing = false;
            }
        }
    }

    /// Global shortcuts, only when no text field has focus.
    fn keyboard(&mut self, ctx: &egui::Context) {
        let typing = ctx.egui_wants_keyboard_input();
        // Dialogs are their own windows with their own keyboard; only when they're
        // embedded (no multi-window backend) do they share the main window's keys.
        let modal = self.any_dialog() && ctx.embed_viewports();
        let rows = num::f32_to_usize(self.list_viewport.1 / self.row_h());
        let page = isize::try_from(rows.saturating_sub(1).max(1)).unwrap_or(1);
        let mut paste = None;
        ctx.input(|i| {
            for e in &i.events {
                if let egui::Event::Paste(t) = e
                    && !typing
                    && !modal
                {
                    paste = Some(t.trim().to_string());
                }
            }
        });
        if let Some(t) = paste
            && (t.starts_with("http://") || t.starts_with("https://"))
        {
            self.act(Action::AddUrl(Some(t)));
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::N)) {
            self.act(Action::Batch(None));
        }
        let cmd = |k: Key| ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, k));
        if cmd(Key::N) {
            self.act(Action::AddUrl(None));
        }
        if cmd(Key::F) {
            self.act(Action::FocusFilter { all: false });
        }
        if cmd(Key::Q) {
            self.act(Action::Quit);
        }
        if cmd(Key::B) {
            self.act(Action::ToggleSidebar);
        }
        if cmd(Key::Comma) {
            self.act(Action::Options);
        }
        if cmd(Key::Plus) || cmd(Key::Equals) {
            self.act(Action::Zoom(1));
        }
        if cmd(Key::Minus) {
            self.act(Action::Zoom(-1));
        }
        if cmd(Key::Num0) {
            self.act(Action::Zoom(0));
        }
        if typing || modal {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F3)) {
            self.act(Action::FocusFilter { all: true });
        }
        if cmd(Key::A) {
            self.act(Action::SelectAll);
        }
        let (shift, plain) = (Modifiers::SHIFT, Modifiers::NONE);
        for (k, d) in [
            (Key::ArrowDown, 1),
            (Key::ArrowUp, -1),
            (Key::PageDown, page),
            (Key::PageUp, -page),
            (Key::Home, isize::MIN / 2),
            (Key::End, isize::MAX / 2),
        ] {
            // Shift first: `consume_key` matches logically, so the plain variant
            // would also swallow Shift+key.
            if ctx.input_mut(|i| i.consume_key(shift, k)) {
                self.move_cursor(d, true);
            }
            if ctx.input_mut(|i| i.consume_key(plain, k)) {
                self.move_cursor(d, false);
            }
        }
        if ctx.input_mut(|i| i.consume_key(plain, Key::Space)) {
            if self.can_stop() && !self.can_resume() {
                self.act(Action::Stop);
            } else {
                self.act(Action::Resume);
            }
        }
        if ctx.input_mut(|i| i.consume_key(plain, Key::Delete)) {
            self.act(Action::Delete);
        }
        if ctx.input_mut(|i| i.consume_key(plain, Key::Enter))
            && let Some(id) = self.cursor
        {
            self.activate(id);
        }
        if ctx.input_mut(|i| i.consume_key(plain, Key::Escape)) && !self.filter_text.is_empty() {
            self.filter_text.clear();
            self.store.set_filter("", false);
        }
    }

    /// Double-click / Enter: open a finished file; otherwise its progress window.
    pub(crate) fn activate(&mut self, id: ItemId) {
        let Some(it) = self.store.items.get(&id) else {
            return;
        };
        if it.status == rdm_ipc::api::ItemStatus::Completed {
            self.act(Action::Open(id));
        } else {
            self.act(Action::ShowProgress(id));
        }
    }

    /// Window size of the dialog last drawn inline (see [`Self::set_inline_dialogs`]).
    #[doc(hidden)]
    pub fn inline_dialog_size(&self) -> Option<egui::Vec2> {
        self.inline_size
    }

    /// Items whose progress window is open.
    #[doc(hidden)]
    pub fn progress_windows(&self) -> Vec<ItemId> {
        self.progress_wins.iter().map(|w| w.id).collect()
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
        self.dl_hist.insert(id, h);
    }

    /// Draw dialogs in the main window instead of their own windows (for offscreen
    /// renders of a single dialog).
    #[doc(hidden)]
    pub fn set_inline_dialogs(&mut self, on: bool) {
        self.window_mode = if on {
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

    /// One frame of the main window.
    pub fn frame(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.install(&ctx) {
            return;
        }
        self.intake();
        self.next_capture();
        // Style changes apply to the next pass: this pass's root Ui already copied the
        // old style, and drawing it would mix themes until the next repaint.
        if let Some(t) = self.pending_theme.take() {
            ctx.set_theme(t);
            ctx.request_discard("theme changed");
        }
        if let Some(z) = self.pending_zoom.take() {
            ctx.set_zoom_factor(z);
        }
        if let Some(f) = self.pending_font.take() {
            ctx.set_fonts(crate::theme::fonts(f));
            ctx.request_discard("font changed");
        }
        self.fill_speed_sample();
        self.now = jiff::Zoned::now();
        self.keyboard(&ctx);
        self.notices.retain(|n| n.until > Instant::now());
        // Without a tray, closing the window quits: ask while downloads run.
        if self.quit_on_close
            && !self.quit_confirmed
            && ctx.input(|i| i.viewport().close_requested())
        {
            let running = self.running_count();
            if running > 0 {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.confirm_quit = Some(running);
            }
        }

        if self.window_mode == WindowMode::Inline && self.any_dialog() {
            self.dialogs(&ctx, Some(ui));
        } else {
            // Menu row across the top; the sidebar runs down the left; toolbar, list
            // and status strip share the rest.
            self.fake_title_panel(ui, "main", "rdm");
            self.menu_bar(ui);
            if self.sidebar_open {
                self.sidebar(ui);
            }
            self.toolbar(ui);
            self.status_bar(ui);
            self.list(ui);
            self.dialogs(&ctx, None);
        }
        self.run_actions(&ctx);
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
}
