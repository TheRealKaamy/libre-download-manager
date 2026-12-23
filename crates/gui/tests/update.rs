//! Updating LDM: the note in the status bar and the update window, through
//! every step the host reports. ("All changes" and "Get it" open the browser, so
//! no test clicks them.)

mod common;

use common::{Fake, item, progress, snapshot};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use ldm_gui::LdmApp;
use ldm_ipc::api::{AppReq, Event, ItemStatus, Request, Snapshot, UpdateStep, UpdateView};

const WAIT: &str = "Wait until my downloads finish";

struct Ldm {
    h: Harness<'static, LdmApp>,
    f: Fake,
}

impl Ldm {
    /// LDM with a newer version on offer and its window open.
    fn offered(snap: Snapshot) -> Self {
        let f = Fake::new(snap);
        let app = LdmApp::new(Box::new(f.clone()));
        let h = Harness::builder()
            .with_size(egui::vec2(1280.0, 800.0))
            .build_ui_state(|ui, app: &mut LdmApp| app.frame(ui), app);
        let mut ldm = Self { h, f };
        ldm.h.run();
        ldm.f
            .push_event(Event::UpdateAvailable(common::update_view()));
        ldm.h.run();
        ldm.click("LDM 0.15.0 is out");
        ldm
    }

    /// The host reports that the update went on.
    fn now(&mut self, change: impl FnOnce(&mut UpdateView)) {
        let mut u = common::update_view();
        change(&mut u);
        self.f.push_event(Event::UpdateChanged(u));
        self.h.run();
    }

    /// Click what has this text (buttons and the status bar's note).
    fn click(&mut self, text: &str) {
        self.h
            .query_all_by_label_contains(text)
            .last()
            .unwrap_or_else(|| panic!("nothing says {text:?}"))
            .click();
        self.h.run();
    }

    fn shows(&self, text: &str) -> bool {
        self.h.query_all_by_label_contains(text).next().is_some()
    }

    fn button(&self, name: &str) -> bool {
        self.h.query_by_label(name).is_some()
    }

    /// The requests about updates so far.
    fn asked(&self) -> Vec<AppReq> {
        let about_updates = |r: &AppReq| {
            matches!(
                r,
                AppReq::InstallUpdate { .. } | AppReq::CancelUpdate | AppReq::SkipUpdate { .. }
            )
        };
        self.f
            .sent()
            .into_iter()
            .filter_map(|r| match r {
                Request::App(r) => Some(r),
                _ => None,
            })
            .filter(about_updates)
            .collect()
    }
}

/// Nothing downloads.
fn idle() -> Snapshot {
    snapshot(vec![item(1, "a.zip", ItemStatus::Paused, 10)], vec![])
}

/// One download runs; `resumable`: its server can continue it.
fn busy(resumable: bool) -> Snapshot {
    let mut p = progress(1, 1_000_000, 0.4, 1, 1e6);
    p.resumable = resumable;
    snapshot(vec![item(1, "a.zip", ItemStatus::Downloading, 10)], vec![p])
}

const NOW: AppReq = AppReq::InstallUpdate { when_idle: false };
const WHEN_IDLE: AppReq = AppReq::InstallUpdate { when_idle: true };

#[test]
fn one_click_updates_and_the_window_follows() {
    let mut ldm = Ldm::offered(idle());
    assert!(ldm.shows("The download is 12.4 MB."));
    assert!(ldm.shows("resume faster"), "what's new");
    assert!(!ldm.button(WAIT), "nothing to wait for");
    ldm.click("Update now");
    assert_eq!(ldm.asked(), [NOW]);

    ldm.now(|u| (u.step, u.received) = (UpdateStep::Downloading, 6_200_000));
    assert!(ldm.shows("6.20 MB of 12.40 MB"));
    assert!(ldm.shows("Downloading LDM 0.15.0 (50%)"), "the status bar");
    assert!(!ldm.button("Update now"));
    ldm.now(|u| u.step = UpdateStep::Installing);
    assert!(ldm.shows("Installing LDM 0.15.0"));
    assert!(!ldm.button("Cancel update"), "too late to cancel");
}

/// Closing the window doesn't stop the update. Its note opens it again.
#[test]
fn a_hidden_update_goes_on_and_can_be_cancelled() {
    let mut ldm = Ldm::offered(idle());
    ldm.now(|u| u.step = UpdateStep::Downloading);
    ldm.click("Hide");
    assert!(!ldm.button("Cancel update"));
    assert_eq!(ldm.asked(), []);
    ldm.click("Downloading LDM 0.15.0");
    ldm.click("Cancel update");
    assert_eq!(ldm.asked(), [AppReq::CancelUpdate]);
    ldm.now(|_| {});
    assert!(ldm.button("Update now"), "offered again");
}

#[test]
fn an_update_can_wait_for_running_downloads() {
    let mut ldm = Ldm::offered(busy(true));
    assert!(ldm.shows("1 download is running. It pauses briefly"));
    ldm.click(WAIT);
    assert!(ldm.shows("1 download is running. The update waits for it."));
    ldm.click("Update");
    assert_eq!(ldm.asked(), [WHEN_IDLE]);
    ldm.now(|u| u.step = UpdateStep::Waiting);
    assert!(ldm.shows("LDM 0.15.0 is ready"));
    ldm.click("Install now");
    assert_eq!(ldm.asked(), [WHEN_IDLE, NOW]);
}

/// A download that would start over: LDM waits for it, unless the user says no.
#[test]
fn by_default_no_download_is_lost() {
    let mut ldm = Ldm::offered(busy(false));
    assert!(ldm.shows("it would start over"));
    ldm.click("Update");
    ldm.click(WAIT);
    ldm.click("Update");
    assert_eq!(ldm.asked(), [WHEN_IDLE, NOW]);
}

#[test]
fn a_failed_update_says_why_and_can_be_tried_again() {
    let mut ldm = Ldm::offered(idle());
    ldm.now(|u| {
        u.step = UpdateStep::Failed;
        u.error = Some("The installation was cancelled.".into());
    });
    assert!(ldm.shows("LDM 0.15.0 wasn't installed"));
    assert!(ldm.shows("The installation was cancelled."));
    assert!(ldm.button("Open the download page"));
    ldm.click("Try again");
    assert_eq!(ldm.asked(), [NOW]);
}

/// A copy that can't update itself has the way to the page, and nothing that
/// would fail.
#[test]
fn a_portable_copy_only_shows_the_page() {
    let mut ldm = Ldm::offered(busy(true));
    ldm.now(|u| (u.can_install, u.size) = (false, None));
    assert!(ldm.button("Get it"));
    for name in ["Update", "Update now", "All changes", WAIT] {
        assert!(!ldm.button(name), "{name}");
    }
}

/// "Skip this version" tells the host and hides the note.
#[test]
fn an_offered_update_can_be_skipped() {
    let mut ldm = Ldm::offered(idle());
    ldm.click("Skip this version");
    let version = "0.15.0".into();
    assert_eq!(ldm.asked(), [AppReq::SkipUpdate { version }]);
    assert!(!ldm.shows("LDM 0.15.0 is out"));
    assert!(!ldm.button("Skip this version"));
}

/// Help, Check for updates asks the host; "none newer" is a short notice.
#[test]
fn check_for_updates_asks_the_host() {
    let mut ldm = Ldm::offered(idle());
    ldm.click("Later");
    ldm.click("Help");
    ldm.click("Check for updates");
    let checks = |r: &Request| matches!(r, Request::App(AppReq::CheckUpdates));
    assert!(ldm.f.sent().iter().any(checks));
    ldm.h.run();
    assert!(ldm.shows("is the newest version"));
}
