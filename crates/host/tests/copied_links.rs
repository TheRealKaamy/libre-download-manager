//! Offering to download links the user copied. The clipboard here is a string
//! in the test, never the computer's own.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use ldm_catalog::Catalog;
use ldm_core::download::Policy;
use ldm_host::desktop::{self, UiMsg};
use ldm_host::{Host, HostConfig, clip};
use ldm_ipc::api::{
    AddRequest, AppReq, Event, EventMsg, ItemReq, Settings, SettingsPatch, SettingsReq,
};
use ldm_model::settings::CopiedLinks;
use ldm_testkit::{TmpDir, within};
use tokio::sync::broadcast;

const ISO: &str = "https://files.example.org/linux.iso";
const ZIP: &str = "https://files.example.org/tools.zip";

async fn host(dir: &TmpDir) -> Arc<Host> {
    let catalog = Arc::new(Catalog::open_in_memory().unwrap());
    let cfg = HostConfig::new(dir.to_path_buf(), Policy::default());
    Host::start(catalog, cfg).await.unwrap()
}

async fn choose(h: &Arc<Host>, c: CopiedLinks) {
    let mut s = Settings::default();
    s.set_copied_links(c);
    let patch = SettingsPatch {
        clipboard_watch: Some(s.clipboard_watch),
        clipboard_anywhere: Some(s.clipboard_anywhere),
        ..SettingsPatch::default()
    };
    h.handle(SettingsReq::Update(Box::new(patch)))
        .await
        .unwrap();
}

/// A clipboard the host follows.
#[derive(Clone, Default)]
struct Clip {
    text: Arc<Mutex<Option<String>>>,
    reads: Arc<AtomicUsize>,
}

impl Clip {
    fn follow(h: &Arc<Host>) -> Self {
        let clip = Self::default();
        let c = clip.clone();
        let read = move || {
            c.reads.fetch_add(1, Ordering::SeqCst);
            c.text.lock().unwrap().clone()
        };
        clip::watch_reader(h.clone(), &tokio::runtime::Handle::current(), read);
        clip
    }

    fn copy(&self, text: &str) {
        *self.text.lock().unwrap() = Some(text.into());
    }

    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

/// The links the host offers next.
async fn offered(rx: &mut broadcast::Receiver<EventMsg>) -> Vec<String> {
    within(async {
        loop {
            if let Event::LinksCopied(links) = rx.recv().await.unwrap().event {
                return links;
            }
        }
    })
    .await
}

/// Time for something that shouldn't happen to happen.
async fn a_moment() {
    tokio::time::sleep(Duration::from_millis(300)).await;
}

fn nothing_offered(rx: &mut broadcast::Receiver<EventMsg>) -> bool {
    std::iter::from_fn(|| rx.try_recv().ok()).all(|m| !matches!(m.event, Event::LinksCopied(_)))
}

#[tokio::test(flavor = "multi_thread")]
async fn only_new_links_to_files_are_offered() {
    let dir = TmpDir::new("ldm-copied-", "filter");
    let h = host(&dir).await;
    let none: [String; 0] = [];
    let page = "https://www.example.org/news/today";
    assert_eq!(h.clipboard_offer(page).await, none, "a web page");
    // Links already in the list (like LDM's own "Copy address").
    let have = "http://127.0.0.1:9/have.zip";
    h.handle(ItemReq::Add(AddRequest {
        url: have.into(),
        ..AddRequest::default()
    }))
    .await
    .unwrap();
    assert_eq!(h.clipboard_offer(have).await, none, "in the list");
    // Two parts of an archive among other text: both, without the web page.
    let text = "parts:\nhttps://files.example.org/a.part1.rar\n\
                https://files.example.org/a.part2.rar\nhttps://example.org/about";
    let parts = [
        "https://files.example.org/a.part1.rar",
        "https://files.example.org/a.part2.rar",
    ];
    assert_eq!(h.clipboard_offer(text).await, parts);
    let mut rx = h.subscribe();
    h.clipboard_changed("get https://files.example.org/movie.MP4 now")
        .await;
    assert_eq!(
        offered(&mut rx).await,
        ["https://files.example.org/movie.MP4"]
    );
    choose(&h, CopiedLinks::Ignore).await;
    assert_eq!(h.clipboard_offer(text).await, none, "turned off");
    dir.remove();
}

/// The default: LDM doesn't even look at the clipboard until the user is back.
#[tokio::test(flavor = "multi_thread")]
async fn a_copied_link_waits_until_the_user_comes_back() {
    let dir = TmpDir::new("ldm-copied-", "back");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    let clip = Clip::follow(&h);
    clip.copy(ISO);
    a_moment().await;
    assert_eq!(clip.reads(), 0);
    h.handle(AppReq::Focused).await.unwrap();
    assert_eq!(offered(&mut rx).await, [ISO]);
    // Each link is offered once.
    h.handle(AppReq::Focused).await.unwrap();
    a_moment().await;
    assert_eq!(clip.reads(), 2);
    assert!(nothing_offered(&mut rx));
    clip.copy(ZIP);
    h.handle(AppReq::Focused).await.unwrap();
    assert_eq!(offered(&mut rx).await, [ZIP]);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copied_link_is_offered_right_away_if_the_user_wants_that() {
    let dir = TmpDir::new("ldm-copied-", "anywhere");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    let clip = Clip::follow(&h);
    // Chosen while LDM runs.
    choose(&h, CopiedLinks::Anywhere).await;
    within(async {
        while clip.reads() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    clip.copy(ISO);
    assert_eq!(offered(&mut rx).await, [ISO]);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn turned_off_the_clipboard_is_never_read() {
    let dir = TmpDir::new("ldm-copied-", "off");
    let h = host(&dir).await;
    choose(&h, CopiedLinks::Ignore).await;
    let clip = Clip::follow(&h);
    clip.copy(ISO);
    h.handle(AppReq::Focused).await.unwrap();
    a_moment().await;
    assert_eq!(clip.reads(), 0);
    dir.remove();
}

/// With only the tray icon left, a copied link opens LDM only if the user
/// wants links right away.
#[tokio::test(flavor = "multi_thread")]
async fn a_copied_link_opens_a_closed_ldm_only_if_the_user_wants_that() {
    let dir = TmpDir::new("ldm-copied-", "tray");
    let h = host(&dir).await;
    let (tx, rx) = mpsc::channel();
    let closed = Arc::new(AtomicBool::new(false));
    tokio::spawn(desktop::relay(h.clone(), closed, tx));
    a_moment().await;
    h.clipboard_changed(ISO).await;
    a_moment().await;
    assert!(rx.try_recv().is_err());
    choose(&h, CopiedLinks::Anywhere).await;
    h.clipboard_changed(ZIP).await;
    let msg = tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .unwrap();
    let UiMsg::Show { copied, .. } = msg else {
        panic!("not a window: {msg:?}");
    };
    assert_eq!(copied, [ZIP]);
    dir.remove();
}
