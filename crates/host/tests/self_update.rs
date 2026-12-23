//! Installing an update, against testsrv (loopback only). The installer is a
//! stand-in, so nothing is replaced. The signed files in `fixtures/updates/`
//! come from `make.py` there.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use ldm_catalog::Catalog;
use ldm_core::download::Policy;
use ldm_host::updates::{AfterUpdate, Installer, UpdateSource};
use ldm_host::{Host, HostConfig};
use ldm_ipc::api::{
    AddOutcome, AddRequest, ApiError, AppReq, ErrorCode, Event, EventMsg, GlobalLimit, ItemId,
    ItemReq, ItemStatus, QueueId, QueueReq, Reply, SettingsPatch, SettingsReq, Snapshot,
    UpdateStep, UpdateView,
};
use ldm_testkit::{TmpDir, sha256_file, within};
use ldm_testsrv::{TestServer, content};
use tokio::sync::broadcast;

const INFO: &[u8] = include_bytes!("fixtures/updates/update.json");
const SIG: &[u8] = include_bytes!("fixtures/updates/update.json.minisig");
const KEY: &str = include_str!("fixtures/updates/test-key.pub");
/// The size of the package in `update.json`.
const SIZE: u64 = 2 << 20;

/// What the installer answers.
type Answer = Result<Option<PathBuf>, String>;

/// A server with a release, a state folder and a catalog that outlive one LDM.
struct Lab {
    dir: TmpDir,
    srv: TestServer,
    catalog: Arc<Catalog>,
    /// The package in `update.json` that this copy installs.
    package: &'static str,
    /// SHA-256 of every package the installer got.
    installed: Arc<Mutex<Vec<[u8; 32]>>>,
}

impl Lab {
    async fn new(tag: &str) -> Self {
        let srv = TestServer::start().await.unwrap();
        srv.put("update.json", INFO);
        srv.put("update.json.minisig", SIG);
        let catalog = Arc::new(Catalog::open_in_memory().unwrap());
        // Checked today, so it doesn't look by itself.
        let today = jiff::Zoned::now().date();
        let last = serde_json::json!({"day": today, "found": null});
        catalog.set_setting("updates.last_check", &last).unwrap();
        Self {
            dir: TmpDir::new("ldm-selfupd-", tag),
            srv,
            catalog,
            package: "test",
            installed: Arc::default(),
        }
    }

    fn state_dir(&self) -> PathBuf {
        self.dir.join("state")
    }

    fn config(&self, version: &str) -> HostConfig {
        std::fs::create_dir_all(self.state_dir()).unwrap();
        HostConfig {
            state_dir: Some(self.state_dir()),
            updates: Some(UpdateSource {
                url: self.srv.url("/blob/update.json").parse().unwrap(),
                public_key: KEY.into(),
                current: version.into(),
                poll: Duration::from_secs(60),
            }),
            ..HostConfig::new(self.dir.to_path_buf(), Policy::default())
        }
    }

    /// Start LDM `version`, with an installer that answers what `answer` returns.
    async fn start(
        &self,
        version: &str,
        answer: impl Fn() -> Answer + Send + Sync + 'static,
    ) -> Arc<Host> {
        let installed = self.installed.clone();
        let install = move |package: &Path| {
            installed.lock().unwrap().push(sha256_file(package));
            answer()
        };
        let cfg = HostConfig {
            installer: Some(Installer {
                package: self.package.into(),
                install: Arc::new(install),
            }),
            ..self.config(version)
        };
        Host::start(self.catalog.clone(), cfg).await.unwrap()
    }

    fn installs(&self) -> usize {
        self.installed.lock().unwrap().len()
    }

    /// Wait until the package is deleted.
    async fn cleaned_up(&self) {
        let folder = self.state_dir().join("update");
        within(async {
            while folder.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
    }

    /// Add a download and start it: `size` bytes at `rate` bytes a second.
    async fn slow_download(&self, h: &Arc<Host>, name: &str, size: u64, rate: u64) -> ItemId {
        let add = AddRequest {
            url: self
                .srv
                .url(&format!("/file/{name}?size={size}&rate={rate}")),
            start: true,
            ..AddRequest::default()
        };
        let Reply::Added(AddOutcome::Added(id)) = h.handle(ItemReq::Add(add)).await.unwrap() else {
            panic!("not added");
        };
        wait_status(h, id, ItemStatus::Downloading).await;
        id
    }
}

/// The installer answers that the new version is ready to be started.
#[expect(
    clippy::unnecessary_wraps,
    reason = "every installer answers this type"
)]
fn ready() -> Answer {
    Ok(Some("/opt/new/ldm".into()))
}

async fn check(h: &Arc<Host>) -> UpdateView {
    match h.handle(AppReq::CheckUpdates).await.unwrap() {
        Reply::Update(Some(u)) => u,
        other => panic!("no update: {other:?}"),
    }
}

async fn install(h: &Arc<Host>, when_idle: bool) -> Result<Reply, ApiError> {
    h.handle(AppReq::InstallUpdate { when_idle }).await
}

async fn snapshot(h: &Arc<Host>) -> Snapshot {
    let Reply::Snapshot(s) = h.handle(AppReq::Snapshot).await.unwrap() else {
        panic!("not a snapshot");
    };
    *s
}

async fn wait_status(h: &Arc<Host>, id: ItemId, status: ItemStatus) {
    within(async {
        loop {
            let s = snapshot(h).await;
            if s.items.iter().any(|i| i.id == id && i.status == status) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
}

/// The update as the next event shows it, once it fits.
async fn wait_update(
    rx: &mut broadcast::Receiver<EventMsg>,
    fits: impl Fn(&UpdateView) -> bool,
) -> UpdateView {
    within(async {
        loop {
            if let Event::UpdateChanged(u) = rx.recv().await.unwrap().event
                && fits(&u)
            {
                return u;
            }
        }
    })
    .await
}

async fn wait_step(rx: &mut broadcast::Receiver<EventMsg>, step: UpdateStep) -> UpdateView {
    wait_update(rx, |u| u.step == step).await
}

async fn limit(h: &Arc<Host>, rate: Option<u64>) {
    let global_limit = GlobalLimit {
        on: rate.is_some(),
        rate: rate.unwrap_or(1_000_000),
        ..GlobalLimit::default()
    };
    let patch = SettingsPatch {
        global_limit: Some(global_limit),
        ..SettingsPatch::default()
    };
    h.handle(SettingsReq::Update(Box::new(patch)))
        .await
        .unwrap();
}

/// One click: the package is downloaded and checked, the installer gets it, and
/// LDM closes to start the new version, which cleans up.
#[tokio::test(flavor = "multi_thread")]
async fn an_update_is_downloaded_checked_and_installed() {
    let lab = Lab::new("install").await;
    let old = lab.start("0.1.0", ready).await;
    let offer = check(&old).await;
    assert!(offer.can_install);
    assert_eq!((offer.size, offer.step), (Some(SIZE), UpdateStep::Offered));

    let mut rx = old.subscribe();
    install(&old, false).await.unwrap();
    wait_step(&mut rx, UpdateStep::Downloading).await;
    wait_step(&mut rx, UpdateStep::Installing).await;
    within(old.quit_requested()).await;
    let expected = content::sha256(SIZE, 7, 0);
    assert_eq!(*lab.installed.lock().unwrap(), [expected]);
    assert_eq!(old.start_next(), Some("/opt/new/ldm".into()));
    old.shutdown().await;

    let new = lab.start("0.2.0", ready).await;
    let after = new.after_update().await.unwrap();
    let expected = AfterUpdate {
        version: "0.2.0".into(),
        installed: true,
        window: false,
    };
    assert_eq!(after, expected);
    assert_eq!(after.notice().1, "LDM is now version 0.2.0");
    assert_eq!(new.after_update().await, None, "said once");
    assert_eq!(snapshot(&new).await.update, None);
    lab.cleaned_up().await;
    lab.dir.remove();
}

/// A download started by hand and a running queue go on in the new version.
#[tokio::test(flavor = "multi_thread")]
async fn what_ran_continues_after_the_update() {
    let lab = Lab::new("continue").await;
    let old = lab.start("0.1.0", ready).await;
    old.set_window_open(true);
    let by_hand = lab.slow_download(&old, "hand.bin", 8 << 20, 200_000).await;
    let queue = queue_with(&lab, &old).await;
    check(&old).await;
    install(&old, false).await.unwrap();
    within(old.quit_requested()).await;
    old.shutdown().await;
    assert!(old.is_idle());

    let new = lab.start("0.2.0", ready).await;
    assert!(new.is_idle(), "nothing starts before the note is read");
    assert!(new.after_update().await.unwrap().window);
    wait_status(&new, by_hand, ItemStatus::Downloading).await;
    let s = snapshot(&new).await;
    assert!(s.queues.iter().any(|q| q.id == queue && q.running));
    new.shutdown().await;
    lab.dir.remove();
}

/// A new queue that runs, with one slow download in it.
async fn queue_with(lab: &Lab, h: &Arc<Host>) -> QueueId {
    let create = QueueReq::Create {
        name: "Night".into(),
        kind: ldm_ipc::api::QueueKind::Download,
    };
    let Reply::QueueCreated(id) = h.handle(create).await.unwrap() else {
        panic!("no queue");
    };
    let add = AddRequest {
        url: lab.srv.url("/file/queued.bin?size=8MiB&rate=200000"),
        queue: Some(id),
        ..AddRequest::default()
    };
    h.handle(ItemReq::Add(add)).await.unwrap();
    h.handle(QueueReq::Start { id }).await.unwrap();
    within(async {
        while !snapshot(h)
            .await
            .queues
            .iter()
            .any(|q| q.id == id && q.running)
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    id
}

/// "When downloads finish": it is installed once the last one is done.
#[tokio::test(flavor = "multi_thread")]
async fn an_update_can_wait_for_downloads() {
    let lab = Lab::new("wait").await;
    let h = lab.start("0.1.0", ready).await;
    let id = lab.slow_download(&h, "a.bin", 1 << 20, 700_000).await;
    check(&h).await;
    let mut rx = h.subscribe();
    install(&h, true).await.unwrap();
    wait_step(&mut rx, UpdateStep::Waiting).await;
    assert_eq!(lab.installs(), 0);
    wait_status(&h, id, ItemStatus::Completed).await;
    within(h.quit_requested()).await;
    assert_eq!(lab.installs(), 1);
    lab.dir.remove();
}

/// While it waits, the user can still say "now".
#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_update_can_be_installed_now() {
    let lab = Lab::new("now").await;
    let h = lab.start("0.1.0", ready).await;
    let id = lab.slow_download(&h, "a.bin", 8 << 20, 100_000).await;
    check(&h).await;
    let mut rx = h.subscribe();
    install(&h, true).await.unwrap();
    wait_step(&mut rx, UpdateStep::Waiting).await;
    let u = check(&h).await;
    assert_eq!(u.step, UpdateStep::Waiting, "looking again changes nothing");
    install(&h, false).await.unwrap();
    within(h.quit_requested()).await;
    assert_eq!(lab.installs(), 1);
    wait_status(&h, id, ItemStatus::Downloading).await;
    h.shutdown().await;
    lab.dir.remove();
}

/// Downloads that stopped because the network is gone aren't finished.
#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_update_waits_for_the_network_too() {
    let lab = Lab::new("offline").await;
    let old = lab.start("0.1.0", ready).await;
    old.set_online(true).await;
    let id = lab.slow_download(&old, "a.bin", 8 << 20, 100_000).await;
    check(&old).await;
    old.set_online(false).await;
    within(async {
        while !old.is_idle() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let mut rx = old.subscribe();
    install(&old, true).await.unwrap();
    wait_step(&mut rx, UpdateStep::Waiting).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(lab.installs(), 0);
    // Installed without a network, it still continues what was stopped.
    install(&old, false).await.unwrap();
    within(old.quit_requested()).await;
    old.shutdown().await;
    let new = lab.start("0.2.0", ready).await;
    assert!(new.after_update().await.unwrap().installed);
    wait_status(&new, id, ItemStatus::Downloading).await;
    new.shutdown().await;
    lab.dir.remove();
}

/// The package counts against the speed limit, and can be cancelled on its way.
#[tokio::test(flavor = "multi_thread")]
async fn an_update_can_be_cancelled_and_started_again() {
    let lab = Lab::new("cancel").await;
    let h = lab.start("0.1.0", ready).await;
    check(&h).await;
    limit(&h, Some(100_000)).await;
    let mut rx = h.subscribe();
    install(&h, false).await.unwrap();
    // At this speed the package takes 20 seconds.
    let u = wait_update(&mut rx, |u| u.received > 0).await;
    assert_eq!(u.step, UpdateStep::Downloading);
    h.handle(AppReq::CancelUpdate).await.unwrap();
    let u = wait_step(&mut rx, UpdateStep::Offered).await;
    assert_eq!((u.received, u.error), (0, None));
    lab.cleaned_up().await;
    assert_eq!(lab.installs(), 0);

    limit(&h, None).await;
    install(&h, false).await.unwrap();
    within(h.quit_requested()).await;
    assert_eq!(lab.installs(), 1);
    lab.dir.remove();
}

/// The installer can't be stopped halfway. If it says it is done, but this LDM
/// was never closed, the user learns what to do.
#[tokio::test(flavor = "multi_thread")]
async fn installing_cannot_be_cancelled() {
    let lab = Lab::new("busy").await;
    let (done, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let answer = move || {
        wait.lock().unwrap().recv().unwrap();
        Ok(None)
    };
    let h = lab.start("0.1.0", answer).await;
    check(&h).await;
    let mut rx = h.subscribe();
    install(&h, false).await.unwrap();
    wait_step(&mut rx, UpdateStep::Installing).await;
    let e = h.handle(AppReq::CancelUpdate).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Conflict);
    done.send(()).unwrap();
    let u = wait_step(&mut rx, UpdateStep::Failed).await;
    assert!(u.error.unwrap().contains("Quit LDM and open it again"));
    lab.dir.remove();
}

/// A file that isn't the one in the signed `update.json` never gets to the
/// installer.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_package_is_not_installed() {
    let mut lab = Lab::new("wrong").await;
    lab.package = "test-damaged";
    let h = lab.start("0.1.0", ready).await;
    assert!(check(&h).await.can_install);
    let mut rx = h.subscribe();
    install(&h, false).await.unwrap();
    let u = wait_step(&mut rx, UpdateStep::Failed).await;
    let why = "The file LDM got isn't the released one, so it wasn't used.";
    assert_eq!(u.error.as_deref(), Some(why));
    assert_eq!(lab.installs(), 0);
    lab.cleaned_up().await;
    assert_eq!(h.start_next(), None);
    lab.dir.remove();
}

/// The installer's own words reach the user, LDM stays, and trying again works.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_install_can_be_tried_again() {
    let lab = Lab::new("again").await;
    let first = Mutex::new(Some("The disk is full."));
    let answer = move || match first.lock().unwrap().take() {
        Some(why) => Err(why.into()),
        None => ready(),
    };
    let h = lab.start("0.1.0", answer).await;
    check(&h).await;
    let mut rx = h.subscribe();
    install(&h, false).await.unwrap();
    let u = wait_step(&mut rx, UpdateStep::Failed).await;
    assert_eq!(u.error.as_deref(), Some("The disk is full."));
    assert!(!h.is_quitting());
    install(&h, false).await.unwrap();
    let u = wait_step(&mut rx, UpdateStep::Downloading).await;
    assert_eq!(u.error, None);
    within(h.quit_requested()).await;
    assert_eq!(lab.installs(), 2);
    lab.dir.remove();
}

/// The Windows installer closes LDM and can still fail after that. The next
/// start says so, and what ran goes on.
#[tokio::test(flavor = "multi_thread")]
async fn an_update_that_failed_after_ldm_closed_is_reported() {
    let lab = Lab::new("late").await;
    let (_never, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let answer = move || {
        let _ = wait.lock().unwrap().recv();
        Ok(None)
    };
    let h = lab.start("0.1.0", answer).await;
    let id = lab.slow_download(&h, "a.bin", 8 << 20, 100_000).await;
    check(&h).await;
    let mut rx = h.subscribe();
    install(&h, false).await.unwrap();
    wait_step(&mut rx, UpdateStep::Installing).await;
    // The installer runs `libre-download-manager --quit`.
    h.handle(AppReq::Quit).await.unwrap();
    within(h.quit_requested()).await;
    h.shutdown().await;

    let same = lab.start("0.1.0", ready).await;
    let after = same.after_update().await.unwrap();
    assert!(!after.installed);
    assert!(after.notice().1.contains("wasn't installed"));
    wait_status(&same, id, ItemStatus::Downloading).await;
    same.shutdown().await;
    lab.dir.remove();
}

/// Quitting while the package downloads forgets the update: nothing is
/// installed, and the next start has nothing to report.
#[tokio::test(flavor = "multi_thread")]
async fn quitting_during_the_download_stops_the_update() {
    let lab = Lab::new("quit").await;
    let h = lab.start("0.1.0", ready).await;
    check(&h).await;
    limit(&h, Some(100_000)).await;
    let mut rx = h.subscribe();
    install(&h, false).await.unwrap();
    wait_update(&mut rx, |u| u.received > 0).await;
    h.shutdown().await;
    wait_step(&mut rx, UpdateStep::Offered).await;
    assert_eq!((lab.installs(), h.start_next()), (0, None));
    let next = lab.start("0.1.0", ready).await;
    assert_eq!(next.after_update().await, None);
    lab.dir.remove();
}

/// A portable copy offers the release page only, also for an update that an
/// installed copy with the same data found today.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_that_cannot_update_itself_says_so() {
    let lab = Lab::new("portable").await;
    let installed = lab.start("0.1.0", ready).await;
    assert!(check(&installed).await.can_install);
    installed.shutdown().await;

    let cfg = lab.config("0.1.0");
    let portable = Host::start(lab.catalog.clone(), cfg).await.unwrap();
    let stored = within(async {
        loop {
            if let Some(u) = snapshot(&portable).await.update {
                return u;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(!stored.can_install);
    let u = check(&portable).await;
    assert_eq!((u.can_install, u.size), (false, None));
    let e = install(&portable, false).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Unsupported);
    lab.dir.remove();
}

/// Nothing to install yet.
#[tokio::test(flavor = "multi_thread")]
async fn without_an_offer_there_is_nothing_to_install() {
    let lab = Lab::new("nothing").await;
    let h = lab.start("0.1.0", ready).await;
    let e = install(&h, false).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Conflict);
    lab.dir.remove();
}
