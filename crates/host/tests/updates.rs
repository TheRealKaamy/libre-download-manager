//! Looking for updates, against testsrv (loopback only). The signed files
//! in `fixtures/updates/` come from `make.py` there.

use std::sync::Arc;
use std::time::Duration;

use rdm_catalog::Catalog;
use rdm_core::download::Policy;
use rdm_host::updates::UpdateSource;
use rdm_host::{Host, HostConfig};
use rdm_ipc::api::{AppReq, ErrorCode, Event, Reply, SettingsPatch, SettingsReq, UpdateView};
use rdm_testkit::{TmpDir, within};
use rdm_testsrv::TestServer;

const INFO: &[u8] = include_bytes!("fixtures/updates/update.json");
const SIG: &[u8] = include_bytes!("fixtures/updates/update.json.minisig");
const KEY: &str = include_str!("fixtures/updates/test-key.pub");
const OTHER_KEY: &str = include_str!("fixtures/updates/other-key.pub");

/// A host that looks for updates at testsrv: `first` after the start, then
/// every hour.
async fn host(
    dir: &TmpDir,
    srv: &TestServer,
    current: &str,
    key: &str,
    first: Duration,
) -> Arc<Host> {
    let mut cfg = HostConfig::new(dir.to_path_buf(), Policy::default());
    cfg.updates = Some(UpdateSource {
        url: srv.url("/blob/update.json").parse().unwrap(),
        public_key: key.into(),
        current: current.into(),
        first,
        every: Duration::from_secs(3600),
    });
    Host::start(Arc::new(Catalog::open_in_memory().unwrap()), cfg)
        .await
        .unwrap()
}

/// A server with the signed `update.json` of version 0.2.0.
async fn server() -> TestServer {
    let srv = TestServer::start().await.unwrap();
    srv.put("update.json", INFO);
    srv.put("update.json.minisig", SIG);
    srv
}

async fn check(h: &Arc<Host>) -> Result<Option<UpdateView>, rdm_ipc::api::ApiError> {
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

/// Soon after the start the host finds the newer version by itself, tells
/// every client, and keeps it in the snapshot. Skipping hides it; a check by
/// hand still finds it.
#[tokio::test(flavor = "multi_thread")]
async fn a_signed_newer_version_is_found_and_can_be_skipped() {
    let srv = server().await;
    let dir = TmpDir::new("rdm-upd-", "found");
    let h = host(&dir, &srv, "0.1.0", KEY, Duration::from_millis(50)).await;
    let mut rx = h.subscribe();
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

/// The running version or an older one isn't offered.
#[tokio::test(flavor = "multi_thread")]
async fn the_same_version_is_not_offered() {
    let srv = server().await;
    let dir = TmpDir::new("rdm-upd-", "same");
    let h = host(&dir, &srv, "0.2.0", KEY, Duration::from_secs(3600)).await;
    assert_eq!(check(&h).await.unwrap(), None);
    dir.remove();
}

/// A changed file, a signature by another key, or no signature: nothing is
/// offered, and a check by hand says why.
#[tokio::test(flavor = "multi_thread")]
async fn without_the_right_signature_nothing_is_offered() {
    let srv = server().await;
    let dir = TmpDir::new("rdm-upd-", "unsigned");
    let h = host(&dir, &srv, "0.1.0", KEY, Duration::from_secs(3600)).await;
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
    let other = host(&dir, &srv, "0.1.0", OTHER_KEY, Duration::from_secs(3600)).await;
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
    let dir = TmpDir::new("rdm-upd-", "off");
    let h = host(&dir, &srv, "0.1.0", KEY, Duration::from_millis(300)).await;
    let off = SettingsPatch {
        check_updates: Some(false),
        ..SettingsPatch::default()
    };
    h.handle(SettingsReq::Update(Box::new(off))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    // A check would have found 0.2.0 (signed and newer).
    assert_eq!(offered(&h).await, None);
    dir.remove();
}

/// A host without an update source (headless, distro packages) refuses a
/// check, in words for the user.
#[tokio::test(flavor = "multi_thread")]
async fn a_host_without_a_source_refuses_to_check() {
    let dir = TmpDir::new("rdm-upd-", "none");
    let cfg = HostConfig::new(dir.to_path_buf(), Policy::default());
    let h = Host::start(Arc::new(Catalog::open_in_memory().unwrap()), cfg)
        .await
        .unwrap();
    assert_eq!(check(&h).await.unwrap_err().code, ErrorCode::Unsupported);
    dir.remove();
}
