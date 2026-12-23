//! Wire forms of the API, and the frozen names of protocol version 3.

use super::*;

#[test]
fn command_lines_split_on_spaces_outside_quotes() {
    assert_eq!(
        split_args(r#"x [File] -o"C:\My Files" "#),
        ["x", "[File]", r"-oC:\My Files"]
    );
    assert_eq!(split_args(r#"a "" b"#), ["a", "", "b"]);
    assert_eq!(split_args("   "), [] as [std::string::String; 0]);
}

/// "Clear it" (`Some(None)`) must not turn into "leave it alone" on the
/// way through JSON.
#[test]
fn patches_keep_clear_apart_from_unchanged() {
    fn round<T: Serialize + serde::de::DeserializeOwned>(v: &T) -> T {
        serde_json::from_str(&serde_json::to_string(v).unwrap()).unwrap()
    }
    let clear = QueuePatch {
        retry_cap: Some(None),
        schedule: Some(None),
        ..QueuePatch::default()
    };
    assert_eq!(round(&clear), clear);
    assert_eq!(round(&QueuePatch::default()), QueuePatch::default());
    let set = QueuePatch {
        retry_cap: Some(Some(3)),
        ..QueuePatch::default()
    };
    assert_eq!(round(&set), set);
    let clear = SettingsPatch {
        quota: Some(None),
        ..SettingsPatch::default()
    };
    assert_eq!(round(&clear), clear);
    assert!(round(&SettingsPatch::default()).is_empty());
}

#[test]
fn request_is_jsonrpc_method_params() {
    let v = serde_json::to_value(Request::from(ItemReq::Start {
        ids: vec![ItemId(3)],
    }))
    .unwrap();
    assert_eq!(
        v,
        serde_json::json!({"method": "items.start", "params": {"ids": [3]}})
    );
    let back: Request = serde_json::from_value(v).unwrap();
    assert_eq!(
        back,
        ItemReq::Start {
            ids: vec![ItemId(3)]
        }
        .into()
    );
    let v = serde_json::to_value(Request::from(AppReq::Snapshot)).unwrap();
    assert_eq!(v, serde_json::json!({"method": "app.snapshot"}));
    let back: Request = serde_json::from_value(v).unwrap();
    assert_eq!(back, AppReq::Snapshot.into());
    // A null params, as a JSON-RPC peer may send for a method without any.
    let back: Request =
        serde_json::from_value(serde_json::json!({"method": "app.snapshot", "params": null}))
            .unwrap();
    assert_eq!(back, AppReq::Snapshot.into());
}

#[test]
fn unknown_methods_and_bad_params_are_refused() {
    for v in [
        serde_json::json!({"method": "nothing.here"}),
        serde_json::json!({"method": "items.nothing"}),
        serde_json::json!({"method": "items.start", "params": {"ids": "x"}}),
    ] {
        assert!(serde_json::from_value::<Request>(v).is_err());
    }
}

#[test]
fn additive_fields_default() {
    let v = serde_json::json!({
        "id": 1, "url": "http://x/a", "name": "a", "dest_dir": "/d",
        "status": "paused", "added_unix": 5
    });
    let it: ItemView = serde_json::from_value(v).unwrap();
    assert_eq!(it.status, ItemStatus::Paused);
    assert_eq!(it.total, None);
    assert_eq!(it.queue, None);
}

#[test]
fn event_roundtrip() {
    let e = EventMsg {
        seq: 9,
        event: Event::Finished {
            id: ItemId(2),
            by_queue: true,
        },
    };
    let s = serde_json::to_string(&e).unwrap();
    assert_eq!(serde_json::from_str::<EventMsg>(&s).unwrap(), e);
}

// -- Frozen names ----------------------------------------------------------
//
// Protocol version 3 is frozen (docs/PROTOCOL.md): these names never change
// within it. Each match covers every variant, so a new method, event or answer
// doesn't build until its name is written here too; the tests check that the
// wire form uses exactly that name.

fn app_method(r: &AppReq) -> &'static str {
    match r {
        AppReq::Hello { .. } => "app.hello",
        AppReq::Snapshot => "app.snapshot",
        AppReq::Subscribe => "app.subscribe",
        AppReq::Diagnostics => "app.diagnostics",
        AppReq::SetWhenDone { .. } => "app.set_when_done",
        AppReq::SetGroupAction { .. } => "app.set_group_action",
        AppReq::CancelCountdown => "app.cancel_countdown",
        AppReq::RunCountdownNow => "app.run_countdown_now",
        AppReq::ShowUi { .. } => "app.show_ui",
        AppReq::Focused => "app.focused",
        AppReq::Quit => "app.quit",
        AppReq::CheckUpdates => "app.check_updates",
        AppReq::SkipUpdate { .. } => "app.skip_update",
        AppReq::InstallUpdate { .. } => "app.install_update",
        AppReq::CancelUpdate => "app.cancel_update",
    }
}

fn item_method(r: &ItemReq) -> &'static str {
    match r {
        ItemReq::Probe { .. } => "items.probe",
        ItemReq::Add(_) => "items.add",
        ItemReq::Start { .. } => "items.start",
        ItemReq::Pause { .. } => "items.pause",
        ItemReq::PauseAll => "items.pause_all",
        ItemReq::Remove { .. } => "items.remove",
        ItemReq::RemoveCompleted => "items.remove_completed",
        ItemReq::Update { .. } => "items.update",
        ItemReq::SetSpeedLimit { .. } => "items.set_speed_limit",
        ItemReq::WatchDetail { .. } => "items.watch_detail",
        ItemReq::Get { .. } => "items.get",
    }
}

fn queue_method(r: &QueueReq) -> &'static str {
    match r {
        QueueReq::Create { .. } => "queues.create",
        QueueReq::Update { .. } => "queues.update",
        QueueReq::Delete { .. } => "queues.delete",
        QueueReq::Start { .. } => "queues.start",
        QueueReq::Stop { .. } => "queues.stop",
        QueueReq::SetOrder { .. } => "queues.set_order",
        QueueReq::MoveItems { .. } => "queues.move_items",
        QueueReq::SetCategory(_) => "queues.set_category",
        QueueReq::List => "queues.list",
    }
}

fn browser_method(r: &BrowserReq) -> &'static str {
    match r {
        BrowserReq::Capture(_) => "browser.capture",
        BrowserReq::Take => "browser.take",
        BrowserReq::CaptureLinks(_) => "browser.capture_links",
        BrowserReq::TakeLinks => "browser.take_links",
        BrowserReq::List => "browser.list",
        BrowserReq::Setup { .. } => "browser.setup",
    }
}

fn settings_method(r: &SettingsReq) -> &'static str {
    match r {
        SettingsReq::Get => "settings.get",
        SettingsReq::Update(_) => "settings.update",
        SettingsReq::Autostart => "settings.autostart",
        SettingsReq::SetAutostart { .. } => "settings.set_autostart",
        SettingsReq::FreeSpace { .. } => "settings.free_space",
    }
}

fn method(r: &Request) -> &'static str {
    match r {
        Request::App(r) => app_method(r),
        Request::Items(r) => item_method(r),
        Request::Queues(r) => queue_method(r),
        Request::Browser(r) => browser_method(r),
        Request::Settings(r) => settings_method(r),
    }
}

fn event_type(e: &Event) -> &'static str {
    match e {
        Event::ItemAdded(_) => "item_added",
        Event::ItemChanged(_) => "item_changed",
        Event::ItemRemoved(_) => "item_removed",
        Event::Progress(_) => "progress",
        Event::Idle(_) => "idle",
        Event::Detail(_) => "detail",
        Event::QueueChanged(_) => "queue_changed",
        Event::QueueRemoved(_) => "queue_removed",
        Event::CategoriesChanged(_) => "categories_changed",
        Event::SettingsChanged(_) => "settings_changed",
        Event::Countdown(_) => "countdown",
        Event::CountdownCancelled => "countdown_cancelled",
        Event::Network { .. } => "network",
        Event::GlobalLimit(_) => "global_limit",
        Event::ShowUi { .. } => "show_ui",
        Event::LinksCopied(_) => "links_copied",
        Event::Captured => "captured",
        Event::Finished { .. } => "finished",
        Event::Notice { .. } => "notice",
        Event::UpdateAvailable(_) => "update_available",
        Event::UpdateChanged(_) => "update_changed",
        Event::Resync => "resync",
        Event::Quitting => "quitting",
    }
}

fn reply_kind(r: &Reply) -> &'static str {
    match r {
        Reply::Ok => "ok",
        Reply::Hello(_) => "hello",
        Reply::Snapshot(_) => "snapshot",
        Reply::Added(_) => "added",
        Reply::Probed(_) => "probed",
        Reply::QueueCreated(_) => "queue_created",
        Reply::Settings(_) => "settings",
        Reply::Autostart { .. } => "autostart",
        Reply::FreeSpace(_) => "free_space",
        Reply::Captured(_) => "captured",
        Reply::Captures(_) => "captures",
        Reply::LinkBatches(_) => "link_batches",
        Reply::Browsers(_) => "browsers",
        Reply::BrowserSetup(_) => "browser_setup",
        Reply::Diagnostics(_) => "diagnostics",
        Reply::Items(_) => "items",
        Reply::Queues(_) => "queues",
        Reply::Update(_) => "update",
    }
}

/// One of each request (the parameters don't matter here).
fn every_request() -> Vec<Request> {
    let (id, q) = (ItemId(1), QueueId(1));
    let cat = CategoryView {
        name: "c".into(),
        extensions: vec![],
        folder: None,
    };
    vec![
        AppReq::Hello { protocol: 3 }.into(),
        AppReq::Snapshot.into(),
        AppReq::Subscribe.into(),
        AppReq::Diagnostics.into(),
        AppReq::SetWhenDone { id, action: None }.into(),
        AppReq::SetGroupAction {
            ids: vec![id],
            action: GroupAction::OpenFolder,
        }
        .into(),
        AppReq::CancelCountdown.into(),
        AppReq::RunCountdownNow.into(),
        AppReq::ShowUi {
            add_url: None,
            batch: false,
            quit: false,
        }
        .into(),
        AppReq::Focused.into(),
        AppReq::Quit.into(),
        AppReq::CheckUpdates.into(),
        AppReq::SkipUpdate {
            version: "0.15.0".into(),
        }
        .into(),
        AppReq::InstallUpdate { when_idle: false }.into(),
        AppReq::CancelUpdate.into(),
        ItemReq::Probe {
            url: "u".into(),
            referer: None,
            cookies: None,
            user_agent: None,
        }
        .into(),
        ItemReq::Add(AddRequest::default()).into(),
        ItemReq::Start { ids: vec![id] }.into(),
        ItemReq::Pause { ids: vec![id] }.into(),
        ItemReq::PauseAll.into(),
        ItemReq::Remove {
            ids: vec![id],
            delete_files: false,
        }
        .into(),
        ItemReq::RemoveCompleted.into(),
        ItemReq::Update {
            id,
            patch: ItemPatch::default(),
        }
        .into(),
        ItemReq::SetSpeedLimit { id, limit: None }.into(),
        ItemReq::WatchDetail { id: None }.into(),
        ItemReq::Get { ids: vec![id] }.into(),
        QueueReq::Create {
            name: "n".into(),
            kind: QueueKind::Download,
        }
        .into(),
        QueueReq::Update {
            id: q,
            patch: QueuePatch::default(),
        }
        .into(),
        QueueReq::Delete { id: q }.into(),
        QueueReq::Start { id: q }.into(),
        QueueReq::Stop { id: q }.into(),
        QueueReq::SetOrder {
            id: q,
            ids: vec![id],
        }
        .into(),
        QueueReq::MoveItems {
            ids: vec![id],
            to: None,
        }
        .into(),
        QueueReq::SetCategory(cat).into(),
        QueueReq::List.into(),
        BrowserReq::Capture(Capture::default()).into(),
        BrowserReq::Take.into(),
        BrowserReq::CaptureLinks(LinkBatch::default()).into(),
        BrowserReq::TakeLinks.into(),
        BrowserReq::List.into(),
        BrowserReq::Setup {
            id: "firefox".into(),
        }
        .into(),
        SettingsReq::Get.into(),
        SettingsReq::Update(Box::default()).into(),
        SettingsReq::Autostart.into(),
        SettingsReq::SetAutostart { on: true }.into(),
        SettingsReq::FreeSpace { dir: "/".into() }.into(),
    ]
}

#[test]
fn every_method_keeps_its_frozen_name() {
    let all = every_request();
    assert_eq!(all.len(), 46, "one sample per method");
    let mut seen = std::collections::HashSet::new();
    for r in all {
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["method"], method(&r), "{r:?}");
        assert!(seen.insert(method(&r)), "two samples of {}", method(&r));
        let back: Request = serde_json::from_value(v).unwrap();
        assert_eq!(back, r);
    }
}

#[test]
fn every_event_and_answer_keeps_its_frozen_name() {
    let id = ItemId(1);
    let events = [
        Event::ItemRemoved(id),
        Event::Idle(id),
        Event::QueueRemoved(QueueId(1)),
        Event::CountdownCancelled,
        Event::Network { online: true },
        Event::GlobalLimit(None),
        Event::Captured,
        Event::LinksCopied(vec![]),
        Event::Finished {
            id,
            by_queue: false,
        },
        Event::Notice {
            level: NoticeLevel::Info,
            text: "t".into(),
            item: None,
        },
        Event::Resync,
        Event::Quitting,
        Event::UpdateAvailable(UpdateView::default()),
        Event::UpdateChanged(UpdateView::default()),
    ];
    for e in events {
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["type"], event_type(&e), "{e:?}");
    }
    let replies = [
        Reply::QueueCreated(QueueId(1)),
        Reply::Autostart {
            supported: true,
            on: false,
        },
        Reply::FreeSpace(None),
        Reply::Captured(true),
        Reply::Captures(vec![]),
        Reply::LinkBatches(vec![]),
        Reply::Browsers(vec![]),
        Reply::Added(AddOutcome::Added(id)),
        Reply::Items(ItemsView::default()),
        Reply::Queues(QueuesView::default()),
        Reply::Update(None),
    ];
    for r in replies {
        let v = serde_json::to_value(&r).unwrap();
        let key = v
            .as_object()
            .and_then(|o| o.keys().next().cloned())
            .unwrap();
        assert_eq!(key, reply_kind(&r), "{r:?}");
    }
    assert_eq!(serde_json::to_value(Reply::Ok).unwrap(), "ok");
}

/// These words appear in views, so the list can't grow within version 3.
#[test]
fn update_steps_are_frozen() {
    let steps = [
        (UpdateStep::Offered, "offered"),
        (UpdateStep::Downloading, "downloading"),
        (UpdateStep::Waiting, "waiting"),
        (UpdateStep::Installing, "installing"),
        (UpdateStep::Failed, "failed"),
    ];
    for (step, word) in steps {
        assert_eq!(serde_json::to_value(step).unwrap(), word);
    }
    // A host from before 0.15.0 sends no step.
    let old = r#"{"version": "0.14.0", "notes": "n"}"#;
    let view: UpdateView = serde_json::from_str(old).unwrap();
    assert_eq!(view.step, UpdateStep::Offered);
}

#[test]
fn error_codes_are_frozen() {
    let codes = [
        (ErrorCode::InvalidRequest, 1, "invalid_request"),
        (ErrorCode::NotFound, 2, "not_found"),
        (ErrorCode::Conflict, 3, "conflict"),
        (ErrorCode::Internal, 4, "internal"),
        (ErrorCode::Unsupported, 5, "unsupported"),
        (ErrorCode::Network, 6, "network"),
    ];
    for (c, n, word) in codes {
        assert_eq!(c.rpc_code(), n);
        assert_eq!(ErrorCode::from_rpc_code(n), c);
        assert_eq!(serde_json::to_value(c).unwrap(), word);
    }
    assert_eq!(ErrorCode::from_rpc_code(-32601), ErrorCode::InvalidRequest);
    assert_eq!(ErrorCode::from_rpc_code(-32603), ErrorCode::Internal);
    assert_eq!(
        crate::PROTOCOL_VERSION,
        3,
        "version 3 is frozen: see docs/PROTOCOL.md"
    );
}
