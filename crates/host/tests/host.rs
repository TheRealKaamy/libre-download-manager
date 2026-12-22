//! `HostCore` against testsrv (loopback only).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ldm_catalog::Catalog;
use ldm_core::download::Policy;
use ldm_host::{Host, HostConfig, LocalClient};
use ldm_ipc::api::{
    AddOutcome, AddRequest, Client, CompletionAction, DuplicateChoice, Event, EventMsg, Incoming,
    ItemId, ItemStatus, Phase, QueueId, Reply, Request,
};
use ldm_ipc::api::{
    AppReq, BrowserReq, GlobalLimit, ItemReq, QueueReq, SettingsPatch, SettingsReq,
};
use ldm_testkit::{TmpDir, within};
use ldm_testsrv::TestServer;
use tokio::sync::broadcast;

fn tmpdir(tag: &str) -> TmpDir {
    TmpDir::new("ldm-host-", tag)
}

async fn host(dir: &std::path::Path) -> Arc<Host> {
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    Host::start(
        c,
        HostConfig::new(
            dir.to_path_buf(),
            Policy {
                max_attempts: 1,
                ..Policy::default()
            },
        ),
    )
    .await
    .unwrap()
}

async fn call(h: &Arc<Host>, r: impl Into<Request>) -> Reply {
    h.handle(r).await.unwrap()
}

async fn add(h: &Arc<Host>, url: String, start: bool, queue: Option<QueueId>) -> ItemId {
    match call(
        h,
        Request::Items(ItemReq::Add(AddRequest {
            url,
            start,
            queue,
            ..AddRequest::default()
        })),
    )
    .await
    {
        Reply::Added(AddOutcome::Added(id)) => id,
        other => panic!("unexpected {other:?}"),
    }
}

async fn status(h: &Arc<Host>, id: ItemId) -> ItemStatus {
    let Reply::Snapshot(s) = call(h, Request::App(AppReq::Snapshot)).await else {
        panic!()
    };
    s.items.iter().find(|i| i.id == id).unwrap().status
}

/// Wait for an event matching `f`.
async fn wait_for(
    rx: &mut broadcast::Receiver<EventMsg>,
    mut f: impl FnMut(&Event) -> bool,
) -> Event {
    within(async {
        loop {
            let m = rx.recv().await.unwrap();
            if f(&m.event) {
                return m.event;
            }
        }
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn add_start_progress_finish() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("basic");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    let id = add(&h, srv.url("/file/a.bin?size=1MiB&rate=2MB"), true, None).await;
    let Event::ItemAdded(v) = wait_for(&mut rx, |e| matches!(e, Event::ItemAdded(_))).await else {
        unreachable!()
    };
    assert_eq!((v.id, v.name.as_str()), (id, "a.bin"));
    let Event::Progress(p) = wait_for(&mut rx, |e| {
        matches!(e, Event::Progress(p) if p.iter().any(|p| p.phase == Phase::Downloading && p.received > 0))
    })
    .await
    else {
        unreachable!()
    };
    assert!(p[0].spans.len() <= 64);
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Finished { id: x, by_queue: false } if *x == id),
    )
    .await;
    let Reply::Snapshot(s) = call(&h, Request::App(AppReq::Snapshot)).await else {
        panic!()
    };
    let it = s.items.iter().find(|i| i.id == id).unwrap();
    assert_eq!(it.status, ItemStatus::Completed);
    assert_eq!((it.total, it.done), (Some(1 << 20), 1 << 20));
    assert!(it.path.as_deref().unwrap().ends_with("a.bin"));
    assert!(s.progress.is_empty(), "nothing runs");
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn duplicates_are_reported_and_resolved() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("dup");
    let h = host(&dir).await;
    let url = srv.url("/file/d.bin?size=64KiB");
    let first = add(&h, url.clone(), false, None).await;
    let req = AddRequest {
        url: url.clone(),
        ..AddRequest::default()
    };
    let Reply::Added(out) = call(&h, Request::Items(ItemReq::Add(req.clone()))).await else {
        panic!()
    };
    assert_eq!(
        out,
        AddOutcome::Duplicate {
            existing: Some(first),
            path_exists: None
        }
    );
    let Reply::Added(out) = call(
        &h,
        Request::Items(ItemReq::Add(AddRequest {
            on_duplicate: Some(DuplicateChoice::ShowExisting),
            ..req.clone()
        })),
    )
    .await
    else {
        panic!()
    };
    assert_eq!(out, AddOutcome::Existing(first));
    let Reply::Added(AddOutcome::Added(second)) = call(
        &h,
        Request::Items(ItemReq::Add(AddRequest {
            on_duplicate: Some(DuplicateChoice::Rename),
            ..req
        })),
    )
    .await
    else {
        panic!()
    };
    assert_ne!(first, second);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_then_resume_completes() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("pause");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    let id = add(&h, srv.url("/file/p.bin?size=2MiB&rate=2MB"), true, None).await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Progress(p) if p.iter().any(|p| p.received > 128 << 10)),
    )
    .await;
    call(&h, Request::Items(ItemReq::Pause { ids: vec![id] })).await;
    wait_for(&mut rx, |e| matches!(e, Event::Idle(x) if *x == id)).await;
    assert_eq!(status(&h, id).await, ItemStatus::Paused);
    let Reply::Snapshot(s) = call(&h, Request::App(AppReq::Snapshot)).await else {
        panic!()
    };
    let it = s.items.iter().find(|i| i.id == id).unwrap();
    assert!(it.done > 0 && it.resumable, "{it:?}");
    call(&h, Request::Items(ItemReq::Start { ids: vec![id] })).await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Finished { id: x, .. } if *x == id),
    )
    .await;
    assert_eq!(status(&h, id).await, ItemStatus::Completed);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn queue_runs_and_paused_item_stays_paused() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("queue");
    let h = host(&dir).await;
    let Reply::Snapshot(s) = call(&h, Request::App(AppReq::Snapshot)).await else {
        panic!()
    };
    let main = s.queues.iter().find(|q| q.name == "main").unwrap().id;
    let mut rx = h.subscribe();
    let slow = add(
        &h,
        // Aggregate throttle: ~8 s in total, so it is still running when paused.
        srv.url("/file/s.bin?size=2MiB&agg_rate=256000&id=slowq"),
        false,
        Some(main),
    )
    .await;
    let fast = add(
        &h,
        srv.url("/file/f.bin?size=256KiB&rate=1MB"),
        false,
        Some(main),
    )
    .await;
    call(&h, Request::Queues(QueueReq::Start { id: main })).await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::QueueChanged(q) if q.id == main && q.running),
    )
    .await;
    // Pause the slow one while the queue runs: it must not be restarted.
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Progress(p) if p.iter().any(|p| p.id == slow && p.received > 0)),
    )
    .await;
    call(&h, Request::Items(ItemReq::Pause { ids: vec![slow] })).await;
    // `fast` may already have finished; the queue ends once it has and `slow` is held.
    wait_for(
        &mut rx,
        |e| matches!(e, Event::QueueChanged(q) if q.id == main && !q.running),
    )
    .await;
    assert_eq!(status(&h, slow).await, ItemStatus::Paused);
    assert_eq!(status(&h, fast).await, ItemStatus::Completed);
    assert_eq!(h.manager().running_ids(), [] as [ItemId; 0]);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn remove_unfinished_deletes_part_file() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("remove");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    let id = add(&h, srv.url("/file/r.bin?size=2MiB&rate=1MB"), true, None).await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Progress(p) if p.iter().any(|p| p.received > 0)),
    )
    .await;
    call(
        &h,
        Request::Items(ItemReq::Remove {
            ids: vec![id],
            delete_files: false,
        }),
    )
    .await;
    wait_for(&mut rx, |e| matches!(e, Event::ItemRemoved(x) if *x == id)).await;
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert!(left.is_empty(), "left behind: {left:?}");
    let Reply::Snapshot(s) = call(&h, Request::App(AppReq::Snapshot)).await else {
        panic!()
    };
    assert_eq!(s.items, [] as [ldm_ipc::api::ItemView; 0]);
    dir.remove();
}

#[test]
fn local_client_replies_and_wakes() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let dir = tmpdir("local");
    let h = rt.block_on(host(&dir));
    let client = LocalClient::connect(h, rt.handle());
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    client.set_waker(Box::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    }));
    client.send(7, Request::App(AppReq::Snapshot));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let reply = loop {
        if let Some(m) = client.try_recv() {
            break m;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    };
    match reply {
        Incoming::Reply {
            tag: 7,
            result: Ok(Reply::Snapshot(s)),
        } => assert_eq!(s.queues.len(), 2),
        other => panic!("unexpected {other:?}"),
    }
    assert!(wakes.load(Ordering::SeqCst) >= 1);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn probe_suggests_name_size_and_category_folder() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("probe");
    let h = host(&dir).await;
    let Reply::Probed(p) = call(
        &h,
        Request::Items(ItemReq::Probe {
            url: srv.url("/file/x?size=2MiB&cd=talk.mp4"),
            referer: None,
            cookies: None,
            user_agent: None,
        }),
    )
    .await
    else {
        panic!()
    };
    assert_eq!(p.file_name, "talk.mp4");
    assert_eq!(p.size, Some(2 << 20));
    assert!(p.resumable);
    assert_eq!(p.category.as_deref(), Some("Video"));
    assert_eq!(p.dest_dir, dir.to_string_lossy());
    let e = h
        .handle(Request::Items(ItemReq::Probe {
            url: srv.url("/file/y.bin?status=404"),
            referer: None,
            cookies: None,
            user_agent: None,
        }))
        .await
        .unwrap_err();
    assert_eq!(e.code, ldm_ipc::api::ErrorCode::Network);
    // A download from the browser is checked with the browser's cookies.
    let gated = srv.url("/file/members.zip?size=1KiB&require_cookie=s%3D1");
    let probe = |cookies: Option<&str>| {
        Request::Items(ItemReq::Probe {
            url: gated.clone(),
            referer: None,
            cookies: cookies.map(Into::into),
            user_agent: Some("TestBrowser/1".into()),
        })
    };
    assert!(h.handle(probe(None)).await.is_err());
    assert!(matches!(
        call(&h, probe(Some("a=2; s=1"))).await,
        Reply::Probed(p) if p.size == Some(1024)
    ));
    let Reply::Snapshot(s) = call(&h, Request::App(AppReq::Snapshot)).await else {
        panic!()
    };
    assert!(s.items.is_empty(), "probing adds nothing");
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn overwrite_replaces_the_existing_file() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("overwrite");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    std::fs::write(dir.join("o.bin"), b"old contents").unwrap();
    let url = srv.url("/file/o.bin?size=256KiB");
    let req = AddRequest {
        url,
        start: true,
        ..AddRequest::default()
    };
    let Reply::Added(out) = call(&h, Request::Items(ItemReq::Add(req.clone()))).await else {
        panic!()
    };
    assert!(matches!(
        out,
        AddOutcome::Duplicate {
            path_exists: Some(_),
            ..
        }
    ));
    let Reply::Added(AddOutcome::Added(id)) = call(
        &h,
        Request::Items(ItemReq::Add(AddRequest {
            on_duplicate: Some(DuplicateChoice::Overwrite),
            ..req
        })),
    )
    .await
    else {
        panic!()
    };
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Finished { id: x, .. } if *x == id),
    )
    .await;
    assert_eq!(
        std::fs::metadata(dir.join("o.bin")).unwrap().len(),
        256 << 10
    );
    assert!(!dir.join("o (1).bin").exists(), "no numbered copy");
    dir.remove();
}

/// A schedule starting daily at `start` and optionally stopping at `stop`.
fn schedule(
    start: Option<jiff::civil::Time>,
    stop: Option<jiff::civil::Time>,
) -> ldm_model::schedule::Schedule {
    ldm_model::schedule::Schedule {
        start: start.map(|t| (t, ldm_model::schedule::Days::Daily)),
        stop,
        sync_every: None,
    }
}

/// A time of day `secs` from now (whole seconds; tests near midnight are rare and
/// would only wait a day for the "daily" start, which the 30 s cap turns into a
/// failure rather than a hang).
fn in_secs(secs: i64) -> jiff::civil::Time {
    let t = jiff::Zoned::now()
        .checked_add(jiff::SignedDuration::from_secs(secs))
        .unwrap();
    jiff::civil::time(t.hour(), t.minute(), t.second(), 0)
}

#[tokio::test(flavor = "multi_thread")]
async fn scheduler_starts_a_queue_at_its_start_time() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("sched-start");
    let h = host(&dir).await;
    let Reply::Snapshot(s) = call(&h, Request::App(AppReq::Snapshot)).await else {
        panic!()
    };
    let main = s.queues.iter().find(|q| q.name == "main").unwrap().id;
    let mut rx = h.subscribe();
    let id = add(
        &h,
        srv.url("/file/t.bin?size=128KiB&rate=1MB"),
        false,
        Some(main),
    )
    .await;
    call(
        &h,
        Request::Queues(QueueReq::Update {
            id: main,
            patch: ldm_ipc::api::QueuePatch {
                schedule: Some(Some(schedule(Some(in_secs(2)), None))),
                ..Default::default()
            },
        }),
    )
    .await;
    // The view announces the next start, then the queue runs by itself.
    wait_for(
        &mut rx,
        |e| matches!(e, Event::QueueChanged(q) if q.id == main && q.next_start_unix.is_some()),
    )
    .await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::QueueChanged(q) if q.id == main && q.running),
    )
    .await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Finished { id: f, by_queue: true } if *f == id),
    )
    .await;
    assert_eq!(status(&h, id).await, ItemStatus::Completed);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_time_pauses_a_running_queue() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("sched-stop");
    let h = host(&dir).await;
    let Reply::Snapshot(s) = call(&h, Request::App(AppReq::Snapshot)).await else {
        panic!()
    };
    let main = s.queues.iter().find(|q| q.name == "main").unwrap().id;
    let mut rx = h.subscribe();
    let id = add(
        &h,
        // ~16 s at this rate: still running when the stop time comes.
        srv.url("/file/st.bin?size=4MiB&agg_rate=256000&id=stopq"),
        false,
        Some(main),
    )
    .await;
    call(
        &h,
        Request::Queues(QueueReq::Update {
            id: main,
            patch: ldm_ipc::api::QueuePatch {
                schedule: Some(Some(schedule(None, Some(in_secs(3))))),
                ..Default::default()
            },
        }),
    )
    .await;
    // A manual start honors the stop time too.
    call(&h, Request::Queues(QueueReq::Start { id: main })).await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::QueueChanged(q) if q.id == main && q.running),
    )
    .await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::QueueChanged(q) if q.id == main && !q.running),
    )
    .await;
    let st = status(&h, id).await;
    assert!(
        matches!(st, ItemStatus::Paused | ItemStatus::Queued),
        "stopped, not finished: {st:?}"
    );
    assert_eq!(h.manager().running_ids(), [] as [ItemId; 0]);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn queues_can_be_renamed_and_deleted_but_not_builtins() {
    let dir = tmpdir("queue-edit");
    let h = host(&dir).await;
    let Reply::QueueCreated(id) = call(
        &h,
        Request::Queues(QueueReq::Create {
            name: "nightly".into(),
            kind: ldm_ipc::api::QueueKind::Download,
        }),
    )
    .await
    else {
        panic!()
    };
    let dup = h
        .handle(Request::Queues(QueueReq::Create {
            name: "nightly".into(),
            kind: ldm_ipc::api::QueueKind::Download,
        }))
        .await;
    assert!(dup.is_err(), "names are unique");
    call(
        &h,
        Request::Queues(QueueReq::Update {
            id,
            patch: ldm_ipc::api::QueuePatch {
                name: Some("weekend".into()),
                ..Default::default()
            },
        }),
    )
    .await;
    let Reply::Snapshot(s) = call(&h, Request::App(AppReq::Snapshot)).await else {
        panic!()
    };
    assert!(s.queues.iter().any(|q| q.id == id && q.name == "weekend"));
    let main = s.queues.iter().find(|q| q.name == "main").unwrap().id;
    assert!(
        h.handle(Request::Queues(QueueReq::Delete { id: main }))
            .await
            .is_err()
    );
    let bad = serde_json::from_value::<ldm_ipc::api::QueuePatch>(
        serde_json::json!({"schedule": {"start": "soon"}}),
    );
    assert!(
        bad.is_err(),
        "schedules are checked when the request is read"
    );
    call(&h, Request::Queues(QueueReq::Delete { id })).await;
    let Reply::Snapshot(s) = call(&h, Request::App(AppReq::Snapshot)).await else {
        panic!()
    };
    assert!(!s.queues.iter().any(|q| q.id == id));
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn watching_a_paused_download_sends_its_saved_map() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("stored-detail");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    let id = add(
        &h,
        srv.url("/file/m.bin?size=2MiB&agg_rate=256000&id=mapq"),
        true,
        None,
    )
    .await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Progress(p) if p.iter().any(|p| p.id == id && p.durable > 0)),
    )
    .await;
    call(&h, Request::Items(ItemReq::Pause { ids: vec![id] })).await;
    wait_for(&mut rx, |e| matches!(e, Event::Idle(x) if *x == id)).await;
    call(&h, Request::Items(ItemReq::WatchDetail { id: Some(id) })).await;
    let Event::Detail(d) = wait_for(&mut rx, |e| matches!(e, Event::Detail(_))).await else {
        unreachable!()
    };
    assert_eq!(d.progress.id, id);
    assert_eq!(d.progress.phase, Phase::Paused);
    assert_eq!(d.connections, [] as [ldm_ipc::api::ConnectionView; 0]);
    let on_disk: u64 = d.progress.spans.iter().map(|s| s.durable - s.start).sum();
    assert!(on_disk > 0 && on_disk == d.progress.durable);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn speed_limit_is_kept_and_changes_a_running_download() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("speed-limit");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    let id = add(&h, srv.url("/file/sl.bin?size=4MiB&seed=8"), false, None).await;
    call(
        &h,
        Request::Items(ItemReq::SetSpeedLimit {
            id,
            limit: Some(200_000),
        }),
    )
    .await;
    let Reply::Snapshot(s) = call(&h, Request::App(AppReq::Snapshot)).await else {
        panic!()
    };
    assert_eq!(
        s.items.iter().find(|i| i.id == id).unwrap().speed_limit,
        Some(200_000)
    );
    let t = std::time::Instant::now();
    call(&h, Request::Items(ItemReq::Start { ids: vec![id] })).await;
    // ~1.5 s at 200 kB/s: well under 1 MiB.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let Reply::Snapshot(s) = call(&h, Request::App(AppReq::Snapshot)).await else {
        panic!()
    };
    let p = s.progress.iter().find(|p| p.id == id).expect("running");
    assert!(p.received < 1 << 20, "limit ignored: {} bytes", p.received);
    call(
        &h,
        Request::Items(ItemReq::SetSpeedLimit { id, limit: None }),
    )
    .await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Finished { id: f, .. } if *f == id),
    )
    .await;
    assert!(t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed());
    dir.remove();
}

/// Collect events until one matches `f`; the match is included.
async fn collect_until(
    rx: &mut broadcast::Receiver<EventMsg>,
    mut f: impl FnMut(&Event) -> bool,
) -> Vec<Event> {
    within(async {
        let mut all = Vec::new();
        loop {
            let m = rx.recv().await.unwrap();
            let hit = f(&m.event);
            all.push(m.event);
            if hit {
                return all;
            }
        }
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_right_after_pause_is_not_lost() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("quick");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    let id = add(&h, srv.url("/file/k.bin?size=1MiB&rate=1MB"), true, None).await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Progress(p) if p.iter().any(|p| p.received > 64 << 10)),
    )
    .await;
    // No waiting in between: the download is still pausing when the resume arrives.
    call(&h, Request::Items(ItemReq::Pause { ids: vec![id] })).await;
    call(&h, Request::Items(ItemReq::Start { ids: vec![id] })).await;
    let seen = collect_until(
        &mut rx,
        |e| matches!(e, Event::Finished { id: x, .. } if *x == id),
    )
    .await;
    assert_eq!(status(&h, id).await, ItemStatus::Completed);
    // The item never dropped out of the live list in between: the only `Idle` is
    // the one that goes with the finish.
    let idles = seen
        .iter()
        .filter(|e| matches!(e, Event::Idle(x) if *x == id))
        .count();
    assert_eq!(idles, 1, "{seen:?}");
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_while_connecting_pauses_at_once() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("probe");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    // The server takes 20 s to answer; the pause must not wait for that, and the
    // download must end up paused, not failed.
    let id = add(
        &h,
        srv.url("/file/c.bin?size=256KiB&latency_ms=20000"),
        true,
        None,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    call(&h, Request::Items(ItemReq::Pause { ids: vec![id] })).await;
    tokio::time::timeout(
        Duration::from_secs(5),
        wait_for(&mut rx, |e| matches!(e, Event::Idle(x) if *x == id)),
    )
    .await
    .expect("pause took as long as the connect");
    assert_eq!(status(&h, id).await, ItemStatus::Paused);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn paused_queue_item_reads_paused_and_resumes() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("qpause");
    let h = host(&dir).await;
    let Reply::Snapshot(s) = call(&h, Request::App(AppReq::Snapshot)).await else {
        panic!()
    };
    let main = s.queues.iter().find(|q| q.name == "main").unwrap().id;
    let mut rx = h.subscribe();
    let slow = add(
        &h,
        srv.url("/file/qp.bin?size=1MiB&agg_rate=400000&id=qpause"),
        false,
        Some(main),
    )
    .await;
    call(&h, Request::Queues(QueueReq::Start { id: main })).await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Progress(p) if p.iter().any(|p| p.id == slow && p.received > 0)),
    )
    .await;
    call(&h, Request::Items(ItemReq::Pause { ids: vec![slow] })).await;
    let seen = collect_until(
        &mut rx,
        |e| matches!(e, Event::QueueChanged(q) if q.id == main && !q.running),
    )
    .await;
    // What clients were told, in order: the last word on the item is "paused", and
    // nothing live follows its `Idle`. (A client left with "downloading" and no
    // progress has dead Stop and Resume buttons.)
    let idle = seen
        .iter()
        .position(|e| matches!(e, Event::Idle(x) if *x == slow))
        .expect("idle");
    assert!(
        !seen[idle..].iter().any(
            |e| matches!(e, Event::Progress(p) if p.iter().any(|p| p.id == slow))
                || matches!(e, Event::Detail(d) if d.progress.id == slow)
        ),
        "progress after idle"
    );
    let last = seen
        .iter()
        .rev()
        .find_map(|e| match e {
            Event::ItemChanged(v) if v.id == slow => Some(v.status),
            _ => None,
        })
        .expect("item change");
    assert_eq!(last, ItemStatus::Paused);
    let after_idle = seen[idle..].iter().find_map(|e| match e {
        Event::ItemChanged(v) if v.id == slow => Some(v.status),
        _ => None,
    });
    assert_eq!(
        after_idle,
        Some(ItemStatus::Paused),
        "first word after idle"
    );
    // And it resumes by hand.
    call(&h, Request::Items(ItemReq::Start { ids: vec![slow] })).await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Finished { id: x, .. } if *x == slow),
    )
    .await;
    assert_eq!(status(&h, slow).await, ItemStatus::Completed);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn edited_address_is_checked_and_stored_like_a_new_one() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("edit");
    let h = host(&dir).await;
    let id = add(&h, srv.url("/file/e1.bin?size=1KiB"), false, None).await;
    let target = srv.url("/file/e2.bin?size=1KiB");
    // Same address, spelled differently (scheme case, surrounding space).
    let typed = format!("  {}  ", target.replacen("http://", "HTTP://", 1));
    let patch = |url: &str| ldm_ipc::api::ItemPatch {
        url: Some(url.to_string()),
        ..Default::default()
    };
    call(
        &h,
        Request::Items(ItemReq::Update {
            id,
            patch: patch(&typed),
        }),
    )
    .await;
    let Reply::Snapshot(s) = call(&h, Request::App(AppReq::Snapshot)).await else {
        panic!()
    };
    assert_eq!(s.items.iter().find(|i| i.id == id).unwrap().url, target);
    // So adding that address again is recognized as a duplicate.
    let r = call(
        &h,
        Request::Items(ItemReq::Add(AddRequest {
            url: target.clone(),
            ..AddRequest::default()
        })),
    )
    .await;
    assert!(
        matches!(r, Reply::Added(AddOutcome::Duplicate { existing: Some(x), .. }) if x == id),
        "{r:?}"
    );
    // Unsupported schemes are refused with the same message as when adding.
    let edit = h
        .handle(Request::Items(ItemReq::Update {
            id,
            patch: patch("ftp://example.invalid/x"),
        }))
        .await
        .unwrap_err();
    let add = h
        .handle(Request::Items(ItemReq::Add(AddRequest {
            url: "ftp://example.invalid/x".into(),
            ..AddRequest::default()
        })))
        .await
        .unwrap_err();
    assert_eq!(edit.message, add.message);
    dir.remove();
}

// -- "when done" actions ----------------------------------------------------------

type Ran = Arc<std::sync::Mutex<Vec<ldm_ipc::api::WhenDone>>>;

/// A host whose power actions are recorded instead of run, with a short countdown.
async fn power_host(dir: &std::path::Path, countdown: Duration) -> (Arc<Host>, Ran) {
    power_host_on(Arc::new(Catalog::open_in_memory().unwrap()), dir, countdown).await
}

async fn power_host_on(
    c: Arc<Catalog>,
    dir: &std::path::Path,
    countdown: Duration,
) -> (Arc<Host>, Ran) {
    let ran: Ran = Arc::default();
    let r2 = ran.clone();
    let h = Host::start(
        c,
        HostConfig {
            power: Some(Arc::new(move |a| {
                r2.lock().unwrap().push(a);
                Ok(())
            })),
            countdown,
            ..HostConfig::new(
                dir.to_path_buf(),
                Policy {
                    max_attempts: 1,
                    ..Policy::default()
                },
            )
        },
    )
    .await
    .unwrap();
    (h, ran)
}

async fn snapshot(h: &Arc<Host>) -> ldm_ipc::api::Snapshot {
    let Reply::Snapshot(s) = call(h, Request::App(AppReq::Snapshot)).await else {
        panic!()
    };
    *s
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_after_a_download_counts_down_then_runs_once() {
    use ldm_ipc::api::WhenDone;
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("after-item");
    let (h, ran) = power_host(&dir, Duration::from_millis(300)).await;
    let mut rx = h.subscribe();
    let id = add(&h, srv.url("/file/w.bin?size=512KiB&rate=1MB"), false, None).await;
    call(
        &h,
        Request::App(AppReq::SetWhenDone {
            id,
            action: Some(WhenDone::Shutdown),
        }),
    )
    .await;
    let s = snapshot(&h).await;
    let it = s.items.iter().find(|i| i.id == id).unwrap();
    assert_eq!(it.when_done, Some(WhenDone::Shutdown));
    call(&h, Request::Items(ItemReq::Start { ids: vec![id] })).await;
    let Event::Countdown(c) = wait_for(&mut rx, |e| matches!(e, Event::Countdown(_))).await else {
        unreachable!()
    };
    assert_eq!(c.action, WhenDone::Shutdown);
    assert!(c.reason.contains("w.bin"), "{}", c.reason);
    assert!(
        ran.lock().unwrap().is_empty(),
        "nothing runs before the countdown ends"
    );
    assert!(snapshot(&h).await.countdown.is_some());
    wait_for(&mut rx, |e| matches!(e, Event::CountdownCancelled)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(*ran.lock().unwrap(), vec![WhenDone::Shutdown]);
    // One-shot: cleared from the item, and nothing counts down any more.
    let s = snapshot(&h).await;
    assert_eq!(s.items.iter().find(|i| i.id == id).unwrap().when_done, None);
    assert!(s.countdown.is_none());
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_countdown_does_nothing() {
    use ldm_ipc::api::WhenDone;
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("after-cancel");
    let (h, ran) = power_host(&dir, Duration::from_secs(30)).await;
    let mut rx = h.subscribe();
    let id = add(&h, srv.url("/file/c.bin?size=64KiB"), false, None).await;
    call(
        &h,
        Request::App(AppReq::SetWhenDone {
            id,
            action: Some(WhenDone::Sleep),
        }),
    )
    .await;
    call(&h, Request::Items(ItemReq::Start { ids: vec![id] })).await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Countdown(c) if c.action == WhenDone::Sleep),
    )
    .await;
    call(&h, Request::App(AppReq::CancelCountdown)).await;
    wait_for(&mut rx, |e| matches!(e, Event::CountdownCancelled)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(ran.lock().unwrap().is_empty());
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn only_one_download_or_queue_holds_the_action() {
    use ldm_ipc::api::{QueuePatch, WhenDone};
    let dir = tmpdir("after-one");
    let (h, _ran) = power_host(&dir, Duration::from_secs(30)).await;
    let main = snapshot(&h)
        .await
        .queues
        .iter()
        .find(|q| q.name == "main")
        .unwrap()
        .id;
    let a = add(&h, "http://127.0.0.1:9/a.bin".into(), false, None).await;
    let b = add(&h, "http://127.0.0.1:9/b.bin".into(), false, None).await;
    let set = |id, action| Request::App(AppReq::SetWhenDone { id, action });
    call(&h, set(a, Some(WhenDone::Sleep))).await;
    call(&h, set(b, Some(WhenDone::Shutdown))).await;
    let s = snapshot(&h).await;
    let wd = |id: ItemId| s.items.iter().find(|i| i.id == id).unwrap().when_done;
    assert_eq!(
        (wd(a), wd(b)),
        (None, Some(WhenDone::Shutdown)),
        "moved to b"
    );
    // A queue taking it clears the download's; programs in the queue stay.
    let prog = CompletionAction::RunProgram {
        program: "true".into(),
        args: vec![],
    };
    call(
        &h,
        Request::Queues(QueueReq::Update {
            id: main,
            patch: QueuePatch {
                actions: Some(vec![prog.clone(), CompletionAction::Hibernate]),
                ..QueuePatch::default()
            },
        }),
    )
    .await;
    let s = snapshot(&h).await;
    assert_eq!(s.items.iter().find(|i| i.id == b).unwrap().when_done, None);
    // And a download taking it back clears the queue's.
    call(&h, set(a, Some(WhenDone::Exit))).await;
    let s = snapshot(&h).await;
    let q = s.queues.iter().find(|q| q.id == main).unwrap();
    assert_eq!(q.actions, vec![prog]);
    assert_eq!(
        s.items.iter().find(|i| i.id == a).unwrap().when_done,
        Some(WhenDone::Exit)
    );
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_queue_runs_its_own_action_when_it_drains() {
    use ldm_ipc::api::{QueuePatch, WhenDone};
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("after-queue");
    let (h, ran) = power_host(&dir, Duration::from_millis(200)).await;
    let main = snapshot(&h)
        .await
        .queues
        .iter()
        .find(|q| q.name == "main")
        .unwrap()
        .id;
    let mut rx = h.subscribe();
    add(&h, srv.url("/file/qq.bin?size=64KiB"), false, Some(main)).await;
    call(
        &h,
        Request::Queues(QueueReq::Update {
            id: main,
            patch: QueuePatch {
                actions: Some(vec![CompletionAction::Shutdown { force: true }]),
                ..QueuePatch::default()
            },
        }),
    )
    .await;
    call(&h, Request::Queues(QueueReq::Start { id: main })).await;
    let Event::Countdown(c) = wait_for(&mut rx, |e| matches!(e, Event::Countdown(_))).await else {
        unreachable!()
    };
    assert_eq!(c.action, WhenDone::ForceShutdown);
    assert!(c.reason.contains("Main queue"), "{}", c.reason);
    wait_for(&mut rx, |e| matches!(e, Event::CountdownCancelled)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(*ran.lock().unwrap(), vec![WhenDone::ForceShutdown]);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_headless_host_refuses_power_actions() {
    use ldm_ipc::api::WhenDone;
    let dir = tmpdir("after-headless");
    let h = host(&dir).await;
    let id = add(&h, "http://127.0.0.1:9/h.bin".into(), false, None).await;
    let r = h
        .handle(Request::App(AppReq::SetWhenDone {
            id,
            action: Some(WhenDone::Shutdown),
        }))
        .await;
    assert!(r.is_err());
    // Quitting LDM needs no power backend.
    call(
        &h,
        Request::App(AppReq::SetWhenDone {
            id,
            action: Some(WhenDone::Exit),
        }),
    )
    .await;
    dir.remove();
}

// -- single instance and the local socket ------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn one_host_per_state_folder_and_requests_over_the_socket() {
    use ldm_host::instance::{self, Claim};
    let dir = tmpdir("instance");
    let lock = instance::claim(&dir).unwrap();
    assert!(matches!(lock, Claim::Host(_)));
    assert!(
        matches!(instance::claim(&dir).unwrap(), Claim::Taken),
        "a second claim loses while the first holds the lock"
    );
    // With a window, so that "show the window" is something it can do.
    let h = Host::start(
        Arc::new(Catalog::open_in_memory().unwrap()),
        HostConfig {
            interactive: true,
            ..HostConfig::new(dir.to_path_buf(), Policy::default())
        },
    )
    .await
    .unwrap();
    let mut rx = h.subscribe();
    tokio::spawn(instance::serve(
        h.clone(),
        dir.clone(),
        instance::Clients::default(),
    ));
    let d2 = dir.clone();
    let reply = tokio::task::spawn_blocking(move || {
        instance::call(
            &d2,
            &Request::App(AppReq::ShowUi {
                add_url: Some("http://x/y".into()),
                batch: false,
                quit: false,
            }),
            Duration::from_secs(5),
        )
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(reply, Ok(Reply::Ok));
    wait_for(
        &mut rx,
        |e| matches!(e, Event::ShowUi { add_url: Some(u), batch: false, .. } if u == "http://x/y"),
    )
    .await;
    // Errors come back as errors, and any request works (the snapshot here).
    let d3 = dir.clone();
    let (snap, bad) = tokio::task::spawn_blocking(move || {
        (
            instance::call(&d3, &Request::App(AppReq::Snapshot), Duration::from_secs(5)),
            instance::call(
                &d3,
                &Request::Items(ItemReq::Start {
                    ids: vec![ItemId(424_242)],
                }),
                Duration::from_secs(5),
            ),
        )
    })
    .await
    .unwrap();
    assert!(matches!(snap.unwrap(), Ok(Reply::Snapshot(_))));
    assert!(bad.unwrap().unwrap_err().contains("424242"));
    drop(lock);
    assert!(matches!(instance::claim(&dir).unwrap(), Claim::Host(_)));
    dir.remove();
}

/// A socket client that subscribes gets events between its replies, and the
/// headers it adds are kept with the download.
#[tokio::test(flavor = "multi_thread")]
async fn a_subscribed_socket_client_gets_events_and_adds_with_headers() {
    use ldm_host::instance;
    use ldm_ipc::local::Conn;
    let dir = tmpdir("subscribe");
    let h = host(&dir).await;
    let clients = instance::Clients::default();
    tokio::spawn(instance::serve(h.clone(), dir.clone(), clients.clone()));
    let mut conn = within(async {
        loop {
            if let Ok(c) = Conn::connect(&dir).await {
                return c;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    conn.subscribe().await.unwrap();
    assert_eq!(clients.count(), 1, "counted once the server answered");
    let add = AddRequest {
        url: "http://127.0.0.1:9/a.bin".into(),
        headers: vec![
            ("Authorization".into(), "Bearer t".into()),
            ("Bad Name".into(), "x".into()),
            ("X-Split".into(), "a\r\nb".into()),
        ],
        ..AddRequest::default()
    };
    let Reply::Added(AddOutcome::Added(id)) = conn.call(ItemReq::Add(add)).await.unwrap() else {
        panic!("not added");
    };
    let ev = within(async {
        loop {
            let m = conn.next_event().await.unwrap();
            if let Event::ItemAdded(v) = m.event {
                return (m.seq, v.id);
            }
        }
    })
    .await;
    assert!(ev.0 > 0);
    assert_eq!(ev.1, id);
    let item = h.db().call(move |c| c.item(id)).await.unwrap().unwrap();
    assert_eq!(
        item.headers,
        vec![("Authorization".to_string(), "Bearer t".to_string())],
        "names with spaces and values with line breaks are dropped"
    );
    // Errors keep their kind across the socket.
    let err = conn
        .call(ItemReq::Start {
            ids: vec![ItemId(424_242)],
        })
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ldm_ipc::local::ConnError::Api(e) if e.code == ldm_ipc::api::ErrorCode::NotFound),
        "{err:?}"
    );
    drop(conn);
    within(async {
        while clients.count() > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    dir.remove();
}

/// A host without a window refuses "show the window", so a second launch can
/// say why nothing opens.
#[tokio::test(flavor = "multi_thread")]
async fn a_host_without_a_window_refuses_to_show_one() {
    let dir = tmpdir("no-window");
    let h = host(&dir).await;
    let r = h
        .handle(AppReq::ShowUi {
            add_url: None,
            batch: false,
            quit: false,
        })
        .await;
    assert_eq!(r.unwrap_err().code, ldm_ipc::api::ErrorCode::Unsupported);
    dir.remove();
}

/// A host started by ldm-cli quits once it is idle and no client is
/// connected, and not before.
#[tokio::test(flavor = "multi_thread")]
async fn an_idle_host_with_no_clients_quits() {
    use ldm_host::instance;
    use ldm_ipc::local::Conn;
    let dir = tmpdir("idle-quit");
    let h = host(&dir).await;
    let clients = instance::Clients::default();
    tokio::spawn(instance::serve(h.clone(), dir.clone(), clients.clone()));
    let conn = within(async {
        loop {
            if let Ok(c) = Conn::connect(&dir).await {
                return c;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let quit = tokio::spawn({
        let h = h.clone();
        async move { h.quit_requested().await }
    });
    tokio::spawn(instance::quit_when_idle(
        h.clone(),
        clients.clone(),
        Duration::from_millis(200),
    ));
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(!quit.is_finished(), "a connected client keeps it running");
    drop(conn);
    within(quit).await.unwrap();
    // Once it decided to quit, a new client is closed before any answer
    // (ldm-cli then starts a new app).
    let mut late = within(Conn::connect(&dir)).await.unwrap();
    let r = within(late.call(AppReq::Hello { protocol: 3 })).await;
    assert!(
        r.as_ref().is_err_and(ldm_ipc::local::ConnError::is_closed),
        "{r:?}"
    );
    dir.remove();
}

/// The quit decision and a client joining can't cross: while a client is
/// connected the gate stays open, and after it closed no client gets in.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_and_the_quit_decision_dont_cross() {
    use ldm_host::instance;
    use ldm_ipc::local::Conn;
    let dir = tmpdir("quit-gate");
    let h = host(&dir).await;
    let clients = instance::Clients::default();
    tokio::spawn(instance::serve(h.clone(), dir.clone(), clients.clone()));
    let mut conn = within(async {
        loop {
            if let Ok(c) = Conn::connect(&dir).await {
                return c;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    conn.call(AppReq::Hello { protocol: 3 }).await.unwrap();
    assert!(!clients.close_if_idle(|| true), "a client is connected");
    drop(conn);
    within(async {
        while clients.count() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(!clients.close_if_idle(|| false), "busy: stays open");
    assert!(clients.close_if_idle(|| true));
    let mut late = within(Conn::connect(&dir)).await.unwrap();
    let r = within(late.call(AppReq::Snapshot)).await;
    assert!(
        r.as_ref().is_err_and(ldm_ipc::local::ConnError::is_closed),
        "{r:?}"
    );
    assert_eq!(clients.count(), 0);
    dir.remove();
}

/// A quit asked for before anyone waits for it isn't lost (the installer's
/// `libre-download-manager --quit` can reach a host that is still starting).
#[tokio::test(flavor = "multi_thread")]
async fn a_quit_asked_for_early_is_kept() {
    let dir = tmpdir("early-quit");
    let h = host(&dir).await;
    call(&h, AppReq::Quit).await;
    within(h.quit_requested()).await;
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn losing_the_network_pauses_and_getting_it_back_resumes() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("net");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    // Offline before the network was ever seen counts for nothing (LAN-only boxes).
    h.set_online(false).await;
    assert!(snapshot(&h).await.online);
    h.set_online(true).await;
    let id = add(&h, srv.url("/file/n.bin?size=8MiB&rate=1MB"), false, None).await;
    call(&h, Request::Items(ItemReq::Start { ids: vec![id] })).await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Progress(p) if p.iter().any(|v| v.id == id && v.received > 0)),
    )
    .await;
    h.set_online(false).await;
    wait_for(&mut rx, |e| matches!(e, Event::Network { online: false })).await;
    assert!(!snapshot(&h).await.online);
    // It stops (not fails) and stays stopped while offline.
    for _ in 0..100 {
        if !h.manager().is_running(id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!h.manager().is_running(id), "still running while offline");
    let it = snapshot(&h)
        .await
        .items
        .into_iter()
        .find(|i| i.id == id)
        .unwrap();
    assert_eq!(it.status, ldm_ipc::api::ItemStatus::Paused);
    // Back online: it starts again by itself and finishes.
    h.set_online(true).await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Finished { id: i, .. } if *i == id),
    )
    .await;
    let it = snapshot(&h)
        .await
        .items
        .into_iter()
        .find(|i| i.id == id)
        .unwrap();
    assert_eq!(it.status, ldm_ipc::api::ItemStatus::Completed);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_queue_stopped_by_the_network_resumes_and_only_then_runs_its_action() {
    use ldm_ipc::api::{QueuePatch, WhenDone};
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("net-queue");
    let (h, ran) = power_host(&dir, Duration::from_millis(200)).await;
    h.set_online(true).await;
    let main = snapshot(&h)
        .await
        .queues
        .iter()
        .find(|q| q.name == "main")
        .unwrap()
        .id;
    let mut rx = h.subscribe();
    add(
        &h,
        srv.url("/file/nq.bin?size=6MiB&rate=1MB"),
        false,
        Some(main),
    )
    .await;
    call(
        &h,
        Request::Queues(QueueReq::Update {
            id: main,
            patch: QueuePatch {
                actions: Some(vec![CompletionAction::Sleep]),
                ..QueuePatch::default()
            },
        }),
    )
    .await;
    call(&h, Request::Queues(QueueReq::Start { id: main })).await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::QueueChanged(q) if q.id == main && q.running),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    h.set_online(false).await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::QueueChanged(q) if q.id == main && !q.running),
    )
    .await;
    // Stopped by the network: not a finished queue, so no countdown.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(snapshot(&h).await.countdown.is_none());
    h.set_online(true).await;
    let Event::Countdown(c) = wait_for(&mut rx, |e| matches!(e, Event::Countdown(_))).await else {
        unreachable!()
    };
    assert_eq!(c.action, WhenDone::Sleep);
    wait_for(&mut rx, |e| matches!(e, Event::CountdownCancelled)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(*ran.lock().unwrap(), vec![WhenDone::Sleep]);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_global_speed_limit_holds_for_all_downloads_together() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("global-limit");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    let limit = GlobalLimit {
        on: true,
        rate: 500_000,
        between: None,
    };
    call(
        &h,
        SettingsReq::Update(Box::new(SettingsPatch {
            global_limit: Some(limit),
            ..SettingsPatch::default()
        })),
    )
    .await;
    assert_eq!(snapshot(&h).await.global_limit, Some(500_000));
    let a = add(&h, srv.url("/file/ga.bin?size=1MiB"), false, None).await;
    let b = add(&h, srv.url("/file/gb.bin?size=1MiB"), false, None).await;
    let t0 = std::time::Instant::now();
    call(&h, Request::Items(ItemReq::Start { ids: vec![a, b] })).await;
    let mut left = 2;
    while left > 0 {
        wait_for(&mut rx, |e| matches!(e, Event::Finished { .. })).await;
        left -= 1;
    }
    // About 3.9 s at the limit (2 MiB at 500 kB/s after the first 0.25 s burst);
    // what each connection has buffered when it finishes makes it a bit faster
    // (measured 3.4 to 3.9 s, and 2.98 s in about one run in forty). Before
    // connections got small receive buffers under a limit, a final read could take
    // ~365 KiB at once and this took 2.5 s about one run in five. Unlimited:
    // milliseconds.
    let took = t0.elapsed();
    assert!(
        took > Duration::from_millis(2800),
        "limit not held: {took:?}"
    );
    // A limit only at other hours is not in force now.
    let now = jiff::Zoned::now();
    let m = u16::try_from(i32::from(now.hour()) * 60 + i32::from(now.minute())).unwrap();
    let later = GlobalLimit {
        on: true,
        rate: 500_000,
        between: Some(((m + 120) % 1440, (m + 180) % 1440)),
    };
    call(
        &h,
        SettingsReq::Update(Box::new(SettingsPatch {
            global_limit: Some(later),
            ..SettingsPatch::default()
        })),
    )
    .await;
    assert_eq!(snapshot(&h).await.global_limit, None);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn copied_download_links_are_offered_and_others_are_not() {
    let dir = tmpdir("clip");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    // A web page address: nothing.
    assert_eq!(
        h.clipboard_offer("https://www.example.org/news/today")
            .await,
        [] as [std::string::String; 0]
    );
    // Links already in the list (like LDM's own "Copy address"): nothing.
    add(&h, "http://127.0.0.1:9/have.zip".into(), false, None).await;
    assert_eq!(
        h.clipboard_offer("http://127.0.0.1:9/have.zip").await,
        [] as [std::string::String; 0]
    );
    // Two parts of an archive among other text: both, web pages dropped.
    let text = "parts:\nhttps://files.example.org/a.part1.rar\n\
                https://files.example.org/a.part2.rar\nhttps://example.org/about";
    assert_eq!(
        h.clipboard_offer(text).await,
        vec![
            "https://files.example.org/a.part1.rar",
            "https://files.example.org/a.part2.rar"
        ]
    );
    h.clipboard_changed("get https://files.example.org/movie.MP4 now")
        .await;
    let Event::ShowUi { add_url, .. } =
        wait_for(&mut rx, |e| matches!(e, Event::ShowUi { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(
        add_url.as_deref(),
        Some("https://files.example.org/movie.MP4")
    );
    // Turned off: nothing.
    call(
        &h,
        SettingsReq::Update(Box::new(SettingsPatch {
            clipboard_watch: Some(false),
            ..SettingsPatch::default()
        })),
    )
    .await;
    assert_eq!(
        h.clipboard_offer(text).await,
        [] as [std::string::String; 0]
    );
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_action_runs_once_on_the_first_file_when_all_parts_are_done() {
    use ldm_ipc::api::GroupAction;
    type Calls = Arc<std::sync::Mutex<Vec<(GroupAction, PathBuf)>>>;
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("group");
    let calls: Calls = Arc::default();
    let c2 = calls.clone();
    let h = Host::start(
        Arc::new(Catalog::open_in_memory().unwrap()),
        HostConfig {
            group: Some(Arc::new(move |a, p| {
                c2.lock().unwrap().push((a.clone(), p.to_path_buf()));
                Ok(())
            })),
            ..HostConfig::new(
                dir.to_path_buf(),
                Policy {
                    max_attempts: 1,
                    ..Policy::default()
                },
            )
        },
    )
    .await
    .unwrap();
    let mut rx = h.subscribe();
    let first = add(&h, srv.url("/file/set.part1.rar?size=64KiB"), false, None).await;
    let second = add(
        &h,
        srv.url("/file/set.part2.rar?size=1MiB&rate=2MB"),
        false,
        None,
    )
    .await;
    let action = GroupAction::RunProgram {
        program: "7z".into(),
        args: vec!["x".into(), "[File]".into()],
    };
    call(
        &h,
        Request::App(AppReq::SetGroupAction {
            ids: vec![first, second],
            action: action.clone(),
        }),
    )
    .await;
    call(
        &h,
        Request::Items(ItemReq::Start {
            ids: vec![first, second],
        }),
    )
    .await;
    for id in [first, second] {
        wait_for(
            &mut rx,
            |e| matches!(e, Event::Finished { id: x, .. } if *x == id),
        )
        .await;
    }
    // The action runs on a blocking thread right after the last part.
    for _ in 0..50 {
        if !calls.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let got = calls.lock().unwrap().clone();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, action);
    assert!(got[0].1.ends_with("set.part1.rar"), "{:?}", got[0].1);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pasted_checksum_is_checked_and_can_be_added_after_the_download() {
    use ldm_core::proto::{DigestAlgo, Hasher, hex_encode};
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("checksum");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    let data = ldm_testsrv::content::bytes(0, 0, 0, 1 << 20);
    let md5 = |d: &[u8]| {
        let mut x = Hasher::new(DigestAlgo::Md5);
        x.update(d);
        hex_encode(&x.finalize())
    };
    // Not a checksum: refused, nothing added.
    let bad = h
        .handle(Request::Items(ItemReq::Add(AddRequest {
            url: srv.url("/file/c0.bin?size=1MiB"),
            checksum: Some("abc123".into()),
            ..AddRequest::default()
        })))
        .await;
    assert!(bad.is_err());
    // As pasted from a page ("<hex>  name"): checked by the engine.
    let Reply::Added(AddOutcome::Added(id)) = call(
        &h,
        Request::Items(ItemReq::Add(AddRequest {
            url: srv.url("/file/c1.bin?size=1MiB"),
            checksum: Some(format!("{}  c1.bin", md5(&data).to_uppercase())),
            start: true,
            ..AddRequest::default()
        })),
    )
    .await
    else {
        panic!()
    };
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Finished { id: x, .. } if *x == id),
    )
    .await;
    let v = snapshot(&h)
        .await
        .items
        .into_iter()
        .find(|i| i.id == id)
        .unwrap();
    assert_eq!(v.status, ItemStatus::Completed);
    assert_eq!(v.checksum, Some(format!("md5:{}", md5(&data))));
    assert_eq!(v.verified, Some(true));
    // A wrong checksum added to the finished download: the file is read again.
    let mut wrong = md5(&data).into_bytes();
    wrong[0] = if wrong[0] == b'0' { b'1' } else { b'0' };
    call(
        &h,
        Request::Items(ItemReq::Update {
            id,
            patch: ldm_ipc::api::ItemPatch {
                checksum: Some(String::from_utf8(wrong).unwrap()),
                ..Default::default()
            },
        }),
    )
    .await;
    wait_for(&mut rx, |e| {
        matches!(e, Event::Notice { item: Some(x), text, .. } if *x == id && text.contains("doesn't match"))
    })
    .await;
    let v = snapshot(&h)
        .await
        .items
        .into_iter()
        .find(|i| i.id == id)
        .unwrap();
    assert_eq!(v.verified, Some(false));
    // Removing it clears the result.
    call(
        &h,
        Request::Items(ItemReq::Update {
            id,
            patch: ldm_ipc::api::ItemPatch {
                checksum: Some(String::new()),
                ..Default::default()
            },
        }),
    )
    .await;
    let v = snapshot(&h)
        .await
        .items
        .into_iter()
        .find(|i| i.id == id)
        .unwrap();
    assert_eq!((v.checksum, v.verified), (None, None));
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_action_is_kept_across_a_restart() {
    use ldm_ipc::api::GroupAction;
    type Calls = Arc<std::sync::Mutex<Vec<(GroupAction, PathBuf)>>>;
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("group-restart");
    // In memory: every host shares it, and no open file keeps Windows from
    // removing the folder.
    let catalog = Arc::new(Catalog::open_in_memory().unwrap());
    let policy = Policy {
        max_attempts: 1,
        ..Policy::default()
    };
    // A host that can't run batch actions (like the headless one) leaves them
    // saved: the parts finish there.
    let h = Host::start(
        catalog.clone(),
        HostConfig::new(dir.to_path_buf(), policy.clone()),
    )
    .await
    .unwrap();
    let mut rx = h.subscribe();
    let first = add(&h, srv.url("/file/kept.part1.rar?size=64KiB"), false, None).await;
    let second = add(
        &h,
        srv.url("/file/kept.part2.rar?size=512KiB&rate=2MB"),
        false,
        None,
    )
    .await;
    call(
        &h,
        Request::App(AppReq::SetGroupAction {
            ids: vec![first, second],
            action: GroupAction::OpenFolder,
        }),
    )
    .await;
    assert_eq!(catalog.batches().unwrap().len(), 1);
    call(
        &h,
        Request::Items(ItemReq::Start {
            ids: vec![first, second],
        }),
    )
    .await;
    for id in [first, second] {
        wait_for(
            &mut rx,
            |e| matches!(e, Event::Finished { id: x, .. } if *x == id),
        )
        .await;
    }
    assert_eq!(
        catalog.batches().unwrap().len(),
        1,
        "kept for a desktop host"
    );
    drop(rx);
    // The next start runs it once and forgets it.
    let calls: Calls = Arc::default();
    let c2 = calls.clone();
    let _h2 = Host::start(
        catalog.clone(),
        HostConfig {
            group: Some(Arc::new(move |a, p| {
                c2.lock().unwrap().push((a.clone(), p.to_path_buf()));
                Ok(())
            })),
            ..HostConfig::new(dir.to_path_buf(), policy)
        },
    )
    .await
    .unwrap();
    for _ in 0..50 {
        if !calls.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let got = calls.lock().unwrap().clone();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, GroupAction::OpenFolder);
    assert!(got[0].1.ends_with("kept.part1.rar"), "{:?}", got[0].1);
    assert_eq!(
        catalog.batches().unwrap(),
        [] as [ldm_catalog::queues::Batch; 0]
    );
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_downloads_when_done_action_is_kept_across_a_restart() {
    use ldm_ipc::api::WhenDone;
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("after-restart");
    // In memory: every host shares it, and no open file keeps Windows from
    // removing the folder.
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    let (h, _) = power_host_on(c.clone(), &dir, Duration::from_secs(30)).await;
    let id = add(&h, srv.url("/file/r.bin?size=64KiB"), false, None).await;
    call(
        &h,
        Request::App(AppReq::SetWhenDone {
            id,
            action: Some(WhenDone::Shutdown),
        }),
    )
    .await;
    let when = |s: ldm_ipc::api::Snapshot| s.items.iter().find(|i| i.id == id).unwrap().when_done;
    // The next run still has it.
    let (h2, _) = power_host_on(c.clone(), &dir, Duration::from_secs(30)).await;
    assert_eq!(when(snapshot(&h2).await), Some(WhenDone::Shutdown));
    // Cleared there: gone for the run after that too.
    call(&h2, Request::App(AppReq::SetWhenDone { id, action: None })).await;
    let (h3, _) = power_host_on(c.clone(), &dir, Duration::from_secs(30)).await;
    assert_eq!(when(snapshot(&h3).await), None);
    // A download that finished meanwhile doesn't bring its action back.
    call(
        &h3,
        Request::App(AppReq::SetWhenDone {
            id,
            action: Some(WhenDone::Sleep),
        }),
    )
    .await;
    c.set_item_status(id, ldm_catalog::queues::ItemStatus::Completed, None)
        .unwrap();
    let (h4, _) = power_host_on(c.clone(), &dir, Duration::from_secs(30)).await;
    assert_eq!(when(snapshot(&h4).await), None);
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn waking_from_sleep_restarts_what_ran_once_there_is_a_network() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("wake");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    let id = add(&h, srv.url("/file/w.bin?size=8MiB&rate=1MB"), false, None).await;
    let idle = add(&h, srv.url("/file/idle.bin?size=64KiB"), false, None).await;
    call(&h, Request::Items(ItemReq::Start { ids: vec![id] })).await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Progress(p) if p.iter().any(|v| v.id == id && v.received > 0)),
    )
    .await;
    // Even without a network seen first (unlike plain offline), waking holds it.
    h.woke().await;
    for _ in 0..100 {
        if !h.manager().is_running(id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !h.manager().is_running(id),
        "the old connections are dropped"
    );
    // A network check that says "online" resumes it (no wait in tests: probe at once).
    ldm_host::net::after_wake(&h, || Some(true)).await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Finished { id: i, .. } if *i == id),
    )
    .await;
    // What wasn't running stays as it was.
    let it = snapshot(&h)
        .await
        .items
        .into_iter()
        .find(|i| i.id == idle)
        .unwrap();
    assert_ne!(it.status, ldm_ipc::api::ItemStatus::Completed);
    assert!(snapshot(&h).await.online);
    dir.remove();
}

/// A download from the browser: a headless host adds and starts it, and
/// the server sees the browser's cookies and referrer on every request; downloads
/// the settings leave to the browser are refused without being added.
#[tokio::test(flavor = "multi_thread")]
async fn browser_downloads_are_taken_with_their_cookies_or_left_to_the_browser() {
    use ldm_ipc::api::Capture;
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("capture");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    let url = srv.url(
        "/file/game.zip?size=1MiB&require_cookie=session%3Dabc&require_referer=https%3A%2F%2Fshop.example%2Fp",
    );
    let cap = Capture {
        url: url.clone(),
        referer: Some("https://shop.example/p".into()),
        cookies: Some("theme=dark; session=abc".into()),
        user_agent: Some("TestBrowser/1".into()),
        file_name: Some("/home/u/Downloads/game.zip".into()),
        ..Capture::default()
    };
    assert_eq!(
        call(&h, Request::Browser(BrowserReq::Capture(cap.clone()))).await,
        Reply::Captured(true)
    );
    let Event::Finished { id, .. } =
        wait_for(&mut rx, |e| matches!(e, Event::Finished { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(status(&h, id).await, ItemStatus::Completed);
    assert_eq!(
        std::fs::metadata(dir.join("game.zip")).unwrap().len(),
        1 << 20
    );
    // Every request carried them (a 403 would have failed the download).
    assert!(!srv.stats("game.zip").statuses.contains_key(&403));

    // A web page, a blob, and a site on the "leave to the browser" list.
    for url in [
        srv.url("/file/page.html?size=10"),
        "blob:https://h/1".to_string(),
    ] {
        let c = Capture {
            url,
            ..Capture::default()
        };
        assert_eq!(
            call(&h, Request::Browser(BrowserReq::Capture(c))).await,
            Reply::Captured(false)
        );
    }
    call(
        &h,
        SettingsReq::Update(Box::new(SettingsPatch {
            browser_skip_sites: Some("127.0.0.1".into()),
            ..SettingsPatch::default()
        })),
    )
    .await;
    let skipped = Capture {
        url: srv.url("/file/other.zip?size=10"),
        ..Capture::default()
    };
    assert_eq!(
        call(&h, Request::Browser(BrowserReq::Capture(skipped.clone()))).await,
        Reply::Captured(false)
    );
    // "Download with LDM" from a link's menu ignores the lists.
    let forced = Capture {
        forced: true,
        ..skipped
    };
    assert_eq!(
        call(&h, Request::Browser(BrowserReq::Capture(forced))).await,
        Reply::Captured(true)
    );
    assert_eq!(snapshot(&h).await.items.len(), 2);
    h.shutdown().await;
    dir.remove();
}

/// With a window, a taken download waits in the host until the window fetches it
/// (it may be closed at the moment), and the window is told.
#[tokio::test(flavor = "multi_thread")]
async fn with_a_window_taken_downloads_wait_until_it_fetches_them() {
    use ldm_ipc::api::Capture;
    let dir = tmpdir("capture-ui");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    let h = Host::start(
        c,
        HostConfig {
            interactive: true,
            ..HostConfig::new(dir.clone(), Policy::default())
        },
    )
    .await
    .unwrap();
    let mut rx = h.subscribe();
    let cap = Capture {
        url: "https://dl.example/big.iso".into(),
        cookies: Some("a=1".into()),
        ..Capture::default()
    };
    assert_eq!(
        call(&h, Request::Browser(BrowserReq::Capture(cap.clone()))).await,
        Reply::Captured(true)
    );
    wait_for(&mut rx, |e| matches!(e, Event::Captured)).await;
    // Not added yet: the window shows File Info first.
    assert_eq!(snapshot(&h).await.items, [] as [ldm_ipc::api::ItemView; 0]);
    assert_eq!(
        call(&h, Request::Browser(BrowserReq::Take)).await,
        Reply::Captures(vec![cap])
    );
    assert_eq!(
        call(&h, Request::Browser(BrowserReq::Take)).await,
        Reply::Captures(vec![])
    );
    h.shutdown().await;
    dir.remove();
}

/// Links selected in the browser: with a window they wait for it as one
/// list; without one each is added and downloads with its own cookies and the
/// page as referrer. Duplicates and non-web links are dropped.
#[tokio::test(flavor = "multi_thread")]
async fn selected_links_from_the_browser_arrive_as_one_list() {
    use ldm_ipc::api::{BrowserLink, LinkBatch};
    let srv = TestServer::start().await.unwrap();
    let link = |name: &str, cookie: &str| {
        BrowserLink {
        url: srv.url(&format!(
            "/file/{name}?size=256KiB&require_cookie={cookie}&require_referer=https%3A%2F%2Fshop.example%2Flist"
        )),
        text: Some(format!("Get {name}")),
        cookies: Some(cookie.replace("%3D", "=")),
    }
    };
    let mut links = vec![link("l1.zip", "a%3D1"), link("l2.zip", "b%3D2")];
    links.push(links[0].clone()); // the same link twice
    links.push(BrowserLink {
        url: "javascript:void(0)".into(),
        ..BrowserLink::default()
    });
    let batch = LinkBatch {
        page: Some("https://shop.example/list".into()),
        user_agent: Some("TestBrowser/1".into()),
        links,
    };

    // With a window: kept for it, cleaned up.
    let dir = tmpdir("links-ui");
    let c = Arc::new(Catalog::open_in_memory().unwrap());
    let h = Host::start(
        c,
        HostConfig {
            interactive: true,
            ..HostConfig::new(dir.clone(), Policy::default())
        },
    )
    .await
    .unwrap();
    let mut rx = h.subscribe();
    assert_eq!(
        call(
            &h,
            Request::Browser(BrowserReq::CaptureLinks(batch.clone()))
        )
        .await,
        Reply::Captured(true)
    );
    wait_for(&mut rx, |e| matches!(e, Event::Captured)).await;
    let Reply::LinkBatches(got) = call(&h, Request::Browser(BrowserReq::TakeLinks)).await else {
        panic!()
    };
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].links.len(), 2, "duplicates and javascript: dropped");
    assert!(snapshot(&h).await.items.is_empty(), "nothing added yet");
    h.shutdown().await;
    dir.remove();

    // Without a window: added and downloaded, each with its own cookies.
    let dir = tmpdir("links-headless");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    assert_eq!(
        call(&h, Request::Browser(BrowserReq::CaptureLinks(batch))).await,
        Reply::Captured(true)
    );
    for _ in 0..2 {
        wait_for(&mut rx, |e| matches!(e, Event::Finished { .. })).await;
    }
    for f in ["l1.zip", "l2.zip"] {
        assert_eq!(
            std::fs::metadata(dir.join(f)).unwrap().len(),
            256 << 10,
            "{f}"
        );
        assert!(
            !srv.stats(f).statuses.contains_key(&403),
            "{f} sent without its cookie"
        );
    }
    h.shutdown().await;
    dir.remove();
}

/// The About page's numbers come from the host, and they are real ones.
#[tokio::test(flavor = "multi_thread")]
async fn diagnostics_answer_with_version_and_memory() {
    let dir = tmpdir("diag");
    let h = host(&dir).await;
    let Reply::Diagnostics(d) = call(&h, Request::App(AppReq::Diagnostics)).await else {
        panic!("no diagnostics")
    };
    assert_eq!(d.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(d.os, std::env::consts::OS);
    assert_eq!(d.buffer_budget_bytes, 256 << 20);
    assert_eq!(d.running, 0);
    if cfg!(any(target_os = "linux", windows)) {
        assert!(d.resident_bytes.unwrap() > 1 << 20);
        assert!(d.private_bytes.unwrap() > 0);
    }
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_are_checked_together_stored_and_announced() {
    let dir = tmpdir("settings");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    // One value out of range: nothing changes, not even the good one.
    let bad = SettingsPatch {
        keep_awake: Some(false),
        max_total: Some(0),
        ..SettingsPatch::default()
    };
    let e = h
        .handle(SettingsReq::Update(Box::new(bad)))
        .await
        .unwrap_err();
    assert_eq!(e.code, ldm_ipc::api::ErrorCode::InvalidRequest);
    assert!(e.message.contains("Downloads at once"), "{}", e.message);
    let Reply::Settings(s) = call(&h, SettingsReq::Get).await else {
        panic!("expected settings");
    };
    assert!(s.keep_awake);
    // A good patch is stored, applied and sent to every client whole.
    let good = SettingsPatch {
        max_total: Some(2),
        theme: Some("dark".into()),
        ..SettingsPatch::default()
    };
    call(&h, SettingsReq::Update(Box::new(good))).await;
    assert_eq!(h.manager().max_total(), 2);
    let Event::SettingsChanged(changed) =
        wait_for(&mut rx, |e| matches!(e, Event::SettingsChanged(_))).await
    else {
        unreachable!()
    };
    assert_eq!((changed.max_total, changed.theme.as_str()), (2, "dark"));
    let Reply::Settings(s) = call(&h, SettingsReq::Get).await else {
        panic!("expected settings");
    };
    assert_eq!(*s, *changed);
    // A value stored out of range by an older version doesn't block changing
    // other settings.
    h.manager()
        .db()
        .call(|c| c.set_setting("downloads.max_total", &40u32))
        .await
        .unwrap();
    let zoom = SettingsPatch {
        zoom: Some(1.25),
        ..SettingsPatch::default()
    };
    call(&h, SettingsReq::Update(Box::new(zoom))).await;
    let Reply::Settings(s) = call(&h, SettingsReq::Get).await else {
        panic!("expected settings");
    };
    assert!((s.zoom - 1.25).abs() < f32::EPSILON);
    h.shutdown().await;
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_installer_can_close_a_running_host() {
    use ldm_host::instance::{self, Claim};
    let dir = tmpdir("installer-quit");
    let wait = Duration::from_secs(5);
    // Nothing runs: nothing to close.
    let d = dir.to_path_buf();
    let none = tokio::task::spawn_blocking(move || instance::stop_running(&d, wait));
    assert!(!within(none).await.unwrap().unwrap());

    // A host holds the folder like `libre-download-manager` does, and lets go once it quits.
    let Claim::Host(lock) = instance::claim(&dir).unwrap() else {
        panic!("the folder is free");
    };
    let h = host(&dir).await;
    tokio::spawn(instance::serve(
        h.clone(),
        dir.clone(),
        instance::Clients::default(),
    ));
    tokio::spawn({
        let h = h.clone();
        async move {
            h.quit_requested().await;
            h.shutdown().await;
            drop(lock);
        }
    });
    let d = dir.to_path_buf();
    let closed = tokio::task::spawn_blocking(move || instance::stop_running(&d, wait));
    assert!(within(closed).await.unwrap().unwrap(), "it was running");
    assert!(matches!(instance::claim(&dir).unwrap(), Claim::Host(_)));
    dir.remove();
}

/// `items.get` answers for the asked downloads only, in the asked order,
/// with the progress of those that run; a download with no run there has its
/// final status. `queues.list` has every queue.
#[tokio::test(flavor = "multi_thread")]
async fn some_items_and_the_queues_without_the_whole_list() {
    let srv = TestServer::start().await.unwrap();
    let dir = tmpdir("items-get");
    let h = host(&dir).await;
    let mut rx = h.subscribe();
    let slow = add(&h, srv.url("/file/s.bin?size=4MiB&rate=1MB"), true, None).await;
    let idle = add(&h, srv.url("/file/i.bin?size=1KiB"), false, None).await;
    let gone = add(&h, srv.url("/file/g.bin?status=404"), true, None).await;
    wait_for(&mut rx, |e| matches!(e, Event::Idle(x) if *x == gone)).await;
    wait_for(
        &mut rx,
        |e| matches!(e, Event::Progress(p) if p.iter().any(|p| p.id == slow)),
    )
    .await;
    let get = |ids: Vec<ItemId>| {
        let h = h.clone();
        async move {
            let Reply::Items(v) = call(&h, ItemReq::Get { ids }).await else {
                panic!()
            };
            v
        }
    };
    let v = get(vec![gone, ItemId(9999), slow, idle]).await;
    let ids: Vec<_> = v.items.iter().map(|i| i.id).collect();
    assert_eq!(ids, [gone, slow, idle], "asked order, unknown left out");
    assert_eq!(v.items[0].status, ItemStatus::Failed);
    let live: Vec<_> = v.progress.iter().map(|p| p.id).collect();
    assert_eq!(live, [slow], "progress of the asked runs only");
    assert!(v.seq > 0);
    assert_eq!(get(vec![idle]).await.progress, []);

    let Reply::Queues(q) = call(&h, QueueReq::List).await else {
        panic!()
    };
    let names: Vec<_> = q.queues.iter().map(|q| q.name.as_str()).collect();
    assert_eq!(names, [ldm_model::MAIN_QUEUE, ldm_model::SYNC_QUEUE]);
    call(&h, ItemReq::Pause { ids: vec![slow] }).await;
    h.shutdown().await;
    dir.remove();
}
