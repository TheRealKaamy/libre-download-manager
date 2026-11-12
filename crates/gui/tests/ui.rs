//! GUI behaviour against a fake host: toolbar enablement,
//! keyboard selection, delete flow, filter, virtualization, zero idle repaint.

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use common::{Fake, item, snapshot};
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use rdm_gui::RdmApp;
use rdm_ipc::api::{ItemStatus, Phase, ProgressView, Request, Snapshot};

fn three() -> Snapshot {
    // Newest first: c (downloading), b (completed), a (paused).
    snapshot(
        vec![
            item(1, "a.zip", ItemStatus::Paused, 10),
            item(2, "b.iso", ItemStatus::Completed, 20),
            item(3, "c.mp4", ItemStatus::Downloading, 30),
        ],
        vec![ProgressView {
            id: 3,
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

fn harness(snap: Snapshot) -> (Harness<'static, RdmApp>, Fake) {
    let fake = Fake::new(snap);
    let app = RdmApp::new(Box::new(fake.clone()));
    let mut h = Harness::builder()
        .with_size(egui::vec2(1200.0, 700.0))
        .build_ui_state(|ui, app: &mut RdmApp| app.frame(ui), app);
    h.run();
    (h, fake)
}

fn sent(f: &Fake) -> Vec<Request> {
    f.sent()
}

fn disabled(h: &Harness<'_, RdmApp>, label: &str) -> bool {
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
        vec![1]
    );
    assert!(!disabled(&h, "Resume"));
    assert!(disabled(&h, "Stop"), "a paused item can't be stopped");
    assert!(!disabled(&h, "Delete"));

    h.key_press(Key::Space);
    h.run();
    assert!(sent(&f).contains(&Request::Start { ids: vec![1] }));
}

#[test]
fn keyboard_selection_and_delete_flow() {
    let (mut h, f) = harness(three());
    h.key_press(Key::ArrowDown);
    h.run();
    assert_eq!(
        h.state().selection().iter().copied().collect::<Vec<_>>(),
        vec![3]
    );
    h.key_press_modifiers(Modifiers::SHIFT, Key::ArrowDown);
    h.run();
    assert_eq!(
        h.state().selection().iter().copied().collect::<Vec<_>>(),
        vec![2, 3]
    );

    h.key_press(Key::Delete);
    h.run();
    h.get_by_label_contains("Remove 2 downloads");
    h.key_press(Key::Enter);
    h.run();
    assert!(sent(&f).contains(&Request::Remove {
        ids: vec![2, 3],
        delete_files: false
    }));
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
    assert!(!sent(&f).iter().any(|r| matches!(r, Request::Remove { .. })));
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
fn add_url_sends_a_started_download() {
    let (mut h, f) = harness(three());
    h.key_press_modifiers(Modifiers::COMMAND, Key::N);
    h.run();
    // The address field has focus when the dialog opens.
    h.query_all_by_role(egui::accesskit::Role::TextInput)
        .find(|n| n.is_focused())
        .expect("a focused text field")
        .type_text("https://example.invalid/new.bin");
    h.run();
    h.key_press(Key::Enter);
    h.run();
    let add = sent(&f).into_iter().find_map(|r| match r {
        Request::Add(a) => Some(a),
        _ => None,
    });
    let add = add.expect("an Add request");
    assert_eq!(add.url, "https://example.invalid/new.bin");
    assert!(add.start);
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
        .map(|v| v.repaint_delay)
        .unwrap_or(Duration::MAX);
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
    assert_eq!(h.state().density(), rdm_gui::Density::Compact);
    h.get_by_label("View").click();
    h.run();
    h.get_by_label("Light").click();
    h.run();
    assert_eq!(h.ctx.theme(), egui::Theme::Light);
    let saved = |k: &str, v: &str| {
        sent(&f).iter().any(|r| {
            matches!(r, Request::SetSetting { key, value }
                if key == k && value == &serde_json::json!(v))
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
    let rects: Vec<egui::Rect> = ["Resume", "Stop all", "Delete…", "Select all"]
        .iter()
        .map(|l| {
            h.query_all_by_label(l)
                .map(|n| n.rect())
                .find(|r| r.height() < 40.0 && r.width() > 100.0)
                .unwrap_or_else(|| panic!("menu entry {l}"))
        })
        .collect();
    for r in &rects {
        assert_eq!(r.height(), rdm_gui::theme::MENU_ITEM_H);
        assert_eq!(r.width(), rects[0].width());
        assert!(r.width() >= rdm_gui::theme::MENU_MIN_W && r.width() < 400.0);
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
    use rdm_gui::store::Col;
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
    use rdm_gui::store::Col;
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
            .any(|r| matches!(r, Request::SetSetting { key, .. } if key == "ui.zoom"))
    );
}
