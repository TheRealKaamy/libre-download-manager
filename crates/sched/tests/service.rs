//! Queue service against testsrv (loopback only).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rdm_catalog::Catalog;
use rdm_catalog::queues::{ItemStatus, NewItem};
use rdm_core::storage::remove_tree_within;
use rdm_model::{ChecksumSource, ItemId};
use rdm_sched::actions::CompletionAction;
use rdm_sched::quota::Quota;
use rdm_sched::service::{QUOTA_KEY, RunOptions, RunSummary, run_queue};
use rdm_testsrv::TestServer;
use tokio::sync::watch;

fn tmpdir(tag: &str) -> TmpDir {
    let d = std::env::temp_dir().join(format!("rdm-sched-{tag}-{}", std::process::id()));
    remove_tree_within(&d, &std::env::temp_dir(), "rdm-sched-").unwrap();
    std::fs::create_dir_all(&d).unwrap();
    TmpDir {
        path: d,
        root: std::env::temp_dir(),
        prefix: "rdm-sched-",
    }
}

/// A test's temp folder: removed when the test ends, also when it fails (a panic
/// unwinds through `Drop`), so test runs never pile up files in the temp folder.
struct TmpDir {
    path: PathBuf,
    root: PathBuf,
    prefix: &'static str,
}

impl std::ops::Deref for TmpDir {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.path
    }
}

// Prints as the path itself (tests build journal keys from `{dir:?}`).
impl std::fmt::Debug for TmpDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.path.fmt(f)
    }
}

impl AsRef<std::path::Path> for TmpDir {
    fn as_ref(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = rdm_core::storage::remove_tree_within(&self.path, &self.root, self.prefix);
    }
}

fn add(c: &Catalog, queue: &str, url: String, dir: &std::path::Path) -> ItemId {
    let key = format!("test|{url}");
    let id = c
        .add_item(
            &NewItem {
                url,
                dest_dir: dir.to_path_buf(),
                file_name: None,
                headers: vec![],
                description: None,
                category: None,
                overwrite: false,
            },
            &key,
        )
        .unwrap();
    let q = c.queue_by_name(queue).unwrap().unwrap();
    c.enqueue(q.id, id).unwrap();
    id
}

async fn run(
    c: &Arc<Catalog>,
    queue: &str,
    opts: RunOptions,
    stop_after: Option<Duration>,
) -> RunSummary {
    let (tx, rx) = watch::channel(false);
    if let Some(d) = stop_after {
        tokio::spawn(async move {
            tokio::time::sleep(d).await;
            let _ = tx.send(true);
        });
    } else {
        std::mem::forget(tx);
    }
    tokio::time::timeout(
        Duration::from_secs(60),
        run_queue(c.clone(), queue, opts, rx),
    )
    .await
    .expect("queue run hung")
    .unwrap()
}

fn status(c: &Catalog, id: ItemId) -> ItemStatus {
    c.item(id).unwrap().unwrap().status
}

#[tokio::test(flavor = "multi_thread")]
async fn queue_runs_retries_and_reports_actions() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("mixed");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    let mut q = c.queue_by_name("main").unwrap().unwrap();
    q.max_parallel = 2;
    q.actions_json = serde_json::to_string(&vec![
        CompletionAction::RunProgram {
            program: "/bin/true".into(),
            args: vec![],
        },
        CompletionAction::Shutdown { force: false },
    ])
    .unwrap();
    c.update_queue(&q).unwrap();
    let a = add(&c, "main", srv.url("/file/a.bin?size=1MiB"), &dir);
    let gone = add(&c, "main", srv.url("/file/g.bin?status=404"), &dir);
    let flaky = add(
        &c,
        "main",
        srv.url("/file/f.bin?size=1MiB&fail_first=1"),
        &dir,
    );
    let b = add(&c, "main", srv.url("/file/b.bin?size=1MiB"), &dir);
    let s = run(&c, "main", RunOptions::default(), None).await;
    assert!(s.finished_naturally, "{s:?}");
    assert_eq!(status(&c, a), ItemStatus::Completed);
    assert_eq!(status(&c, b), ItemStatus::Completed);
    assert_eq!(
        status(&c, flaky),
        ItemStatus::Completed,
        "transient failure retried at the end of the queue"
    );
    assert_eq!(status(&c, gone), ItemStatus::Failed);
    assert_eq!(s.failed.len(), 1);
    assert_eq!(s.actions.immediate.len(), 1);
    assert!(
        s.actions.power.is_some(),
        "power actions are planned (with a grace period), not executed"
    );
    assert!(dir.join("a.bin").exists() && dir.join("f.bin").exists());
    // Completed items left the download queue.
    assert_eq!(c.queue_items(q.id).unwrap(), vec![gone]);
    remove_tree_within(&dir, &std::env::temp_dir(), "rdm-sched-").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_stop_pauses_without_actions_and_resumes() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("stop");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    let mut q = c.queue_by_name("main").unwrap().unwrap();
    q.actions_json = serde_json::to_string(&vec![CompletionAction::ExitApp]).unwrap();
    c.update_queue(&q).unwrap();
    let id = add(
        &c,
        "main",
        srv.url("/file/slow.bin?size=4MiB&rate=500kB"),
        &dir,
    );
    let s = run(
        &c,
        "main",
        RunOptions::default(),
        Some(Duration::from_millis(700)),
    )
    .await;
    assert!(!s.finished_naturally);
    assert!(
        s.actions.immediate.is_empty() && s.actions.power.is_none(),
        "no actions after a manual stop"
    );
    assert_eq!(status(&c, id), ItemStatus::Paused);
    let s = run(&c, "main", RunOptions::default(), None).await;
    assert!(s.finished_naturally);
    assert_eq!(status(&c, id), ItemStatus::Completed);
    assert_eq!(s.actions.immediate, vec![CompletionAction::ExitApp]);
    remove_tree_within(&dir, &std::env::temp_dir(), "rdm-sched-").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn scheduled_stop_time() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("sched");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    let id = add(
        &c,
        "main",
        srv.url("/file/s.bin?size=4MiB&rate=500kB"),
        &dir,
    );
    let opts = RunOptions {
        stop_at: Some(Instant::now() + Duration::from_millis(600)),
        ..RunOptions::default()
    };
    let s = run(&c, "main", opts, None).await;
    assert!(
        s.stopped
            .as_deref()
            .is_some_and(|r| r.contains("scheduled")),
        "{s:?}"
    );
    assert_eq!(status(&c, id), ItemStatus::Paused);
    remove_tree_within(&dir, &std::env::temp_dir(), "rdm-sched-").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn quota_pauses_the_queue() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("quota");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    c.set_setting(
        QUOTA_KEY,
        &Quota {
            limit_bytes: 3 << 20,
            window_secs: 3600,
        },
    )
    .unwrap();
    let mut q = c.queue_by_name("main").unwrap().unwrap();
    q.max_parallel = 1;
    c.update_queue(&q).unwrap();
    let ids: Vec<ItemId> = (0..4)
        .map(|i| {
            add(
                &c,
                "main",
                srv.url(&format!("/file/q{i}.bin?size=2MiB&rate=4MB")),
                &dir,
            )
        })
        .collect();
    let opts = RunOptions {
        max_quota_wait: Some(Duration::from_secs(5)),
        ..RunOptions::default()
    };
    let s = run(&c, "main", opts, None).await;
    assert!(
        s.stopped
            .as_deref()
            .is_some_and(|r| r.contains("download limit")),
        "{s:?}"
    );
    let done = ids
        .iter()
        .filter(|i| status(&c, **i) == ItemStatus::Completed)
        .count();
    assert!(
        (1..4).contains(&done),
        "quota should stop the queue part-way ({done} done)"
    );
    let w: Option<rdm_sched::quota::QuotaWindow> =
        c.setting(rdm_sched::service::QUOTA_WINDOW_KEY).unwrap();
    assert!(w.is_some(), "window persisted");
    remove_tree_within(&dir, &std::env::temp_dir(), "rdm-sched-").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_queue_redownloads_only_changed_files() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("sync");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    let a = add(&c, "sync", srv.url("/file/sa.bin?size=512KiB"), &dir);
    let b = add(&c, "sync", srv.url("/file/sb.bin?size=512KiB"), &dir);
    let s = run(&c, "sync", RunOptions::default(), None).await;
    assert_eq!(s.completed.len(), 2);
    let s = run(&c, "sync", RunOptions::default(), None).await;
    assert_eq!((s.completed.len(), s.unchanged.len()), (0, 2), "{s:?}");
    srv.bump("sb.bin");
    let s = run(&c, "sync", RunOptions::default(), None).await;
    assert_eq!((s.completed, s.unchanged), (vec![b], vec![a]));
    let body = std::fs::read(dir.join("sb.bin")).unwrap();
    assert_eq!(
        body,
        rdm_testsrv::content::bytes(0, 1, 0, 512 << 10),
        "file replaced with the new version"
    );
    assert!(
        !dir.join("sb (1).bin").exists(),
        "sync replaces its own file instead of numbering"
    );
    assert_eq!(
        c.queue_items(c.queue_by_name("sync").unwrap().unwrap().id)
            .unwrap(),
        vec![a, b],
        "sync items stay"
    );
    remove_tree_within(&dir, &std::env::temp_dir(), "rdm-sched-").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_the_limit_off_releases_a_blocked_queue() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("quota-off");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    c.set_setting(
        QUOTA_KEY,
        &Quota {
            limit_bytes: 1 << 20,
            window_secs: 3600,
        },
    )
    .unwrap();
    let mut q = c.queue_by_name("main").unwrap().unwrap();
    q.max_parallel = 1;
    c.update_queue(&q).unwrap();
    let ids: Vec<ItemId> = (0..3)
        .map(|i| {
            add(
                &c,
                "main",
                srv.url(&format!("/file/qo{i}.bin?size=1MiB&rate=4MB")),
                &dir,
            )
        })
        .collect();
    // With the limit left on, the queue would sit blocked for an hour.
    let c2 = c.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        c2.set_setting(QUOTA_KEY, &Option::<Quota>::None).unwrap();
    });
    let s = run(&c, "main", RunOptions::default(), None).await;
    assert!(s.finished_naturally, "{s:?}");
    for id in ids {
        assert_eq!(status(&c, id), ItemStatus::Completed);
    }
    remove_tree_within(&dir, &std::env::temp_dir(), "rdm-sched-").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn resumed_bytes_are_not_counted_against_the_limit_again() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("quota-resume");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    let id = add(
        &c,
        "main",
        // Throttled across all connections: ~2 s in total.
        srv.url("/file/qr.bin?size=3MiB&agg_rate=1500000&id=qresume"),
        &dir,
    );
    // First run without a limit, stopped part-way.
    let s = run(
        &c,
        "main",
        RunOptions::default(),
        Some(Duration::from_millis(1000)),
    )
    .await;
    assert!(s.stopped.is_some(), "{s:?}");
    assert_eq!(status(&c, id), ItemStatus::Paused);
    // The first run's bytes sit in the window (kept in case a limit is turned on).
    // Start clean, then resume under a limit the rest fits in but the file doesn't:
    // counting the bytes already on disk again would block the queue.
    c.set_setting(
        rdm_sched::service::QUOTA_WINDOW_KEY,
        &rdm_sched::quota::QuotaWindow::default(),
    )
    .unwrap();
    c.set_setting(
        QUOTA_KEY,
        &Quota {
            limit_bytes: 5 << 19, // 2.5 MiB
            window_secs: 3600,
        },
    )
    .unwrap();
    c.set_item_status(id, ItemStatus::Queued, None).unwrap();
    let opts = RunOptions {
        max_quota_wait: Some(Duration::from_secs(5)),
        ..RunOptions::default()
    };
    let s = run(&c, "main", opts, None).await;
    assert!(s.finished_naturally, "{s:?}");
    assert_eq!(status(&c, id), ItemStatus::Completed);
    remove_tree_within(&dir, &std::env::temp_dir(), "rdm-sched-").unwrap();
}

/// A checksum the server sent is recorded (with where it came from) once the file
/// matched it. When the file changes on the server, a sync downloads it again and
/// checks it against the server's *new* checksum: the stored one is only a record,
/// never used as if the user had typed it.
#[tokio::test(flavor = "multi_thread")]
async fn a_servers_checksum_is_recorded_and_a_changed_file_is_checked_against_the_new_one() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("sync-sum");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    let id = add(
        &c,
        "sync",
        srv.url("/file/ss.bin?size=512KiB&seed=4&digest=1"),
        &dir,
    );
    let s = run(&c, "sync", RunOptions::default(), None).await;
    assert_eq!(s.completed, vec![id]);
    let it = c.item(id).unwrap().unwrap();
    let v0 = rdm_core::proto::stored_checksum(
        rdm_core::proto::DigestAlgo::Sha256,
        &rdm_testsrv::content::sha256(512 << 10, 4, 0),
    );
    assert_eq!(it.checksum.as_deref(), Some(v0.as_str()));
    assert_eq!(it.checksum_source, Some(ChecksumSource::Server));
    assert_eq!(it.verified, Some(true));

    srv.bump("ss.bin");
    let s = run(&c, "sync", RunOptions::default(), None).await;
    assert_eq!(s.completed, vec![id], "{s:?}");
    let it = c.item(id).unwrap().unwrap();
    let v1 = rdm_core::proto::stored_checksum(
        rdm_core::proto::DigestAlgo::Sha256,
        &rdm_testsrv::content::sha256(512 << 10, 4, 1),
    );
    assert_eq!(
        it.checksum.as_deref(),
        Some(v1.as_str()),
        "the new checksum"
    );
    assert_eq!(it.verified, Some(true));

    // A checksum the user sets is theirs: a later server checksum doesn't replace it.
    c.set_item_checksum(id, Some(&v1)).unwrap();
    c.set_item_server_checksum(id, &v0, ChecksumSource::Server)
        .unwrap();
    let it = c.item(id).unwrap().unwrap();
    assert_eq!(it.checksum.as_deref(), Some(v1.as_str()));
    assert_eq!(it.checksum_source, None);
    remove_tree_within(&dir, &std::env::temp_dir(), "rdm-sched-").unwrap();
}
