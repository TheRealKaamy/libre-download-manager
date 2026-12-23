//! GUI behaviour against a fake host: toolbar enablement,
//! keyboard selection, delete flow, filter, virtualization, zero idle repaint.

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use common::{Fake, ids, item, snapshot};
use egui::{Key, Modifiers, ViewportCommand, ViewportEvent, ViewportId};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use jiff::civil::time;
use ldm_gui::LdmApp;
use ldm_ipc::api::{AppReq, Event, ItemReq, QueueReq, Settings, SettingsReq};
use ldm_ipc::api::{ItemId, ItemStatus, Phase, ProgressView, QueueId, Request, Snapshot};
use ldm_model::schedule::{Days, Schedule};

/// The settings a request writes: (stored key, value) pairs.
fn set_pairs(r: &Request) -> Vec<(String, serde_json::Value)> {
    match r {
        Request::Settings(SettingsReq::Update(p)) => Settings::entries(p)
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
        _ => Vec::new(),
    }
}

fn three() -> Snapshot {
    // Newest first: c (downloading), b (completed), a (paused).
    snapshot(
        vec![
            item(1, "a.zip", ItemStatus::Paused, 10),
            item(2, "b.iso", ItemStatus::Completed, 20),
            item(3, "c.mp4", ItemStatus::Downloading, 30),
        ],
        vec![ProgressView {
            id: ItemId(3),
            phase: Phase::Downloading,
            name: None,
            total: Some(1000),
            received: 400,
            durable: 300,
            speed: 1e6,
            eta_secs: Some(1),
            resumable: true,
            live: 4,
            attempt: 1,
            spans: vec![],
        }],
    )
}

fn harness(snap: Snapshot) -> (Harness<'static, LdmApp>, Fake) {
    harness_sized(snap, egui::vec2(1200.0, 700.0))
}

fn harness_sized(snap: Snapshot, size: egui::Vec2) -> (Harness<'static, LdmApp>, Fake) {
    let fake = Fake::new(snap);
    let app = LdmApp::new(Box::new(fake.clone()));
    let mut h = Harness::builder()
        .with_size(size)
        .build_ui_state(|ui, app: &mut LdmApp| app.frame(ui), app);
    h.run();
    (h, fake)
}

/// The text field labelled `label` (rows also have a plain label with that text).
fn input<'a>(h: &'a Harness<'_, LdmApp>, label: &'a str) -> egui_kittest::Node<'a> {
    h.query_all_by_label(label)
        .find(|n| n.accesskit_node().role() == egui::accesskit::Role::TextInput)
        .expect("text field")
}

/// A few frames, for windows that ask for timed repaints (the batch list while it
/// looks up sizes), where `run` would wait for the UI to settle.
fn steps(h: &mut Harness<'_, LdmApp>, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

fn sent(f: &Fake) -> Vec<Request> {
    f.sent()
}

fn disabled(h: &Harness<'_, LdmApp>, label: &str) -> bool {
    h.get_by_label(label).accesskit_node().is_disabled()
}

#[test]
fn toolbar_follows_selection_and_space_resumes() {
    let (mut h, f) = harness(three());
    assert!(disabled(&h, "Resume"));
    assert!(disabled(&h, "Delete"));
    assert!(!disabled(&h, "Stop all"), "something is downloading");

    h.get_by_label("a.zip").click();
    h.run();
    assert_eq!(
        h.state().selection().iter().copied().collect::<Vec<_>>(),
        ids(&[1])
    );
    assert!(!disabled(&h, "Resume"));
    assert!(disabled(&h, "Stop"), "a paused item can't be stopped");
    assert!(!disabled(&h, "Delete"));

    h.key_press(Key::Space);
    h.run();
    assert!(sent(&f).contains(&Request::Items(ItemReq::Start {
        ids: vec![ItemId(1)]
    })));
}

#[test]
fn keyboard_selection_and_delete_flow() {
    let (mut h, f) = harness(three());
    h.key_press(Key::ArrowDown);
    h.run();
    assert_eq!(
        h.state().selection().iter().copied().collect::<Vec<_>>(),
        ids(&[3])
    );
    h.key_press_modifiers(Modifiers::SHIFT, Key::ArrowDown);
    h.run();
    assert_eq!(
        h.state().selection().iter().copied().collect::<Vec<_>>(),
        ids(&[2, 3])
    );

    h.key_press(Key::Delete);
    h.run();
    h.get_by_label_contains("Remove 2 downloads");
    h.key_press(Key::Enter);
    h.run();
    assert!(sent(&f).contains(&Request::Items(ItemReq::Remove {
        ids: vec![ItemId(2), ItemId(3)],
        delete_files: false
    })));
    assert!(
        h.query_by_label_contains("Remove 2 downloads").is_none(),
        "dialog closed"
    );
}

#[test]
fn escape_cancels_delete() {
    let (mut h, f) = harness(three());
    h.get_by_label("b.iso").click();
    h.run();
    h.key_press(Key::Delete);
    h.run();
    h.get_by_label_contains("Remove this download");
    h.key_press(Key::Escape);
    h.run();
    assert!(h.query_by_label_contains("Remove this download").is_none());
    assert!(
        !sent(&f)
            .iter()
            .any(|r| matches!(r, Request::Items(ItemReq::Remove { .. })))
    );
}

#[test]
fn filter_narrows_the_list() {
    let (mut h, _f) = harness(three());
    h.key_press_modifiers(Modifiers::COMMAND, Key::F);
    h.run();
    h.get_by_role(egui::accesskit::Role::TextInput)
        .type_text("iso");
    h.run();
    assert!(h.query_by_label("b.iso").is_some());
    assert!(h.query_by_label("a.zip").is_none());
    assert!(h.query_by_label("c.mp4").is_none());
}

#[test]
fn add_url_probes_then_file_info_starts_the_download() {
    let (mut h, f) = harness(three());
    h.key_press_modifiers(Modifiers::COMMAND, Key::N);
    h.run();
    // The address field has focus when the window opens.
    h.query_all_by_role(egui::accesskit::Role::TextInput)
        .find(egui_kittest::Node::is_focused)
        .expect("a focused text field")
        .type_text("https://example.invalid/talk.mp4");
    h.run();
    h.key_press(Key::Enter);
    h.run();
    assert!(
        sent(&f)
            .iter()
            .any(|r| matches!(r, Request::Items(ItemReq::Probe { url, .. })
        if url == "https://example.invalid/talk.mp4"))
    );
    // File Info: the probed name, size and the suggested category and folder.
    h.get_by_label_contains("181 MB");
    h.get_by_label("Start download").click();
    h.run();
    let add = sent(&f).into_iter().find_map(|r| match r {
        Request::Items(ItemReq::Add(a)) => Some(a),
        _ => None,
    });
    let add = add.expect("an Add request");
    assert_eq!(add.url, "https://example.invalid/talk.mp4");
    assert_eq!(add.file_name.as_deref(), Some("talk.mp4"));
    assert_eq!(add.category.as_deref(), Some("Video"));
    assert_eq!(add.dest_dir.as_deref(), Some("/home/user/Videos"));
    assert!(add.start);
    // The flow ends in the new download's progress window.
    assert!(
        h.query_by_label("Start download").is_none(),
        "File Info closed"
    );
    assert_eq!(
        h.state().progress_windows().len(),
        1,
        "progress window open"
    );
}

#[test]
fn a_download_from_the_browser_opens_file_info_and_keeps_its_cookies() {
    let (mut h, f) = harness(three());
    f.s.lock().unwrap().captures.push(ldm_ipc::api::Capture {
        url: "https://example.invalid/members/talk.mp4".into(),
        referer: Some("https://example.invalid/videos".into()),
        cookies: Some("session=abc".into()),
        user_agent: Some("TestBrowser/1".into()),
        file_name: Some("/home/user/Downloads/talk.mp4".into()),
        ..Default::default()
    });
    f.push_event(ldm_ipc::api::Event::Captured);
    // A focused field blinks its cursor: step frames instead of waiting for idle.
    h.run_steps(6);
    let probe = sent(&f).into_iter().find_map(|r| match r {
        Request::Items(ItemReq::Probe {
            url,
            referer,
            cookies,
            user_agent,
        }) => Some((url, referer, cookies, user_agent)),
        _ => None,
    });
    let (url, referer, cookies, ua) = probe.expect("the address was checked");
    assert_eq!(url, "https://example.invalid/members/talk.mp4");
    assert_eq!(referer.as_deref(), Some("https://example.invalid/videos"));
    assert_eq!(cookies.as_deref(), Some("session=abc"));
    assert_eq!(ua.as_deref(), Some("TestBrowser/1"));
    h.get_by_label("Start download").click();
    h.run_steps(3);
    let add = sent(&f)
        .into_iter()
        .find_map(|r| match r {
            Request::Items(ItemReq::Add(a)) => Some(a),
            _ => None,
        })
        .expect("an Add request");
    assert_eq!(add.cookies.as_deref(), Some("session=abc"));
    assert_eq!(add.user_agent.as_deref(), Some("TestBrowser/1"));
    assert_eq!(
        add.referer.as_deref(),
        Some("https://example.invalid/videos")
    );
    assert!(add.start);
}

/// The server's checksum fills File Info's field. Left as it is, it isn't sent
/// as the user's (the engine reads it from the server again and records where it
/// came from); a checksum the user pastes over it is sent as theirs.
#[test]
fn file_info_fills_in_the_servers_checksum() {
    let server = "ab".repeat(32);
    for (edit, expect) in [(None, None), (Some("cd".repeat(32)), Some("cd".repeat(32)))] {
        let (mut h, f) = harness(three());
        h.key_press_modifiers(Modifiers::COMMAND, Key::N);
        h.run();
        h.query_all_by_role(egui::accesskit::Role::TextInput)
            .find(egui_kittest::Node::is_focused)
            .expect("a focused text field")
            .type_text("https://example.invalid/withsum/disk.iso");
        h.run();
        h.key_press(Key::Enter);
        h.run();
        let field = h.get_by_label("Checksum");
        assert_eq!(field.value().as_deref(), Some(server.as_str()));
        if let Some(t) = &edit {
            field.click();
            h.run();
            h.key_press_modifiers(Modifiers::COMMAND, Key::A);
            h.get_by_label("Checksum").type_text(t);
            h.run();
        }
        h.get_by_label("Start download").click();
        h.run_steps(3);
        let add = sent(&f)
            .into_iter()
            .find_map(|r| match r {
                Request::Items(ItemReq::Add(a)) => Some(a),
                _ => None,
            })
            .expect("an Add request");
        assert_eq!(add.checksum, expect);
    }
}

/// Links selected in the browser open the batch window as one list:
/// unchecked links stay out, a new queue is made first, and every link is added
/// to it with its own cookies and the page as referrer.
#[test]
fn selected_links_from_the_browser_go_into_a_new_queue() {
    use ldm_ipc::api::{BrowserLink, LinkBatch};
    let (mut h, f) = harness(three());
    let links: Vec<BrowserLink> = (1..=4)
        .map(|i| BrowserLink {
            url: format!("https://dl.example.org/files/part{i}.rar"),
            text: Some(format!("Part {i}")),
            cookies: Some(format!("s={i}")),
        })
        .collect();
    f.s.lock().unwrap().link_batches.push(LinkBatch {
        page: Some("https://www.example.org/downloads".into()),
        user_agent: Some("TestBrowser/1".into()),
        links,
    });
    f.push_event(ldm_ipc::api::Event::Captured);
    // The window looks up sizes, so it keeps repainting: step frames.
    h.run_steps(4);
    assert!(
        h.query_by_label("Links you selected on www.example.org")
            .is_some()
    );
    h.get_by_label("https://dl.example.org/files/part2.rar")
        .click();
    h.run_steps(2);
    h.query_all_by_label("Queue")
        .find(|n| n.accesskit_node().role() != egui::accesskit::Role::Label)
        .expect("the queue drop-down")
        .click();
    h.run_steps(2);
    h.get_by_label("New queue...").click();
    h.run_steps(3);
    let name = h.get_by_label("Queue name");
    assert_eq!(name.value().as_deref(), Some("example.org"));
    h.get_by_label("Add 3").click();
    h.run_steps(4);
    let sent = sent(&f);
    let made = sent
        .iter()
        .position(|r| matches!(r, Request::Queues(QueueReq::Create { name, .. }) if name == "example.org"))
        .expect("the queue was made");
    let adds: Vec<_> = sent
        .iter()
        .enumerate()
        .filter_map(|(i, r)| match r {
            Request::Items(ItemReq::Add(a)) => Some((i, a.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(adds.len(), 3, "the unchecked link stays out");
    for (i, a) in &adds {
        assert!(*i > made, "added before the queue existed");
        assert_eq!(a.queue, Some(QueueId(77)));
        assert_eq!(
            a.referer.as_deref(),
            Some("https://www.example.org/downloads")
        );
        assert_eq!(a.user_agent.as_deref(), Some("TestBrowser/1"));
        let n = a
            .url
            .trim_end_matches(".rar")
            .rsplit("part")
            .next()
            .unwrap();
        assert_eq!(a.cookies.as_deref(), Some(format!("s={n}").as_str()));
        assert!(!a.url.contains("part2"));
    }
}

#[test]
fn starting_at_sign_in_is_an_option() {
    let (mut h, f) = harness(three());
    h.get_by_label("Options").click();
    h.run();
    let cb = h.get_by_label("Start LDM when I sign in");
    cb.click();
    h.run();
    assert!(
        sent(&f)
            .iter()
            .any(|r| matches!(r, Request::Settings(SettingsReq::SetAutostart { on: true })))
    );
}

#[test]
fn only_visible_rows_are_laid_out() {
    let items = (0..10_000)
        .map(|i| item(i + 1, &format!("file-{i:05}.bin"), ItemStatus::Paused, i))
        .collect();
    let (h, _f) = harness(snapshot(items, vec![]));
    let rows = h.query_all_by_label_contains("file-").count();
    assert!(rows > 5 && rows < 100, "laid out {rows} rows");
}

#[test]
fn idle_window_requests_no_repaint() {
    // Nothing downloading: after settling, egui must not schedule another frame.
    let snap = snapshot(vec![item(1, "a.zip", ItemStatus::Paused, 1)], vec![]);
    let (mut h, f) = harness(snap);
    h.run();
    let out = h.output();
    let delay = out
        .viewport_output
        .get(&egui::ViewportId::ROOT)
        .map_or(Duration::MAX, |v| v.repaint_delay);
    assert_eq!(
        delay,
        Duration::MAX,
        "idle frame scheduled a repaint in {delay:?}"
    );
    assert_eq!(f.wakes.load(Ordering::SeqCst), 1, "waker installed once");
}

#[test]
fn view_menu_choices_are_saved() {
    let (mut h, f) = harness(three());
    h.get_by_label("View").click();
    h.run();
    h.get_by_label("Compact").click();
    h.run();
    assert_eq!(h.state().density(), ldm_gui::Density::Compact);
    h.get_by_label("View").click();
    h.run();
    h.get_by_label("Light").click();
    h.run();
    assert_eq!(h.ctx.theme(), egui::Theme::Light);
    let saved = |k: &str, v: &str| {
        sent(&f).iter().any(|r| {
            set_pairs(r)
                .iter()
                .any(|(key, value)| key == k && value == &serde_json::json!(v))
        })
    };
    assert!(saved("ui.density", "compact"));
    assert!(saved("ui.theme", "light"));
}

#[test]
fn menu_entries_share_one_height_and_width() {
    let (mut h, _f) = harness(three());
    h.get_by_label("Downloads").click();
    h.run();
    let rects: Vec<egui::Rect> = ["Resume", "Stop all", "Delete...", "Select all"]
        .iter()
        .map(|l| {
            h.query_all_by_label(l)
                .map(|n| n.rect())
                .find(|r| r.height() < 40.0 && r.width() > 100.0)
                .unwrap_or_else(|| panic!("menu entry {l}"))
        })
        .collect();
    for r in &rects {
        assert_eq!(r.height(), ldm_gui::theme::MENU_ITEM_H);
        assert_eq!(r.width(), rects[0].width());
        assert!(r.width() >= ldm_gui::theme::MENU_MIN_W && r.width() < 400.0);
    }
}

#[test]
fn header_right_click_opens_the_column_chooser() {
    let (mut h, _f) = harness(three());
    h.get_by_label("Sort by Size").click_secondary();
    h.run();
    assert!(h.query_by_label("Reset columns").is_some());
}

#[test]
fn dragging_a_header_reorders_columns() {
    use ldm_gui::store::Col;
    let (mut h, _f) = harness(three());
    let from = h.get_by_label("Sort by Speed").rect().center();
    let to = h.get_by_label("Sort by Size").rect().left_center() + egui::vec2(4.0, 0.0);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    h.event(egui::Event::PointerMoved(from));
    h.event(button(from, true));
    h.run();
    for t in [0.3, 0.6, 1.0] {
        h.event(egui::Event::PointerMoved(from + (to - from) * t));
        h.run();
    }
    h.event(button(to, false));
    h.run();
    let cols = h.state().columns();
    let pos = |c| cols.iter().position(|x| *x == c).unwrap();
    assert!(pos(Col::Speed) < pos(Col::Size), "{cols:?}");
    assert_eq!(cols[0], Col::Name);
}

#[test]
fn clicking_a_header_still_sorts() {
    use ldm_gui::store::Col;
    let (mut h, _f) = harness(three());
    h.get_by_label("Sort by Size").click();
    h.run();
    assert_eq!(h.state().store().sort().col, Col::Size);
}

#[test]
fn zoom_keys_step_and_are_saved() {
    let (mut h, f) = harness(three());
    h.key_press_modifiers(Modifiers::COMMAND, Key::Equals);
    h.run();
    assert!((h.ctx.zoom_factor() - 1.1).abs() < 1e-3);
    h.key_press_modifiers(Modifiers::COMMAND, Key::Num0);
    h.run();
    assert!((h.ctx.zoom_factor() - 1.0).abs() < 1e-3);
    assert!(
        sent(&f)
            .iter()
            .any(|r| set_pairs(r).iter().any(|(key, _)| key == "ui.zoom"))
    );
}

#[test]
fn enter_on_an_unfinished_download_opens_its_progress_window() {
    // Tall enough for the whole download window (embedded in tests).
    let (mut h, f) = harness_sized(three(), egui::vec2(1200.0, 960.0));
    // Newest first: c.mp4 (downloading) is the first row.
    h.key_press(Key::ArrowDown);
    h.run();
    h.key_press(Key::Enter);
    h.run();
    assert_eq!(h.state().progress_windows(), ids(&[3]));
    // The counter moves on between samples (1 MB/s in the fixture), so only the row.
    h.get_by_label_contains("Downloaded:");
    h.get_by_label_contains("File size: 1.00 kB");
    assert!(
        sent(&f).contains(&Request::Items(ItemReq::WatchDetail {
            id: Some(ItemId(3))
        })),
        "details are open by default and ask the host for connections"
    );
    h.get_by_label_contains("Hide details").click();
    h.run();
    h.get_by_label_contains("Show details").click();
    h.run();
    h.get_by_label("Cancel").click();
    h.run();
    assert!(sent(&f).contains(&Request::Items(ItemReq::Pause {
        ids: vec![ItemId(3)]
    })));
    assert_eq!(h.state().progress_windows(), [] as [ItemId; 0]);
    assert!(sent(&f).contains(&Request::Items(ItemReq::WatchDetail { id: None })));
}

#[test]
fn finished_download_shows_the_complete_window_unless_switched_off() {
    use ldm_ipc::api::Event;
    let (mut h, f) = harness(three());
    f.push_event(Event::Finished {
        id: ItemId(2),
        by_queue: false,
    });
    h.run();
    h.get_by_label("Don't show this window again").click();
    h.run();
    h.get_by_label("Close").click();
    h.run();
    assert!(h.query_by_label("Don't show this window again").is_none());
    assert!(
        sent(&f).iter().any(|r| set_pairs(r)
            .iter()
            .any(|(key, value)| key == "downloads.show_complete"
                && value == &serde_json::json!(false)))
    );
    f.push_event(Event::Finished {
        id: ItemId(1),
        by_queue: false,
    });
    h.run();
    assert!(h.query_by_label("Don't show this window again").is_none());
}

#[test]
fn queue_runs_get_no_complete_window() {
    use ldm_ipc::api::Event;
    let (mut h, f) = harness(three());
    f.push_event(Event::Finished {
        id: ItemId(2),
        by_queue: true,
    });
    h.run();
    assert!(h.query_by_label("Don't show this window again").is_none());
}

#[test]
fn properties_save_only_what_changed() {
    fn field<'a>(h: &'a Harness<'_, LdmApp>) -> egui_kittest::Node<'a> {
        h.query_all_by_label("Description")
            .find(|n| n.accesskit_node().role() == egui::accesskit::Role::TextInput)
            .expect("description field")
    }
    let (mut h, f) = harness(three());
    h.get_by_label("a.zip").click_secondary();
    h.run();
    h.get_by_label("Properties...").click();
    h.run();
    field(&h).click();
    h.run();
    field(&h).type_text("lecture slides");
    h.run();
    h.get_by_label("Save").click();
    h.run();
    let patch = sent(&f).into_iter().find_map(|r| match r {
        Request::Items(ItemReq::Update {
            id: ItemId(1),
            patch,
        }) => Some(patch),
        _ => None,
    });
    let patch = patch.expect("an Update request");
    assert_eq!(patch.description.as_deref(), Some("lecture slides"));
    assert_eq!(
        (patch.url, patch.referer, patch.category),
        (None, None, None)
    );
}

#[test]
fn a_checksum_pasted_in_properties_is_sent_and_its_state_shown() {
    let mut snap = three();
    snap.items[0].checksum = Some("md5:d41d8cd98f00b204e9800998ecf8427e".into());
    let (mut h, f) = harness(snap);
    h.get_by_label("a.zip").click_secondary();
    h.run();
    h.get_by_label("Properties...").click();
    h.run();
    h.get_by_label_contains("MD5: checked when the download finishes");
    input(&h, "Checksum").click();
    h.run();
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    input(&h, "Checksum")
        .type_text("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  a.zip");
    h.run();
    h.get_by_label("Save").click();
    h.run();
    let patch = sent(&f)
        .into_iter()
        .find_map(|r| match r {
            Request::Items(ItemReq::Update {
                id: ItemId(1),
                patch,
            }) => Some(patch),
            _ => None,
        })
        .expect("an Update request");
    assert_eq!(
        patch.checksum.as_deref(),
        Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  a.zip")
    );
    assert_eq!(patch.description, None);
}

#[test]
fn unreachable_address_can_be_added_anyway() {
    let (mut h, f) = harness(three());
    h.key_press_modifiers(Modifiers::COMMAND, Key::N);
    h.run();
    h.query_all_by_role(egui::accesskit::Role::TextInput)
        .find(egui_kittest::Node::is_focused)
        .unwrap()
        .type_text("https://offline.invalid/notes.pdf");
    h.run();
    h.key_press(Key::Enter);
    h.run();
    h.get_by_label_contains("couldn't connect to the server");
    h.get_by_label("Add anyway").click();
    h.run();
    h.get_by_label_contains("Size unknown until");
    h.get_by_label("Download later").click();
    h.run();
    let add = sent(&f).into_iter().find_map(|r| match r {
        Request::Items(ItemReq::Add(a)) => Some(a),
        _ => None,
    });
    let add = add.expect("an Add request");
    assert_eq!(add.file_name.as_deref(), Some("notes.pdf"));
    assert!(!add.start);
    assert_eq!(add.queue, Some(QueueId(1)), "later = the main queue");
}

#[test]
fn duplicate_file_can_be_replaced() {
    let (mut h, f) = harness(three());
    h.key_press_modifiers(Modifiers::COMMAND, Key::N);
    h.run();
    h.query_all_by_role(egui::accesskit::Role::TextInput)
        .find(egui_kittest::Node::is_focused)
        .unwrap()
        .type_text("https://example.invalid/dup.bin");
    h.run();
    h.key_press(Key::Enter);
    h.run();
    h.get_by_label("Start download").click();
    h.run();
    h.get_by_label_contains("A file with this name already exists");
    h.get_by_label("Replace the file").click();
    h.run();
    assert!(
        sent(&f)
            .iter()
            .any(|r| matches!(r, Request::Items(ItemReq::Add(a))
        if a.on_duplicate == Some(ldm_ipc::api::DuplicateChoice::Overwrite)))
    );
    assert!(
        h.query_by_label("Start download").is_none(),
        "flow finished"
    );
}

#[test]
fn added_addresses_are_remembered_and_can_be_cleared() {
    let (mut h, f) = harness(three());
    h.key_press_modifiers(Modifiers::COMMAND, Key::N);
    h.run();
    h.query_all_by_role(egui::accesskit::Role::TextInput)
        .find(egui_kittest::Node::is_focused)
        .unwrap()
        .type_text("https://example.invalid/one.iso");
    h.run();
    h.key_press(Key::Enter);
    h.run();
    h.get_by_label("Start download").click();
    h.run();
    let saved = |v: serde_json::Value| {
        sent(&f).iter().any(|r| {
            set_pairs(r)
                .iter()
                .any(|(key, value)| key == "ui.add_url_history" && value == &v)
        })
    };
    assert!(saved(serde_json::json!([
        "https://example.invalid/one.iso"
    ])));
    h.key_press_modifiers(Modifiers::COMMAND, Key::N);
    h.run();
    h.get_by_label("Recent addresses").click();
    h.run();
    h.get_by_label("https://example.invalid/one.iso").click();
    h.run();
    let probes = |f: &Fake| {
        sent(f)
            .iter()
            .filter(|r| matches!(r, Request::Items(ItemReq::Probe { url, .. }) if url == "https://example.invalid/one.iso"))
            .count()
    };
    assert_eq!(probes(&f), 1);
    h.get_by_label("OK").click();
    h.run();
    assert_eq!(probes(&f), 2, "the picked address went into the field");
    h.get_by_label("Cancel").click();
    h.run();
    h.key_press_modifiers(Modifiers::COMMAND, Key::N);
    h.run();
    h.get_by_label("Recent addresses").click();
    h.run();
    h.get_by_label_contains("Clear history").click();
    h.run();
    assert!(saved(serde_json::json!([])));
}

#[test]
fn when_done_choice_opens_the_folder_instead_of_the_complete_window() {
    use ldm_ipc::api::Event;
    let (mut h, f) = harness(three());
    h.key_press(Key::ArrowDown);
    h.run();
    h.key_press(Key::Enter);
    h.run();
    h.get_by_label("When done").click();
    h.run();
    h.get_by_label("Do nothing").click();
    h.run();
    f.push_event(Event::Finished {
        id: ItemId(3),
        by_queue: false,
    });
    h.run();
    assert_eq!(h.state().progress_windows(), [] as [ItemId; 0]);
    assert!(
        h.query_by_label("Don't show this window again").is_none(),
        "the window's choice wins over the setting"
    );
}

#[test]
fn batch_pattern_adds_each_checked_address_to_the_queue() {
    // Tall enough that the embedded window's buttons are on screen.
    let (mut h, f) = harness_sized(three(), egui::vec2(1280.0, 900.0));
    h.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::N);
    steps(&mut h, 3);
    h.get_by_label("Address").type_text("http://h/f.part*.rar");
    steps(&mut h, 3);
    h.get_by_label("http://h/f.part1.rar");
    h.get_by_label("http://h/f.part2.rar").click();
    steps(&mut h, 3);
    h.get_by_label("Add 9").click();
    steps(&mut h, 3);
    let adds: Vec<_> = f
        .sent()
        .into_iter()
        .filter_map(|r| match r {
            Request::Items(ItemReq::Add(a)) => Some(a),
            _ => None,
        })
        .collect();
    assert_eq!(adds.len(), 9);
    assert_eq!(adds[0].url, "http://h/f.part1.rar");
    assert!(adds.iter().all(|a| a.queue == Some(QueueId(1)) && !a.start));
    assert!(!adds.iter().any(|a| a.url.ends_with("part2.rar")));
    assert_eq!(adds[8].url, "http://h/f.part10.rar");
}

#[test]
fn pasting_several_links_opens_the_batch_list() {
    let (mut h, _f) = harness(three());
    h.state_mut().act(ldm_gui::Action::AddUrl(Some(
        "http://h/a.r00\nhttp://h/a.r01 http://h/a.r00".into(),
    )));
    steps(&mut h, 3);
    h.get_by_label_contains("2 of 2 addresses");
    h.get_by_label("http://h/a.r01");
}

#[test]
fn tray_requests_open_add_url_or_the_batch_window() {
    use ldm_ipc::api::Event;
    let (mut h, f) = harness_sized(three(), egui::vec2(1280.0, 900.0));
    f.push_event(Event::ShowUi {
        add_url: Some(String::new()),
        batch: false,
        quit: false,
    });
    for _ in 0..3 {
        h.step();
    }
    h.get_by_label("Recent addresses");
    let (mut h, f) = harness_sized(three(), egui::vec2(1280.0, 900.0));
    f.push_event(Event::ShowUi {
        add_url: None,
        batch: true,
        quit: false,
    });
    for _ in 0..3 {
        h.step();
    }
    h.get_by_label("From a pattern");
}

#[test]
fn exit_quits_the_host_not_only_the_window() {
    // Nothing running: no question.
    let (mut h, f) = harness(snapshot(
        vec![item(1, "a.zip", ItemStatus::Paused, 10)],
        vec![],
    ));
    h.state_mut().act(ldm_gui::Action::Quit);
    h.run();
    assert!(f.sent().contains(&Request::App(AppReq::Quit)));
}

#[test]
fn quitting_while_downloading_asks_first() {
    use ldm_ipc::api::Event;
    let (mut h, f) = harness(three());
    h.state_mut().act(ldm_gui::Action::Quit);
    h.run();
    h.get_by_label_contains("1 download is running");
    assert!(
        !f.sent().contains(&Request::App(AppReq::Quit)),
        "not before the answer"
    );
    // Escape keeps LDM running.
    h.key_press(Key::Escape);
    h.run();
    assert!(h.query_by_label_contains("1 download is running").is_none());
    assert!(!f.sent().contains(&Request::App(AppReq::Quit)));
    // The tray's Quit asks the same way; Enter says yes.
    f.push_event(Event::ShowUi {
        add_url: None,
        batch: false,
        quit: true,
    });
    for _ in 0..3 {
        h.step();
    }
    h.get_by_label_contains("1 download is running");
    h.key_press(Key::Enter);
    h.run();
    assert!(f.sent().contains(&Request::App(AppReq::Quit)));
}

#[test]
fn shutdown_after_this_download_is_sent_to_the_host() {
    use ldm_ipc::api::WhenDone;
    let (mut h, f) = harness(three());
    h.key_press(Key::ArrowDown);
    h.run();
    h.key_press(Key::Enter);
    h.run();
    h.get_by_label("When done").click();
    h.run();
    h.get_by_label("Shut down").click();
    h.run();
    assert!(f.sent().contains(&Request::App(AppReq::SetWhenDone {
        id: ItemId(3),
        action: Some(WhenDone::Shutdown),
    })));
}

#[test]
fn setting_when_done_on_a_queue_moves_it_off_the_download() {
    use ldm_gui::store::Holder;
    use ldm_ipc::api::WhenDone;
    let (mut h, f) = harness(three());
    h.state_mut().act(ldm_gui::Action::SetWhenDone(
        Holder::Item(ItemId(3)),
        Some(WhenDone::Sleep),
    ));
    h.run();
    h.step(); // actions run at the end of a frame; draw once more
    let armed = h.state().store().armed().unwrap();
    assert_eq!(
        (armed.holder, armed.action),
        (Holder::Item(ItemId(3)), WhenDone::Sleep)
    );
    // The chip in the status strip names where it is set.
    h.get(egui_kittest::kittest::by().predicate(|n| {
        let has = |t: Option<String>| t.is_some_and(|v| v.contains("Sleep after"));
        has(n.value()) || has(n.label())
    }));
    h.state_mut().act(ldm_gui::Action::SetWhenDone(
        Holder::Queue(QueueId(1)),
        Some(WhenDone::Shutdown),
    ));
    h.run();
    let armed = h.state().store().armed().unwrap();
    assert_eq!(armed.holder, Holder::Queue(QueueId(1)));
    assert_eq!(
        h.state().store().items[&ItemId(3)].when_done,
        None,
        "moved, not doubled"
    );
    assert!(
        f.sent()
            .iter()
            .any(|r| matches!(r, Request::Queues(QueueReq::Update { id: QueueId(1), .. })))
    );
}

#[test]
fn countdown_window_cancels_on_escape_and_runs_on_request() {
    use ldm_ipc::api::{CountdownView, Event, WhenDone};
    let (mut h, f) = harness(three());
    let cd = CountdownView {
        action: WhenDone::Sleep,
        reason: "Main queue finished".into(),
        deadline_unix: jiff::Timestamp::now().as_second() + 60,
    };
    f.push_event(Event::Countdown(cd.clone()));
    h.run();
    h.get_by_label_contains("goes to sleep in");
    h.get_by_label("Sleep now").click();
    h.run();
    assert!(f.sent().contains(&Request::App(AppReq::RunCountdownNow)));
    assert!(h.query_by_label("Sleep now").is_none(), "closes at once");
    f.push_event(Event::Countdown(CountdownView {
        deadline_unix: cd.deadline_unix + 1,
        ..cd
    }));
    h.run();
    h.key_press(Key::Escape);
    h.run();
    assert!(f.sent().contains(&Request::App(AppReq::CancelCountdown)));
}

#[test]
fn detail_tabs_switch_and_show_the_disk_map_legend() {
    let (mut h, _f) = harness(three());
    h.key_press(Key::ArrowDown);
    h.run();
    h.key_press(Key::Enter);
    h.run();
    h.get_by_label("Disk map");
    h.get_by_label("Connections").click();
    h.run();
    h.get_by_label_contains("Waiting for connection info");
}

fn queue_snapshot() -> Snapshot {
    let mut s = three();
    s.queues.push(common::queue(
        7,
        "nightly",
        ldm_ipc::api::QueueKind::Download,
        false,
    ));
    s.queues[0].items = vec![ItemId(1), ItemId(3)];
    s
}

#[test]
fn schedule_edits_are_saved_at_once() {
    let (mut h, f) = harness(queue_snapshot());
    h.get_by_label("Scheduler").click();
    h.run();
    h.get_by_label("nightly").click();
    h.run();
    h.get_by_label("Start the queue by itself").click();
    h.run();
    let sched = sent(&f).into_iter().rev().find_map(|r| match r {
        Request::Queues(QueueReq::Update {
            id: QueueId(7),
            patch,
        }) => patch.schedule,
        _ => None,
    });
    assert_eq!(
        sched,
        Some(Some(Schedule {
            start: Some((time(2, 0, 0, 0), Days::Daily)),
            ..Schedule::default()
        }))
    );
    h.get_by_label("On these days").click();
    h.run();
    h.get_by_label("Sat").click();
    h.run();
    let last = sent(&f).into_iter().rev().find_map(|r| match r {
        Request::Queues(QueueReq::Update {
            id: QueueId(7),
            patch,
        }) => patch.schedule,
        _ => None,
    });
    // Mon-Fri preset plus Saturday.
    assert_eq!(
        last,
        Some(Some(Schedule {
            start: Some((time(2, 0, 0, 0), Days::Weekdays(0b011_1111))),
            ..Schedule::default()
        }))
    );
    h.get_by_label("Start the queue by itself").click();
    h.run();
    assert!(sent(&f).iter().any(|r| matches!(r,
        Request::Queues(QueueReq::Update { id: QueueId(7), patch }) if patch.schedule == Some(None))));
}

#[test]
fn queue_files_reorder_and_settings_change() {
    let (mut h, f) = harness(queue_snapshot());
    h.get_by_label("Scheduler").click();
    h.run();
    h.get_by_label("Files").click();
    h.run();
    // The dialog is drawn over the main list (embedded in tests): its row is last.
    h.query_all_by_label("c.mp4").last().unwrap().click();
    h.run();
    h.get_by_label_contains("Move up").click();
    h.run();
    assert!(sent(&f).contains(&Request::Queues(QueueReq::SetOrder {
        id: QueueId(1),
        ids: vec![ItemId(3), ItemId(1)]
    })));
    h.get_by_label("Remove from queue").click();
    h.run();
    assert!(sent(&f).contains(&Request::Queues(QueueReq::MoveItems {
        ids: vec![ItemId(3)],
        to: None
    })));
    h.get_by_label("Settings").click();
    h.run();
    // "At once" is the first spin box on the page.
    h.query_all_by_label("Increase").next().unwrap().click();
    h.run();
    assert!(sent(&f).iter().any(|r| matches!(r,
        Request::Queues(QueueReq::Update { id: QueueId(1), patch }) if patch.max_parallel == Some(5))));
}

#[test]
fn a_queue_name_is_saved_on_enter_and_never_empty() {
    let (mut h, f) = harness(queue_snapshot());
    h.get_by_label("Scheduler").click();
    h.run();
    h.get_by_label("nightly").click();
    h.run();
    h.get_by_label("Settings").click();
    h.run();
    let names = |f: &Fake| -> Vec<String> {
        f.sent()
            .into_iter()
            .filter_map(|r| match r {
                Request::Queues(QueueReq::Update {
                    id: QueueId(7),
                    patch,
                }) => patch.name,
                _ => None,
            })
            .collect()
    };
    let field = egui::accesskit::Role::TextInput;
    h.get_by_role_and_label(field, "Name").click();
    h.run();
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.run();
    h.get_by_role_and_label(field, "Name").type_text("late");
    h.run();
    assert!(names(&f).is_empty(), "nothing is saved while typing");
    h.key_press(Key::Enter);
    h.run();
    assert_eq!(names(&f), ["late"]);

    h.get_by_role_and_label(field, "Name").click();
    h.run();
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.run();
    h.key_press(Key::Backspace);
    h.run();
    h.key_press(Key::Enter);
    h.run();
    assert_eq!(names(&f), ["late"], "an empty name is not saved");
}

#[test]
fn custom_queues_can_be_deleted_after_confirming() {
    let (mut h, f) = harness(queue_snapshot());
    h.get_by_label("Scheduler").click();
    h.run();
    h.get_by_label("nightly").click();
    h.run();
    h.get_by_label("Settings").click();
    h.run();
    h.get_by_label("Delete queue...").click();
    h.run();
    assert!(!sent(&f).contains(&Request::Queues(QueueReq::Delete { id: QueueId(7) })));
    h.get_by_label("Delete queue").click();
    h.run();
    assert!(sent(&f).contains(&Request::Queues(QueueReq::Delete { id: QueueId(7) })));
}

#[test]
fn a_refused_queue_change_shows_in_its_window_and_the_list_is_read_again() {
    let (mut h, f) = harness(queue_snapshot());
    f.s.lock().unwrap().refuse_queue_changes = true;
    h.get_by_label("Scheduler").click();
    h.run();
    h.get_by_label("nightly").click();
    h.run();
    h.get_by_label("Settings").click();
    h.run();
    let reads = |f: &common::Fake| {
        f.sent()
            .iter()
            .filter(|r| **r == Request::App(AppReq::Snapshot))
            .count()
    };
    let before = reads(&f);
    h.get_by_label("Delete queue...").click();
    h.run();
    h.get_by_label("Delete queue").click();
    h.run();
    // The answer went back to the window that asked: shown there, not as a notice.
    assert_eq!(
        h.query_all_by_label_contains("Couldn't delete the queue: the queue is busy")
            .count(),
        1
    );
    assert!(reads(&f) > before, "the list is read again");
}

#[test]
fn options_apply_right_away() {
    let (mut h, f) = harness(three());
    h.key_press_modifiers(Modifiers::COMMAND, Key::Comma);
    h.run();
    assert!(sent(&f).contains(&Request::Settings(SettingsReq::Get)));
    h.query_all_by_label("Downloads").last().unwrap().click();
    h.run();
    // Connections, then downloads at once.
    h.query_all_by_label("Increase").nth(1).unwrap().click();
    h.run();
    assert!(sent(&f).iter().any(|r| {
        set_pairs(r)
            .iter()
            .any(|(key, value)| key == "downloads.max_total" && value == &serde_json::json!(5))
    }));
    h.get_by_label("Ask where to save before downloading")
        .click();
    h.run();
    assert!(
        sent(&f).iter().any(|r| set_pairs(r)
            .iter()
            .any(|(key, value)| key == "downloads.show_file_info"
                && value == &serde_json::json!(false)))
    );
    h.get_by_label("Limits").click();
    h.run();
    h.get_by_label("Limit how much queues download").click();
    h.run();
    assert!(sent(&f).iter().any(|r| set_pairs(r).iter().any(|(key, value)| key == "quota"
            && value == &serde_json::json!({"limit_bytes": 1_000_000_000u64, "window_secs": 86_400}))));
    h.key_press(Key::Escape);
    h.run();
    assert!(h.query_by_label("Limits").is_none(), "Esc closes Options");
}

/// What the main window was told in the last frame.
fn main_window_commands(h: &Harness<'static, LdmApp>) -> Vec<ViewportCommand> {
    h.output().viewport_output[&ViewportId::ROOT]
        .commands
        .clone()
}

/// Ask the main window to close, like its X button.
fn ask_to_close(h: &mut Harness<'static, LdmApp>) {
    let root = h.input_mut().viewports.entry(ViewportId::ROOT);
    root.or_default().events.push(ViewportEvent::Close);
    h.step();
}

#[test]
fn closing_the_main_window_closes_the_other_windows_first() {
    let (mut h, _f) = harness(three());
    // Nothing else is open: it closes at once.
    ask_to_close(&mut h);
    assert!(!main_window_commands(&h).contains(&ViewportCommand::CancelClose));

    let text_fields = |h: &Harness<'static, LdmApp>| {
        h.query_all_by_role(egui::accesskit::Role::TextInput)
            .count()
    };
    let (mut h, f) = harness(three());
    let fields = text_fields(&h);
    h.key_press_modifiers(Modifiers::COMMAND, Key::Comma);
    h.run();
    assert!(h.query_by_label("Limits").is_some(), "Options is open");
    ask_to_close(&mut h);
    let told = main_window_commands(&h);
    assert!(told.contains(&ViewportCommand::CancelClose), "{told:?}");
    assert!(told.contains(&ViewportCommand::Close), "{told:?}");
    assert!(h.query_by_label("Limits").is_none(), "Options is gone");
    // The next frame lets it close, and opens nothing that would stay behind.
    f.push_event(Event::ShowUi {
        add_url: Some(String::new()),
        batch: false,
        quit: false,
    });
    ask_to_close(&mut h);
    assert!(!main_window_commands(&h).contains(&ViewportCommand::CancelClose));
    h.step();
    assert_eq!(text_fields(&h), fields, "Add URL must not open any more");
}

#[test]
fn a_minimized_window_still_opens_and_quits() {
    let (mut h, f) = harness(three());
    let ctx = h.ctx.clone();
    let told = |h: &mut Harness<'static, LdmApp>| {
        let mut input = egui::RawInput::default();
        let root = input.viewports.entry(ViewportId::ROOT).or_default();
        root.minimized = Some(true);
        ctx.run_logic(&input, |ctx| h.state_mut().logic(ctx))
            .viewport_commands
            .remove(&ViewportId::ROOT)
            .unwrap_or_default()
    };
    f.push_event(Event::ShowUi {
        add_url: None,
        batch: false,
        quit: false,
    });
    assert_eq!(
        told(&mut h),
        [ViewportCommand::Minimized(false), ViewportCommand::Focus]
    );
    f.push_event(Event::Quitting);
    assert_eq!(told(&mut h), [ViewportCommand::Close]);
}

#[test]
fn font_choice_is_saved() {
    let (mut h, f) = harness(three());
    h.key_press_modifiers(Modifiers::COMMAND, Key::Comma);
    h.run();
    // The caption and the drop-down share the label; the drop-down comes last.
    h.query_all_by_label("Font").last().unwrap().click();
    h.run();
    h.get_by_label("Fira Sans").click();
    h.run();
    assert!(sent(&f).iter().any(|r| {
        set_pairs(r)
            .iter()
            .any(|(key, value)| key == "ui.font" && value == &serde_json::json!("fira"))
    }));
}

#[test]
fn speed_limit_from_the_download_window() {
    let (mut h, f) = harness(three());
    h.key_press(Key::ArrowDown);
    h.run();
    h.key_press(Key::Enter);
    h.run();
    h.get_by_label("Speed limit").click();
    h.run();
    h.get_by_label("1 MB/s").click();
    h.run();
    assert!(sent(&f).contains(&Request::Items(ItemReq::SetSpeedLimit {
        id: ItemId(3),
        limit: Some(1_000_000)
    })));
    h.get_by_label("Limit this download to").click();
    h.run();
    assert!(sent(&f).contains(&Request::Items(ItemReq::SetSpeedLimit {
        id: ItemId(3),
        limit: None
    })));
}

#[test]
fn new_address_replaces_the_link_and_resumes() {
    use ldm_ipc::api::ItemPatch;
    let (mut h, f) = harness(three());
    h.state_mut().act(ldm_gui::Action::NewAddress(ItemId(2)));
    h.run();
    h.step();
    h.get_by_label("New address")
        .type_text("https://mirror.example.org/file.iso");
    h.run();
    h.get_by_label("Use it and resume").click();
    h.run();
    h.run();
    let sent = f.sent();
    assert!(sent.contains(&Request::Items(ItemReq::Update {
        id: ItemId(2),
        patch: ItemPatch {
            url: Some("https://mirror.example.org/file.iso".into()),
            ..ItemPatch::default()
        },
    })));
    assert!(
        sent.contains(&Request::Items(ItemReq::Start {
            ids: vec![ItemId(2)]
        })),
        "{sent:?}"
    );
}

#[test]
fn batch_checks_sizes_and_warns_when_the_folder_is_too_small() {
    use std::time::Duration;
    let (mut h, f) = harness_sized(three(), egui::vec2(1280.0, 900.0));
    h.state_mut().act(ldm_gui::Action::Batch(Some(
        (1..=8)
            .map(|i| format!("https://files.example.org/movie.part{i}.rar"))
            .collect::<Vec<_>>()
            .join("\n"),
    )));
    steps(&mut h, 3);
    h.get_by_label_contains("8 of 8 addresses");
    // Sizes are looked up once the list stops changing.
    std::thread::sleep(Duration::from_millis(900));
    for _ in 0..12 {
        h.step();
    }
    let probes = f
        .sent()
        .iter()
        .filter(|r| matches!(r, Request::Items(ItemReq::Probe { .. })))
        .count();
    assert_eq!(probes, 8, "{:?}", f.sent());
    assert!(
        f.sent()
            .iter()
            .any(|r| matches!(r, Request::Settings(SettingsReq::FreeSpace { .. })))
    );
    // 8 files of 181 MB in a folder with 1 GB free.
    h.get_by_label_contains("Not enough space");
}

#[test]
fn batch_action_is_set_for_the_new_downloads_in_list_order_before_they_start() {
    let (mut h, f) = harness_sized(three(), egui::vec2(1280.0, 1000.0));
    h.state_mut().act(ldm_gui::Action::Batch(Some(
        "http://h/set.part1.rar\nhttp://h/set.part2.rar".into(),
    )));
    steps(&mut h, 3);
    h.query_all_by_label("When done")
        .find(|n| n.accesskit_node().role() != egui::accesskit::Role::Label)
        .unwrap()
        .click();
    steps(&mut h, 2);
    h.get_by_label("Run a program").click();
    steps(&mut h, 2);
    input(&h, "Program").click();
    steps(&mut h, 1);
    input(&h, "Program").type_text("/usr/bin/7z");
    steps(&mut h, 1);
    input(&h, "Arguments").click();
    steps(&mut h, 1);
    for _ in 0.."[File]".len() {
        h.key_press(Key::Backspace);
    }
    input(&h, "Arguments").type_text("x \"[File]\" -y");
    steps(&mut h, 1);
    h.get_by_label("Add 2").click();
    steps(&mut h, 4);
    let sent = f.sent();
    let adds: Vec<usize> = sent
        .iter()
        .enumerate()
        .filter(|(_, r)| matches!(r, Request::Items(ItemReq::Add(_))))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(adds.len(), 2);
    let Some((g, Request::App(AppReq::SetGroupAction { ids, action }))) = sent
        .iter()
        .enumerate()
        .find(|(_, r)| matches!(r, Request::App(AppReq::SetGroupAction { .. })))
    else {
        panic!("no batch action: {sent:?}")
    };
    // The fake host numbers new items by request count: part 1 first.
    assert_eq!(ids.len(), 2);
    assert!(ids[0] < ids[1]);
    assert_eq!(
        *action,
        ldm_ipc::api::GroupAction::RunProgram {
            program: "/usr/bin/7z".into(),
            args: vec!["x".into(), "[File]".into(), "-y".into()],
        }
    );
    // Added to the main queue: the queue isn't started (box unchecked), and no
    // download was added already running.
    assert!(g > adds[1]);
    assert!(
        sent.iter()
            .all(|r| !matches!(r, Request::Items(ItemReq::Add(a)) if a.start))
    );
}

/// Like a desktop menu bar: with a menu open, moving to another title opens
/// that one. With none open, hovering a title opens nothing.
#[test]
fn an_open_menu_follows_the_pointer_to_the_next_title() {
    let (mut h, _f) = harness(three());
    h.get_by_label("File").click();
    h.run();
    assert!(h.query_by_label("Add many downloads...").is_some());
    h.get_by_label("Downloads").hover();
    steps(&mut h, 3);
    assert!(
        h.query_by_label("Select all").is_some(),
        "the next menu opens"
    );
    assert!(
        h.query_by_label("Add many downloads...").is_none(),
        "the first one closes"
    );
    h.get_by_label("View").hover();
    steps(&mut h, 3);
    assert!(h.query_by_label("Follow the system").is_some());
    h.key_press(egui::Key::Escape);
    steps(&mut h, 3);
    assert!(h.query_by_label("Follow the system").is_none());
    h.get_by_label("Queues").hover();
    steps(&mut h, 3);
    h.get_by_label("File").hover();
    steps(&mut h, 3);
    assert!(
        h.query_by_label("Add many downloads...").is_none(),
        "hovering alone opens nothing"
    );
}

/// The host found a newer version: the status bar says so, its window shows
/// what's new, and "Skip this version" tells the host and hides the note.
#[test]
fn an_offered_update_can_be_skipped() {
    use ldm_ipc::api::Event;
    let (mut h, f) = harness(three());
    f.push_event(Event::UpdateAvailable(common::update_view()));
    h.run();
    h.get_by_label_contains("LDM 0.15.0 is out").click();
    h.run();
    assert!(h.query_by_label_contains("resume faster").is_some());
    h.get_by_label("Skip this version").click();
    h.run();
    assert!(sent(&f).iter().any(|r| matches!(
        r,
        Request::App(AppReq::SkipUpdate { version }) if version == "0.15.0"
    )));
    assert!(h.query_by_label_contains("LDM 0.15.0 is out").is_none());
    assert!(h.query_by_label("Skip this version").is_none());
}

/// Help, Check for updates asks the host; "none newer" is a short notice.
#[test]
fn check_for_updates_asks_the_host() {
    let (mut h, f) = harness(three());
    h.get_by_label("Help").click();
    h.run();
    h.get_by_label("Check for updates").click();
    h.run();
    assert!(
        sent(&f)
            .iter()
            .any(|r| matches!(r, Request::App(AppReq::CheckUpdates)))
    );
    h.run();
    assert!(h.query_by_label_contains("is the newest version").is_some());
}
