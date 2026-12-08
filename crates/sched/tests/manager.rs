//! Download manager against testsrv (loopback only): global cap, no double runs, stops.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rdm_catalog::Catalog;
use rdm_catalog::queues::{Item, ItemStatus, NewItem};
use rdm_core::download::Policy;
use rdm_core::storage::remove_tree_within;
use rdm_model::ItemId;
use rdm_sched::manager::{Done, Manager, Origin};
use rdm_sched::queue::{ItemOutcome, QueueKind};
use rdm_sched::service::{RunOptions, run_queue};
use rdm_testsrv::TestServer;
use tokio::sync::watch;

fn tmpdir(tag: &str) -> TmpDir {
    let d = std::env::temp_dir().join(format!("rdm-mgr-{tag}-{}", std::process::id()));
    remove_tree_within(&d, &std::env::temp_dir(), "rdm-mgr-").unwrap();
    std::fs::create_dir_all(&d).unwrap();
    TmpDir {
        path: d,
        root: std::env::temp_dir(),
        prefix: "rdm-mgr-",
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

fn item(c: &Catalog, url: String, dir: &std::path::Path) -> Item {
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
    c.item(id).unwrap().unwrap()
}

fn policy() -> Policy {
    Policy {
        max_attempts: 1,
        ..Policy::default()
    }
}

async fn within<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), f)
        .await
        .expect("timed out")
}

#[tokio::test(flavor = "multi_thread")]
async fn global_cap_holds_back_the_second_download() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("cap");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    let m = Manager::new(c.clone(), 1);
    // ~0.5 s each at 1 MB/s.
    let a = item(&c, srv.url("/file/a.bin?size=512KiB&rate=1MB"), &dir);
    let b = item(&c, srv.url("/file/b.bin?size=64KiB"), &dir);
    let ha = m.start(a.clone(), QueueKind::Download, &policy(), Origin::Manual);
    within(ha.has_slot.clone().wait_for(|s| *s)).await.unwrap();
    let hb = m.start(b.clone(), QueueKind::Download, &policy(), Origin::Manual);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !*hb.has_slot.borrow(),
        "second download must wait for a slot"
    );
    assert_eq!(c.item(b.id).unwrap().unwrap().status, ItemStatus::Queued);

    assert_eq!(
        within(ha.finished()).await,
        Done::Finished(ItemOutcome::Completed, None)
    );
    assert_eq!(
        within(hb.finished()).await,
        Done::Finished(ItemOutcome::Completed, None)
    );
    assert_eq!(c.item(a.id).unwrap().unwrap().status, ItemStatus::Completed);
    assert_eq!(c.item(b.id).unwrap().unwrap().status, ItemStatus::Completed);
    assert_eq!(m.running_ids(), [] as [ItemId; 0]);
    remove_tree_within(&dir, &std::env::temp_dir(), "rdm-mgr-").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn second_start_joins_the_running_download() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("join");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    let m = Manager::new(c.clone(), 4);
    let a = item(&c, srv.url("/file/j.bin?size=512KiB&rate=2MB"), &dir);
    let mut events = m.subscribe();
    let h1 = m.start(a.clone(), QueueKind::Download, &policy(), Origin::Manual);
    let h2 = m.start(a.clone(), QueueKind::Download, &policy(), Origin::Queue);
    assert_eq!(h2.origin, Origin::Manual, "joined the existing run");
    let (d1, d2) = within(async { tokio::join!(h1.finished(), h2.finished()) }).await;
    assert_eq!(d1, d2);
    let mut starts = 0;
    while let Ok(e) = events.try_recv() {
        if matches!(e, rdm_sched::manager::ManagerEvent::Started { .. }) {
            starts += 1;
        }
    }
    assert_eq!(starts, 1, "the item ran once");
    // Exactly one file, no numbered copy.
    let files: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
    assert_eq!(files.len(), 1);
    remove_tree_within(&dir, &std::env::temp_dir(), "rdm-mgr-").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_while_waiting_for_a_slot_pauses() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("wait");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    let m = Manager::new(c.clone(), 1);
    let a = item(&c, srv.url("/file/w1.bin?size=1MiB&rate=1MB"), &dir);
    let b = item(&c, srv.url("/file/w2.bin?size=64KiB"), &dir);
    let ha = m.start(a.clone(), QueueKind::Download, &policy(), Origin::Manual);
    within(ha.has_slot.clone().wait_for(|s| *s)).await.unwrap();
    let hb = m.start(b.clone(), QueueKind::Download, &policy(), Origin::Manual);
    assert!(m.stop(b.id));
    assert_eq!(
        within(hb.finished()).await,
        Done::Finished(ItemOutcome::Paused, None)
    );
    assert_eq!(c.item(b.id).unwrap().unwrap().status, ItemStatus::Paused);
    m.stop_all();
    assert_eq!(
        within(ha.finished()).await,
        Done::Finished(ItemOutcome::Paused, None)
    );
    remove_tree_within(&dir, &std::env::temp_dir(), "rdm-mgr-").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn queue_respects_shared_cap() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("queue");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    let m = Manager::new(c.clone(), 1);
    let main = c.queue_by_name("main").unwrap().unwrap();
    let mut q = main.clone();
    q.max_parallel = 3;
    c.update_queue(&q).unwrap();
    let ids: Vec<ItemId> = (0..3)
        .map(|n| {
            let it = item(
                &c,
                srv.url(&format!("/file/q{n}.bin?size=128KiB&rate=1MB")),
                &dir,
            );
            c.enqueue(main.id, it.id).unwrap();
            it.id
        })
        .collect();
    let mut events = m.subscribe();
    let (_tx, rx) = watch::channel(false);
    let opts = RunOptions {
        manager: Some(m.clone()),
        ..RunOptions::default()
    };
    let run = tokio::spawn(run_queue(c.clone(), "main", opts, rx));
    // Never more than one active at a time.
    let mut active = 0i32;
    let mut peak = 0i32;
    let mut finished = 0;
    while finished < 3 {
        match within(events.recv()).await.unwrap() {
            rdm_sched::manager::ManagerEvent::Active { .. } => {
                active += 1;
                peak = peak.max(active);
            }
            rdm_sched::manager::ManagerEvent::Finished { .. } => {
                active -= 1;
                finished += 1;
            }
            _ => {}
        }
    }
    let s = within(run).await.unwrap().unwrap();
    assert_eq!(peak, 1);
    assert_eq!(s.completed.len(), 3);
    for id in ids {
        assert_eq!(c.item(id).unwrap().unwrap().status, ItemStatus::Completed);
    }
    remove_tree_within(&dir, &std::env::temp_dir(), "rdm-mgr-").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn start_while_pausing_runs_again_afterwards() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("again");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    let m = Manager::new(c.clone(), 4);
    let a = item(&c, srv.url("/file/r.bin?size=1MiB&rate=1MB"), &dir);
    let h1 = m.start(a.clone(), QueueKind::Download, &policy(), Origin::Manual);
    within(h1.progress.clone().wait_for(|v| v.received > 0))
        .await
        .unwrap();
    // Pause and resume back to back: the resume must not be swallowed by the run
    // that is still stopping.
    assert!(m.stop(a.id));
    let h2 = m.start(a.clone(), QueueKind::Download, &policy(), Origin::Manual);
    assert_ne!(h1.run, h2.run, "a new run, not the stopping one");
    assert!(!h2.stopping());
    // A third start joins the waiting run.
    let h3 = m.start(a.clone(), QueueKind::Download, &policy(), Origin::Manual);
    assert_eq!(h2.run, h3.run);
    assert_eq!(
        within(h1.finished()).await,
        Done::Finished(ItemOutcome::Paused, None)
    );
    assert_eq!(
        within(h2.finished()).await,
        Done::Finished(ItemOutcome::Completed, None)
    );
    assert_eq!(c.item(a.id).unwrap().unwrap().status, ItemStatus::Completed);
    assert_eq!(m.running_ids(), [] as [ItemId; 0]);
    let files: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
    assert_eq!(files.len(), 1, "one file, no numbered copy");
    remove_tree_within(&dir, &std::env::temp_dir(), "rdm-mgr-").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn pausing_a_waiting_rerun_never_runs_twice() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("twice");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    let m = Manager::new(c.clone(), 4);
    let a = item(&c, srv.url("/file/t.bin?size=1MiB&rate=1MB"), &dir);
    let h1 = m.start(a.clone(), QueueKind::Download, &policy(), Origin::Manual);
    within(h1.progress.clone().wait_for(|v| v.received > 0))
        .await
        .unwrap();
    // pause, resume, pause, resume
    m.stop(a.id);
    let h2 = m.start(a.clone(), QueueKind::Download, &policy(), Origin::Manual);
    m.stop(a.id);
    let h3 = m.start(a.clone(), QueueKind::Download, &policy(), Origin::Manual);
    assert!(h2.stopping() && !h3.stopping());
    assert_eq!(
        within(h2.finished()).await,
        Done::Finished(ItemOutcome::Paused, None)
    );
    assert_eq!(
        within(h3.finished()).await,
        Done::Finished(ItemOutcome::Completed, None)
    );
    assert_eq!(c.item(a.id).unwrap().unwrap().status, ItemStatus::Completed);
    let files: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
    assert_eq!(files.len(), 1);
    remove_tree_within(&dir, &std::env::temp_dir(), "rdm-mgr-").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn status_is_recorded_before_the_end_is_announced() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("order");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    let m = Manager::new(c.clone(), 4);
    // A queue's run too: listeners read the catalog as soon as they hear of the end.
    let a = item(&c, srv.url("/file/o.bin?size=1MiB&rate=1MB"), &dir);
    let mut events = m.subscribe();
    let h = m.start(a.clone(), QueueKind::Download, &policy(), Origin::Queue);
    within(h.progress.clone().wait_for(|v| v.received > 0))
        .await
        .unwrap();
    assert_eq!(
        c.item(a.id).unwrap().unwrap().status,
        ItemStatus::Downloading
    );
    m.stop(a.id);
    within(async {
        loop {
            if let rdm_sched::manager::ManagerEvent::Finished { replaced, .. } =
                events.recv().await.unwrap()
            {
                assert!(!replaced);
                break;
            }
        }
    })
    .await;
    assert_eq!(c.item(a.id).unwrap().unwrap().status, ItemStatus::Paused);
    assert!(!m.is_running(a.id));
    remove_tree_within(&dir, &std::env::temp_dir(), "rdm-mgr-").unwrap();
}
