//! Looking for updates, against testsrv (loopback only). The signed files
//! in `fixtures/updates/` come from `make.py` there.

use std::sync::Arc;
use std::time::Duration;

use ldm_catalog::Catalog;
use ldm_core::download::Policy;
use ldm_host::updates::UpdateSource;
use ldm_host::{Host, HostConfig};
use ldm_ipc::api::{AppReq, ErrorCode, Event, Reply, SettingsReq, UpdateView};
use ldm_testkit::{TmpDir, within};
use ldm_testsrv::TestServer;

const INFO: &[u8] = include_bytes!("fixtures/updates/update.json");
const SIG: &[u8] = include_bytes!("fixtures/updates/update.json.minisig");
const KEY: &str = include_str!("fixtures/updates/test-key.pub");
const OTHER_KEY: &str = include_str!("fixtures/updates/other-key.pub");

/// The stored record of the last check.
const LAST: &str = "updates.last_check";

fn catalog() -> Arc<Catalog> {
    Arc::new(Catalog::open_in_memory().unwrap())
}

/// A catalog whose last check was today and found nothing, so the host
/// doesn't look by itself.
fn checked_today() -> Arc<Catalog> {
    let c = catalog();
    let day = jiff::Zoned::now().date();
    c.set_setting(LAST, &serde_json::json!({"day": day, "found": null}))
        .unwrap();
    c
}

/// A host that looks for updates at testsrv.
async fn host(
    dir: &TmpDir,
    srv: &TestServer,
    current: &str,
    key: &str,
    catalog: Arc<Catalog>,
) -> Arc<Host> {
    let mut cfg = HostConfig::new(dir.to_path_buf(), Policy::default());
    cfg.updates = Some(UpdateSource {
        url: srv.url("/blob/update.json").parse().unwrap(),
        public_key: key.into(),
        current: current.into(),
        poll: Duration::from_millis(50),
    });
    Host::start(catalog, cfg).await.unwrap()
}

/// Wait until the host offers a newer version.
async fn wait_offered(h: &Arc<Host>) -> UpdateView {
    within(async {
        loop {
            if let Some(u) = offered(h).await {
                return u;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
}

/// A server with the signed `update.json` of version 0.2.0.
async fn server() -> TestServer {
    let srv = TestServer::start().await.unwrap();
    srv.put("update.json", INFO);
    srv.put("update.json.minisig", SIG);
    srv
}

async fn check(h: &Arc<Host>) -> Result<Option<UpdateView>, ldm_ipc::api::ApiError> {
    h.handle(AppReq::CheckUpdates).await.map(|r| match r {
        Reply::Update(u) => u,
        other => panic!("unexpected {other:?}"),
    })
}

async fn offered(h: &Arc<Host>) -> Option<UpdateView> {
    let Reply::Snapshot(s) = h.handle(AppReq::Snapshot).await.unwrap() else {
        panic!()
    };
    s.update
}

/// Right after the start the host finds the newer version by itself, tells
/// every client, and keeps it in the snapshot. Skipping hides it; a check by
/// hand still finds it.
#[tokio::test(flavor = "multi_thread")]
async fn a_signed_newer_version_is_found_and_can_be_skipped() {
    let srv = server().await;
    let dir = TmpDir::new("ldm-upd-", "found");
    // The server has nothing at first, so the event can't come before the
    // subscription. The host tries again until it gets an answer.
    srv.unput("update.json");
    let h = host(&dir, &srv, "0.1.0", KEY, catalog()).await;
    let mut rx = h.subscribe();
    srv.put("update.json", INFO);
    let found = within(async {
        loop {
            if let Event::UpdateAvailable(u) = rx.recv().await.unwrap().event {
                return u;
            }
        }
    })
    .await;
    assert_eq!(found.version, "0.2.0");
    assert_eq!(found.summary.len(), 2);
    assert_eq!(
        found.notes,
        srv.url("/blob/notes.html"),
        "relative to update.json"
    );
    assert!(!found.can_install);
    assert_eq!(offered(&h).await, Some(found.clone()));

    h.handle(AppReq::SkipUpdate {
        version: "0.2.0".into(),
    })
    .await
    .unwrap();
    assert_eq!(offered(&h).await, None);
    let Reply::Settings(s) = h.handle(SettingsReq::Get).await.unwrap() else {
        panic!()
    };
    assert_eq!(s.skip_version, "0.2.0", "kept for the next start");
    assert_eq!(
        check(&h).await.unwrap(),
        Some(found),
        "a check by hand ignores the skip"
    );
    dir.remove();
}

/// Another start on the same day doesn't look again, but still offers what
/// the first one found. On the next day it looks again.
#[tokio::test(flavor = "multi_thread")]
async fn it_looks_once_a_day_across_starts() {
    let srv = server().await;
    let dir = TmpDir::new("ldm-upd-", "daily");
    let c = catalog();
    let first = host(&dir, &srv, "0.1.0", KEY, c.clone()).await;
    let found = wait_offered(&first).await;

    // The server has nothing now: only the stored answer can be offered.
    srv.unput("update.json");
    let again = host(&dir, &srv, "0.1.0", KEY, c.clone()).await;
    assert_eq!(wait_offered(&again).await, found);
    let updated = host(&dir, &srv, "0.2.0", KEY, c).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(offered(&updated).await, None, "it is that version now");

    // Checked today, nothing found: a newer version waits until tomorrow.
    srv.put("update.json", INFO);
    let today = host(&dir, &srv, "0.1.0", KEY, checked_today()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(offered(&today).await, None);

    // Checked on an earlier day: it looks right away.
    let c = catalog();
    c.set_setting(
        LAST,
        &serde_json::json!({"day": "2020-01-01", "found": null}),
    )
    .unwrap();
    let later = host(&dir, &srv, "0.1.0", KEY, c).await;
    assert_eq!(wait_offered(&later).await, found);
    dir.remove();
}

/// The running version or an older one isn't offered.
#[tokio::test(flavor = "multi_thread")]
async fn the_same_version_is_not_offered() {
    let srv = server().await;
    let dir = TmpDir::new("ldm-upd-", "same");
    let h = host(&dir, &srv, "0.2.0", KEY, checked_today()).await;
    assert_eq!(check(&h).await.unwrap(), None);
    dir.remove();
}

/// A changed file, a signature by another key, or no signature: nothing is
/// offered, and a check by hand says why.
#[tokio::test(flavor = "multi_thread")]
async fn without_the_right_signature_nothing_is_offered() {
    let srv = server().await;
    let dir = TmpDir::new("ldm-upd-", "unsigned");
    let h = host(&dir, &srv, "0.1.0", KEY, checked_today()).await;
    let changed = String::from_utf8_lossy(INFO).replace("0.2.0", "9.9.0");
    srv.put("update.json", changed.into_bytes());
    let e = check(&h).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Network);
    assert!(e.message.contains("signature doesn't match"), "{e:?}");
    assert_eq!(offered(&h).await, None);

    srv.put("update.json", INFO);
    srv.unput("update.json.minisig");
    assert!(check(&h).await.is_err());

    srv.put("update.json.minisig", SIG);
    let other = host(&dir, &srv, "0.1.0", OTHER_KEY, checked_today()).await;
    assert!(
        check(&other).await.is_err(),
        "signed by a key it doesn't trust"
    );
    assert_eq!(offered(&other).await, None);
    dir.remove();
}

/// With "Check for updates" off, the host doesn't look by itself.
#[tokio::test(flavor = "multi_thread")]
async fn turned_off_it_doesnt_look() {
    let srv = server().await;
    let dir = TmpDir::new("ldm-upd-", "off");
    let c = catalog();
    c.set_setting("updates.check", &false).unwrap();
    let h = host(&dir, &srv, "0.1.0", KEY, c).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    // A check would have found 0.2.0 (signed and newer).
    assert_eq!(offered(&h).await, None);
    dir.remove();
}

/// A host without an update source (headless, distro packages) refuses a
/// check, in words for the user.
#[tokio::test(flavor = "multi_thread")]
async fn a_host_without_a_source_refuses_to_check() {
    let dir = TmpDir::new("ldm-upd-", "none");
    let cfg = HostConfig::new(dir.to_path_buf(), Policy::default());
    let h = Host::start(Arc::new(Catalog::open_in_memory().unwrap()), cfg)
        .await
        .unwrap();
    assert_eq!(check(&h).await.unwrap_err().code, ErrorCode::Unsupported);
    dir.remove();
}
