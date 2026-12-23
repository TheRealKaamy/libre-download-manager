//! Shared fixtures for the GUI tests: a fake host and snapshot builders.
#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jiff::civil::time;
use ldm_ipc::api::{
    AddOutcome, ApiError, BrowserSetup, BrowserView, Capture, CategoryView, ChecksumSource, Client,
    ErrorCode, Event, EventMsg, HostInfo, Incoming, ItemId, ItemStatus, ItemView, Phase, ProbeView,
    ProgressView, QueueId, QueueKind, QueueView, Reply, Request, Snapshot, Span,
};
use ldm_ipc::api::{AppReq, BrowserReq, ItemReq, QueueReq, SettingsReq};
use ldm_model::num;
use ldm_model::schedule::{Days, Schedule};

#[derive(Default)]
pub struct Shared {
    pub sent: Vec<Request>,
    pub inbox: Vec<Incoming>,
    pub wakes: usize,
    /// Downloads "taken from the browser", handed out by `browser.take`.
    pub captures: Vec<Capture>,
    /// Link lists from the browser, handed out by `browser.take_links`.
    pub link_batches: Vec<ldm_ipc::api::LinkBatch>,
    /// Refuse changes to queues (updates and deletes).
    pub refuse_queue_changes: bool,
}

/// Answers `List` with a fixed snapshot, settings with null, everything else `Ok`.
#[derive(Clone)]
pub struct Fake {
    pub snap: Arc<Snapshot>,
    pub s: Arc<Mutex<Shared>>,
    pub wakes: Arc<AtomicUsize>,
}

impl Fake {
    pub fn new(snap: Snapshot) -> Self {
        Self {
            snap: Arc::new(snap),
            s: Arc::default(),
            wakes: Arc::default(),
        }
    }

    pub fn sent(&self) -> Vec<Request> {
        self.s.lock().unwrap().sent.clone()
    }

    /// Deliver a host event on the next frame.
    pub fn push_event(&self, event: Event) {
        let mut s = self.s.lock().unwrap();
        let seq = 100 + s.inbox.len() as u64 + s.sent.len() as u64;
        s.inbox
            .push(Incoming::Event(Box::new(EventMsg { seq, event })));
    }
}

impl Client for Fake {
    fn send(&self, tag: u64, req: Request) {
        let refuse = self.s.lock().unwrap().refuse_queue_changes;
        let result = match &req {
            Request::Queues(QueueReq::Update { .. } | QueueReq::Delete { .. }) if refuse => {
                Err(ApiError {
                    code: ErrorCode::InvalidRequest,
                    message: "the queue is busy".into(),
                })
            }
            Request::Browser(BrowserReq::Take) => Ok(Reply::Captures(std::mem::take(
                &mut self.s.lock().unwrap().captures,
            ))),
            Request::Browser(BrowserReq::List) => Ok(Reply::Browsers(browsers())),
            Request::App(AppReq::Diagnostics) => {
                Ok(Reply::Diagnostics(ldm_ipc::api::DiagnosticsView {
                    version: "0.6.0".into(),
                    os: "linux".into(),
                    arch: "x86_64".into(),
                    uptime_secs: 7_500,
                    resident_bytes: Some(124_000_000),
                    private_bytes: Some(45_000_000),
                    threads: Some(25),
                    buffer_bytes: 12 << 20,
                    buffer_budget_bytes: 256 << 20,
                    running: 2,
                    state_dir: Some("/home/sam/.local/share/ldm".into()),
                    log_file: Some("/home/sam/.local/share/ldm/ldm.log".into()),
                }))
            }
            Request::Browser(BrowserReq::TakeLinks) => Ok(Reply::LinkBatches(std::mem::take(
                &mut self.s.lock().unwrap().link_batches,
            ))),
            Request::Queues(QueueReq::Create { .. }) => Ok(Reply::QueueCreated(QueueId(77))),
            Request::Settings(SettingsReq::Autostart) => Ok(Reply::Autostart {
                supported: true,
                on: false,
            }),
            Request::Browser(BrowserReq::Setup { id }) => {
                let b = browsers().into_iter().find(|b| &b.id == id).unwrap();
                Ok(Reply::BrowserSetup(BrowserSetup {
                    browser: BrowserView {
                        registered: true,
                        ..b
                    },
                    extension_dir: "/home/sam/.local/share/ldm/browser/chromium".into(),
                    xpi: None,
                    page: "chrome://extensions/".into(),
                    page_opened: true,
                }))
            }
            Request::App(AppReq::CheckUpdates) => Ok(Reply::Update(None)),
            Request::App(AppReq::Snapshot) => Ok(Reply::Snapshot(Box::new((*self.snap).clone()))),
            Request::Settings(SettingsReq::Get) => Ok(Reply::Settings(Box::default())),
            Request::Settings(SettingsReq::FreeSpace { .. }) => {
                Ok(Reply::FreeSpace(Some(1_000_000_000)))
            }
            Request::Items(ItemReq::Probe { url, .. }) if url.contains("offline") => {
                Err(ApiError {
                    code: ErrorCode::Network,
                    message: "couldn't connect to the server".into(),
                })
            }
            Request::Items(ItemReq::Probe { url, .. }) => Ok(Reply::Probed(ProbeView {
                final_url: url.clone(),
                file_name: url.rsplit('/').next().unwrap_or("download").to_string(),
                size: Some(181_000_000),
                resumable: true,
                content_type: Some("video/mp4".into()),
                category: Some("Video".into()),
                dest_dir: "/home/user/Videos".into(),
                // Addresses with "withsum" come with the server's SHA-256.
                checksum: url
                    .contains("withsum")
                    .then(|| format!("sha-256:{}", "ab".repeat(32))),
                checksum_source: url.contains("withsum").then_some(ChecksumSource::Server),
            })),
            Request::Items(ItemReq::Add(a))
                if a.url.contains("dup") && a.on_duplicate.is_none() =>
            {
                Ok(Reply::Added(AddOutcome::Duplicate {
                    existing: None,
                    path_exists: Some("/tmp/dup.bin".into()),
                }))
            }
            Request::Items(ItemReq::Add(_)) => Ok(Reply::Added(AddOutcome::Added(ItemId(
                1000 + i64::try_from(self.s.lock().unwrap().sent.len()).unwrap(),
            )))),
            _ => Ok(Reply::Ok),
        };
        let mut s = self.s.lock().unwrap();
        s.sent.push(req);
        s.inbox.push(Incoming::Reply { tag, result });
    }

    fn try_recv(&self) -> Option<Incoming> {
        let mut s = self.s.lock().unwrap();
        if s.inbox.is_empty() {
            None
        } else {
            Some(s.inbox.remove(0))
        }
    }

    fn set_waker(&self, _w: Box<dyn Fn() + Send + Sync>) {
        self.wakes.fetch_add(1, Ordering::SeqCst);
        self.s.lock().unwrap().wakes += 1;
    }
}

/// A newer version, as the host offers it.
pub fn update_view() -> ldm_ipc::api::UpdateView {
    ldm_ipc::api::UpdateView {
        version: "0.15.0".into(),
        summary: vec![
            "Downloads that lost their connection resume faster.".into(),
            "The menu bar follows the pointer once a menu is open.".into(),
            "A new Updates section in Options.".into(),
        ],
        notes: "https://example.com/ldm/releases/v0.15.0".into(),
        can_install: true,
        size: Some(12_400_000),
        ..ldm_ipc::api::UpdateView::default()
    }
}

/// Browsers on the fake computer: Chrome set up, Firefox not, Edge not installed.
pub fn browsers() -> Vec<BrowserView> {
    let b = |id: &str, name: &str, firefox, installed, registered| BrowserView {
        id: id.into(),
        name: name.into(),
        firefox,
        installed,
        registered,
    };
    vec![
        b("chrome", "Google Chrome", false, true, false),
        b("edge", "Microsoft Edge", false, false, false),
        b("firefox", "Firefox", true, true, true),
    ]
}

/// Item ids from plain numbers.
pub fn ids(n: &[i64]) -> Vec<ItemId> {
    n.iter().copied().map(ItemId).collect()
}

pub fn item(id: i64, name: &str, status: ItemStatus, added: i64) -> ItemView {
    ItemView {
        id: ItemId(id),
        url: format!("http://example.invalid/{name}"),
        name: name.into(),
        dest_dir: "/tmp".into(),
        path: Some(format!("/tmp/{name}")),
        category: None,
        description: None,
        status,
        total: Some(1000),
        done: if status == ItemStatus::Completed {
            1000
        } else {
            200
        },
        resumable: true,
        added_unix: added,
        last_try_unix: None,
        last_error: None,
        queue: Some(QueueId(1)),
        referer: None,
        speed_limit: None,
        when_done: None,
        checksum: None,
        verified: None,
        checksum_source: None,
    }
}

pub fn queue(id: i64, name: &str, kind: QueueKind, builtin: bool) -> QueueView {
    QueueView {
        id: QueueId(id),
        name: name.into(),
        kind,
        builtin,
        max_parallel: 4,
        retry_cap: None,
        schedule: None,
        actions: vec![],
        running: false,
        items: vec![],
        next_start_unix: None,
    }
}

pub fn snapshot(items: Vec<ItemView>, progress: Vec<ProgressView>) -> Snapshot {
    Snapshot {
        seq: 1,
        info: HostInfo {
            version: "test".into(),
            protocol: 1,
            default_dir: "/tmp".into(),
            updates: true,
        },
        items,
        queues: vec![queue(1, "main", QueueKind::Download, true)],
        categories: vec![],
        progress,
        countdown: None,
        online: true,
        global_limit: None,
        update: None,
    }
}

/// Live progress with `n` evenly split segments, each `frac` done.
pub fn progress(id: i64, total: u64, frac: f64, n: u64, speed: f64) -> ProgressView {
    let seg = total / n;
    let spans: Vec<Span> = (0..n)
        .map(|i| {
            let start = i * seg;
            let end = if i + 1 == n { total } else { start + seg };
            let cursor = start + num::f64_to_u64((end - start) as f64 * frac);
            Span {
                start,
                end,
                cursor,
                durable: cursor,
                live: 1,
            }
        })
        .collect();
    let received = spans.iter().map(|s| s.cursor - s.start).sum();
    ProgressView {
        id: ItemId(id),
        phase: Phase::Downloading,
        name: None,
        total: Some(total),
        received,
        durable: received,
        speed,
        eta_secs: Some(num::f64_to_u64((total - received) as f64 / speed)),
        resumable: true,
        live: u32::try_from(n).unwrap(),
        attempt: 1,
        spans,
    }
}

/// A realistic list for renders: categories, three queues, every status.
#[expect(clippy::too_many_lines, reason = "a table of demo data")]
pub fn demo() -> Snapshot {
    use ItemStatus::*;
    const MB: u64 = 1_000_000;
    let now = jiff::Timestamp::now().as_second();
    let it = |id: i64, name: &str, host: &str, cat: Option<&str>, st, total, done, ago| {
        let mut i = item(id, name, st, now - ago);
        i.url = format!("https://{host}/files/{name}");
        i.category = cat.map(str::to_string);
        i.total = total;
        i.done = done;
        i
    };
    let mut items = vec![
        it(
            1,
            "libre-download-manager-0.1.0-x86_64.AppImage",
            "releases.example.org",
            Some("Programs"),
            Queued,
            None,
            0,
            60,
        ),
        it(
            2,
            "backup-photos-2026-10.tar.zst",
            "nas.example.lan",
            Some("Compressed"),
            Queued,
            Some(4_200 * MB),
            0,
            120,
        ),
        it(
            3,
            "dataset-weather-2025.parquet.zip",
            "data.example.org",
            Some("Compressed"),
            Downloading,
            Some(210 * MB),
            0,
            300,
        ),
        it(
            4,
            "conference-talk-2026-keynote.mp4",
            "media.example.com",
            Some("Video"),
            Downloading,
            Some(181 * MB),
            0,
            600,
        ),
        it(
            5,
            "ubuntu-26.04-desktop-amd64.iso",
            "cdimage.example.com",
            Some("Programs"),
            Downloading,
            Some(6_100 * MB),
            0,
            900,
        ),
        it(
            6,
            "podcast-episode-142.mp3",
            "cdn.example.fm",
            Some("Music"),
            Completed,
            Some(126 * MB / 10),
            126 * MB / 10,
            3_600,
        ),
        it(
            7,
            "lecture-notes-week-9.pdf",
            "uni.example.edu",
            Some("Documents"),
            Paused,
            Some(8 * MB),
            3 * MB,
            86_400,
        ),
        it(
            8,
            "expired-link.zip",
            "share.example.net",
            Some("Compressed"),
            Failed,
            Some(40 * MB),
            0,
            2 * 86_400,
        ),
        it(
            9,
            "font-pack.zip",
            "fonts.example.org",
            Some("Compressed"),
            Completed,
            Some(22 * MB),
            22 * MB,
            3 * 86_400,
        ),
        it(
            10,
            "screenshot-2026-11-01.png",
            "img.example.com",
            None,
            Completed,
            Some(2 * MB),
            2 * MB,
            5 * 86_400,
        ),
    ];
    items[7].last_error = Some("HTTP 410 Gone".into());
    items[6].checksum =
        Some("sha-256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08".into());
    items[1].queue = Some(QueueId(3));
    let progress = vec![
        progress(3, 210 * MB, 0.24, 16, 892e3),
        progress(4, 181 * MB, 0.37, 16, 1.75e6),
        progress(5, 6_100 * MB, 0.34, 16, 2.46e6),
    ];
    let mut s = snapshot(items, progress);
    s.queues[0].running = true;
    s.queues.push(queue(2, "sync", QueueKind::Sync, true));
    let mut nightly = queue(3, "nightly", QueueKind::Download, false);
    nightly.schedule = Some(Schedule {
        start: Some((time(23, 30, 0, 0), Days::Weekdays(0b001_1111))),
        stop: Some(time(7, 0, 0, 0)),
        sync_every: None,
    });
    nightly.max_parallel = 2;
    nightly.retry_cap = Some(5);
    nightly.items = vec![ItemId(2)];
    nightly.next_start_unix = Some(now + 3 * 3600);
    s.queues.push(nightly);
    s.queues[0].items = s
        .items
        .iter()
        .filter(|i| i.queue == Some(QueueId(1)) && i.status != ItemStatus::Completed)
        .map(|i| i.id)
        .collect();
    s.categories = ["Compressed", "Documents", "Music", "Video", "Programs"]
        .into_iter()
        .map(|n| CategoryView {
            name: n.into(),
            extensions: vec![],
            folder: None,
        })
        .collect();
    s.info.default_dir = "/home/user/Downloads".into();
    s
}
