//! Links the user copied: when the window asks the host for them, and how it
//! offers them.

mod common;

use common::{Fake, item, snapshot};
use egui::ViewportId;
use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use ldm_gui::{Action, LdmApp};
use ldm_ipc::api::{AppReq, Capture, Event, ItemStatus, Request, Settings, SettingsReq};
use ldm_model::settings::CopiedLinks;

const ISO: &str = "https://files.example.org/linux.iso";
const ZIP: &str = "https://files.example.org/tools.zip";

struct Ldm {
    h: Harness<'static, LdmApp>,
    f: Fake,
}

impl Ldm {
    fn fake() -> Fake {
        Fake::new(snapshot(
            vec![item(1, "a.zip", ItemStatus::Paused, 10)],
            vec![],
        ))
    }

    /// The user opens LDM: its main window has the focus.
    fn open(f: Fake) -> Self {
        let app = LdmApp::new(Box::new(f.clone()));
        let h = Harness::builder()
            .with_size(egui::vec2(1280.0, 900.0))
            .build_ui_state(|ui, app: &mut LdmApp| app.frame(ui), app);
        let mut ldm = Self { h, f };
        ldm.focus(true);
        ldm
    }

    /// The main window gets or loses the focus. A second or two goes by.
    fn focus(&mut self, on: bool) {
        let views = &mut self.h.input_mut().viewports;
        views.get_mut(&ViewportId::ROOT).unwrap().focused = Some(on);
        self.frames();
    }

    /// A few frames. (A text field with the focus blinks, so waiting until
    /// nothing changes would take forever.)
    fn frames(&mut self) {
        self.h.run_steps(6);
    }

    /// The host found these new links in the clipboard.
    fn found(&mut self, links: &[&str]) {
        let links = links.iter().map(|l| (*l).to_string()).collect();
        self.f.push_event(Event::LinksCopied(links));
        self.frames();
    }

    /// How often the window told the host that the user is back.
    fn asked(&self) -> usize {
        let focused = Request::App(AppReq::Focused);
        self.f.sent().iter().filter(|r| **r == focused).count()
    }

    /// The text in the address field of Add URL, if that is open.
    fn address(&self) -> Option<String> {
        self.h
            .query_all_by_label("Address")
            .find(|n| n.accesskit_node().role() == Role::TextInput)
            .map(|n| n.accesskit_node().value().unwrap_or_default())
    }

    fn type_address(&mut self, text: &str) {
        self.h.state_mut().act(Action::AddUrl(None));
        self.frames();
        self.h
            .query_all_by_label("Address")
            .find(|n| n.accesskit_node().role() == Role::TextInput)
            .expect("the address field")
            .type_text(text);
        self.frames();
    }

    fn choose(&mut self, c: CopiedLinks) {
        let mut s = Settings::default();
        s.set_copied_links(c);
        self.f.push_event(Event::SettingsChanged(Box::new(s)));
        self.frames();
    }
}

#[test]
fn the_host_hears_when_the_user_opens_ldm_or_comes_back() {
    let mut ldm = Ldm::open(Ldm::fake());
    assert_eq!(ldm.asked(), 1, "opened");
    ldm.frames();
    assert_eq!(ldm.asked(), 1, "still there");
    ldm.focus(false);
    assert_eq!(ldm.asked(), 1, "in another program");
    ldm.focus(true);
    assert_eq!(ldm.asked(), 2, "back");
}

#[test]
fn a_copied_link_opens_add_url_and_a_newer_one_replaces_it() {
    let mut ldm = Ldm::open(Ldm::fake());
    assert_eq!(ldm.address(), None);
    ldm.found(&[ISO]);
    assert_eq!(ldm.address().as_deref(), Some(ISO));
    ldm.found(&[ZIP]);
    assert_eq!(ldm.address().as_deref(), Some(ZIP));
}

#[test]
fn an_empty_add_url_gets_the_copied_link() {
    let mut ldm = Ldm::open(Ldm::fake());
    ldm.h.state_mut().act(Action::AddUrl(None));
    ldm.frames();
    ldm.focus(false);
    ldm.focus(true);
    assert_eq!(ldm.asked(), 2);
    ldm.found(&[ISO]);
    assert_eq!(ldm.address().as_deref(), Some(ISO));
}

#[test]
fn a_typed_address_stays_when_a_link_is_copied() {
    let mut ldm = Ldm::open(Ldm::fake());
    ldm.type_address("https://example.invalid/mine.mp4");
    ldm.found(&[ISO]);
    let typed = Some("https://example.invalid/mine.mp4");
    assert_eq!(ldm.address().as_deref(), typed);
    ldm.focus(false);
    ldm.focus(true);
    assert_eq!(ldm.asked(), 1, "not while they add something else");
    assert_eq!(ldm.address().as_deref(), typed);
}

#[test]
fn a_copied_link_changed_by_hand_stays_too() {
    let mut ldm = Ldm::open(Ldm::fake());
    ldm.found(&[ISO]);
    ldm.type_address("?mirror=2");
    let changed = ldm.address().unwrap();
    assert_ne!(changed, ISO);
    ldm.found(&[ZIP]);
    assert_eq!(ldm.address().unwrap(), changed);
}

#[test]
fn several_copied_links_open_the_batch_list() {
    let mut ldm = Ldm::open(Ldm::fake());
    ldm.h.state_mut().act(Action::AddUrl(None));
    ldm.frames();
    ldm.found(&[ISO, ZIP]);
    assert_eq!(ldm.address(), None, "the empty Add URL makes room");
    ldm.h.get_by_label(ISO);
    ldm.h.get_by_label(ZIP);
}

/// LDM comes to the front because the browser gave it a download. That isn't
/// the user coming back, and a link copied earlier doesn't get in between.
#[test]
fn a_download_from_the_browser_comes_first() {
    let f = Ldm::fake();
    f.s.lock().unwrap().captures.push(Capture {
        url: "https://example.invalid/members/talk.mp4".into(),
        ..Capture::default()
    });
    let mut ldm = Ldm::open(f);
    assert_eq!(ldm.asked(), 0);
    ldm.h.get_by_label_contains("talk.mp4");
    ldm.found(&[ISO]);
    assert_eq!(ldm.address(), None);
}

#[test]
fn a_late_answer_does_not_bring_ldm_to_the_front() {
    let mut ldm = Ldm::open(Ldm::fake());
    ldm.focus(false);
    ldm.found(&[ISO]);
    assert_eq!(ldm.address(), None);
    // It does if the user wants links right away.
    ldm.choose(CopiedLinks::Anywhere);
    ldm.found(&[ISO]);
    assert_eq!(ldm.address().as_deref(), Some(ISO));
}

#[test]
fn options_says_what_happens_with_copied_links() {
    let mut ldm = Ldm::open(Ldm::fake());
    let changes = |ldm: &Ldm| -> Vec<(String, serde_json::Value)> {
        ldm.f
            .sent()
            .iter()
            .filter_map(|r| match r {
                Request::Settings(SettingsReq::Update(p)) => Some(Settings::entries(p)),
                _ => None,
            })
            .flatten()
            .map(|(k, v)| (k.to_string(), v))
            .collect()
    };
    ldm.h.get_by_label("Options").click();
    ldm.frames();
    // The menu bar has a "Downloads" too; the window's page comes after it.
    ldm.h
        .query_all_by_label("Downloads")
        .last()
        .unwrap()
        .click();
    ldm.frames();
    ldm.h.get_by_label("What to do with copied links").click();
    ldm.frames();
    ldm.h.get_by_label("Offer them right away").click();
    ldm.frames();
    let anywhere = ("clipboard.anywhere".to_string(), true.into());
    assert_eq!(changes(&ldm), std::slice::from_ref(&anywhere));
    ldm.h.get_by_label("What to do with copied links").click();
    ldm.frames();
    ldm.h.get_by_label("Do nothing").click();
    ldm.frames();
    let off = |k: &str| (k.to_string(), false.into());
    assert_eq!(
        changes(&ldm),
        [anywhere, off("clipboard.watch"), off("clipboard.anywhere")]
    );
}
