//! Options window: pages on the left
//! (Interface, Downloads, Save to, Limits, Browsers, About), the page on the right. Changes apply at
//! once; text fields apply when you leave them or press Enter.

use std::path::PathBuf;
use std::sync::mpsc;

use egui::{Ui, vec2};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{
    ApiError, AppReq, BrowserReq, BrowserSetup, BrowserView, CategoryView, NoticeLevel, Reply,
    Request, Settings, SettingsReq,
};

use crate::win::frame::{close_requested, footer, heading};
use crate::win::{Act, Shared, Spec, Window, failed};

pub(crate) mod about;
mod browsers;
mod downloads;
mod general;
mod limits;
mod save_to;

pub use about::GraphicsInfo;

pub(crate) const KEY: &str = "options";
use crate::theme;
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;

/// Index of the Limits page in [`PAGES`].
pub const LIMITS_PAGE: usize = 3;

/// Index of the About page in [`PAGES`].
pub const ABOUT_PAGE: usize = 5;

const PAGES: [(&str, &str); 6] = [
    (icon::SLIDERS_HORIZONTAL, "Interface"),
    (icon::DOWNLOAD_SIMPLE, "Downloads"),
    (icon::FOLDERS, "Save to"),
    (icon::GAUGE, "Limits"),
    (icon::BROWSER, "Browsers"),
    (icon::INFO, "About"),
];

/// Where a folder picked with Browse goes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PickFor {
    Default,
    Category(String),
}

#[derive(Debug)]
pub struct OptionsWin {
    pub page: usize,
    pub default_dir: String,
    pub quota_on: bool,
    /// Amount in `quota_unit`s.
    pub quota_amount: u32,
    /// 0 = MB, 1 = GB.
    pub quota_unit: usize,
    pub quota_hours: u32,
    /// Start rdm when the user signs in; `None` until the host answers, or when
    /// this system can't.
    pub autostart: Option<bool>,
    /// The global speed limit: amount in `speed_unit`s (0 is KB/s, 1 is MB/s).
    pub speed_on: bool,
    pub speed_amount: u32,
    pub speed_unit: usize,
    pub speed_hours: bool,
    pub speed_from: (u32, u32),
    pub speed_to: (u32, u32),
    /// Browsers rdm can set up (`browser.list`); empty until the host answers.
    pub browsers: Vec<BrowserView>,
    /// The browser being set up now.
    pub setting_up: Option<String>,
    /// The last setup, with the steps left for the user.
    pub setup: Option<BrowserSetup>,
    pub setup_error: Option<String>,
    /// The host's answer for the About page (`system.diagnostics`).
    pub diagnostics: Option<rdm_ipc::api::DiagnosticsView>,
    /// Category edits not applied yet: (extensions, folder) per name.
    cats: Vec<(String, String, String)>,
    picking: Option<(PickFor, mpsc::Receiver<Option<PathBuf>>)>,
}

impl OptionsWin {
    pub fn new(default_dir: String, cats: &[CategoryView]) -> Self {
        Self {
            page: 0,
            default_dir,
            quota_on: false,
            quota_amount: 1,
            quota_unit: 1,
            quota_hours: 24,
            autostart: None,
            speed_on: false,
            speed_amount: 1,
            speed_unit: 1,
            speed_hours: false,
            speed_from: (8, 0),
            speed_to: (23, 0),
            browsers: Vec::new(),
            setting_up: None,
            setup: None,
            setup_error: None,
            diagnostics: None,
            cats: cat_rows(cats),
            picking: None,
        }
    }

    /// Show the stored settings.
    pub fn load(&mut self, s: &Settings) {
        self.load_speed(&s.global_limit);
        self.load_quota(s.quota.as_ref());
    }
}

fn cat_rows(cats: &[CategoryView]) -> Vec<(String, String, String)> {
    cats.iter()
        .map(|c| {
            (
                c.name.clone(),
                c.extensions.join(" "),
                c.folder.clone().unwrap_or_default(),
            )
        })
        .collect()
}

pub mod size {
    pub const OPTIONS: (f32, f32) = (820.0, 640.0);
}

const NAV_W: f32 = 190.0;

impl Window for OptionsWin {
    fn spec(&mut self, _sh: &Shared) -> Option<Spec> {
        Some(Spec::new(KEY, "Options", size::OPTIONS).resizable())
    }

    fn show(&mut self, ui: &mut Ui, sh: &Shared) -> Vec<Act> {
        let mut acts = Vec::new();
        let repaint = ui.ctx().clone();
        let pal = theme::palette(ui.ctx());
        let mut close = close_requested(ui);
        // A folder picked with Browse arrives here.
        let mut picked: Option<(PickFor, String)> = None;
        if let Some((target, rx)) = &self.picking
            && let Ok(p) = rx.try_recv()
        {
            if let Some(p) = p {
                picked = Some((target.clone(), p.to_string_lossy().into_owned()));
            }
            self.picking = None;
        }
        let body_h = ui.available_height() - theme::CONTROL_H - theme::SP4 - theme::SP5;
        let mut page = self.page;
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(NAV_W);
                ui.set_height(body_h);
                ui.spacing_mut().item_spacing.y = 2.0;
                for (i, (g, l)) in PAGES.iter().enumerate() {
                    if form::nav_item(ui, g, l, page == i, None).clicked() {
                        page = i;
                    }
                }
            });
            let (sep, _) = ui.allocate_exact_size(vec2(1.0, body_h), egui::Sense::hover());
            ui.painter().vline(
                sep.center().x,
                sep.y_range(),
                egui::Stroke::new(1.0, pal.hairline),
            );
            ui.add_space(theme::SP5);
            ui.vertical(|ui| {
                ui.set_height(body_h);
                heading(ui, PAGES[page].1);
                ui.add_space(theme::SP3);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = theme::SP2;
                        match page {
                            0 => self.general_page(ui, sh, &mut acts),
                            1 => self.downloads_page(ui, &repaint, &mut picked, sh, &mut acts),
                            2 => self.save_to_page(ui, &repaint, &mut picked, sh, &mut acts),
                            LIMITS_PAGE => self.limits_page(ui, &mut acts),
                            ABOUT_PAGE => self.about_page(ui, sh, &mut acts),
                            _ => self.browsers_page(ui, sh, &mut acts),
                        }
                    });
            });
        });
        let opened_about = page == ABOUT_PAGE && self.page != ABOUT_PAGE;
        self.page = page;
        if opened_about {
            acts.push(Act::Send(AppReq::Diagnostics.into()));
        }
        footer(ui, |ui| {
            if controls::button(ui, "Close", Kind::Primary, true).clicked() {
                close = true;
            }
        });
        if close {
            acts.push(Act::Close);
        }
        acts
    }

    fn on_reply(&mut self, req: &Request, r: Result<Reply, ApiError>) -> Vec<Act> {
        match (req, r) {
            (_, Ok(Reply::Autostart { supported, on })) => {
                self.autostart = supported.then_some(on);
            }
            (Request::Settings(SettingsReq::SetAutostart { on }), Err(e)) => {
                // It didn't change: show what is true, and why.
                self.autostart = Some(!on);
                return vec![Act::Notify(NoticeLevel::Error, e.message)];
            }
            (_, Ok(Reply::Diagnostics(d))) => self.diagnostics = Some(d),
            (_, Ok(Reply::Browsers(b))) => self.browsers = b,
            (Request::Browser(BrowserReq::Setup { .. }), r) => {
                self.setting_up = None;
                match r {
                    Ok(Reply::BrowserSetup(s)) => {
                        if let Some(b) = self.browsers.iter_mut().find(|b| b.id == s.browser.id) {
                            *b = s.browser.clone();
                        }
                        self.setup = Some(s);
                    }
                    Ok(_) => {}
                    Err(e) => self.setup_error = Some(e.message),
                }
            }
            (_, Err(e)) => return vec![failed(req, &e)],
            (_, Ok(_)) => {}
        }
        Vec::new()
    }
}
