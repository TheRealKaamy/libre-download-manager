//! Typed host API: the requests, replies, events and views shared by the host
//! and its clients.
//!
//! The same values travel in-process (GUI and host, no serialization) and over
//! the socket (JSON-RPC 2.0: `Request` serializes to `{"method": ..., "params": ...}`).
//! `docs/PROTOCOL.md` describes the wire form. Version 3 is frozen: new fields
//! must be `#[serde(default)]` so older peers keep working, and anything that
//! isn't an addition bumps [`crate::PROTOCOL_VERSION`]. The tests pin every
//! method, event and answer name.

use serde::{Deserialize, Serialize};

pub use ldm_model::schedule::Schedule;
pub use ldm_model::settings::{
    BROWSER_TYPES_DEFAULT, Columns, GlobalLimit, Quota, Settings, SettingsPatch,
};
pub use ldm_model::{
    ChecksumSource, CompletionAction, ItemId, ItemStatus, QueueId, QueueKind, WhenDone,
};

/// What a running download is doing right now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Started but waiting for a free slot (global cap).
    #[default]
    Waiting,
    /// Asking the server about the file.
    Probing,
    /// Receiving data.
    Downloading,
    /// Checking the file and moving it into place.
    Finalizing,
    /// Waiting before the next try, after an error.
    Retrying,
    /// The disk is full: it goes on by itself once there is room.
    WaitingForSpace,
    /// Done.
    Completed,
    /// Stopped; it can resume.
    Paused,
}

/// One download in the list. Live numbers come separately ([`ProgressView`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemView {
    /// The download's id.
    pub id: ItemId,
    /// Where it downloads from.
    pub url: String,
    /// Display name: chosen name, server name, or the last URL path segment.
    pub name: String,
    /// The folder it saves into.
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
    /// The category name.
    #[serde(default)]
    pub category: Option<String>,
    /// The user's note.
    #[serde(default)]
    pub description: Option<String>,
    /// Where it stands.
    pub status: ItemStatus,
    /// The size in bytes, once known.
    #[serde(default)]
    pub total: Option<u64>,
    /// Bytes safely on disk.
    #[serde(default)]
    pub done: u64,
    /// The server allows resuming.
    #[serde(default)]
    pub resumable: bool,
    /// When it was added, unix seconds.
    pub added_unix: i64,
    /// When it last ran, unix seconds.
    #[serde(default)]
    pub last_try_unix: Option<i64>,
    /// Why the last run failed, for the user.
    #[serde(default)]
    pub last_error: Option<String>,
    /// Queue membership (an item is in at most one queue).
    #[serde(default)]
    pub queue: Option<QueueId>,
    /// The page it came from, sent as the referrer.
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
    /// The action.
    pub action: WhenDone,
    /// Why, for the user ("Queue Main finished").
    pub reason: String,
    /// When it runs, unix seconds.
    pub deadline_unix: i64,
}

/// A segment of the progress map: `[start, end)`, received up to `cursor`, durable
/// up to `durable`. Joined up by the host (at most 64 per item in list updates).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    /// First byte.
    pub start: u64,
    /// One past the last byte.
    pub end: u64,
    /// Received up to here.
    pub cursor: u64,
    /// Safely on disk up to here.
    pub durable: u64,
    /// Number of connections writing this span (0 = idle, 2 = endgame race).
    #[serde(default)]
    pub live: u8,
}

/// Live state of a running download (at most 5 times a second, only while
/// something changes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressView {
    /// The download's id.
    pub id: ItemId,
    /// What it is doing.
    pub phase: Phase,
    /// The file name, once known.
    #[serde(default)]
    pub name: Option<String>,
    /// The size in bytes, once known.
    #[serde(default)]
    pub total: Option<u64>,
    /// Bytes received.
    pub received: u64,
    /// Bytes safely on disk.
    pub durable: u64,
    /// Bytes per second.
    pub speed: f64,
    /// Seconds left at the current speed.
    #[serde(default)]
    pub eta_secs: Option<u64>,
    /// The server allows resuming.
    #[serde(default)]
    pub resumable: bool,
    /// Live connections.
    #[serde(default)]
    pub live: u32,
    /// The try this run is on (counts the tries that saved nothing new).
    #[serde(default)]
    pub attempt: u32,
    /// The progress map (see [`Span`]).
    #[serde(default)]
    pub spans: Vec<Span>,
}

/// A queue and its downloads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueueView {
    /// The queue's id.
    pub id: QueueId,
    /// Its stored name (the built-in ones: `main` and `sync`).
    pub name: String,
    /// Download queue or synchronization queue.
    pub kind: QueueKind,
    /// Made by LDM: it can't be deleted.
    pub builtin: bool,
    /// How many of its downloads run at once.
    pub max_parallel: u32,
    /// How many times one download is tried before the queue moves on.
    #[serde(default)]
    pub retry_cap: Option<u32>,
    /// When it starts and stops by itself.
    #[serde(default)]
    pub schedule: Option<Schedule>,
    /// What to do when it finishes.
    #[serde(default)]
    pub actions: Vec<CompletionAction>,
    /// It is running now.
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
        self.builtin && self.name == ldm_model::MAIN_QUEUE
    }
}

/// A download category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryView {
    /// The name shown in the sidebar.
    pub name: String,
    /// File extensions in lower case, without the dot.
    pub extensions: Vec<String>,
    /// Where such files go; `None`: the default folder.
    #[serde(default)]
    pub folder: Option<String>,
}

/// The answer to `app.hello`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostInfo {
    /// The host's version.
    pub version: String,
    /// The protocol version it speaks.
    pub protocol: u32,
    /// The default download folder.
    pub default_dir: String,
    /// It looks for newer versions (`app.check_updates` works). False in
    /// builds a package manager updates.
    #[serde(default)]
    pub updates: bool,
}

/// The host's own state for the About page in Options (`system.diagnostics`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticsView {
    /// The host's version.
    pub version: String,
    /// `linux`, `windows`, `macos` and so on.
    pub os: String,
    /// `x86_64`, `aarch64` and so on.
    pub arch: String,
    /// Seconds since the host started.
    pub uptime_secs: u64,
    /// In RAM now (bytes), shared library pages included; `None` if the OS won't say.
    #[serde(default)]
    pub resident_bytes: Option<u64>,
    /// LDM's own memory (bytes): heap, buffers, driver allocations.
    #[serde(default)]
    pub private_bytes: Option<u64>,
    /// Threads in the host process.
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
    /// The sequence number of the last event before this snapshot.
    pub seq: u64,
    /// The host's version and folders.
    pub info: HostInfo,
    /// Every download.
    pub items: Vec<ItemView>,
    /// Every queue.
    pub queues: Vec<QueueView>,
    /// Every category.
    pub categories: Vec<CategoryView>,
    /// Live progress of the running downloads.
    pub progress: Vec<ProgressView>,
    /// A countdown in progress.
    #[serde(default)]
    pub countdown: Option<CountdownView>,
    /// False while LDM waits for the network (downloads paused by it).
    #[serde(default = "yes")]
    pub online: bool,
    /// The global speed limit in force now (bytes/s).
    #[serde(default)]
    pub global_limit: Option<u64>,
    /// A newer version of LDM, when one was found and not skipped.
    #[serde(default)]
    pub update: Option<UpdateView>,
}

/// A newer version of LDM.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateView {
    /// Its version, like `0.15.0`.
    pub version: String,
    /// A few lines on what changed, for the user.
    #[serde(default)]
    pub summary: Vec<String>,
    /// The page with the full release notes and the downloads.
    pub notes: String,
    /// This copy of LDM can install it by itself ([`AppReq::InstallUpdate`]);
    /// otherwise the user downloads it from `notes`.
    #[serde(default)]
    pub can_install: bool,
    /// Bytes to download, when this copy can install it by itself.
    #[serde(default)]
    pub size: Option<u64>,
    /// How far installing it is.
    #[serde(default)]
    pub step: UpdateStep,
    /// Bytes downloaded so far.
    #[serde(default)]
    pub received: u64,
    /// Why the last try failed, for the user.
    #[serde(default)]
    pub error: Option<String>,
}

/// How far installing an update is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStep {
    /// Nobody asked to install it yet.
    #[default]
    Offered,
    /// Its package is downloading.
    Downloading,
    /// The package is ready. It is installed once no download runs.
    Waiting,
    /// The installer works. LDM closes and opens again as the new version.
    Installing,
    /// The last try failed ([`UpdateView::error`] says why).
    Failed,
}

/// Some downloads, read together with their live progress (the answer to
/// [`ItemReq::Get`]). Events after `seq` follow, as for a [`Snapshot`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ItemsView {
    /// The sequence number of the last event before this answer.
    pub seq: u64,
    /// The downloads asked for that are in the list, in the order asked.
    pub items: Vec<ItemView>,
    /// Live progress of those that run. One that doesn't appear here has no
    /// run: its status in `items` is final.
    pub progress: Vec<ProgressView>,
}

/// Every queue (the answer to [`QueueReq::List`]). Events after `seq` follow.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QueuesView {
    /// The sequence number of the last event before this answer.
    pub seq: u64,
    /// Every queue, the built-in ones first.
    pub queues: Vec<QueueView>,
}

/// What the server says about a URL, plus where LDM would save it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeView {
    /// After redirects.
    pub final_url: String,
    /// The name LDM would save it as.
    pub file_name: String,
    /// The size in bytes, when the server says.
    #[serde(default)]
    pub size: Option<u64>,
    /// The server allows resuming.
    pub resumable: bool,
    /// The MIME type the server sent.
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
    /// Where `checksum` came from.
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

/// A download to add.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AddRequest {
    /// Where to download from.
    pub url: String,
    /// Default: the category folder, then the default download folder.
    #[serde(default)]
    pub dest_dir: Option<String>,
    /// The name to save as; default: the server's name.
    #[serde(default)]
    pub file_name: Option<String>,
    /// The user's note.
    #[serde(default)]
    pub description: Option<String>,
    /// The page it came from, sent as the referrer.
    #[serde(default)]
    pub referer: Option<String>,
    /// The category; default: from the site rules and the extension.
    #[serde(default)]
    pub category: Option<String>,
    /// Put into this queue ("Download later"); `None` with `start` = download now.
    #[serde(default)]
    pub queue: Option<QueueId>,
    /// Start at once.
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
    /// More request headers (`ldm-cli -H`), sent with every request. Lines
    /// with a line break in them are dropped.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
}

/// A browser LDM can work with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserView {
    /// `chrome`, `edge`, `brave`, `vivaldi`, `chromium`, `firefox`, `librewolf`.
    pub id: String,
    /// The browser's name for the user.
    pub name: String,
    /// Firefox family (else Chromium family): the steps differ.
    #[serde(default)]
    pub firefox: bool,
    /// It seems to be used on this computer.
    #[serde(default)]
    pub installed: bool,
    /// LDM is registered with it (the extension may still need adding).
    #[serde(default)]
    pub registered: bool,
}

/// Result of [`BrowserReq::Setup`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSetup {
    /// The browser, after the setup.
    pub browser: BrowserView,
    /// The extension's folder (load it as an unpacked extension).
    pub extension_dir: String,
    /// A signed Firefox package, when this build has one (open it in Firefox to
    /// install for good).
    #[serde(default)]
    pub xpi: Option<String>,
    /// The browser's extensions page (shown to copy when it couldn't be opened).
    pub page: String,
    /// LDM opened that page in the browser.
    #[serde(default)]
    pub page_opened: bool,
}

/// Links chosen together in the browser (a selection on a page).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkBatch {
    /// The page the links are on (sent as the referrer).
    #[serde(default)]
    pub page: Option<String>,
    /// The browser's User-Agent.
    #[serde(default)]
    pub user_agent: Option<String>,
    /// The links, in page order.
    pub links: Vec<BrowserLink>,
}

/// One link of a [`LinkBatch`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserLink {
    /// The link's address.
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
    /// The download's address.
    pub url: String,
    /// The page the download came from.
    #[serde(default)]
    pub referer: Option<String>,
    /// The browser's cookies for the address (`name=value; ...`).
    #[serde(default)]
    pub cookies: Option<String>,
    /// The browser's User-Agent.
    #[serde(default)]
    pub user_agent: Option<String>,
    /// The name the browser chose.
    #[serde(default)]
    pub file_name: Option<String>,
    /// Bytes, when the browser knows.
    #[serde(default)]
    pub size: Option<u64>,
    /// The MIME type, when the browser knows.
    #[serde(default)]
    pub mime: Option<String>,
    /// From "Download with LDM" in a link's menu: taken whatever the file type.
    #[serde(default)]
    pub forced: bool,
}

/// The answer to `items.add`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddOutcome {
    /// Added with this id.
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
    /// The new address (a fresh link for the same file).
    #[serde(default)]
    pub url: Option<String>,
    /// The new note.
    #[serde(default)]
    pub description: Option<String>,
    /// The new referrer.
    #[serde(default)]
    pub referer: Option<String>,
    /// The new category.
    #[serde(default)]
    pub category: Option<String>,
    /// `Some("")` removes it. A finished download is checked at once.
    #[serde(default)]
    pub checksum: Option<String>,
}

/// Queue settings (`None` = unchanged).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QueuePatch {
    /// The new name.
    #[serde(default)]
    pub name: Option<String>,
    /// How many downloads run at once.
    #[serde(default)]
    pub max_parallel: Option<u32>,
    /// `Some(None)` clears the cap.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "ldm_model::patch::present"
    )]
    pub retry_cap: Option<Option<u32>>,
    /// `Some(None)` clears the schedule.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "ldm_model::patch::present"
    )]
    pub schedule: Option<Option<Schedule>>,
    /// What to do when the queue finishes.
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
    /// `app.*`
    App(AppReq),
    /// `items.*`
    Items(ItemReq),
    /// `queues.*`
    Queues(QueueReq),
    /// `browser.*`
    Browser(BrowserReq),
    /// `settings.*`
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
    /// The first request of a connection: compare protocol versions.
    #[serde(rename = "app.hello")]
    Hello {
        /// The client's [`crate::PROTOCOL_VERSION`].
        protocol: u32,
    },
    /// Everything a client shows: downloads, queues, categories, live progress.
    #[serde(rename = "app.snapshot")]
    Snapshot,
    /// Over the socket: send every event from now on to this connection, as
    /// `app.event` notifications (no `id`) carrying an [`EventMsg`]. Ask for
    /// the snapshot after this and drop events with a `seq` not above its own.
    /// In-process clients get events anyway, so for them it does nothing.
    #[serde(rename = "app.subscribe")]
    Subscribe,
    /// The host's version, memory and folders (the About page in Options).
    #[serde(rename = "app.diagnostics")]
    Diagnostics,
    /// After download `id` completes, do `action` (`None` clears it). One-shot: it
    /// is cleared when it runs. Only one download or queue holds such an action:
    /// setting it here clears it everywhere else (queues' too).
    #[serde(rename = "app.set_when_done")]
    SetWhenDone {
        /// The download.
        id: ItemId,
        /// The action; `None` clears it.
        action: Option<WhenDone>,
    },
    /// When every download in `ids` has finished, do `action` once. `ids[0]` is
    /// the "first file". Saved, so it survives a restart; removing a download
    /// takes it out of the batch.
    #[serde(rename = "app.set_group_action")]
    SetGroupAction {
        /// The downloads; the first one is the "first file".
        ids: Vec<ItemId>,
        /// What to do.
        action: GroupAction,
    },
    /// Stop the countdown; the action doesn't run.
    #[serde(rename = "app.cancel_countdown")]
    CancelCountdown,
    /// Run the counting-down action now.
    #[serde(rename = "app.run_countdown_now")]
    RunCountdownNow,
    /// Show the main window (tray, a second launch); `add_url` opens Add URL with
    /// that text (empty: blank), `batch` the batch window.
    #[serde(rename = "app.show_ui")]
    ShowUi {
        /// Open Add URL with this text (empty: blank).
        #[serde(default)]
        add_url: Option<String>,
        /// Open the batch window.
        #[serde(default)]
        batch: bool,
        /// Ask "Quit LDM?" (the tray's Quit while downloads run).
        #[serde(default)]
        quit: bool,
    },
    /// The user opened LDM, or came back to it from another program. The host
    /// looks for download links they copied ([`Event::LinksCopied`]).
    #[serde(rename = "app.focused")]
    Focused,
    /// Pause every download and quit the host.
    #[serde(rename = "app.quit")]
    Quit,
    /// Look for a newer version now, also when checking is turned off or
    /// the version was skipped. The answer is `update`: the newer version,
    /// or `null` when this one is the newest.
    #[serde(rename = "app.check_updates")]
    CheckUpdates,
    /// Don't offer this version again (a newer one is offered).
    #[serde(rename = "app.skip_update")]
    SkipUpdate {
        /// The version to skip.
        version: String,
    },
    /// Download the newest version and install it. LDM then closes and opens
    /// again; what was downloading continues. Answered at once;
    /// [`Event::UpdateChanged`] tells how it goes. Asked again while it is on
    /// its way, this only changes `when_idle`.
    #[serde(rename = "app.install_update")]
    InstallUpdate {
        /// Install it only once no download runs.
        #[serde(default)]
        when_idle: bool,
    },
    /// Stop an update that isn't being installed yet.
    #[serde(rename = "app.cancel_update")]
    CancelUpdate,
}

/// Downloads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params")]
pub enum ItemReq {
    /// Ask the server about a URL without adding it (the File Info dialog).
    #[serde(rename = "items.probe")]
    Probe {
        /// The address.
        url: String,
        /// The page it came from, sent as the referrer.
        #[serde(default)]
        referer: Option<String>,
        /// The browser's cookies for the address (`name=value; ...`), when the
        /// download came from the browser.
        #[serde(default)]
        cookies: Option<String>,
        /// The browser's User-Agent.
        #[serde(default)]
        user_agent: Option<String>,
    },
    /// Add a download.
    #[serde(rename = "items.add")]
    Add(AddRequest),
    /// Start or resume downloads.
    #[serde(rename = "items.start")]
    Start {
        /// The downloads.
        ids: Vec<ItemId>,
    },
    /// Pause downloads.
    #[serde(rename = "items.pause")]
    Pause {
        /// The downloads.
        ids: Vec<ItemId>,
    },
    /// Pause every running download.
    #[serde(rename = "items.pause_all")]
    PauseAll,
    /// Remove downloads from the list.
    #[serde(rename = "items.remove")]
    Remove {
        /// The downloads.
        ids: Vec<ItemId>,
        /// Also move finished files to the trash.
        #[serde(default)]
        delete_files: bool,
    },
    /// Remove every completed download from the list (files stay).
    #[serde(rename = "items.remove_completed")]
    RemoveCompleted,
    /// Change a download's address, note, referrer, category or checksum.
    #[serde(rename = "items.update")]
    Update {
        /// The download.
        id: ItemId,
        /// The changes.
        patch: ItemPatch,
    },
    /// Set (`Some`) or clear a download's speed limit in bytes/s; applies at once
    /// if it is running and is kept for later runs.
    #[serde(rename = "items.set_speed_limit")]
    SetSpeedLimit {
        /// The download.
        id: ItemId,
        /// Bytes per second; `None`: no limit.
        limit: Option<u64>,
    },
    /// Send detailed progress (connections, disk map) for this download.
    #[serde(rename = "items.watch_detail")]
    WatchDetail {
        /// The download; `None` stops.
        id: Option<ItemId>,
    },
    /// Some downloads and their live progress, without the whole list.
    #[serde(rename = "items.get")]
    Get {
        /// The downloads. Ids not in the list are left out of the answer.
        ids: Vec<ItemId>,
    },
}

/// Queues and categories.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params")]
pub enum QueueReq {
    /// Make an empty queue.
    #[serde(rename = "queues.create")]
    Create {
        /// Its name, unique among queues.
        name: String,
        /// Download queue or synchronization queue.
        kind: QueueKind,
    },
    /// Change a queue's settings.
    #[serde(rename = "queues.update")]
    Update {
        /// The queue.
        id: QueueId,
        /// The changes.
        patch: QueuePatch,
    },
    /// Delete a queue (not a built-in one). Its downloads stay in the list.
    #[serde(rename = "queues.delete")]
    Delete {
        /// The queue.
        id: QueueId,
    },
    /// Start a queue now.
    #[serde(rename = "queues.start")]
    Start {
        /// The queue.
        id: QueueId,
    },
    /// Stop a queue: its running downloads pause.
    #[serde(rename = "queues.stop")]
    Stop {
        /// The queue.
        id: QueueId,
    },
    /// Put a queue's downloads in this order.
    #[serde(rename = "queues.set_order")]
    SetOrder {
        /// The queue.
        id: QueueId,
        /// Its downloads in the new order (ids not in the queue are ignored).
        ids: Vec<ItemId>,
    },
    /// Move items into a queue (`None` = out of any queue).
    #[serde(rename = "queues.move_items")]
    MoveItems {
        /// The downloads.
        ids: Vec<ItemId>,
        /// The queue; `None`: out of any queue.
        to: Option<QueueId>,
    },
    /// Add a category, or replace the one with the same name.
    #[serde(rename = "queues.set_category")]
    SetCategory(CategoryView),
    /// Every queue, without the downloads' details.
    #[serde(rename = "queues.list")]
    List,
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
    /// The window takes the downloads LDM accepted from the browser (after
    /// [`Event::Captured`], and when it opens).
    #[serde(rename = "browser.take")]
    Take,
    /// Several links chosen in the browser at once ("Download selected links with
    /// LDM"): the window shows them as one list to pick from.
    #[serde(rename = "browser.capture_links")]
    CaptureLinks(LinkBatch),
    /// The window takes the link lists waiting for it (after [`Event::Captured`]).
    #[serde(rename = "browser.take_links")]
    TakeLinks,
    /// Browsers LDM can work with, and whether each is set up.
    #[serde(rename = "browser.list")]
    List,
    /// Set up one browser (Options > Browsers): register `ldm-nmh` with it, put the
    /// extension in LDM's folder and open the browser's extensions page.
    #[serde(rename = "browser.setup")]
    Setup {
        /// The browser's id, as [`BrowserView::id`].
        id: String,
    },
}

/// Settings, and the system settings Options shows next to them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params")]
pub enum SettingsReq {
    /// All of the user's settings.
    #[serde(rename = "settings.get")]
    Get,
    /// Change some settings. All of them are checked first; if one is out
    /// of range nothing changes.
    #[serde(rename = "settings.update")]
    Update(Box<SettingsPatch>),
    /// Whether LDM starts when the user signs in.
    #[serde(rename = "settings.autostart")]
    Autostart,
    /// Turn starting at sign-in (minimized, in the tray) on or off.
    #[serde(rename = "settings.set_autostart")]
    SetAutostart {
        /// On or off.
        on: bool,
    },
    /// Free bytes where `dir` is (a missing folder: its nearest parent).
    #[serde(rename = "settings.free_space")]
    FreeSpace {
        /// The folder.
        dir: String,
    },
}

/// A successful answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    /// Done; nothing to say.
    Ok,
    /// Answer to [`AppReq::Hello`].
    Hello(HostInfo),
    /// Answer to [`AppReq::Snapshot`].
    Snapshot(Box<Snapshot>),
    /// Answer to [`ItemReq::Add`].
    Added(AddOutcome),
    /// Answer to [`ItemReq::Probe`].
    Probed(ProbeView),
    /// Answer to [`QueueReq::Create`]: the new queue's id.
    QueueCreated(QueueId),
    /// Answer to [`SettingsReq::Get`].
    Settings(Box<Settings>),
    /// Answer to [`SettingsReq::Autostart`].
    Autostart {
        /// This system lets LDM start at sign-in.
        supported: bool,
        /// It is turned on.
        on: bool,
    },
    /// Answer to [`SettingsReq::FreeSpace`]: `None` when unknown.
    FreeSpace(Option<u64>),
    /// Answer to [`BrowserReq::Capture`]: true when LDM takes the download (the
    /// browser then cancels its own).
    Captured(bool),
    /// Answer to [`BrowserReq::Take`], oldest first.
    Captures(Vec<Capture>),
    /// Answer to [`BrowserReq::TakeLinks`], oldest first.
    LinkBatches(Vec<LinkBatch>),
    /// Answer to [`BrowserReq::List`].
    Browsers(Vec<BrowserView>),
    /// Answer to [`BrowserReq::Setup`].
    BrowserSetup(BrowserSetup),
    /// Answer to [`AppReq::Diagnostics`].
    Diagnostics(DiagnosticsView),
    /// Answer to [`ItemReq::Get`].
    Items(ItemsView),
    /// Answer to [`QueueReq::List`].
    Queues(QueuesView),
    /// Answer to [`AppReq::CheckUpdates`]: the newer version, if any.
    Update(Option<UpdateView>),
}

/// A failed request. `message` is user-facing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub struct ApiError {
    /// The kind of failure.
    pub code: ErrorCode,
    /// What went wrong, for the user.
    pub message: String,
}

/// The kind of failure. Each has a fixed number on the wire ([`ErrorCode::rpc_code`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The request was wrong.
    InvalidRequest,
    /// No such download, queue or browser.
    NotFound,
    /// It can't be done in this state (a queue name that is taken, for example).
    Conflict,
    /// Something failed inside LDM.
    Internal,
    /// Not possible here (a window from a host without one, for example).
    Unsupported,
    /// The server couldn't be reached or answered with an error.
    Network,
}

impl ErrorCode {
    /// The JSON-RPC error code on the wire: ours count from 1.
    pub fn rpc_code(self) -> i64 {
        match self {
            Self::InvalidRequest => 1,
            Self::NotFound => 2,
            Self::Conflict => 3,
            Self::Internal => 4,
            Self::Unsupported => 5,
            Self::Network => 6,
        }
    }

    /// Back from the wire. The standard JSON-RPC codes (parse error, unknown
    /// method and so on) all mean the request was wrong.
    pub fn from_rpc_code(code: i64) -> Self {
        match code {
            2 => Self::NotFound,
            3 => Self::Conflict,
            4 | -32603 => Self::Internal,
            5 => Self::Unsupported,
            6 => Self::Network,
            _ => Self::InvalidRequest,
        }
    }
}

impl ApiError {
    /// An error with this code and message.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// How much a notice matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeLevel {
    /// For information.
    Info,
    /// Something the user may want to fix.
    Warning,
    /// Something failed.
    Error,
}

/// Something changed in the host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Event {
    /// A download was added.
    ItemAdded(ItemView),
    /// A download changed.
    ItemChanged(ItemView),
    /// A download was removed.
    ItemRemoved(ItemId),
    /// Live progress of running downloads.
    Progress(Vec<ProgressView>),
    /// The item stopped running: drop its live progress.
    Idle(ItemId),
    /// Full detail (all spans, connections) for the watched item.
    Detail(DetailView),
    /// A queue was created or changed, started or stopped.
    QueueChanged(QueueView),
    /// A queue was deleted.
    QueueRemoved(QueueId),
    /// The categories after a change.
    CategoriesChanged(Vec<CategoryView>),
    /// The settings after a change.
    SettingsChanged(Box<Settings>),
    /// A "when done" action will run at its deadline unless cancelled.
    Countdown(CountdownView),
    /// The countdown ended without running (cancelled) or its action has started.
    CountdownCancelled,
    /// The network went away (downloads paused) or came back (resumed).
    Network {
        /// Downloads can run.
        online: bool,
    },
    /// The global speed limit in force changed (bytes/s; `None`: no limit).
    GlobalLimit(Option<u64>),
    /// A client asked for the main window ([`AppReq::ShowUi`]).
    ShowUi {
        /// Open Add URL with this text (empty: blank).
        #[serde(default)]
        add_url: Option<String>,
        /// Open the batch window.
        #[serde(default)]
        batch: bool,
        /// Ask "Quit LDM?" (the tray's Quit while downloads run).
        #[serde(default)]
        quit: bool,
    },
    /// The user copied these download links. The window offers to add them.
    /// Links that are in the list already are left out.
    LinksCopied(Vec<String>),
    /// LDM took a download from the browser: the window fetches it with
    /// [`BrowserReq::Take`], checks it and shows File Info.
    Captured,
    /// A download finished; the GUI decides whether to show the completion dialog.
    Finished {
        /// The download.
        id: ItemId,
        /// Started by a queue or the scheduler: show no dialogs.
        #[serde(default)]
        by_queue: bool,
    },
    /// A message for the user.
    Notice {
        /// How much it matters.
        level: NoticeLevel,
        /// The message.
        text: String,
        /// The download it is about.
        #[serde(default)]
        item: Option<ItemId>,
    },
    /// A newer version of LDM was found.
    UpdateAvailable(UpdateView),
    /// Installing the update went on, failed or was cancelled.
    UpdateChanged(UpdateView),
    /// The subscriber fell behind; re-read the snapshot.
    Resync,
    /// The host is shutting down.
    Quitting,
}

/// Details for the download window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DetailView {
    /// Live progress, with every span.
    pub progress: ProgressView,
    /// The open connections.
    pub connections: Vec<ConnectionView>,
    /// Average speed since this run started.
    #[serde(default)]
    pub avg_speed: f64,
}

/// One open connection of a download.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectionView {
    /// The connection's number within the download.
    pub id: u32,
    /// The server's address and port.
    pub peer: String,
    /// Bytes it received in this run.
    pub bytes: u64,
    /// Bytes per second.
    pub speed: f64,
}

/// An event with its sequence number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventMsg {
    /// Counts up by one for each event.
    pub seq: u64,
    /// The event.
    pub event: Event,
}

/// Everything a client receives, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// The answer to a request.
    Reply {
        /// The `tag` the request was sent with.
        tag: u64,
        /// The answer or the error.
        result: Result<Reply, ApiError>,
    },
    /// An event.
    Event(Box<EventMsg>),
}

/// A connection to the host as seen by a UI: fire a request, get the reply later
/// (with the same `tag`) through [`Client::try_recv`], interleaved with events.
/// Implementations call the waker whenever something becomes available, so an
/// immediate-mode UI can sleep until then.
pub trait Client: Send + Sync {
    /// Send a request; its answer comes back with the same `tag`.
    fn send(&self, tag: u64, req: Request);
    /// The next reply or event, if one is waiting.
    fn try_recv(&self) -> Option<Incoming>;
    /// Call `waker` whenever something new is waiting.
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
    RunProgram {
        /// The program.
        program: String,
        /// Its arguments.
        args: Vec<String>,
    },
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

fn yes() -> bool {
    true
}

#[cfg(test)]
mod tests;
