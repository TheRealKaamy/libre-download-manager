//! Typed host API: the requests, replies, events and views shared by the host
//! and its clients.
//!
//! The same values travel in-process (GUI ↔ host, no serialization) and over the
//! socket (JSON-RPC 2.0: `Request` serializes to `{"method": ..., "params": ...}`).
//! New fields must be `#[serde(default)]` so older peers keep working; anything else
//! bumps [`crate::PROTOCOL_VERSION`].

use serde::{Deserialize, Serialize};

pub use rdm_model::schedule::Schedule;
pub use rdm_model::{
    ChecksumSource, CompletionAction, ItemId, ItemStatus, QueueId, QueueKind, WhenDone,
};

/// What a running download is doing right now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Started but waiting for a free slot (global cap).
    #[default]
    Waiting,
    Probing,
    Downloading,
    Finalizing,
    Retrying,
    WaitingForSpace,
    Completed,
    Paused,
}

/// One download in the list. Live numbers come separately ([`ProgressView`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemView {
    pub id: ItemId,
    pub url: String,
    /// Display name: chosen name, server name, or the last URL path segment.
    pub name: String,
    pub dest_dir: String,
    /// Final file path once known (after the probe).
    #[serde(default)]
    pub path: Option<String>,
    /// The checksum to check against, as "algo:hex" (like "sha-256:9f0a").
    #[serde(default)]
    pub checksum: Option<String>,
    /// Whether the finished file matched `checksum`; `None`: not checked (yet).
    #[serde(default)]
    pub verified: Option<bool>,
    /// Where `checksum` came from: `None` when the user typed it.
    #[serde(default)]
    pub checksum_source: Option<ChecksumSource>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    pub status: ItemStatus,
    #[serde(default)]
    pub total: Option<u64>,
    /// Bytes safely on disk.
    #[serde(default)]
    pub done: u64,
    #[serde(default)]
    pub resumable: bool,
    pub added_unix: i64,
    #[serde(default)]
    pub last_try_unix: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
    /// Queue membership (an item is in at most one queue).
    #[serde(default)]
    pub queue: Option<QueueId>,
    #[serde(default)]
    pub referer: Option<String>,
    /// Speed limit in bytes/s.
    #[serde(default)]
    pub speed_limit: Option<u64>,
    /// What the computer does after this download completes.
    #[serde(default)]
    pub when_done: Option<WhenDone>,
}

/// A pending "when done" action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CountdownView {
    pub action: WhenDone,
    /// Why, for the user ("Queue Main finished").
    pub reason: String,
    pub deadline_unix: i64,
}

/// A segment of the progress map: `[start, end)`, received up to `cursor`, durable
/// up to `durable`. Joined up by the host (at most 64 per item in list updates).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub start: u64,
    pub end: u64,
    pub cursor: u64,
    pub durable: u64,
    /// Number of connections writing this span (0 = idle, 2 = endgame race).
    #[serde(default)]
    pub live: u8,
}

/// Live state of a running download (at most 5 times a second, only while
/// something changes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressView {
    pub id: ItemId,
    pub phase: Phase,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub total: Option<u64>,
    pub received: u64,
    pub durable: u64,
    /// Bytes per second.
    pub speed: f64,
    #[serde(default)]
    pub eta_secs: Option<u64>,
    #[serde(default)]
    pub resumable: bool,
    /// Live connections.
    #[serde(default)]
    pub live: u32,
    #[serde(default)]
    pub attempt: u32,
    #[serde(default)]
    pub spans: Vec<Span>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueueView {
    pub id: QueueId,
    pub name: String,
    pub kind: QueueKind,
    pub builtin: bool,
    pub max_parallel: u32,
    #[serde(default)]
    pub retry_cap: Option<u32>,
    #[serde(default)]
    pub schedule: Option<Schedule>,
    #[serde(default)]
    pub actions: Vec<CompletionAction>,
    pub running: bool,
    /// Items in queue order.
    #[serde(default)]
    pub items: Vec<ItemId>,
    /// When the queue starts next by itself (scheduled start or the next
    /// synchronization pass), unix seconds; `None` while it runs or unscheduled.
    #[serde(default)]
    pub next_start_unix: Option<i64>,
}

impl QueueView {
    /// The built-in queue that new downloads go to.
    pub fn is_main(&self) -> bool {
        self.builtin && self.name == rdm_model::MAIN_QUEUE
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryView {
    pub name: String,
    pub extensions: Vec<String>,
    #[serde(default)]
    pub folder: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostInfo {
    pub version: String,
    pub protocol: u32,
    pub default_dir: String,
}

/// The host's own state for the About page in Options (`system.diagnostics`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticsView {
    pub version: String,
    /// `linux`, `windows`, `macos` and so on.
    pub os: String,
    pub arch: String,
    /// Seconds since the host started.
    pub uptime_secs: u64,
    /// In RAM now (bytes), shared library pages included; `None` if the OS won't say.
    #[serde(default)]
    pub resident_bytes: Option<u64>,
    /// rdm's own memory (bytes): heap, buffers, driver allocations.
    #[serde(default)]
    pub private_bytes: Option<u64>,
    #[serde(default)]
    pub threads: Option<u32>,
    /// Download write buffers reserved now (bytes).
    #[serde(default)]
    pub buffer_bytes: u64,
    /// The cap on all write buffers together (bytes).
    #[serde(default)]
    pub buffer_budget_bytes: u64,
    /// Downloads running now.
    #[serde(default)]
    pub running: usize,
    /// Catalog, logs and other state.
    #[serde(default)]
    pub state_dir: Option<String>,
    /// Where the log goes, when it goes to a file.
    #[serde(default)]
    pub log_file: Option<String>,
}

/// Everything a client needs to draw the list; events after `seq` follow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub seq: u64,
    pub info: HostInfo,
    pub items: Vec<ItemView>,
    pub queues: Vec<QueueView>,
    pub categories: Vec<CategoryView>,
    pub progress: Vec<ProgressView>,
    /// A countdown in progress.
    #[serde(default)]
    pub countdown: Option<CountdownView>,
    /// False while rdm waits for the network (downloads paused by it).
    #[serde(default = "yes")]
    pub online: bool,
    /// The global speed limit in force now (bytes/s).
    #[serde(default)]
    pub global_limit: Option<u64>,
}

/// What the server says about a URL, plus where rdm would save it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeView {
    /// After redirects.
    pub final_url: String,
    pub file_name: String,
    #[serde(default)]
    pub size: Option<u64>,
    pub resumable: bool,
    #[serde(default)]
    pub content_type: Option<String>,
    /// Category from the site rules / extension, if any.
    #[serde(default)]
    pub category: Option<String>,
    /// Folder the download would go to (category folder or the default).
    pub dest_dir: String,
    /// A checksum the server offers ("algo:hex"), and from where ("server" or
    /// "checksum-file").
    #[serde(default)]
    pub checksum: Option<String>,
    #[serde(default)]
    pub checksum_source: Option<ChecksumSource>,
}

/// What to do when an added download matches an existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuplicateChoice {
    /// Add with a numbered file name.
    Rename,
    /// Replace the existing file.
    Overwrite,
    /// Don't add; select (and resume, if unfinished) the existing item.
    ShowExisting,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AddRequest {
    pub url: String,
    /// Default: the category folder, then the default download folder.
    #[serde(default)]
    pub dest_dir: Option<String>,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub referer: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    /// Put into this queue ("Download later"); `None` with `start` = download now.
    #[serde(default)]
    pub queue: Option<QueueId>,
    #[serde(default)]
    pub start: bool,
    /// Answer to a previous [`AddOutcome::Duplicate`].
    #[serde(default)]
    pub on_duplicate: Option<DuplicateChoice>,
    /// A checksum to check the finished file against (MD5, SHA-1, SHA-256 or
    /// SHA-512 in hex; surrounding text such as a file name is ignored).
    #[serde(default)]
    pub checksum: Option<String>,
    /// Browser cookies for the address (`name=value; ...`), sent with every request.
    #[serde(default)]
    pub cookies: Option<String>,
    /// The browser's User-Agent, for servers that answer browsers only.
    #[serde(default)]
    pub user_agent: Option<String>,
}

/// A browser rdm can work with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserView {
    /// `chrome`, `edge`, `brave`, `vivaldi`, `chromium`, `firefox`, `librewolf`.
    pub id: String,
    pub name: String,
    /// Firefox family (else Chromium family): the steps differ.
    #[serde(default)]
    pub firefox: bool,
    /// It seems to be used on this computer.
    #[serde(default)]
    pub installed: bool,
    /// rdm is registered with it (the extension may still need adding).
    #[serde(default)]
    pub registered: bool,
}

/// Result of [`BrowserReq::Setup`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSetup {
    pub browser: BrowserView,
    /// The extension's folder (load it as an unpacked extension).
    pub extension_dir: String,
    /// A signed Firefox package, when this build has one (open it in Firefox to
    /// install for good).
    #[serde(default)]
    pub xpi: Option<String>,
    /// The browser's extensions page (shown to copy when it couldn't be opened).
    pub page: String,
    /// rdm opened that page in the browser.
    #[serde(default)]
    pub page_opened: bool,
}

/// Links chosen together in the browser (a selection on a page).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkBatch {
    /// The page the links are on (sent as the referrer).
    #[serde(default)]
    pub page: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    pub links: Vec<BrowserLink>,
}

/// One link of a [`LinkBatch`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserLink {
    pub url: String,
    /// The link's text on the page.
    #[serde(default)]
    pub text: Option<String>,
    /// The browser's cookies for this address (`name=value; ...`).
    #[serde(default)]
    pub cookies: Option<String>,
}

/// A download offered by the browser extension.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capture {
    pub url: String,
    /// The page the download came from.
    #[serde(default)]
    pub referer: Option<String>,
    /// The browser's cookies for the address (`name=value; ...`).
    #[serde(default)]
    pub cookies: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    /// The name the browser chose.
    #[serde(default)]
    pub file_name: Option<String>,
    /// Bytes, when the browser knows.
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub mime: Option<String>,
    /// From "Download with rdm" in a link's menu: taken whatever the file type.
    #[serde(default)]
    pub forced: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddOutcome {
    Added(ItemId),
    /// Ask the user, then re-send with `on_duplicate`.
    Duplicate {
        /// An item with the same URL.
        #[serde(default)]
        existing: Option<ItemId>,
        /// A file already at the target path.
        #[serde(default)]
        path_exists: Option<String>,
    },
    /// `ShowExisting` was chosen: the existing item.
    Existing(ItemId),
}

/// Editable item fields (`None` = unchanged).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ItemPatch {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub referer: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    /// `Some("")` removes it. A finished download is checked at once.
    #[serde(default)]
    pub checksum: Option<String>,
}

/// Queue settings (`None` = unchanged).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QueuePatch {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub max_parallel: Option<u32>,
    /// `Some(None)` clears the cap.
    #[serde(default)]
    pub retry_cap: Option<Option<u32>>,
    /// `Some(None)` clears the schedule.
    #[serde(default)]
    pub schedule: Option<Option<Schedule>>,
    #[serde(default)]
    pub actions: Option<Vec<CompletionAction>>,
}

/// A request to the host, grouped by the service that answers it.
///
/// On the wire it is JSON-RPC `method` + `params`, and the method's first word
/// names the group (`items.add`, `queues.start`). The inner enums carry the
/// method names; [`Request`] only adds the grouping.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Request {
    App(AppReq),
    Items(ItemReq),
    Queues(QueueReq),
    Browser(BrowserReq),
    Settings(SettingsReq),
}

impl<'de> Deserialize<'de> for Request {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        #[derive(Deserialize)]
        struct Raw {
            method: String,
            #[serde(default)]
            params: Option<serde_json::Value>,
        }
        fn inner<T: serde::de::DeserializeOwned, E: Error>(raw: Raw) -> Result<T, E> {
            let mut v = serde_json::Map::new();
            v.insert("method".into(), raw.method.into());
            if let Some(p) = raw.params {
                v.insert("params".into(), p);
            }
            serde_json::from_value(serde_json::Value::Object(v)).map_err(E::custom)
        }
        let raw = Raw::deserialize(d)?;
        match raw.method.split('.').next().unwrap_or_default() {
            "app" => inner(raw).map(Request::App),
            "items" => inner(raw).map(Request::Items),
            "queues" => inner(raw).map(Request::Queues),
            "browser" => inner(raw).map(Request::Browser),
            "settings" => inner(raw).map(Request::Settings),
            _ => Err(D::Error::custom(format!("unknown method {}", raw.method))),
        }
    }
}

macro_rules! into_request {
    ($($t:ident => $v:ident),*) => {$(
        impl From<$t> for Request {
            fn from(r: $t) -> Self {
                Request::$v(r)
            }
        }
    )*};
}
into_request!(AppReq => App, ItemReq => Items, QueueReq => Queues, BrowserReq => Browser, SettingsReq => Settings);

/// The app as a whole: the first hello, the full list, "when done" actions
/// and the countdown before them, the window, quitting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params")]
pub enum AppReq {
    #[serde(rename = "app.hello")]
    Hello { protocol: u32 },
    /// Everything a client shows: downloads, queues, categories, live progress.
    #[serde(rename = "app.snapshot")]
    Snapshot,
    /// The host's version, memory and folders (the About page in Options).
    #[serde(rename = "app.diagnostics")]
    Diagnostics,
    /// After download `id` completes, do `action` (`None` clears it). One-shot: it
    /// is cleared when it runs. Only one download or queue holds such an action:
    /// setting it here clears it everywhere else (queues' too).
    #[serde(rename = "app.set_when_done")]
    SetWhenDone {
        id: ItemId,
        action: Option<WhenDone>,
    },
    /// When every download in `ids` has finished, do `action` once. `ids[0]` is
    /// the "first file". Saved, so it survives a restart; removing a download
    /// takes it out of the batch.
    #[serde(rename = "app.set_group_action")]
    SetGroupAction {
        ids: Vec<ItemId>,
        action: GroupAction,
    },
    #[serde(rename = "app.cancel_countdown")]
    CancelCountdown,
    /// Run the counting-down action now.
    #[serde(rename = "app.run_countdown_now")]
    RunCountdownNow,
    /// Show the main window (tray, a second launch); `add_url` opens Add URL with
    /// that text (empty: blank), `batch` the batch window.
    #[serde(rename = "app.show_ui")]
    ShowUi {
        #[serde(default)]
        add_url: Option<String>,
        #[serde(default)]
        batch: bool,
        /// Ask "Quit rdm?" (the tray's Quit while downloads run).
        #[serde(default)]
        quit: bool,
    },
    #[serde(rename = "app.quit")]
    Quit,
}

/// Downloads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params")]
pub enum ItemReq {
    /// Ask the server about a URL without adding it (the File Info dialog).
    #[serde(rename = "items.probe")]
    Probe {
        url: String,
        #[serde(default)]
        referer: Option<String>,
        /// The browser's cookies for the address (`name=value; ...`), when the
        /// download came from the browser.
        #[serde(default)]
        cookies: Option<String>,
        #[serde(default)]
        user_agent: Option<String>,
    },
    #[serde(rename = "items.add")]
    Add(AddRequest),
    #[serde(rename = "items.start")]
    Start { ids: Vec<ItemId> },
    #[serde(rename = "items.pause")]
    Pause { ids: Vec<ItemId> },
    #[serde(rename = "items.pause_all")]
    PauseAll,
    #[serde(rename = "items.remove")]
    Remove {
        ids: Vec<ItemId>,
        /// Also move finished files to the trash.
        #[serde(default)]
        delete_files: bool,
    },
    #[serde(rename = "items.remove_completed")]
    RemoveCompleted,
    #[serde(rename = "items.update")]
    Update { id: ItemId, patch: ItemPatch },
    /// Set (`Some`) or clear a download's speed limit in bytes/s; applies at once
    /// if it is running and is kept for later runs.
    #[serde(rename = "items.set_speed_limit")]
    SetSpeedLimit { id: ItemId, limit: Option<u64> },
    /// Send detailed progress (connections, disk map) for this download.
    #[serde(rename = "items.watch_detail")]
    WatchDetail { id: Option<ItemId> },
}

/// Queues and categories.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params")]
pub enum QueueReq {
    #[serde(rename = "queues.create")]
    Create { name: String, kind: QueueKind },
    #[serde(rename = "queues.update")]
    Update { id: QueueId, patch: QueuePatch },
    #[serde(rename = "queues.delete")]
    Delete { id: QueueId },
    #[serde(rename = "queues.start")]
    Start { id: QueueId },
    #[serde(rename = "queues.stop")]
    Stop { id: QueueId },
    #[serde(rename = "queues.set_order")]
    SetOrder { id: QueueId, ids: Vec<ItemId> },
    /// Move items into a queue (`None` = out of any queue).
    #[serde(rename = "queues.move_items")]
    MoveItems {
        ids: Vec<ItemId>,
        to: Option<QueueId>,
    },
    #[serde(rename = "queues.set_category")]
    SetCategory(CategoryView),
}

/// The browser add-on and browser setup.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params")]
pub enum BrowserReq {
    /// The browser extension offers a download the browser started, or one
    /// picked from a link's menu. The host decides whether to take it (Options >
    /// Browsers); when it does, the browser cancels its own download.
    #[serde(rename = "browser.capture")]
    Capture(Capture),
    /// The window takes the downloads rdm accepted from the browser (after
    /// [`Event::Captured`], and when it opens).
    #[serde(rename = "browser.take")]
    Take,
    /// Several links chosen in the browser at once ("Download selected links with
    /// rdm"): the window shows them as one list to pick from.
    #[serde(rename = "browser.capture_links")]
    CaptureLinks(LinkBatch),
    /// The window takes the link lists waiting for it (after [`Event::Captured`]).
    #[serde(rename = "browser.take_links")]
    TakeLinks,
    /// Browsers rdm can work with, and whether each is set up.
    #[serde(rename = "browser.list")]
    List,
    /// Set up one browser (Options > Browsers): register `rdm-nmh` with it, put the
    /// extension in rdm's folder and open the browser's extensions page.
    #[serde(rename = "browser.setup")]
    Setup { id: String },
}

/// Settings, and the system settings Options shows next to them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params")]
pub enum SettingsReq {
    #[serde(rename = "settings.get")]
    Get { key: String },
    #[serde(rename = "settings.set")]
    Set {
        key: String,
        value: serde_json::Value,
    },
    /// Whether rdm starts when the user signs in.
    #[serde(rename = "settings.autostart")]
    Autostart,
    /// Turn starting at sign-in (minimized, in the tray) on or off.
    #[serde(rename = "settings.set_autostart")]
    SetAutostart { on: bool },
    /// Free bytes where `dir` is (a missing folder: its nearest parent).
    #[serde(rename = "settings.free_space")]
    FreeSpace { dir: String },
}

/// A successful answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Ok,
    Hello(HostInfo),
    Snapshot(Box<Snapshot>),
    Added(AddOutcome),
    Probed(ProbeView),
    QueueCreated(QueueId),
    /// Answer to [`SettingsReq::Get`]: the stored value, or null.
    Setting(serde_json::Value),
    /// Answer to [`SettingsReq::Autostart`].
    Autostart {
        supported: bool,
        on: bool,
    },
    /// Answer to [`SettingsReq::FreeSpace`]: `None` when unknown.
    FreeSpace(Option<u64>),
    /// Answer to [`BrowserReq::Capture`]: true when rdm takes the download (the
    /// browser then cancels its own).
    Captured(bool),
    /// Answer to [`BrowserReq::Take`], oldest first.
    Captures(Vec<Capture>),
    /// Answer to [`BrowserReq::TakeLinks`], oldest first.
    LinkBatches(Vec<LinkBatch>),
    Browsers(Vec<BrowserView>),
    BrowserSetup(BrowserSetup),
    Diagnostics(DiagnosticsView),
}

/// A failed request. `message` is user-facing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidRequest,
    NotFound,
    Conflict,
    Internal,
    Unsupported,
    /// The server couldn't be reached or answered with an error.
    Network,
}

impl ApiError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeLevel {
    Info,
    Warning,
    Error,
}

/// Something changed in the host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Event {
    ItemAdded(ItemView),
    ItemChanged(ItemView),
    ItemRemoved(ItemId),
    Progress(Vec<ProgressView>),
    /// The item stopped running: drop its live progress.
    Idle(ItemId),
    /// Full detail (all spans, connections) for the watched item.
    Detail(DetailView),
    QueueChanged(QueueView),
    QueueRemoved(QueueId),
    CategoriesChanged(Vec<CategoryView>),
    SettingChanged {
        key: String,
        value: serde_json::Value,
    },
    /// A "when done" action will run at its deadline unless cancelled.
    Countdown(CountdownView),
    /// The countdown ended without running (cancelled) or its action has started.
    CountdownCancelled,
    /// The network went away (downloads paused) or came back (resumed).
    Network {
        online: bool,
    },
    /// The global speed limit in force changed (bytes/s; `None`: no limit).
    GlobalLimit(Option<u64>),
    /// A client asked for the main window ([`AppReq::ShowUi`]).
    ShowUi {
        #[serde(default)]
        add_url: Option<String>,
        #[serde(default)]
        batch: bool,
        /// Ask "Quit rdm?" (the tray's Quit while downloads run).
        #[serde(default)]
        quit: bool,
    },
    /// rdm took a download from the browser: the window fetches it with
    /// [`BrowserReq::Take`], checks it and shows File Info.
    Captured,
    /// A download finished; the GUI decides whether to show the completion dialog.
    Finished {
        id: ItemId,
        /// Started by a queue or the scheduler: show no dialogs.
        #[serde(default)]
        by_queue: bool,
    },
    Notice {
        level: NoticeLevel,
        text: String,
        #[serde(default)]
        item: Option<ItemId>,
    },
    /// The subscriber fell behind; re-read the snapshot.
    Resync,
    /// The host is shutting down.
    Quitting,
}

/// Details for the download window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DetailView {
    pub progress: ProgressView,
    pub connections: Vec<ConnectionView>,
    /// Average speed since this run started.
    #[serde(default)]
    pub avg_speed: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectionView {
    pub id: u32,
    pub peer: String,
    pub bytes: u64,
    pub speed: f64,
}

/// An event with its sequence number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventMsg {
    pub seq: u64,
    pub event: Event,
}

/// Everything a client receives, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Reply {
        tag: u64,
        result: Result<Reply, ApiError>,
    },
    Event(Box<EventMsg>),
}

/// A connection to the host as seen by a UI: fire a request, get the reply later
/// (with the same `tag`) through [`Client::try_recv`], interleaved with events.
/// Implementations call the waker whenever something becomes available, so an
/// immediate-mode UI can sleep until then.
pub trait Client: Send + Sync {
    fn send(&self, tag: u64, req: Request);
    fn try_recv(&self) -> Option<Incoming>;
    fn set_waker(&self, waker: Box<dyn Fn() + Send + Sync>);
}

/// What to do once every download of a group (a batch) has finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupAction {
    /// Open the folder of the first file.
    OpenFolder,
    /// Open the first file with its default program (for a split archive, the
    /// archive program, which joins the parts).
    OpenFirst,
    /// Run a program (no shell); `[File]` in `args` becomes the first file, and
    /// with no args the file is the only argument.
    RunProgram { program: String, args: Vec<String> },
}

/// Split a command line into arguments: spaces separate them, double quotes
/// keep spaces inside one.
pub fn split_args(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut any) = (false, false);
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(cur);
    }
    out
}

/// Settings key: look for a checksum file next to each download (bool, default
/// off; `Policy::checksum_files`).
pub const CHECKSUM_FILES_KEY: &str = "downloads.checksum_files";

/// Settings key: watch the clipboard for download links (bool, default on).
pub const CLIPBOARD_WATCH_KEY: &str = "clipboard.watch";

/// Settings key: take over downloads the browser starts (bool, default on).
pub const BROWSER_CAPTURE_KEY: &str = "browser.capture";
/// Settings key: file types taken from the browser (extensions separated by
/// spaces; default [`BROWSER_TYPES_DEFAULT`]).
pub const BROWSER_TYPES_KEY: &str = "browser.types";
/// Settings key: sites whose downloads stay in the browser (host names separated by
/// spaces, `*` matches any part).
pub const BROWSER_SKIP_SITES_KEY: &str = "browser.skip_sites";
/// Default file types taken from the browser: archives, disk images, programs,
/// audio, video and documents people usually want managed.
pub const BROWSER_TYPES_DEFAULT: &str = "zip rar 7z gz bz2 xz zst tar tgz iso img bin \
    exe msi deb rpm appimage dmg pkg apk flatpak \
    mp3 flac wav ogg m4a aac opus wma \
    mp4 mkv avi mov webm m4v wmv flv mpg mpeg ts 3gp \
    pdf epub";

/// Settings key of the global speed limit; the value is a [`GlobalLimit`].
pub const GLOBAL_LIMIT_KEY: &str = "speed.global";

/// The global speed limit: one total for all downloads, optionally only during
/// some hours (for example limited by day, full speed at night).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalLimit {
    pub on: bool,
    /// Bytes per second.
    pub rate: u64,
    /// Only from `.0` to `.1` (local time, minutes after midnight). When `.1` is
    /// earlier than `.0` the span crosses midnight. `None`: all day.
    #[serde(default)]
    pub between: Option<(u16, u16)>,
}

impl GlobalLimit {
    /// The limit in force at `minute` after midnight (local time).
    pub fn rate_at(&self, minute: u16) -> Option<u64> {
        if !self.on || self.rate == 0 {
            return None;
        }
        let inside = match self.between {
            None => true,
            Some((a, b)) if a == b => true,
            Some((a, b)) if a < b => (a..b).contains(&minute),
            Some((a, b)) => minute >= a || minute < b,
        };
        inside.then_some(self.rate)
    }
}

fn yes() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_lines_split_on_spaces_outside_quotes() {
        assert_eq!(
            split_args(r#"x [File] -o"C:\My Files" "#),
            ["x", "[File]", r"-oC:\My Files"]
        );
        assert_eq!(split_args(r#"a "" b"#), ["a", "", "b"]);
        assert_eq!(split_args("   "), [] as [std::string::String; 0]);
    }

    #[test]
    fn global_limit_hours_wrap_past_midnight() {
        let day = GlobalLimit {
            on: true,
            rate: 1000,
            between: Some((8 * 60, 23 * 60)),
        };
        assert_eq!(day.rate_at(12 * 60), Some(1000));
        assert_eq!(day.rate_at(23 * 60), None);
        assert_eq!(day.rate_at(3 * 60), None);
        let night = GlobalLimit {
            between: Some((23 * 60, 7 * 60)),
            ..day.clone()
        };
        assert_eq!(night.rate_at(60), Some(1000));
        assert_eq!(night.rate_at(12 * 60), None);
        let off = GlobalLimit { on: false, ..day };
        assert_eq!(off.rate_at(12 * 60), None);
    }

    #[test]
    fn request_is_jsonrpc_method_params() {
        let v = serde_json::to_value(Request::from(ItemReq::Start {
            ids: vec![ItemId(3)],
        }))
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({"method": "items.start", "params": {"ids": [3]}})
        );
        let back: Request = serde_json::from_value(v).unwrap();
        assert_eq!(
            back,
            ItemReq::Start {
                ids: vec![ItemId(3)]
            }
            .into()
        );
        let v = serde_json::to_value(Request::from(AppReq::Snapshot)).unwrap();
        assert_eq!(v, serde_json::json!({"method": "app.snapshot"}));
        let back: Request = serde_json::from_value(v).unwrap();
        assert_eq!(back, AppReq::Snapshot.into());
        // A null params, as a JSON-RPC peer may send for a method without any.
        let back: Request =
            serde_json::from_value(serde_json::json!({"method": "app.snapshot", "params": null}))
                .unwrap();
        assert_eq!(back, AppReq::Snapshot.into());
    }

    #[test]
    fn unknown_methods_and_bad_params_are_refused() {
        for v in [
            serde_json::json!({"method": "nothing.here"}),
            serde_json::json!({"method": "items.nothing"}),
            serde_json::json!({"method": "items.start", "params": {"ids": "x"}}),
        ] {
            assert!(serde_json::from_value::<Request>(v).is_err());
        }
    }

    #[test]
    fn additive_fields_default() {
        let v = serde_json::json!({
            "id": 1, "url": "http://x/a", "name": "a", "dest_dir": "/d",
            "status": "paused", "added_unix": 5
        });
        let it: ItemView = serde_json::from_value(v).unwrap();
        assert_eq!(it.status, ItemStatus::Paused);
        assert_eq!(it.total, None);
        assert_eq!(it.queue, None);
    }

    #[test]
    fn event_roundtrip() {
        let e = EventMsg {
            seq: 9,
            event: Event::Finished {
                id: ItemId(2),
                by_queue: true,
            },
        };
        let s = serde_json::to_string(&e).unwrap();
        assert_eq!(serde_json::from_str::<EventMsg>(&s).unwrap(), e);
    }
}
