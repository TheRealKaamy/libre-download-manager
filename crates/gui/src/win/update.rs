//! A new version of LDM: what changed, and installing it. The window follows
//! the update on offer (`Store::update`) through its steps; the host does the
//! work, so closing the window only hides it.

use egui::{Align, Key, Layout, RichText, Sense, Ui, vec2};
use egui_phosphor::regular as icon;
use ldm_ipc::api::{AppReq, ItemStatus, NoticeLevel, UpdateStep, UpdateView};

use super::frame::{footer, heading, muted, pressed, size};
use super::{Act, Shared, Spec, Window, close_requested};
use crate::app::Action;
use crate::fmt;
use crate::store::Store;
use crate::theme;
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;
use crate::widgets::segbar::{self, Bar, BarState};

pub(super) const KEY: &str = "update";

/// Opened from the status bar or Help > Check for updates.
#[derive(Debug, Default)]
pub struct Update {
    /// Install it only once the downloads are done. `None`: the user hasn't
    /// chosen; then it waits if a download would have to start over.
    wait: Option<bool>,
}

/// What a button of the window does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Do {
    Install,
    InstallNow,
    Cancel,
    OpenPage,
    /// Open the page of a version this copy can't install, and close.
    GetIt,
    Skip,
    Close,
}

/// The buttons of a step, the most important first (it is also on Enter).
struct Buttons {
    main: Option<(&'static str, Do)>,
    close: &'static str,
    /// At the far left.
    other: Option<(&'static str, Do)>,
}

impl Window for Update {
    fn spec(&mut self, sh: &Shared) -> Option<Spec> {
        // Skipped, or this is the newest version again: nothing to show.
        sh.store.update.as_ref()?;
        Some(Spec::new(KEY, "LDM update", size::UPDATE))
    }

    fn show(&mut self, ui: &mut Ui, sh: &Shared) -> Vec<Act> {
        let Some(u) = &sh.store.update else {
            return vec![Act::Close];
        };
        ui.spacing_mut().item_spacing.y = theme::SP1 + 2.0;
        title(ui, u);
        state(ui, u, sh);
        let runs = Runs::of(sh.store);
        let asks = u.can_install && matches!(u.step, UpdateStep::Offered | UpdateStep::Failed);
        if asks && runs.all > 0 {
            self.about_downloads(ui, runs);
        }
        let mut clicked = whats_new(ui, u).then_some(Do::OpenPage);
        ui.add_space(theme::SP3);
        let b = buttons(u, asks && runs.all > 0);
        clicked = clicked.or(draw_buttons(ui, &b));
        if close_requested(ui) {
            clicked = Some(Do::Close);
        }
        clicked.map_or_else(Vec::new, |d| self.acts(d, u, runs))
    }
}

impl Update {
    /// The downloads that run would stop: say so, and offer to wait for them.
    fn about_downloads(&mut self, ui: &mut Ui, runs: Runs) {
        ui.add_space(theme::SP2);
        let mut wait = self.waits(runs);
        ui.label(runs.text(wait));
        if controls::checkbox(ui, &mut wait, "Wait until my downloads finish").changed() {
            self.wait = Some(wait);
        }
    }

    fn waits(&self, runs: Runs) -> bool {
        runs.all > 0 && self.wait.unwrap_or(runs.start_over > 0)
    }

    fn acts(&self, clicked: Do, u: &UpdateView, runs: Runs) -> Vec<Act> {
        let install = |when_idle| vec![Act::Send(AppReq::InstallUpdate { when_idle }.into())];
        match clicked {
            Do::Install => install(self.waits(runs)),
            Do::InstallNow => install(false),
            Do::Cancel => vec![Act::Send(AppReq::CancelUpdate.into())],
            Do::OpenPage => open_page(u).into_iter().collect(),
            Do::GetIt => open_page(u).into_iter().chain([Act::Close]).collect(),
            Do::Skip => vec![Act::Do(Action::SkipUpdate(u.version.clone())), Act::Close],
            Do::Close => vec![Act::Close],
        }
    }
}

/// The release page: its notes and the packages.
fn open_page(u: &UpdateView) -> Option<Act> {
    let e = open::that_detached(&u.notes).err()?;
    let text = format!("Couldn't open {}: {e}", u.notes);
    Some(Act::Notify(NoticeLevel::Error, text))
}

/// The downloads that run now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Runs {
    all: usize,
    /// Those whose server can't continue them from the middle.
    start_over: usize,
}

impl Runs {
    fn of(store: &Store) -> Self {
        let running = |i: &&ldm_ipc::api::ItemView| i.status == ItemStatus::Downloading;
        let starts_over = |i: &&ldm_ipc::api::ItemView| {
            let p = store.progress.get(&i.id);
            p.is_some_and(|p| p.received > 0 && !p.resumable)
        };
        let items = store.items.values().filter(running);
        Self {
            all: items.clone().count(),
            start_over: items.filter(starts_over).count(),
        }
    }

    /// What the update does to them, now or once they finished (`wait`).
    fn text(self, wait: bool) -> String {
        match (self.all, self.start_over) {
            (1, 0) if wait => "1 download is running. The update waits for it.".into(),
            (n, 0) if wait => format!("{n} downloads are running. The update waits for them."),
            (1, 0) => "1 download is running. It pauses briefly and then continues.".into(),
            (n, 0) => {
                format!("{n} downloads are running. They pause briefly and then continue.")
            }
            (1, _) => "1 download is running. Its server can't continue it, so after the \
                       update it would start over."
                .into(),
            (n, 1) => format!(
                "{n} downloads are running. One of them can't be continued, so after the \
                 update it would start over."
            ),
            (n, k) => format!(
                "{n} downloads are running. {k} of them can't be continued, so after the \
                 update they would start over."
            ),
        }
    }
}

fn title(ui: &mut Ui, u: &UpdateView) {
    let pal = theme::palette(ui.ctx());
    let v = &u.version;
    let (glyph, color, text) = match u.step {
        UpdateStep::Offered => (
            icon::ARROW_CIRCLE_UP,
            pal.accent_a,
            format!("LDM {v} is out"),
        ),
        UpdateStep::Downloading => (
            icon::ARROW_CIRCLE_DOWN,
            pal.accent_a,
            format!("Downloading LDM {v}"),
        ),
        UpdateStep::Waiting => (icon::CHECK_CIRCLE, pal.done, format!("LDM {v} is ready")),
        UpdateStep::Installing => (
            icon::ARROWS_CLOCKWISE,
            pal.accent_a,
            format!("Installing LDM {v}"),
        ),
        UpdateStep::Failed => (
            icon::WARNING_CIRCLE,
            pal.error,
            format!("LDM {v} wasn't installed"),
        ),
    };
    ui.horizontal(|ui| {
        let size = theme::ICON_TOOL + 2.0;
        ui.label(RichText::new(glyph).size(size).color(color));
        heading(ui, &text);
    });
}

const HOW: &str = "LDM downloads the new version from GitHub, checks that it is the real one, \
                   and installs it. Then LDM closes and opens again. Your list, your settings \
                   and your unfinished downloads stay as they are.";
const HOW_NOT: &str = "LDM can update itself if you installed it with the Windows installer (.msi) \
                       or, on Linux, with install.sh. This copy is a different kind, so you \
                       download the new version from its page.";

/// Where the update is, below the title.
fn state(ui: &mut Ui, u: &UpdateView, sh: &Shared) {
    match u.step {
        UpdateStep::Offered => {
            let current = sh.store.info.as_ref().map_or("", |i| i.version.as_str());
            let size = u
                .size
                .map(|s| format!(" The download is {}.", fmt::size(s)));
            let text = format!("You have version {current}.{}", size.unwrap_or_default());
            ui.horizontal(|ui| {
                muted(ui, &text);
                form::info(ui, if u.can_install { HOW } else { HOW_NOT });
            });
        }
        UpdateStep::Downloading => {
            let got = fmt::size_precise(u.received);
            let of = u.size.map(|s| format!(" of {}", fmt::size_precise(s)));
            muted(ui, &format!("{got}{}", of.unwrap_or_default()));
            bar(ui, u);
        }
        UpdateStep::Waiting => muted(ui, "LDM installs it when your downloads finish."),
        UpdateStep::Installing => muted(ui, "LDM closes and opens again by itself."),
        UpdateStep::Failed => {
            ui.label(u.error.as_deref().unwrap_or("Something went wrong."));
        }
    }
}

fn bar(ui: &mut Ui, u: &UpdateView) {
    let pal = theme::palette(ui.ctx());
    ui.add_space(theme::SP1);
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 10.0), Sense::hover());
    let bar = Bar {
        total: u.size,
        done: u.received,
        spans: &[],
        state: BarState::Active,
        ticks: false,
    };
    segbar::paint(ui.painter(), rect, &bar, pal);
    let done = fmt::percent(u.received, u.size).unwrap_or(0.0);
    r.widget_info(|| {
        let mut w = egui::WidgetInfo::labeled(egui::WidgetType::ProgressIndicator, true, "Update");
        w.value = Some(f64::from(done));
        w
    });
}

/// The list of changes; true if the user wants to read all of them. (Without
/// `can_install`, the main button opens the same page.)
fn whats_new(ui: &mut Ui, u: &UpdateView) -> bool {
    let pal = theme::palette(ui.ctx());
    ui.add_space(theme::SP2);
    let all = ui
        .horizontal(|ui| {
            ui.label(RichText::new("What's new").font(theme::font_bold(theme::BODY)));
            u.can_install
                && controls::flat_button(ui, icon::ARROW_SQUARE_OUT, "All changes").clicked()
        })
        .inner;
    for line in &u.summary {
        ui.horizontal_top(|ui| {
            ui.label(RichText::new(icon::DOT).color(pal.text2));
            ui.add(egui::Label::new(line).wrap());
        });
    }
    all
}

/// `can_wait`: the user can choose to wait for downloads, so "now" would be
/// wrong on the button.
fn buttons(u: &UpdateView, can_wait: bool) -> Buttons {
    let update = if can_wait { "Update" } else { "Update now" };
    let (main, close, other) = match u.step {
        UpdateStep::Offered if u.can_install => (
            Some((update, Do::Install)),
            "Later",
            Some(("Skip this version", Do::Skip)),
        ),
        UpdateStep::Offered => (
            Some(("Get it", Do::GetIt)),
            "Later",
            Some(("Skip this version", Do::Skip)),
        ),
        UpdateStep::Downloading => (None, "Hide", Some(("Cancel update", Do::Cancel))),
        UpdateStep::Waiting => (
            Some(("Install now", Do::InstallNow)),
            "Hide",
            Some(("Cancel update", Do::Cancel)),
        ),
        UpdateStep::Installing => (None, "Hide", None),
        UpdateStep::Failed => (
            Some(("Try again", Do::Install)),
            "Close",
            Some(("Open the download page", Do::OpenPage)),
        ),
    };
    Buttons { main, close, other }
}

fn draw_buttons(ui: &mut Ui, b: &Buttons) -> Option<Do> {
    let enter = pressed(ui, Key::Enter);
    let mut clicked = b.main.filter(|_| enter).map(|(_, d)| d);
    footer(ui, |ui| {
        if let Some((text, d)) = b.main
            && controls::button(ui, text, Kind::Primary, true).clicked()
        {
            clicked = Some(d);
        }
        if controls::button(ui, b.close, Kind::Secondary, true).clicked() {
            clicked = Some(Do::Close);
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            if let Some((text, d)) = b.other
                && controls::button(ui, text, Kind::Secondary, true).clicked()
            {
                clicked = Some(d);
            }
        });
    });
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_about_downloads_says_what_starts_over() {
        let text = |all, start_over| Runs { all, start_over }.text(false);
        assert!(text(1, 0).starts_with("1 download is running. It pauses"));
        assert!(text(3, 0).starts_with("3 downloads are running. They pause"));
        assert!(text(1, 1).contains("it would start over"));
        assert!(text(3, 1).contains("One of them can't be continued"));
        assert!(text(3, 2).contains("2 of them can't be continued"));
        let waiting = |all, start_over| Runs { all, start_over }.text(true);
        assert!(waiting(1, 0).ends_with("The update waits for it."));
        assert!(waiting(3, 0).ends_with("The update waits for them."));
        assert!(waiting(1, 1).contains("it would start over"));
    }

    #[test]
    fn it_waits_by_itself_only_if_a_download_would_start_over() {
        let mut w = Update::default();
        let runs = |all, start_over| Runs { all, start_over };
        assert!(!w.waits(runs(0, 0)));
        assert!(!w.waits(runs(2, 0)));
        assert!(w.waits(runs(2, 1)));
        w.wait = Some(false);
        assert!(!w.waits(runs(2, 1)));
        w.wait = Some(true);
        assert!(w.waits(runs(2, 0)));
        assert!(!w.waits(runs(0, 0)), "nothing left to wait for");
    }
}
