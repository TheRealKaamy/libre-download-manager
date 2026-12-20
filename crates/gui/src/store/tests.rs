use rdm_ipc::api::{Phase, QueueKind};

use super::*;

pub fn ids(n: &[i64]) -> Vec<ItemId> {
    n.iter().copied().map(ItemId).collect()
}

pub fn item(id: ItemId, name: &str, status: ItemStatus, added: i64) -> ItemView {
    ItemView {
        id,
        url: format!("http://example.invalid/{name}"),
        name: name.into(),
        dest_dir: "/tmp".into(),
        path: None,
        category: None,
        description: None,
        status,
        total: Some(1000),
        done: if status == ItemStatus::Completed {
            1000
        } else {
            100
        },
        resumable: true,
        added_unix: added,
        last_try_unix: None,
        last_error: None,
        queue: None,
        referer: None,
        speed_limit: None,
        when_done: None,
        checksum: None,
        verified: None,
        checksum_source: None,
    }
}

pub fn snapshot(items: Vec<ItemView>) -> Snapshot {
    Snapshot {
        seq: 10,
        info: HostInfo {
            version: "0".into(),
            protocol: 1,
            default_dir: "/tmp".into(),
            updates: false,
        },
        items,
        queues: vec![QueueView {
            id: QueueId(1),
            name: "main".into(),
            kind: QueueKind::Download,
            builtin: true,
            max_parallel: 4,
            retry_cap: None,
            schedule: None,
            actions: vec![],
            running: false,
            items: vec![],
            next_start_unix: None,
        }],
        categories: vec![],
        progress: vec![],
        countdown: None,
        online: true,
        global_limit: None,
        update: None,
    }
}

#[test]
fn views_filters_and_sorting() {
    let mut s = Store::new();
    s.apply_snapshot(snapshot(vec![
        item(ItemId(1), "b.iso", ItemStatus::Completed, 10),
        item(ItemId(2), "a.zip", ItemStatus::Paused, 20),
        item(ItemId(3), "c.mp4", ItemStatus::Queued, 30),
    ]));
    assert_eq!(s.index(), ids(&[3, 2, 1]), "newest first");
    s.sort_by(Col::Name);
    assert_eq!(s.index(), ids(&[2, 1, 3]));
    s.sort_by(Col::Name);
    assert_eq!(s.index(), ids(&[3, 1, 2]));
    s.set_view(View::Unfinished);
    assert_eq!(s.index(), ids(&[3, 2]));
    s.set_filter("ZIP", false);
    assert_eq!(s.index(), ids(&[2]));
    s.set_view(View::Finished);
    s.set_filter("zip", true);
    assert_eq!(s.index(), ids(&[2]), "F3 searches everything");
}

#[test]
fn downloading_and_failed_views() {
    let mut s = Store::new();
    s.apply_snapshot(snapshot(vec![
        item(ItemId(1), "a", ItemStatus::Downloading, 10),
        item(ItemId(2), "b", ItemStatus::Failed, 20),
        item(ItemId(3), "c", ItemStatus::Paused, 30),
    ]));
    s.set_view(View::Downloading);
    assert_eq!(s.index(), ids(&[1]));
    s.set_view(View::Failed);
    assert_eq!(s.index(), ids(&[2]));
    assert_eq!(s.count(&View::Failed), 1);
}

#[test]
fn events_after_snapshot_apply_older_ones_dont() {
    let mut s = Store::new();
    s.apply_snapshot(snapshot(vec![item(ItemId(1), "a", ItemStatus::Paused, 1)]));
    let old = EventMsg {
        seq: 9,
        event: Event::ItemRemoved(ItemId(1)),
    };
    assert!(!s.apply(&old));
    assert!(s.items.contains_key(&ItemId(1)));
    let new = EventMsg {
        seq: 11,
        event: Event::ItemChanged(item(ItemId(1), "a", ItemStatus::Completed, 1)),
    };
    s.apply(&new);
    assert_eq!(s.items[&ItemId(1)].status, ItemStatus::Completed);
    assert!(s.apply(&EventMsg {
        seq: 0,
        event: Event::Resync
    }));
}

#[test]
fn index_rebuilds_only_on_change() {
    let mut s = Store::new();
    s.apply_snapshot(snapshot(vec![item(ItemId(1), "a", ItemStatus::Paused, 1)]));
    s.index();
    let g = s.generation;
    s.index();
    assert_eq!(s.generation, g, "no change, no rebuild");
    // Progress doesn't rebuild unless sorting by a live column.
    s.apply(&EventMsg {
        seq: 12,
        event: Event::Progress(vec![ProgressView {
            id: ItemId(1),
            phase: Phase::Downloading,
            name: None,
            total: Some(1000),
            received: 500,
            durable: 400,
            speed: 10.0,
            eta_secs: Some(50),
            resumable: true,
            live: 2,
            attempt: 1,
            spans: vec![],
        }]),
    });
    s.index();
    assert_eq!(s.generation, g);
    s.sort_by(Col::Speed);
    s.index();
    assert_ne!(s.generation, g);
}
