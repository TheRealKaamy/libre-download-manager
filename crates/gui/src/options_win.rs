//! Options window: pages on the left
//! (Interface, Downloads, Save to, Limits, Browsers, About), the page on the right. Changes apply at
//! once; text fields apply when you leave them or press Enter.

use std::path::PathBuf;
use std::sync::mpsc;

use egui::{Key, RichText, Ui, vec2};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{
    BROWSER_CAPTURE_KEY, BROWSER_SKIP_SITES_KEY, BROWSER_TYPES_DEFAULT, BROWSER_TYPES_KEY,
    BrowserSetup, BrowserView, CategoryView,
};
use rdm_ipc::api::{BrowserReq, QueueReq, SettingsReq};
use rdm_model::num;

use crate::app::{
    Density, Pending, RdmApp, SHOW_COMPLETE_KEY, SHOW_FILE_INFO_KEY, SHOW_PROGRESS_KEY,
};
use crate::dialogs::{Spec, close_requested, footer, heading, pick_folder};
use crate::theme;
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;
use crate::widgets::menu::{self, Lead};

/// Host settings keys (rdm-host `host.rs`, rdm-sched `service.rs`).
pub const MAX_TOTAL_KEY: &str = "downloads.max_total";
pub const MAX_CONNECTIONS_KEY: &str = "downloads.max_connections";
pub const DEFAULT_DIR_KEY: &str = "downloads.default_dir";
pub const QUOTA_KEY: &str = "quota";
/// Hold off automatic sleep while downloading (host `main.rs`; default on).
pub const KEEP_AWAKE_KEY: &str = "downloads.keep_awake";

/// Keys the window reads when it opens.
pub const LOADED_KEYS: [&str; 10] = [
    rdm_ipc::api::CHECKSUM_FILES_KEY,
    BROWSER_CAPTURE_KEY,
    BROWSER_TYPES_KEY,
    BROWSER_SKIP_SITES_KEY,
    rdm_ipc::api::CLIPBOARD_WATCH_KEY,
    rdm_ipc::api::GLOBAL_LIMIT_KEY,
    MAX_TOTAL_KEY,
    MAX_CONNECTIONS_KEY,
    QUOTA_KEY,
    KEEP_AWAKE_KEY,
];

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
    pub max_total: u32,
    pub max_conns: u32,
    pub default_dir: String,
    pub quota_on: bool,
    /// Amount in `quota_unit`s.
    pub quota_amount: u32,
    /// 0 = MB, 1 = GB.
    pub quota_unit: usize,
    pub quota_hours: u32,
    pub keep_awake: bool,
    pub clipboard: bool,
    /// Look for a checksum file next to each download (off by default).
    pub checksum_files: bool,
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
    /// Take downloads from the browser.
    pub capture: bool,
    pub capture_types: String,
    pub skip_sites: String,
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
            max_total: 4,
            max_conns: 16,
            default_dir,
            quota_on: false,
            quota_amount: 1,
            quota_unit: 1,
            quota_hours: 24,
            keep_awake: true,
            clipboard: true,
            checksum_files: false,
            autostart: None,
            speed_on: false,
            speed_amount: 1,
            speed_unit: 1,
            speed_hours: false,
            speed_from: (8, 0),
            speed_to: (23, 0),
            capture: true,
            capture_types: BROWSER_TYPES_DEFAULT
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            skip_sites: String::new(),
            browsers: Vec::new(),
            setting_up: None,
            setup: None,
            setup_error: None,
            diagnostics: None,
            cats: cat_rows(cats),
            picking: None,
        }
    }

    /// A setting the window asked for arrived.
    pub fn loaded(&mut self, key: &str, v: &serde_json::Value) {
        match key {
            MAX_TOTAL_KEY => {
                if let Some(n) = v.as_u64() {
                    self.max_total = n.clamp(1, 32) as u32;
                }
            }
            MAX_CONNECTIONS_KEY => {
                if let Some(n) = v.as_u64() {
                    self.max_conns = n.clamp(1, 32) as u32;
                }
            }
            rdm_ipc::api::CLIPBOARD_WATCH_KEY => {
                if let Some(b) = v.as_bool() {
                    self.clipboard = b;
                }
            }
            KEEP_AWAKE_KEY => {
                if let Some(b) = v.as_bool() {
                    self.keep_awake = b;
                }
            }
            rdm_ipc::api::CHECKSUM_FILES_KEY => {
                if let Some(b) = v.as_bool() {
                    self.checksum_files = b;
                }
            }
            BROWSER_CAPTURE_KEY => {
                if let Some(b) = v.as_bool() {
                    self.capture = b;
                }
            }
            BROWSER_TYPES_KEY => {
                if let Some(t) = v.as_str() {
                    self.capture_types = t.to_string();
                }
            }
            BROWSER_SKIP_SITES_KEY => {
                if let Some(t) = v.as_str() {
                    self.skip_sites = t.to_string();
                }
            }
            rdm_ipc::api::GLOBAL_LIMIT_KEY => {
                if let Ok(g) = serde_json::from_value::<rdm_ipc::api::GlobalLimit>(v.clone()) {
                    self.speed_on = g.on;
                    if g.rate >= 1_000_000 && g.rate % 1_000_000 == 0 {
                        self.speed_unit = 1;
                        self.speed_amount = (g.rate / 1_000_000).clamp(1, 99_999) as u32;
                    } else if g.rate > 0 {
                        self.speed_unit = 0;
                        self.speed_amount = (g.rate / 1000).clamp(1, 99_999) as u32;
                    }
                    self.speed_hours = g.between.is_some();
                    if let Some((a, b)) = g.between {
                        self.speed_from = (u32::from(a / 60), u32::from(a % 60));
                        self.speed_to = (u32::from(b / 60), u32::from(b % 60));
                    }
                }
            }
            QUOTA_KEY => {
                let limit = v.get("limit_bytes").and_then(serde_json::Value::as_u64);
                let window = v.get("window_secs").and_then(serde_json::Value::as_i64);
                if let (Some(l), Some(w)) = (limit, window) {
                    self.quota_on = true;
                    let gb = 1_000_000_000;
                    if l >= gb && l % gb == 0 {
                        self.quota_unit = 1;
                        self.quota_amount = (l / gb).clamp(1, 9999) as u32;
                    } else {
                        self.quota_unit = 0;
                        self.quota_amount = (l / 1_000_000).clamp(1, 9999) as u32;
                    }
                    self.quota_hours = num::i64_to_u32((w / 3600).clamp(1, 720));
                }
            }
            _ => {}
        }
    }

    fn speed_value(&self) -> serde_json::Value {
        let unit: u64 = if self.speed_unit == 1 {
            1_000_000
        } else {
            1000
        };
        let m = |(h, m): (u32, u32)| u16::try_from(h * 60 + m).unwrap_or(0);
        serde_json::to_value(rdm_ipc::api::GlobalLimit {
            on: self.speed_on,
            rate: u64::from(self.speed_amount) * unit,
            between: self
                .speed_hours
                .then(|| (m(self.speed_from), m(self.speed_to))),
        })
        .unwrap_or_default()
    }

    fn quota_value(&self) -> serde_json::Value {
        if !self.quota_on {
            return serde_json::Value::Null;
        }
        let unit: u64 = if self.quota_unit == 1 {
            1_000_000_000
        } else {
            1_000_000
        };
        serde_json::json!({
            "limit_bytes": u64::from(self.quota_amount) * unit,
            "window_secs": i64::from(self.quota_hours) * 3600,
        })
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

impl RdmApp {
    pub(crate) fn open_options(&mut self) {
        if self.options_win.is_some() {
            self.focus_dialog("options");
            return;
        }
        let dir = self
            .store
            .info
            .as_ref()
            .map(|i| i.default_dir.clone())
            .unwrap_or_default();
        self.options_win = Some(OptionsWin::new(dir, &self.store.categories));
        self.request(BrowserReq::List, Pending::Browsers);
        self.request(SettingsReq::Autostart, Pending::Autostart);
        for key in LOADED_KEYS {
            self.request(
                SettingsReq::Get { key: key.into() },
                Pending::OptionValue(key),
            );
        }
    }

    fn set(&mut self, key: &'static str, value: serde_json::Value) {
        self.request(
            SettingsReq::Set {
                key: key.into(),
                value,
            },
            Pending::Other("Couldn't save the option"),
        );
    }

    pub(crate) fn options_dialog(&mut self, ctx: &egui::Context, inline: &mut Option<&mut Ui>) {
        let mut spec = Spec::new("options", "Options", size::OPTIONS);
        spec.resizable = true;
        let repaint = ctx.clone();
        self.window(ctx, inline, spec, |app, ui| {
            let pal = theme::palette(ui.ctx());
            let mut close = close_requested(ui);
            let Some(o) = app.options_win.as_mut() else {
                return;
            };
            // A folder picked with Browse arrives here.
            let mut picked: Option<(PickFor, String)> = None;
            if let Some((target, rx)) = &o.picking
                && let Ok(p) = rx.try_recv()
            {
                if let Some(p) = p {
                    picked = Some((target.clone(), p.to_string_lossy().into_owned()));
                }
                o.picking = None;
            }
            let body_h = ui.available_height() - theme::CONTROL_H - theme::SP4 - theme::SP5;
            let mut page = o.page;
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
                                0 => app.general_page(ui),
                                1 => app.downloads_page(ui, &repaint, &mut picked),
                                2 => app.save_to_page(ui, &repaint, &mut picked),
                                LIMITS_PAGE => app.limits_page(ui),
                                ABOUT_PAGE => app.about_page(ui),
                                _ => app.browsers_page(ui),
                            }
                        });
                });
            });
            if let Some(o) = app.options_win.as_mut() {
                let opened_about = page == ABOUT_PAGE && o.page != ABOUT_PAGE;
                o.page = page;
                if opened_about {
                    app.refresh_diagnostics();
                }
            }
            footer(ui, |ui| {
                if controls::button(ui, "Close", Kind::Primary, true).clicked() {
                    close = true;
                }
            });
            if close {
                app.options_win = None;
            }
        });
    }

    fn general_page(&mut self, ui: &mut Ui) {
        let pref = ui.ctx().options(|o| o.theme_preference);
        controls::row(ui, "Appearance", |ui| {
            let cur = match pref {
                egui::ThemePreference::System => "Follow the system",
                egui::ThemePreference::Light => "Light",
                egui::ThemePreference::Dark => "Dark",
            };
            let mut set = None;
            controls::dropdown(ui, "Appearance", cur, 240.0, |ui| {
                for (p, l) in [
                    (egui::ThemePreference::System, "Follow the system"),
                    (egui::ThemePreference::Light, "Light"),
                    (egui::ThemePreference::Dark, "Dark"),
                ] {
                    if menu::item(ui, Lead::Radio(pref == p), l, None, true).clicked() {
                        set = Some(p);
                    }
                }
            });
            if let Some(p) = set {
                self.set_theme(p);
            }
        });
        controls::row(ui, "List rows", |ui| {
            let cur = match self.density {
                Density::Comfortable => "Comfortable (two lines)",
                Density::Compact => "Compact",
            };
            let mut set = None;
            controls::dropdown(ui, "List rows", cur, 240.0, |ui| {
                for (d, l) in [
                    (Density::Comfortable, "Comfortable (two lines)"),
                    (Density::Compact, "Compact"),
                ] {
                    if menu::item(ui, Lead::Radio(self.density == d), l, None, true).clicked() {
                        set = Some(d);
                    }
                }
            });
            if let Some(d) = set {
                self.set_density(d);
            }
        });
        controls::row(ui, "Font", |ui| {
            let cur = self.font;
            let mut set = None;
            controls::dropdown(ui, "Font", cur.label(), 240.0, |ui| {
                for f in crate::theme::UiFont::ALL {
                    if menu::item(ui, Lead::Radio(cur == f), f.label(), None, true).clicked() {
                        set = Some(f);
                    }
                }
            });
            if let Some(f) = set {
                self.set_font(f);
            }
        });
        let mut autostart = self.options_win.as_ref().and_then(|o| o.autostart);
        if let Some(on) = autostart.as_mut() {
            ui.add_space(theme::SP3);
            form::group(ui, "Startup");
            let changed = ui
                .horizontal(|ui| {
                    let c = controls::checkbox(ui, on, "Start rdm when I sign in").changed();
                    form::info(
                        ui,
                        "rdm starts in the background when you sign in to your computer \
                         and waits in the tray, near the clock. It can then take downloads \
                         from your browser and run your scheduled queues. No window opens.",
                    );
                    c
                })
                .inner;
            if changed {
                let on = *on;
                if let Some(o) = self.options_win.as_mut() {
                    o.autostart = Some(on);
                }
                self.request(SettingsReq::SetAutostart { on }, Pending::AutostartSet(on));
            }
        }
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn downloads_page(
        &mut self,
        ui: &mut Ui,
        repaint: &egui::Context,
        picked: &mut Option<(PickFor, String)>,
    ) {
        let pal = theme::palette(ui.ctx());
        let Some(o) = self.options_win.as_mut() else {
            return;
        };
        let mut apply_dir = false;
        if let Some((PickFor::Default, d)) = picked.take_if(|p| p.0 == PickFor::Default) {
            o.default_dir = d;
            apply_dir = true;
        }
        let picking = o.picking.is_some();
        let (r, browse) = form::folder_row(
            ui,
            "Folder",
            egui::Id::new("opt-dir"),
            &mut o.default_dir,
            "folder",
            !picking,
            Some(
                "New downloads go into this folder. If a category has its own folder \
                 (see Save to), its files go there instead.",
            ),
        );
        if r.lost_focus() || (r.has_focus() && ui.input(|i| i.key_pressed(Key::Enter))) {
            apply_dir = true;
        }
        if browse {
            o.picking = Some((PickFor::Default, pick_folder(repaint, o.default_dir.trim())));
        }
        ui.add_space(theme::SP2);
        let mut n = o.max_conns;
        let conns = controls::row(ui, "Connections", |ui| {
            let c = form::spin(ui, egui::Id::new("opt-conns"), &mut n, 1..=32, false, true);
            ui.label(RichText::new("per download, at most").color(pal.text2));
            form::info(
                ui,
                "rdm splits each file into parts and downloads the parts at the same \
                 time. More parts is usually faster. If a server allows fewer, rdm uses \
                 fewer.",
            );
            c
        });
        if conns {
            o.max_conns = n;
        }
        ui.add_space(theme::SP2);
        let mut total = o.max_total;
        let total_changed = controls::row(ui, "At once", |ui| {
            let c = form::spin(
                ui,
                egui::Id::new("opt-total"),
                &mut total,
                1..=32,
                false,
                true,
            );
            ui.label(RichText::new("downloads in total, all queues together").color(pal.text2));
            c
        });

        if total_changed {
            o.max_total = total;
        }
        ui.add_space(theme::SP2);
        let awake_changed = ui
            .horizontal(|ui| {
                let c = controls::checkbox(
                    ui,
                    &mut o.keep_awake,
                    "Keep the computer from sleeping while downloading",
                )
                .changed();
                form::info(
                    ui,
                    "Your computer won't go to sleep by itself while something is \
                     downloading. The screen can still turn off.",
                );
                c
            })
            .inner;
        let keep_awake = o.keep_awake;
        let clip_changed = ui
            .horizontal(|ui| {
                let c = controls::checkbox(ui, &mut o.clipboard, "Offer to download links I copy")
                    .changed();
                form::info(
                    ui,
                    "When you copy a link to a file, like a .zip or .mp4, rdm asks if \
                     you want to download it. If you copy many links at once, rdm shows \
                     them in a list so you can pick.",
                );
                c
            })
            .inner;
        let clipboard = o.clipboard;
        let sums_changed = ui
            .horizontal(|ui| {
                let c = controls::checkbox(
                    ui,
                    &mut o.checksum_files,
                    "Look for a checksum file next to each download",
                )
                .changed();
                form::info(
                    ui,
                    "Many sites put a small file with the checksum next to a download, \
                     like file.iso.sha256 or SHA256SUMS. When the server doesn't send a \
                     checksum itself, rdm looks for such a file and uses it to check \
                     that the download is complete and not damaged.\n\n\
                     This makes a few small extra requests for each download.",
                );
                c
            })
            .inner;
        let checksum_files = o.checksum_files;
        let dir = o.default_dir.trim().to_string();
        ui.add_space(theme::SP3);
        form::group(ui, "Windows");
        let mut flow = self.flow;
        let mut changed: Vec<(&'static str, bool)> = Vec::new();
        if ui
            .horizontal(|ui| {
                let c = controls::checkbox(
                    ui,
                    &mut flow.file_info,
                    "Ask where to save before downloading",
                )
                .changed();
                form::info(
                    ui,
                    "Before a download starts, rdm shows a window where you can change \
                     the name and the folder. If this is off, downloads start at once \
                     and go to the usual folder.",
                );
                c
            })
            .inner
        {
            changed.push((SHOW_FILE_INFO_KEY, flow.file_info));
        }
        if controls::checkbox(
            ui,
            &mut flow.progress,
            "Open the download window when a download starts",
        )
        .changed()
        {
            changed.push((SHOW_PROGRESS_KEY, flow.progress));
        }
        if ui
            .horizontal(|ui| {
                let c = controls::checkbox(
                    ui,
                    &mut flow.complete,
                    "Show a window when a download finishes",
                )
                .changed();
                form::info(ui, "Downloads that run in a queue don't show this window.");
                c
            })
            .inner
        {
            changed.push((SHOW_COMPLETE_KEY, flow.complete));
        }
        self.flow = flow;
        for (k, v) in changed {
            self.save_value(k, serde_json::json!(v));
        }
        if conns {
            self.set(MAX_CONNECTIONS_KEY, serde_json::json!(n));
        }
        if total_changed {
            self.set(MAX_TOTAL_KEY, serde_json::json!(total));
        }
        if awake_changed {
            self.set(KEEP_AWAKE_KEY, serde_json::json!(keep_awake));
        }
        if sums_changed {
            self.set(
                rdm_ipc::api::CHECKSUM_FILES_KEY,
                serde_json::json!(checksum_files),
            );
        }
        if clip_changed {
            self.set(
                rdm_ipc::api::CLIPBOARD_WATCH_KEY,
                serde_json::json!(clipboard),
            );
        }
        if apply_dir {
            let cur = self.store.info.as_ref().map(|i| i.default_dir.clone());
            if !dir.is_empty() && cur.as_deref() != Some(dir.as_str()) {
                if let Some(i) = self.store.info.as_mut() {
                    i.default_dir.clone_from(&dir);
                }
                self.set(DEFAULT_DIR_KEY, serde_json::json!(dir));
            }
        }
    }

    fn save_to_page(
        &mut self,
        ui: &mut Ui,
        repaint: &egui::Context,
        picked: &mut Option<(PickFor, String)>,
    ) {
        let pal = theme::palette(ui.ctx());
        ui.label(
            RichText::new(
                "Files are sorted into categories by their extension. A category with a \
                 folder saves there; one without uses the download folder.",
            )
            .color(pal.text2),
        );
        ui.add_space(theme::SP2);
        let Some(o) = self.options_win.as_mut() else {
            return;
        };
        let mut apply: Vec<usize> = Vec::new();
        if let Some((PickFor::Category(c), d)) =
            picked.take_if(|p| matches!(p.0, PickFor::Category(_)))
            && let Some(i) = o.cats.iter().position(|x| x.0 == c)
        {
            o.cats[i].2 = d;
            apply.push(i);
        }
        let picking = o.picking.is_some();
        let mut pick: Option<(String, String)> = None;
        for (i, (name, exts, folder)) in o.cats.iter_mut().enumerate() {
            ui.add_space(theme::SP1);
            form::group(ui, name);
            let r = controls::field_row(
                ui,
                "Extensions",
                egui::Id::new(("opt-ext", i)),
                exts,
                "extensions, separated by spaces",
            );
            if r.lost_focus() || (r.has_focus() && ui.input(|x| x.key_pressed(Key::Enter))) {
                apply.push(i);
            }
            let (r, browse) = form::folder_row(
                ui,
                "Folder",
                egui::Id::new(("opt-folder", i)),
                folder,
                "the download folder",
                !picking,
                None,
            );
            if r.lost_focus() || (r.has_focus() && ui.input(|x| x.key_pressed(Key::Enter))) {
                apply.push(i);
            }
            if browse {
                pick = Some((name.clone(), folder.clone()));
            }
        }
        if let Some((name, start)) = pick {
            o.picking = Some((PickFor::Category(name), pick_folder(repaint, start.trim())));
        }
        apply.sort_unstable();
        apply.dedup();
        let rows: Vec<CategoryView> = apply
            .into_iter()
            .filter_map(|i| o.cats.get(i))
            .map(|(name, exts, folder)| CategoryView {
                name: name.clone(),
                extensions: exts
                    .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
                    .map(|e| e.trim().trim_start_matches('.').to_lowercase())
                    .filter(|e| !e.is_empty())
                    .collect(),
                folder: Some(folder.trim().to_string()).filter(|f| !f.is_empty()),
            })
            .collect();
        for c in rows {
            if self.store.categories.contains(&c) {
                continue;
            }
            self.request(
                QueueReq::SetCategory(c),
                Pending::Other("Couldn't save the category"),
            );
        }
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn browsers_page(&mut self, ui: &mut Ui) {
        let pal = theme::palette(ui.ctx());
        let Some(o) = self.options_win.as_mut() else {
            return;
        };
        let mut save: Vec<(&'static str, serde_json::Value)> = Vec::new();
        let capture_changed = ui
            .horizontal(|ui| {
                let c = controls::checkbox(ui, &mut o.capture, "Take downloads from the browser")
                    .changed();
                form::info(
                    ui,
                    "When you download one of these file types in your browser, rdm \
                     downloads it instead of the browser.\n\n\
                     For any other link, right-click it in the browser and choose \
                     \"Download with rdm\".",
                );
                c
            })
            .inner;
        if capture_changed {
            save.push((BROWSER_CAPTURE_KEY, serde_json::json!(o.capture)));
        }
        let on = o.capture;
        let types = text_row(
            ui,
            "File types",
            egui::Id::new("opt-br-types"),
            &mut o.capture_types,
            on,
            "The file types rdm takes from the browser: the ending of the file \
             name, with spaces between them. Example: zip exe mp4",
        );
        if types {
            let t = o.capture_types.trim().to_string();
            save.push((BROWSER_TYPES_KEY, serde_json::json!(t)));
        }
        let sites = text_row(
            ui,
            "Skip sites",
            egui::Id::new("opt-br-sites"),
            &mut o.skip_sites,
            on,
            "Downloads from these sites stay in the browser. Put spaces between the \
             sites.\n\n\
             Use * for any part of a name: *.example.com means every site that ends \
             in .example.com.",
        );
        if sites {
            let t = o.skip_sites.trim().to_string();
            save.push((BROWSER_SKIP_SITES_KEY, serde_json::json!(t)));
        }

        ui.add_space(theme::SP3);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Connect a browser")
                    .font(theme::font_bold(theme::BODY))
                    .color(pal.text),
            );
            form::info(
                ui,
                "Your browser needs a small add-on to send downloads to rdm. It isn't \
                 in the Chrome or Firefox add-on store yet, so you add it yourself. \
                 Click Set up, and rdm shows you what to do.",
            );
        });
        let shown: Vec<BrowserView> = if o.browsers.iter().any(|b| b.installed) {
            o.browsers.iter().filter(|b| b.installed).cloned().collect()
        } else {
            o.browsers.clone()
        };
        let mut setup = None;
        for b in &shown {
            let busy = o.setting_up.as_deref() == Some(b.id.as_str());
            controls::row(ui, &b.name, |ui| {
                let label = if b.registered {
                    "Set up again"
                } else {
                    "Set up"
                };
                if controls::button(ui, label, Kind::Secondary, o.setting_up.is_none()).clicked() {
                    setup = Some(b.id.clone());
                }
                if busy {
                    ui.add(egui::Spinner::new().size(theme::ICON_SM));
                } else if b.registered {
                    controls::message(ui, icon::CHECK_CIRCLE, "Connected", pal.done);
                }
            });
        }
        if let Some(e) = &o.setup_error {
            form::problem(ui, controls::FACT_LABEL_W, e);
        }
        let copy = o.setup.as_ref().and_then(|s| setup_steps(ui, s));
        if let Some(t) = copy {
            ui.ctx().copy_text(t);
        }
        if let Some(id) = setup {
            o.setting_up = Some(id.clone());
            o.setup_error = None;
            o.setup = None;
            self.request(BrowserReq::Setup { id }, Pending::BrowserSetup);
        }
        for (k, v) in save {
            self.set(k, v);
        }
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn limits_page(&mut self, ui: &mut Ui) {
        let pal = theme::palette(ui.ctx());
        let Some(o) = self.options_win.as_mut() else {
            return;
        };
        let before = o.quota_value();
        form::group(ui, "Download limit");
        ui.horizontal(|ui| {
            controls::checkbox(ui, &mut o.quota_on, "Limit how much queues download");
            form::info(
                ui,
                "Queues stop when they have downloaded this much in the time you set. \
                 They go on when that time has passed. Useful if your internet plan \
                 charges for each gigabyte.\n\n\
                 Downloads you start yourself are not counted.",
            );
        });
        let on = o.quota_on;
        form::line(ui, |ui| {
            ui.add_space(26.0);
            ui.label(RichText::new("At most").color(pal.text2));
            form::spin(
                ui,
                egui::Id::new("opt-q-amount"),
                &mut o.quota_amount,
                1..=9999,
                false,
                on,
            );
            ui.add_enabled_ui(on, |ui| {
                let units = ["MB", "GB"];
                let mut unit = o.quota_unit;
                controls::dropdown(ui, "Unit", units[unit.min(1)], 84.0, |ui| {
                    for (i, u) in units.iter().enumerate() {
                        if menu::item(ui, Lead::Radio(unit == i), u, None, true).clicked() {
                            unit = i;
                        }
                    }
                });
                o.quota_unit = unit;
            });
            ui.label(RichText::new("every").color(pal.text2));
            form::spin(
                ui,
                egui::Id::new("opt-q-hours"),
                &mut o.quota_hours,
                1..=720,
                false,
                on,
            );
            ui.label(RichText::new("hours").color(pal.text2));
        });
        ui.add_space(theme::SP3);
        let after = o.quota_value();
        if after != before {
            self.set(QUOTA_KEY, after);
        }
        let Some(o) = self.options_win.as_mut() else {
            return;
        };
        let before = o.speed_value();
        form::group(ui, "Speed limit");
        ui.horizontal(|ui| {
            controls::checkbox(ui, &mut o.speed_on, "Limit the total download speed");
            form::info(
                ui,
                "The highest speed for all downloads together, so they don't use all \
                 of your internet.\n\n\
                 You can also give one download its own limit in its window.",
            );
        });
        let on = o.speed_on;
        form::line(ui, |ui| {
            ui.add_space(26.0);
            ui.label(RichText::new("At most").color(pal.text2));
            form::spin(
                ui,
                egui::Id::new("opt-speed"),
                &mut o.speed_amount,
                1..=99_999,
                false,
                on,
            );
            ui.add_enabled_ui(on, |ui| {
                let units = ["KB/s", "MB/s"];
                let mut unit = o.speed_unit;
                controls::dropdown(ui, "Speed unit", units[unit.min(1)], 96.0, |ui| {
                    for (i, u) in units.iter().enumerate() {
                        if menu::item(ui, Lead::Radio(unit == i), u, None, true).clicked() {
                            unit = i;
                        }
                    }
                });
                o.speed_unit = unit;
            });
        });
        form::line(ui, |ui| {
            ui.add_space(26.0);
            ui.add_enabled_ui(on, |ui| {
                controls::checkbox(ui, &mut o.speed_hours, "Only during these hours");
            });
            form::info(
                ui,
                "The limit is used only between these times. Example: limit the \
                 speed during the day, and download at full speed at night.",
            );
        });
        let hours = on && o.speed_hours;
        for (label, id, t) in [
            ("From", "opt-speed-from", &mut o.speed_from),
            ("To", "opt-speed-to", &mut o.speed_to),
        ] {
            form::line(ui, |ui| {
                ui.add_space(52.0);
                let (r, _) =
                    ui.allocate_exact_size(vec2(44.0, theme::CONTROL_H), egui::Sense::hover());
                ui.painter().text(
                    r.left_center(),
                    egui::Align2::LEFT_CENTER,
                    label,
                    theme::font(theme::BODY),
                    pal.text2,
                );
                form::time(ui, egui::Id::new(id), t, hours);
            });
        }
        let after = o.speed_value();
        if after != before {
            self.set(rdm_ipc::api::GLOBAL_LIMIT_KEY, after);
        }
    }
}

/// A text field with a caption and an info icon; true when it should be saved
/// (focus left it, or Enter).
fn text_row(
    ui: &mut Ui,
    label: &str,
    id: egui::Id,
    text: &mut String,
    on: bool,
    info: &str,
) -> bool {
    controls::row(ui, label, |ui| {
        let w = (ui.available_width() - theme::ICON_SM - theme::SP3).max(120.0);
        let r = ui
            .add_enabled_ui(on, |ui| {
                ui.allocate_ui(vec2(w, theme::CONTROL_H + 4.0), |ui| {
                    controls::field(ui, id, text, "")
                })
                .inner
            })
            .inner;
        form::info(ui, info);
        r.lost_focus() || (r.has_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
    })
}

/// What to do in the browser after Set up; returns text to copy when a Copy
/// button was clicked.
fn setup_steps(ui: &mut Ui, s: &BrowserSetup) -> Option<String> {
    let pal = theme::palette(ui.ctx());
    let mut copy = None;
    ui.add_space(theme::SP3);
    form::group(ui, &format!("Finish in {}", s.browser.name));
    let name = &s.browser.name;
    let mut steps: Vec<String> = Vec::new();
    let open = if s.page_opened {
        format!("{name} opened its extensions page.")
    } else {
        format!("Open {name} and go to {}", s.page)
    };
    let with_copy_page = !s.page_opened;
    if s.xpi.is_some() {
        steps.push(format!("{name} asks to add rdm. Click Add."));
    } else if s.browser.firefox {
        steps.push(open);
        steps.push("Click \"Load Temporary Add-on...\".".into());
        steps.push("Choose the file manifest.json in this folder:".into());
    } else {
        steps.push(open);
        steps.push("Turn on \"Developer mode\" (top right).".into());
        steps.push("Click \"Load unpacked\" and choose this folder:".into());
    }
    let last = steps.len();
    for (i, t) in steps.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{}.", i + 1)).color(pal.text2));
            ui.label(t);
            if i == 0
                && with_copy_page
                && s.xpi.is_none()
                && controls::flat_button(ui, icon::COPY, "Copy").clicked()
            {
                copy = Some(s.page.clone());
            }
            if s.browser.firefox && s.xpi.is_none() && i == 0 {
                form::info(
                    ui,
                    "Firefox removes an add-on added this way when you close Firefox. \
                     Each time you start Firefox, click Set up again.",
                );
            }
        });
        if i + 1 == last && s.xpi.is_none() {
            ui.horizontal(|ui| {
                ui.add_space(theme::SP4);
                ui.label(
                    RichText::new(&s.extension_dir)
                        .font(egui::FontId::monospace(theme::BODY))
                        .color(pal.text),
                );
                if controls::flat_button(ui, icon::COPY, "Copy").clicked() {
                    copy = Some(s.extension_dir.clone());
                }
            });
        }
    }
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{}.", last + 1)).color(pal.text2));
        ui.label(format!("Done. Downloads from {name} now come to rdm."));
    });
    copy
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_round_trip() {
        let mut o = OptionsWin::new("/d".into(), &[]);
        assert_eq!(o.quota_value(), serde_json::Value::Null);
        o.loaded(
            QUOTA_KEY,
            &serde_json::json!({"limit_bytes": 5_000_000_000u64, "window_secs": 86_400}),
        );
        assert!(o.quota_on);
        assert_eq!((o.quota_amount, o.quota_unit, o.quota_hours), (5, 1, 24));
        assert_eq!(
            o.quota_value(),
            serde_json::json!({"limit_bytes": 5_000_000_000u64, "window_secs": 86_400})
        );
        o.loaded(
            QUOTA_KEY,
            &serde_json::json!({"limit_bytes": 750_000_000u64, "window_secs": 3_600}),
        );
        assert_eq!((o.quota_amount, o.quota_unit, o.quota_hours), (750, 0, 1));
    }
}
