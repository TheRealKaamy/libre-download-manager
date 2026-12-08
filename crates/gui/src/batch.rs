//! Batch download: many addresses at once, either from a
//! template with a `*` placeholder and a range (`part*.rar`, 01-16 or a-z), from
//! pasted text (any number of links), or from links selected in the browser
//! (with each link's cookies and the page as referrer). One review list
//! with check boxes, then one folder and queue (an existing one or a new one) for
//! all of them.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use egui::{Key, RichText, Ui, vec2};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{
    AddRequest, GroupAction, ItemId, LinkBatch, QueueId, QueueKind, Request, split_args,
};

use crate::app::{Pending, RdmApp};
use crate::dialogs::{Spec, close_requested, footer, muted, pick_folder, pressed};
use crate::fmt;
use crate::theme;
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;
use crate::widgets::menu::{self, Lead};

/// More than this is almost certainly a typo in the range.
pub const MAX_ADDRESSES: usize = 10_000;

/// Why a template doesn't expand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchError {
    NoPlaceholder,
    BadRange,
    TooMany(usize),
}

impl std::fmt::Display for BatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPlaceholder => write!(f, "Put a * where the number or letter goes."),
            Self::BadRange => write!(
                f,
                "From and To must both be numbers (like 1 and 16, or 01 and 16) or both \
                 single letters (like a and z)."
            ),
            Self::TooMany(n) => write!(f, "That makes {n} addresses; the most is {MAX_ADDRESSES}."),
        }
    }
}

/// The values a range stands for, as text. Numbers are zero-padded to the
/// longer bound when either bound is written with a leading zero (`01`-`16`
/// gives `01`, `02` and so on); `step` is at least 1; a range may count down
/// (`16`-`1`).
pub fn range(from: &str, to: &str, step: u32) -> Result<Vec<String>, BatchError> {
    let (from, to) = (from.trim(), to.trim());
    let step = u64::from(step.max(1));
    let digits = |s: &str| !s.is_empty() && s.len() <= 18 && s.bytes().all(|b| b.is_ascii_digit());
    let count = |a: u64, b: u64| a.abs_diff(b) / step + 1;
    if digits(from) && digits(to) {
        let (a, b) = (
            from.parse::<u64>().map_err(|_| BatchError::BadRange)?,
            to.parse::<u64>().map_err(|_| BatchError::BadRange)?,
        );
        let n = count(a, b);
        if n > MAX_ADDRESSES as u64 {
            return Err(BatchError::TooMany(
                usize::try_from(n).unwrap_or(usize::MAX),
            ));
        }
        let padded = |s: &str| s.len() > 1 && s.starts_with('0');
        let width = if padded(from) || padded(to) {
            from.len().max(to.len())
        } else {
            0
        };
        let down = a > b;
        return Ok((0..n)
            .map(|i| {
                let v = if down { a - i * step } else { a + i * step };
                format!("{v:0width$}")
            })
            .collect());
    }
    let letter = |s: &str| {
        let mut c = s.chars();
        match (c.next(), c.next()) {
            (Some(ch), None) if ch.is_ascii_alphabetic() => Some(ch),
            _ => None,
        }
    };
    if let (Some(a), Some(b)) = (letter(from), letter(to))
        && a.is_ascii_lowercase() == b.is_ascii_lowercase()
    {
        let (a, b) = (a as u8, b as u8);
        let n = count(u64::from(a), u64::from(b));
        let down = a > b;
        return Ok((0..n)
            .map(|i| {
                let i = i * step;
                let v = if down {
                    u64::from(a) - i
                } else {
                    u64::from(a) + i
                };
                char::from(u8::try_from(v).unwrap_or(b'?')).to_string()
            })
            .collect());
    }
    Err(BatchError::BadRange)
}

/// The addresses a template makes: every `*` replaced by each value of the range.
pub fn expand(template: &str, from: &str, to: &str, step: u32) -> Result<Vec<String>, BatchError> {
    let t = template.trim();
    if !t.contains('*') {
        return Err(BatchError::NoPlaceholder);
    }
    Ok(range(from, to, step)?
        .into_iter()
        .map(|v| t.replace('*', &v))
        .collect())
}

pub use rdm_ipc::text::links_in;

/// Where the addresses come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Template,
    Pasted,
    /// Links selected in the browser ([`Batch::browser`]).
    Browser,
}

/// What the browser sent with its links.
#[derive(Debug, Default)]
pub struct BrowserLinks {
    /// The page the links are on (the referrer).
    pub page: Option<String>,
    pub user_agent: Option<String>,
    /// Cookies and link text, by address.
    pub cookies: HashMap<String, String>,
    pub texts: HashMap<String, String>,
}

/// What to do once every download of the batch has finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    Nothing,
    OpenFolder,
    OpenFirst,
    Run,
}

impl After {
    const ALL: [After; 4] = [
        After::Nothing,
        After::OpenFolder,
        After::OpenFirst,
        After::Run,
    ];

    fn label(self) -> &'static str {
        match self {
            After::Nothing => "Do nothing",
            After::OpenFolder => "Open the folder",
            After::OpenFirst => "Open the first file",
            After::Run => "Run a program",
        }
    }
}

/// What is known about one address's size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Size {
    Asked,
    Known { bytes: Option<u64>, dir: String },
    Failed,
}

/// Sizes are looked up for at most this many addresses (one small request each).
const MAX_PROBES: usize = 200;
/// Lookups at the same time.
const PROBES_AT_ONCE: usize = 4;
/// The list must stay the same this long before sizes are looked up.
const SETTLE: Duration = Duration::from_millis(800);
/// Free space kept back, as the engine does (`storage::SPACE_MARGIN`).
const SPACE_MARGIN: u64 = 512 << 20;

/// The space check over the chosen addresses.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SpaceCheck {
    /// Bytes of the chosen addresses whose size is known.
    pub total: u64,
    /// Chosen addresses whose size isn't known (yet).
    pub unknown: usize,
    /// Folders without enough room: (folder, bytes needed, bytes free).
    pub short: Vec<(String, u64, u64)>,
}

#[derive(Debug)]
pub struct Batch {
    pub source: Source,
    pub template: String,
    pub from: String,
    pub to: String,
    pub step: u32,
    pub pasted: String,
    /// Empty: each file's category folder, else the default folder.
    pub dest_dir: String,
    /// `None`: not in a queue.
    pub queue: Option<QueueId>,
    /// "New queue..." chosen: its name (created when the list is added).
    pub new_queue: Option<String>,
    pub start: bool,
    /// Links from the browser: their cookies, text and page.
    pub browser: Option<BrowserLinks>,
    /// The list as last generated, with check marks.
    pub list: Vec<(String, bool)>,
    /// Inputs the list was generated from.
    made_from: Option<(Source, String, String, String, u32, String)>,
    pub error: Option<String>,
    /// Adds sent and not answered yet.
    pub waiting: usize,
    pub added: usize,
    pub skipped: usize,
    pub failed: Vec<String>,
    picking: Option<mpsc::Receiver<Option<PathBuf>>>,
    focused: bool,
    /// Sizes looked up so far, by address.
    pub sizes: HashMap<String, Size>,
    /// Free bytes per folder ("" = the default folder).
    pub free: HashMap<String, Option<u64>>,
    free_asked: HashSet<String>,
    /// Size lookups not answered yet.
    pub probing: usize,
    changed_at: Instant,
    pub after: After,
    /// For `After::Run`.
    pub program: String,
    pub args: String,
    /// Downloads made from the list (index in the list, id), for the action.
    /// (index in the list, id, added now rather than already in the list)
    ids: Vec<(usize, ItemId, bool)>,
    picking_program: Option<mpsc::Receiver<Option<PathBuf>>>,
    /// Start the downloads (not in a queue) once the action is set.
    start_after: bool,
}

impl Batch {
    pub fn new(queue: Option<QueueId>) -> Self {
        Self {
            source: Source::Template,
            template: String::new(),
            from: "1".into(),
            to: "10".into(),
            step: 1,
            pasted: String::new(),
            dest_dir: String::new(),
            queue,
            new_queue: None,
            start: false,
            browser: None,
            list: Vec::new(),
            made_from: None,
            error: None,
            waiting: 0,
            added: 0,
            skipped: 0,
            failed: Vec::new(),
            picking: None,
            focused: false,
            sizes: HashMap::new(),
            free: HashMap::new(),
            free_asked: HashSet::new(),
            probing: 0,
            changed_at: Instant::now(),
            after: After::Nothing,
            program: String::new(),
            args: "[File]".into(),
            ids: Vec::new(),
            picking_program: None,
            start_after: false,
        }
    }

    /// The action to send once the downloads exist, if one was chosen.
    pub fn group_action(&self) -> Option<GroupAction> {
        match self.after {
            After::Nothing => None,
            After::OpenFolder => Some(GroupAction::OpenFolder),
            After::OpenFirst => Some(GroupAction::OpenFirst),
            After::Run => Some(GroupAction::RunProgram {
                program: self.program.trim().to_string(),
                args: split_args(&self.args),
            }),
        }
    }

    /// Links selected in the browser, all checked.
    pub fn from_browser(b: LinkBatch, queue: Option<QueueId>) -> Self {
        let mut ctx = BrowserLinks {
            page: b.page,
            user_agent: b.user_agent,
            ..BrowserLinks::default()
        };
        let mut list = Vec::with_capacity(b.links.len());
        for l in b.links {
            if let Some(c) = l.cookies.filter(|c| !c.is_empty()) {
                ctx.cookies.insert(l.url.clone(), c);
            }
            if let Some(t) = l.text.filter(|t| !t.is_empty()) {
                ctx.texts.insert(l.url.clone(), t);
            }
            list.push((l.url, true));
        }
        Self {
            source: Source::Browser,
            browser: Some(ctx),
            list,
            ..Self::new(queue)
        }
    }

    /// The site the browser's links came from, for the window.
    pub fn page_host(&self) -> Option<String> {
        let page = self.browser.as_ref()?.page.as_deref()?;
        url::Url::parse(page).ok()?.host_str().map(str::to_string)
    }

    /// The browser context a link is sent with: (referrer, cookies, User-Agent).
    fn context(&self, url: &str) -> (Option<String>, Option<String>, Option<String>) {
        match &self.browser {
            Some(b) => (
                b.page.clone(),
                b.cookies.get(url).cloned(),
                b.user_agent.clone(),
            ),
            None => (None, None, None),
        }
    }

    /// Opened with pasted links.
    pub fn from_links(text: &str, queue: Option<QueueId>) -> Self {
        Self {
            source: Source::Pasted,
            pasted: text.trim().to_string(),
            ..Self::new(queue)
        }
    }

    /// Regenerate the list when an input changed; keeps check marks of addresses
    /// that are still there.
    fn refresh(&mut self) {
        // Browser links are the list itself.
        if self.source == Source::Browser {
            return;
        }
        let key = (
            self.source,
            self.template.clone(),
            self.from.clone(),
            self.to.clone(),
            self.step,
            self.pasted.clone(),
        );
        if self.made_from.as_ref() == Some(&key) {
            return;
        }
        self.made_from = Some(key);
        self.changed_at = Instant::now();
        let made = match self.source {
            Source::Template if self.template.trim().is_empty() => Ok(Vec::new()),
            Source::Template => expand(&self.template, &self.from, &self.to, self.step),
            Source::Pasted => Ok(links_in(&self.pasted)),
            Source::Browser => return,
        };
        match made {
            Ok(urls) => {
                let old = std::mem::take(&mut self.list);
                self.list = urls
                    .into_iter()
                    .map(|u| {
                        let on = old.iter().find(|(x, _)| *x == u).is_none_or(|(_, on)| *on);
                        (u, on)
                    })
                    .collect();
                self.error = None;
            }
            Err(e) => {
                self.list.clear();
                self.error = Some(e.to_string());
            }
        }
    }

    /// The folder an address will be saved in ("" = the default folder).
    fn dir_of(&self, url: &str) -> Option<String> {
        let custom = self.dest_dir.trim();
        if !custom.is_empty() {
            return Some(custom.to_string());
        }
        match self.sizes.get(url) {
            Some(Size::Known { dir, .. }) => Some(dir.clone()),
            _ => None,
        }
    }

    /// Total size of the chosen addresses and whether their folders have room.
    pub fn space(&self) -> SpaceCheck {
        let mut c = SpaceCheck::default();
        let mut need: Vec<(String, u64)> = Vec::new();
        for url in self.chosen() {
            let bytes = if let Some(Size::Known { bytes: Some(b), .. }) = self.sizes.get(&url) {
                *b
            } else {
                c.unknown += 1;
                continue;
            };
            c.total += bytes;
            if let Some(dir) = self.dir_of(&url) {
                match need.iter_mut().find(|(d, _)| *d == dir) {
                    Some((_, n)) => *n += bytes,
                    None => need.push((dir, bytes)),
                }
            }
        }
        for (dir, n) in need {
            if let Some(Some(free)) = self.free.get(&dir)
                && n.saturating_add(SPACE_MARGIN) > *free
            {
                c.short.push((dir, n, *free));
            }
        }
        c
    }

    /// The next lookups to send: addresses without a size, and folders without a
    /// free-space figure. Marks them as asked.
    fn next_lookups(&mut self) -> (Vec<String>, Vec<String>) {
        let mut urls = Vec::new();
        if self.changed_at.elapsed() >= SETTLE {
            let want: Vec<String> = self
                .list
                .iter()
                .take(MAX_PROBES)
                .map(|(u, _)| u.clone())
                .filter(|u| !self.sizes.contains_key(u))
                .take(PROBES_AT_ONCE.saturating_sub(self.probing))
                .collect();
            for u in want {
                self.sizes.insert(u.clone(), Size::Asked);
                self.probing += 1;
                urls.push(u);
            }
        }
        let mut dirs: Vec<String> = self
            .chosen()
            .iter()
            .filter_map(|u| self.dir_of(u))
            .filter(|d| !self.free_asked.contains(d))
            .collect();
        dirs.sort();
        dirs.dedup();
        for d in &dirs {
            self.free_asked.insert(d.clone());
        }
        (urls, dirs)
    }

    /// Sizes are still being looked up (or will be, once the list settles).
    fn sizing(&self) -> bool {
        self.probing > 0
            || self
                .list
                .iter()
                .take(MAX_PROBES)
                .any(|(u, _)| !self.sizes.contains_key(u))
    }

    pub fn chosen(&self) -> Vec<String> {
        self.list
            .iter()
            .filter(|(_, on)| *on)
            .map(|(u, _)| u.clone())
            .collect()
    }
}

/// The window's size (logical px); the height fits the content.
const SIZE: (f32, f32) = (680.0, 560.0);
/// Height of the review list.
const LIST_H: f32 = 200.0;

impl RdmApp {
    pub(crate) fn open_batch(&mut self, links: Option<&str>) {
        let queue = self.default_batch_queue();
        match (&mut self.batch, links) {
            (Some(b), Some(t)) => {
                b.source = Source::Pasted;
                b.pasted = t.trim().to_string();
            }
            (Some(_), None) => {}
            (None, Some(t)) => self.batch = Some(Batch::from_links(t, queue)),
            (None, None) => self.batch = Some(Batch::new(queue)),
        }
        self.focus_dialog("batch");
    }

    /// The queue the user is looking at, else the main queue.
    pub(crate) fn default_batch_queue(&self) -> Option<QueueId> {
        match self.store.view() {
            crate::store::View::Queue(q) => Some(*q),
            _ => self
                .store
                .queues
                .iter()
                .find(|q| q.builtin && q.name == "main")
                .map(|q| q.id),
        }
    }

    /// One add of a batch was answered: `index` in the list, the download's id.
    pub(crate) fn batch_reply(
        &mut self,
        index: usize,
        id: Option<ItemId>,
        outcome: Result<bool, String>,
    ) {
        let Some(b) = self.batch.as_mut() else {
            return;
        };
        b.waiting = b.waiting.saturating_sub(1);
        if let Some(id) = id {
            b.ids.push((index, id, outcome == Ok(true)));
        }
        match outcome {
            Ok(true) => b.added += 1,
            Ok(false) => b.skipped += 1,
            Err(e) => b.failed.push(e),
        }
        if b.waiting > 0 {
            return;
        }
        let (added, skipped, failed) = (b.added, b.skipped, b.failed.clone());
        let start_queue = b.start.then_some(b.queue).flatten();
        b.ids.sort_by_key(|(i, _, _)| *i);
        let group = b
            .group_action()
            .filter(|_| !b.ids.is_empty())
            .map(|a| (b.ids.iter().map(|(_, id, _)| *id).collect::<Vec<_>>(), a));
        let start_ids: Vec<ItemId> = if b.start_after {
            b.ids
                .iter()
                .filter(|(_, _, new)| *new)
                .map(|(_, id, _)| *id)
                .collect()
        } else {
            Vec::new()
        };
        b.start_after = false;
        b.ids.clear();
        // Before the queue starts, so no part finishes without it.
        if let Some((ids, action)) = group {
            self.request(
                Request::SetGroupAction { ids, action },
                Pending::Other("Couldn't set the batch action"),
            );
        }
        if failed.is_empty() {
            self.batch = None;
        } else if let Some(b) = self.batch.as_mut() {
            b.error = Some(format!(
                "{} couldn't be added: {}",
                failed.len(),
                failed.first().cloned().unwrap_or_default()
            ));
            b.added = 0;
            b.skipped = 0;
            b.failed.clear();
        }
        if !start_ids.is_empty() {
            self.request(
                Request::Start { ids: start_ids },
                Pending::Other("Couldn't start the downloads"),
            );
        }
        if added > 0
            && let Some(id) = start_queue
        {
            self.request(
                Request::StartQueue { id },
                Pending::Other("Couldn't start the queue"),
            );
        }
        let mut text = format!(
            "Added {added} download{}",
            if added == 1 { "" } else { "s" }
        );
        if skipped > 0 {
            let _ = write!(text, " ({skipped} already in the list)");
        }
        self.notify(rdm_ipc::api::NoticeLevel::Info, text);
    }

    /// Send the size and free-space lookups the batch list needs.
    fn batch_lookups(&mut self, ctx: &egui::Context) {
        let Some(b) = self.batch.as_mut() else {
            return;
        };
        let (urls, dirs) = b.next_lookups();
        let waiting = b.sizing();
        let probes: Vec<Request> = urls
            .iter()
            .map(|url| {
                // Links behind a login need the browser's cookies to be checked.
                let (referer, cookies, user_agent) = b.context(url);
                Request::Probe {
                    url: url.clone(),
                    referer,
                    cookies,
                    user_agent,
                }
            })
            .collect();
        for (url, req) in urls.into_iter().zip(probes) {
            self.request(req, Pending::BatchProbe(url));
        }
        for dir in dirs {
            self.request(
                Request::FreeSpace { dir: dir.clone() },
                Pending::BatchFree(dir),
            );
        }
        if waiting {
            // Until the list settles and the answers are in (not while idle).
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    pub(crate) fn batch_dialog(&mut self, ctx: &egui::Context, inline: &mut Option<&mut Ui>) {
        self.batch_lookups(ctx);
        let browser = self
            .batch
            .as_ref()
            .is_some_and(|b| b.source == Source::Browser);
        let title = if browser {
            "Download links"
        } else {
            "Add many downloads"
        };
        let spec = Spec::new("batch", title, SIZE);
        let queues: Vec<(QueueId, String)> = self
            .store
            .queues
            .iter()
            .filter(|q| q.kind == rdm_ipc::api::QueueKind::Download)
            .map(|q| (q.id, crate::sidebar::display_queue_name(&q.name)))
            .collect();
        let repaint = ctx.clone();
        self.window(ctx, inline, spec, |app, ui| {
            let Some(b) = app.batch.as_mut() else {
                return;
            };
            if let Some(rx) = &b.picking
                && let Ok(pick) = rx.try_recv()
            {
                if let Some(p) = pick {
                    b.dest_dir = p.to_string_lossy().into_owned();
                }
                b.picking = None;
            }
            if let Some(rx) = &b.picking_program
                && let Ok(pick) = rx.try_recv()
            {
                if let Some(p) = pick {
                    b.program = p.to_string_lossy().into_owned();
                }
                b.picking_program = None;
            }
            let pal = theme::palette(ui.ctx());
            let busy = b.waiting > 0;
            let mut cancel = close_requested(ui) && !busy;
            let mut add = false;
            ui.spacing_mut().item_spacing.y = theme::SP2;
            if b.source != Source::Browser {
                let mut tab = match b.source {
                    Source::Pasted => 1,
                    _ => 0,
                };
                if form::tabs(
                    ui,
                    "batch-tabs",
                    &mut tab,
                    &["From a pattern", "Pasted links"],
                ) {
                    b.focused = false;
                }
                b.source = if tab == 0 {
                    Source::Template
                } else {
                    Source::Pasted
                };
                ui.add_space(theme::SP1);
            }
            match b.source {
                Source::Browser => {
                    let from = b
                        .page_host()
                        .map_or("the browser".to_string(), |h| h.clone());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("Links you selected on {from}")).color(pal.text2),
                        );
                        form::info(
                            ui,
                            "Uncheck the links you don't want. rdm downloads each one with \
                             your browser's login for that site, like the browser would.",
                        );
                    });
                }
                Source::Template => {
                    let r = controls::field_row(
                        ui,
                        "Address",
                        egui::Id::new("batch-template"),
                        &mut b.template,
                        "https://example.com/file.part*.rar",
                    );
                    if !b.focused {
                        b.focused = true;
                        r.request_focus();
                    }
                    controls::row(ui, "From", |ui| {
                        ui.spacing_mut().item_spacing.x = theme::SP2;
                        ui.allocate_ui(vec2(90.0, theme::CONTROL_H + 4.0), |ui| {
                            controls::field(ui, egui::Id::new("batch-from"), &mut b.from, "1")
                        });
                        ui.label(RichText::new("to").color(pal.text2));
                        ui.allocate_ui(vec2(90.0, theme::CONTROL_H + 4.0), |ui| {
                            controls::field(ui, egui::Id::new("batch-to"), &mut b.to, "16")
                        });
                        ui.add_space(theme::SP3);
                        ui.label(RichText::new("every").color(pal.text2));
                        form::spin(
                            ui,
                            egui::Id::new("batch-step"),
                            &mut b.step,
                            1..=1000,
                            false,
                            true,
                        );
                        form::info(
                            ui,
                            "Write * in the address where the number goes. rdm adds one \
                             download for each number from the first to the last.\n\n\
                             Example: file.part*.rar from 1 to 3 gives file.part1.rar, \
                             file.part2.rar and file.part3.rar.\n\n\
                             Letters work too (a to z). To get 01, 02, 03, write 01 as \
                             the first number.",
                        );
                    });
                }
                Source::Pasted => {
                    controls::row(ui, "Links", |ui| {
                        let r = ui.add_sized(
                            vec2(ui.available_width(), 84.0),
                            egui::TextEdit::multiline(&mut b.pasted)
                                .id(egui::Id::new("batch-pasted"))
                                .hint_text("Paste links here, one per line")
                                .font(egui::TextStyle::Monospace),
                        );
                        if !b.focused {
                            b.focused = true;
                            r.request_focus();
                        }
                    });
                }
            }
            b.refresh();

            // -- review list ------------------------------------------------------
            ui.add_space(theme::SP1);
            let n = b.list.len();
            let chosen = b.list.iter().filter(|(_, on)| *on).count();
            let space = b.space();
            let sizing = b.sizing();
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if n == 0 {
                        "No addresses yet".to_string()
                    } else {
                        format!("{chosen} of {n} addresses")
                    })
                    .font(theme::font_bold(theme::BODY)),
                );
                if chosen > 0 && (space.total > 0 || sizing) {
                    let t = if sizing {
                        "Checking sizes...".to_string()
                    } else if space.unknown > 0 {
                        format!("{} + {} unknown", fmt::size(space.total), space.unknown)
                    } else {
                        fmt::size(space.total)
                    };
                    ui.label(RichText::new(t).color(pal.text2));
                }
                if n > 0 {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if controls::flat_button(ui, icon::SQUARE, "None").clicked() {
                            b.list.iter_mut().for_each(|(_, on)| *on = false);
                        }
                        if controls::flat_button(ui, icon::CHECK_SQUARE, "All").clicked() {
                            b.list.iter_mut().for_each(|(_, on)| *on = true);
                        }
                    });
                }
            });
            let frame = egui::Frame::NONE
                .fill(pal.bg_sunken)
                .corner_radius(egui::CornerRadius::same(theme::RADIUS_CONTROL))
                .inner_margin(egui::Margin::same(theme::margin(theme::SP2)));
            frame.show(ui, |ui| {
                ui.set_min_size(vec2(ui.available_width(), LIST_H));
                ui.set_max_height(LIST_H);
                if let Some(e) = &b.error {
                    controls::message(ui, icon::WARNING_CIRCLE, e, pal.error);
                } else if n == 0 {
                    muted(
                        ui,
                        match b.source {
                            Source::Template => "The addresses appear here as you type.",
                            Source::Pasted => "The links you paste appear here.",
                            Source::Browser => "The selection had no links.",
                        },
                    );
                } else {
                    let row_h = 24.0;
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .max_height(LIST_H)
                        .show_rows(ui, row_h, n, |ui, rows| {
                            let w = ui.available_width();
                            for i in rows {
                                let size = match b.sizes.get(&b.list[i].0) {
                                    Some(Size::Known { bytes: Some(s), .. }) => fmt::size(*s),
                                    Some(Size::Known { bytes: None, .. }) => "?".into(),
                                    Some(Size::Failed) => "-".into(),
                                    _ => String::new(),
                                };
                                let text = b
                                    .browser
                                    .as_ref()
                                    .and_then(|x| x.texts.get(&b.list[i].0))
                                    .cloned();
                                let (u, on) = &mut b.list[i];
                                let label = u.clone();
                                ui.horizontal(|ui| {
                                    ui.allocate_ui(vec2(w - 90.0, row_h), |ui| {
                                        let r = controls::checkbox(ui, on, &label);
                                        if let Some(t) = &text {
                                            r.on_hover_text(t);
                                        }
                                    });
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new(size)
                                                    .size(theme::SMALL)
                                                    .color(pal.text2),
                                            );
                                        },
                                    );
                                });
                            }
                        });
                }
            });

            for (dir, need, free) in &space.short {
                let where_ = if dir.is_empty() {
                    "the download folder"
                } else {
                    dir
                };
                controls::message(
                    ui,
                    icon::WARNING,
                    &format!(
                        "Not enough space in {where_}: needs {}, {} free.",
                        fmt::size(*need),
                        fmt::size(*free)
                    ),
                    pal.paused,
                );
            }

            // -- where ------------------------------------------------------------
            ui.add_space(theme::SP2);
            let picking = b.picking.is_some();
            let (_, browse) = form::folder_row(
                ui,
                "Save to",
                egui::Id::new("batch-dir"),
                &mut b.dest_dir,
                "Category folder, else the default folder",
                !picking,
                None,
            );
            if browse {
                b.picking = Some(pick_folder(&repaint, b.dest_dir.trim()));
            }
            let current = if b.new_queue.is_some() {
                "New queue".to_string()
            } else {
                b.queue
                    .and_then(|q| queues.iter().find(|(id, _)| *id == q))
                    .map_or("No queue".to_string(), |(_, n)| n.clone())
            };
            let suggested = new_queue_name(
                b.page_host().as_deref(),
                queues.iter().map(|(_, n)| n.as_str()),
            );
            let mut name_focus = false;
            controls::row(ui, "Queue", |ui| {
                controls::dropdown(ui, "Queue", &current, 240.0, |ui| {
                    let none = b.queue.is_none() && b.new_queue.is_none();
                    if menu::item(ui, Lead::Radio(none), "No queue", None, true).clicked() {
                        b.queue = None;
                        b.new_queue = None;
                    }
                    for (id, name) in &queues {
                        let on = b.new_queue.is_none() && b.queue == Some(*id);
                        if menu::item(ui, Lead::Radio(on), name, None, true).clicked() {
                            b.queue = Some(*id);
                            b.new_queue = None;
                        }
                    }
                    menu::separator(ui);
                    if menu::item(ui, Lead::Icon(icon::PLUS), "New queue...", None, true).clicked()
                    {
                        b.new_queue = Some(suggested.clone());
                        name_focus = true;
                    }
                });
                ui.add_space(theme::SP3);
                controls::checkbox(
                    ui,
                    &mut b.start,
                    if b.queue.is_some() || b.new_queue.is_some() {
                        "Start the queue"
                    } else {
                        "Start now"
                    },
                );
            });
            if let Some(name) = b.new_queue.as_mut() {
                let r = controls::field_row(
                    ui,
                    "Queue name",
                    egui::Id::new("batch-new-queue"),
                    name,
                    "Name of the new queue",
                );
                if name_focus {
                    r.request_focus();
                }
            }
            controls::row(ui, "When done", |ui| {
                controls::dropdown(ui, "When done", b.after.label(), 240.0, |ui| {
                    for a in After::ALL {
                        if menu::item(ui, Lead::Radio(b.after == a), a.label(), None, true)
                            .clicked()
                        {
                            b.after = a;
                        }
                    }
                });
                form::info(
                    ui,
                    "rdm does this one time, after all the files in this list are \
                     downloaded.\n\n\"The first file\" is the top file in the list. For a \
                     split archive, that is part 1.",
                );
            });
            if b.after == After::Run {
                let (_, browse) = form::folder_row(
                    ui,
                    "Program",
                    egui::Id::new("batch-program"),
                    &mut b.program,
                    "Program to run",
                    b.picking_program.is_none(),
                    None,
                );
                if browse {
                    b.picking_program = Some(pick_program(&repaint));
                }
                form::field_info_row(
                    ui,
                    "Arguments",
                    egui::Id::new("batch-args"),
                    &mut b.args,
                    "[File]",
                    "What rdm passes to the program. rdm puts the path of the first \
                     file where you write [File].\n\n\
                     Example, to unpack with 7-Zip: x [File]\n\n\
                     If a part has spaces in it, put it in quotes.",
                );
            }
            let run_ok = b.after != After::Run || !b.program.trim().is_empty();
            let queue_ok = b.new_queue.as_ref().is_none_or(|n| !n.trim().is_empty());
            let can_add = chosen > 0 && !busy && run_ok && queue_ok;
            footer(ui, |ui| {
                let label = if busy {
                    "Adding...".to_string()
                } else {
                    format!("Add {chosen}")
                };
                if controls::button(ui, &label, Kind::Primary, can_add).clicked() {
                    add = true;
                }
                if controls::button(ui, "Cancel", Kind::Secondary, !busy).clicked() {
                    cancel = true;
                }
            });
            if can_add && pressed(ui, Key::Enter) && ui.ctx().memory(|m| m.focused().is_none()) {
                add = true;
            }
            if cancel {
                app.batch = None;
            } else if add {
                app.send_batch();
            }
        });
    }

    fn send_batch(&mut self) {
        let Some(b) = self.batch.as_mut() else {
            return;
        };
        // A new queue first; the downloads go in once it exists (`batch_queue_made`).
        if let Some(name) = b.new_queue.clone() {
            b.waiting = 1;
            b.error = None;
            self.request(
                Request::CreateQueue {
                    name: name.trim().to_string(),
                    kind: QueueKind::Download,
                },
                Pending::BatchQueue,
            );
            return;
        }
        let urls = b.chosen();
        b.waiting = urls.len();
        b.added = 0;
        b.skipped = 0;
        b.failed.clear();
        b.error = None;
        let dest_dir = Some(b.dest_dir.trim().to_string()).filter(|d| !d.is_empty());
        let (queue, start) = (b.queue, b.start);
        // With an action, the downloads start only once it is set (below,
        // when every add is answered), so none can finish without it.
        let start_now = start && queue.is_none() && b.after == After::Nothing;
        b.start_after = start && queue.is_none() && !start_now;
        let reqs: Vec<AddRequest> = urls
            .into_iter()
            .map(|url| {
                let (referer, cookies, user_agent) = b.context(&url);
                AddRequest {
                    url,
                    dest_dir: dest_dir.clone(),
                    queue,
                    // In a queue the queue starts them (in order, at its pace).
                    start: start_now,
                    referer,
                    cookies,
                    user_agent,
                    ..AddRequest::default()
                }
            })
            .collect();
        for (i, req) in reqs.into_iter().enumerate() {
            self.request(Request::Add(req), Pending::BatchAdd(i));
        }
    }

    /// The batch's new queue exists (`Ok`) or couldn't be made: add the list to it.
    pub(crate) fn batch_queue_made(&mut self, made: Result<QueueId, String>) {
        let Some(b) = self.batch.as_mut() else {
            return;
        };
        b.waiting = 0;
        match made {
            Ok(id) => {
                b.queue = Some(id);
                b.new_queue = None;
                self.send_batch();
            }
            Err(e) => b.error = Some(format!("Couldn't make the queue: {e}")),
        }
    }
}

/// A name for a new queue: after the site the links came from, made unique.
pub fn new_queue_name<'a>(site: Option<&str>, taken: impl Iterator<Item = &'a str>) -> String {
    let taken: Vec<&str> = taken.collect();
    let base = site.map_or("New queue".to_string(), |h| {
        h.strip_prefix("www.").unwrap_or(h).to_string()
    });
    if !taken.contains(&base.as_str()) {
        return base;
    }
    // One of the first len + 1 numbers is always free.
    (2..=taken.len() + 2)
        .map(|n| format!("{base} {n}"))
        .find(|n| !taken.contains(&n.as_str()))
        .unwrap_or(base)
}

/// Ask for a program to run (on its own thread; the dialog blocks).
fn pick_program(ctx: &egui::Context) -> mpsc::Receiver<Option<PathBuf>> {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(rfd::FileDialog::new().set_title("Program").pick_file());
        ctx.request_repaint();
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_pad_when_written_with_a_leading_zero() {
        assert_eq!(range("1", "3", 1).unwrap(), ["1", "2", "3"]);
        assert_eq!(range("01", "3", 1).unwrap(), ["01", "02", "03"]);
        assert_eq!(range("8", "010", 1).unwrap(), ["008", "009", "010"]);
        assert_eq!(range("001", "100", 1).unwrap().len(), 100);
        assert_eq!(
            range("0", "2", 1).unwrap(),
            ["0", "1", "2"],
            "a lone 0 isn't padding"
        );
    }

    #[test]
    fn steps_and_counting_down() {
        assert_eq!(range("0", "10", 5).unwrap(), ["0", "5", "10"]);
        assert_eq!(range("0", "9", 5).unwrap(), ["0", "5"]);
        assert_eq!(range("3", "1", 1).unwrap(), ["3", "2", "1"]);
        assert_eq!(range("5", "5", 1).unwrap(), ["5"]);
    }

    #[test]
    fn letters_keep_their_case() {
        assert_eq!(range("a", "c", 1).unwrap(), ["a", "b", "c"]);
        assert_eq!(range("X", "Z", 1).unwrap(), ["X", "Y", "Z"]);
        assert_eq!(range("z", "x", 1).unwrap(), ["z", "y", "x"]);
        assert_eq!(range("a", "Z", 1), Err(BatchError::BadRange));
        assert_eq!(range("a", "3", 1), Err(BatchError::BadRange));
        assert_eq!(range("ab", "c", 1), Err(BatchError::BadRange));
        assert_eq!(range("", "3", 1), Err(BatchError::BadRange));
    }

    #[test]
    fn templates_expand_every_star() {
        assert_eq!(
            expand("http://h/f.part*.rar", "01", "03", 1).unwrap(),
            [
                "http://h/f.part01.rar",
                "http://h/f.part02.rar",
                "http://h/f.part03.rar"
            ]
        );
        assert_eq!(
            expand("http://h/s*/e*.mp4", "1", "2", 1).unwrap(),
            ["http://h/s1/e1.mp4", "http://h/s2/e2.mp4"]
        );
        assert_eq!(
            expand("http://h/f.zip", "1", "2", 1),
            Err(BatchError::NoPlaceholder)
        );
    }

    #[test]
    fn a_new_queue_is_named_after_the_site_and_never_clashes() {
        assert_eq!(
            new_queue_name(Some("www.example.org"), [].into_iter()),
            "example.org"
        );
        assert_eq!(
            new_queue_name(
                Some("example.org"),
                ["example.org", "example.org 2"].into_iter()
            ),
            "example.org 3"
        );
        assert_eq!(
            new_queue_name(None, ["Main queue"].into_iter()),
            "New queue"
        );
    }

    #[test]
    fn huge_ranges_are_refused() {
        assert!(matches!(
            range("1", "99999999", 1),
            Err(BatchError::TooMany(99_999_999))
        ));
        assert_eq!(range("1", "10000", 1).unwrap().len(), MAX_ADDRESSES);
    }

    #[test]
    fn pasted_text_yields_each_link_once() {
        let t = "Part 1: https://h/a.part1.rar\n\
                 https://h/a.part2.rar, \"https://h/a.part3.rar\"\n\
                 <https://h/a.part1.rar> not-a-link ftp://x/y http://";
        assert_eq!(
            links_in(t),
            [
                "https://h/a.part1.rar",
                "https://h/a.part2.rar",
                "https://h/a.part3.rar"
            ]
        );
    }
}
