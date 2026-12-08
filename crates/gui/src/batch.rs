//! Batch download: many addresses at once, either from a
//! template with a `*` placeholder and a range (`part*.rar`, 01-16 or a-z), from
//! pasted text (any number of links), or from links selected in the browser
//! (with each link's cookies and the page as referrer). One review list
//! with check boxes, then one folder and queue (an existing one or a new one) for
//! all of them.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rdm_ipc::api::{GroupAction, ItemId, LinkBatch, QueueId, split_args};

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
    pub(crate) const ALL: [After; 4] = [
        After::Nothing,
        After::OpenFolder,
        After::OpenFirst,
        After::Run,
    ];

    pub(crate) fn label(self) -> &'static str {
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
    pub(crate) picking: Option<mpsc::Receiver<Option<PathBuf>>>,
    pub(crate) focused: bool,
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
    pub(crate) ids: Vec<(usize, ItemId, bool)>,
    pub(crate) picking_program: Option<mpsc::Receiver<Option<PathBuf>>>,
    /// Start the downloads (not in a queue) once the action is set.
    pub(crate) start_after: bool,
    /// The addresses last sent, in list order (answers find their place by them).
    pub(crate) sent: Vec<String>,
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
            sent: Vec::new(),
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
    pub(crate) fn context(&self, url: &str) -> (Option<String>, Option<String>, Option<String>) {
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
    pub(crate) fn refresh(&mut self) {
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
    pub(crate) fn next_lookups(&mut self) -> (Vec<String>, Vec<String>) {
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
    pub(crate) fn sizing(&self) -> bool {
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
pub(crate) const SIZE: (f32, f32) = (680.0, 560.0);
/// Height of the review list.
pub(crate) const LIST_H: f32 = 200.0;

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
pub(crate) fn pick_program(ctx: &egui::Context) -> mpsc::Receiver<Option<PathBuf>> {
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
