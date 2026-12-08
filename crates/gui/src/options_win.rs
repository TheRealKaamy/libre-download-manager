//! Options window: pages on the left
//! (Interface, Downloads, Save to, Limits, Browsers, About), the page on the right. Changes apply at
//! once; text fields apply when you leave them or press Enter.

use std::path::PathBuf;
use std::sync::mpsc;

use egui::{Key, RichText, Ui, vec2};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{ApiError, AppReq, NoticeLevel, Reply, Request};
use rdm_ipc::api::{
    BROWSER_TYPES_DEFAULT, BrowserSetup, BrowserView, CategoryView, GlobalLimit, Quota, Settings,
    SettingsPatch,
};
use rdm_ipc::api::{BrowserReq, QueueReq, SettingsReq};
use rdm_model::num;
use rdm_model::settings::MAX_PARALLEL;

use crate::app::Density;
use crate::win::frame::{close_requested, footer, heading, pick_folder};
use crate::win::{Act, Shared, Spec, Window, failed};

pub(crate) const KEY: &str = "options";
use crate::theme;
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;
use crate::widgets::menu::{self, Lead};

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

    /// Show the stored settings.
    pub fn load(&mut self, s: &Settings) {
        self.max_total = s.max_total.clamp(1, MAX_PARALLEL);
        self.max_conns = s.max_connections.clamp(1, MAX_PARALLEL);
        self.clipboard = s.clipboard_watch;
        self.keep_awake = s.keep_awake;
        self.checksum_files = s.checksum_files;
        self.capture = s.browser_capture;
        self.capture_types.clone_from(&s.browser_types);
        self.skip_sites.clone_from(&s.browser_skip_sites);
        self.load_speed(&s.global_limit);
        self.load_quota(s.quota.as_ref());
    }

    fn load_speed(&mut self, g: &GlobalLimit) {
        self.speed_on = g.on;
        if g.rate >= 1_000_000 && g.rate.is_multiple_of(1_000_000) {
            self.speed_unit = 1;
            self.speed_amount = u32::try_from((g.rate / 1_000_000).clamp(1, 99_999)).unwrap_or(1);
        } else if g.rate > 0 {
            self.speed_unit = 0;
            self.speed_amount = u32::try_from((g.rate / 1000).clamp(1, 99_999)).unwrap_or(1);
        }
        self.speed_hours = g.between.is_some();
        if let Some((a, b)) = g.between {
            self.speed_from = (u32::from(a / 60), u32::from(a % 60));
            self.speed_to = (u32::from(b / 60), u32::from(b % 60));
        }
    }

    fn load_quota(&mut self, q: Option<&Quota>) {
        self.quota_on = q.is_some();
        let Some(q) = q else {
            return;
        };
        let gb = 1_000_000_000;
        let l = q.limit_bytes;
        if l >= gb && l.is_multiple_of(gb) {
            self.quota_unit = 1;
            self.quota_amount = u32::try_from((l / gb).clamp(1, 9999)).unwrap_or(1);
        } else {
            self.quota_unit = 0;
            self.quota_amount = u32::try_from((l / 1_000_000).clamp(1, 9999)).unwrap_or(1);
        }
        self.quota_hours = num::i64_to_u32((q.window_secs / 3600).clamp(1, 720));
    }

    fn speed_value(&self) -> GlobalLimit {
        let unit: u64 = if self.speed_unit == 1 {
            1_000_000
        } else {
            1000
        };
        let m = |(h, m): (u32, u32)| u16::try_from(h * 60 + m).unwrap_or(0);
        GlobalLimit {
            on: self.speed_on,
            rate: u64::from(self.speed_amount) * unit,
            between: self
                .speed_hours
                .then(|| (m(self.speed_from), m(self.speed_to))),
        }
    }

    fn quota_value(&self) -> Option<Quota> {
        if !self.quota_on {
            return None;
        }
        let unit: u64 = if self.quota_unit == 1 {
            1_000_000_000
        } else {
            1_000_000
        };
        Some(Quota {
            limit_bytes: u64::from(self.quota_amount) * unit,
            window_secs: i64::from(self.quota_hours) * 3600,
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

impl OptionsWin {
    fn general_page(&mut self, ui: &mut Ui, sh: &Shared, acts: &mut Vec<Act>) {
        let pref = ui.ctx().options(|x| x.theme_preference);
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
                acts.push(Act::Theme(p));
            }
        });
        controls::row(ui, "List rows", |ui| {
            let cur = match sh.density {
                Density::Comfortable => "Comfortable (two lines)",
                Density::Compact => "Compact",
            };
            let mut set = None;
            controls::dropdown(ui, "List rows", cur, 240.0, |ui| {
                for (d, l) in [
                    (Density::Comfortable, "Comfortable (two lines)"),
                    (Density::Compact, "Compact"),
                ] {
                    if menu::item(ui, Lead::Radio(sh.density == d), l, None, true).clicked() {
                        set = Some(d);
                    }
                }
            });
            if let Some(d) = set {
                acts.push(Act::Density(d));
            }
        });
        controls::row(ui, "Font", |ui| {
            let cur = sh.font;
            let mut set = None;
            controls::dropdown(ui, "Font", cur.label(), 240.0, |ui| {
                for f in crate::theme::UiFont::ALL {
                    if menu::item(ui, Lead::Radio(cur == f), f.label(), None, true).clicked() {
                        set = Some(f);
                    }
                }
            });
            if let Some(f) = set {
                acts.push(Act::Font(f));
            }
        });
        let mut autostart = self.autostart;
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
                self.autostart = Some(on);
                acts.push(Act::Send((SettingsReq::SetAutostart { on }).into()));
            }
        }
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn downloads_page(
        &mut self,
        ui: &mut Ui,
        repaint: &egui::Context,
        picked: &mut Option<(PickFor, String)>,
        sh: &Shared,
        acts: &mut Vec<Act>,
    ) {
        let pal = theme::palette(ui.ctx());
        let mut apply_dir = false;
        if let Some((PickFor::Default, d)) = picked.take_if(|p| p.0 == PickFor::Default) {
            self.default_dir = d;
            apply_dir = true;
        }
        let picking = self.picking.is_some();
        let (r, browse) = form::folder_row(
            ui,
            "Folder",
            egui::Id::new("opt-dir"),
            &mut self.default_dir,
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
            self.picking = Some((
                PickFor::Default,
                pick_folder(repaint, self.default_dir.trim()),
            ));
        }
        ui.add_space(theme::SP2);
        let mut n = self.max_conns;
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
            self.max_conns = n;
        }
        ui.add_space(theme::SP2);
        let mut total = self.max_total;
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
            self.max_total = total;
        }
        ui.add_space(theme::SP2);
        let awake_changed = ui
            .horizontal(|ui| {
                let c = controls::checkbox(
                    ui,
                    &mut self.keep_awake,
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
        let keep_awake = self.keep_awake;
        let clip_changed = ui
            .horizontal(|ui| {
                let c =
                    controls::checkbox(ui, &mut self.clipboard, "Offer to download links I copy")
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
        let clipboard = self.clipboard;
        let sums_changed = ui
            .horizontal(|ui| {
                let c = controls::checkbox(
                    ui,
                    &mut self.checksum_files,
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
        let checksum_files = self.checksum_files;
        let dir = self.default_dir.trim().to_string();
        ui.add_space(theme::SP3);
        form::group(ui, "Windows");
        let mut flow = sh.flow();
        let mut p = SettingsPatch::default();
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
            p.show_file_info = Some(flow.file_info);
        }
        if controls::checkbox(
            ui,
            &mut flow.progress,
            "Open the download window when a download starts",
        )
        .changed()
        {
            p.show_progress = Some(flow.progress);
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
            p.show_complete = Some(flow.complete);
        }
        if conns {
            p.max_connections = Some(n);
        }
        if total_changed {
            p.max_total = Some(total);
        }
        if awake_changed {
            p.keep_awake = Some(keep_awake);
        }
        if sums_changed {
            p.checksum_files = Some(checksum_files);
        }
        if clip_changed {
            p.clipboard_watch = Some(clipboard);
        }
        if apply_dir {
            let cur = sh.store.info.as_ref().map(|i| i.default_dir.clone());
            if !dir.is_empty() && cur.as_deref() != Some(dir.as_str()) {
                p.default_dir = Some(dir);
            }
        }
        if !p.is_empty() {
            acts.push(Act::Settings(p));
        }
    }

    fn save_to_page(
        &mut self,
        ui: &mut Ui,
        repaint: &egui::Context,
        picked: &mut Option<(PickFor, String)>,
        sh: &Shared,
        acts: &mut Vec<Act>,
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
        let mut apply: Vec<usize> = Vec::new();
        if let Some((PickFor::Category(c), d)) =
            picked.take_if(|p| matches!(p.0, PickFor::Category(_)))
            && let Some(i) = self.cats.iter().position(|x| x.0 == c)
        {
            self.cats[i].2 = d;
            apply.push(i);
        }
        let picking = self.picking.is_some();
        let mut pick: Option<(String, String)> = None;
        for (i, (name, exts, folder)) in self.cats.iter_mut().enumerate() {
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
            self.picking = Some((PickFor::Category(name), pick_folder(repaint, start.trim())));
        }
        apply.sort_unstable();
        apply.dedup();
        let rows: Vec<CategoryView> = apply
            .into_iter()
            .filter_map(|i| self.cats.get(i))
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
            if sh.store.categories.contains(&c) {
                continue;
            }
            acts.push(Act::Send((QueueReq::SetCategory(c)).into()));
        }
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn browsers_page(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let pal = theme::palette(ui.ctx());
        let mut save = SettingsPatch::default();
        let capture_changed = ui
            .horizontal(|ui| {
                let c =
                    controls::checkbox(ui, &mut self.capture, "Take downloads from the browser")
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
            save.browser_capture = Some(self.capture);
        }
        let on = self.capture;
        let types = text_row(
            ui,
            "File types",
            egui::Id::new("opt-br-types"),
            &mut self.capture_types,
            on,
            "The file types rdm takes from the browser: the ending of the file \
             name, with spaces between them. Example: zip exe mp4",
        );
        if types {
            let t = self.capture_types.trim().to_string();
            save.browser_types = Some(t);
        }
        let sites = text_row(
            ui,
            "Skip sites",
            egui::Id::new("opt-br-sites"),
            &mut self.skip_sites,
            on,
            "Downloads from these sites stay in the browser. Put spaces between the \
             sites.\n\n\
             Use * for any part of a name: *.example.com means every site that ends \
             in .example.com.",
        );
        if sites {
            let t = self.skip_sites.trim().to_string();
            save.browser_skip_sites = Some(t);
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
        let shown: Vec<BrowserView> = if self.browsers.iter().any(|b| b.installed) {
            self.browsers
                .iter()
                .filter(|b| b.installed)
                .cloned()
                .collect()
        } else {
            self.browsers.clone()
        };
        let mut setup = None;
        for b in &shown {
            let busy = self.setting_up.as_deref() == Some(b.id.as_str());
            controls::row(ui, &b.name, |ui| {
                let label = if b.registered {
                    "Set up again"
                } else {
                    "Set up"
                };
                if controls::button(ui, label, Kind::Secondary, self.setting_up.is_none()).clicked()
                {
                    setup = Some(b.id.clone());
                }
                if busy {
                    ui.add(egui::Spinner::new().size(theme::ICON_SM));
                } else if b.registered {
                    controls::message(ui, icon::CHECK_CIRCLE, "Connected", pal.done);
                }
            });
        }
        if let Some(e) = &self.setup_error {
            form::problem(ui, controls::FACT_LABEL_W, e);
        }
        let copy = self.setup.as_ref().and_then(|s| setup_steps(ui, s));
        if let Some(t) = copy {
            ui.ctx().copy_text(t);
        }
        if let Some(id) = setup {
            self.setting_up = Some(id.clone());
            self.setup_error = None;
            self.setup = None;
            acts.push(Act::Send((BrowserReq::Setup { id }).into()));
        }
        if !save.is_empty() {
            acts.push(Act::Settings(save));
        }
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn limits_page(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let pal = theme::palette(ui.ctx());
        let before = self.quota_value();
        form::group(ui, "Download limit");
        ui.horizontal(|ui| {
            controls::checkbox(ui, &mut self.quota_on, "Limit how much queues download");
            form::info(
                ui,
                "Queues stop when they have downloaded this much in the time you set. \
                 They go on when that time has passed. Useful if your internet plan \
                 charges for each gigabyte.\n\n\
                 Downloads you start yourself are not counted.",
            );
        });
        let on = self.quota_on;
        form::line(ui, |ui| {
            ui.add_space(26.0);
            ui.label(RichText::new("At most").color(pal.text2));
            form::spin(
                ui,
                egui::Id::new("opt-q-amount"),
                &mut self.quota_amount,
                1..=9999,
                false,
                on,
            );
            ui.add_enabled_ui(on, |ui| {
                let units = ["MB", "GB"];
                let mut unit = self.quota_unit;
                controls::dropdown(ui, "Unit", units[unit.min(1)], 84.0, |ui| {
                    for (i, u) in units.iter().enumerate() {
                        if menu::item(ui, Lead::Radio(unit == i), u, None, true).clicked() {
                            unit = i;
                        }
                    }
                });
                self.quota_unit = unit;
            });
            ui.label(RichText::new("every").color(pal.text2));
            form::spin(
                ui,
                egui::Id::new("opt-q-hours"),
                &mut self.quota_hours,
                1..=720,
                false,
                on,
            );
            ui.label(RichText::new("hours").color(pal.text2));
        });
        ui.add_space(theme::SP3);
        let after = self.quota_value();
        if after != before {
            acts.push(Act::Settings(SettingsPatch {
                quota: Some(after),
                ..SettingsPatch::default()
            }));
        }
        let before = self.speed_value();
        form::group(ui, "Speed limit");
        ui.horizontal(|ui| {
            controls::checkbox(ui, &mut self.speed_on, "Limit the total download speed");
            form::info(
                ui,
                "The highest speed for all downloads together, so they don't use all \
                 of your internet.\n\n\
                 You can also give one download its own limit in its window.",
            );
        });
        let on = self.speed_on;
        form::line(ui, |ui| {
            ui.add_space(26.0);
            ui.label(RichText::new("At most").color(pal.text2));
            form::spin(
                ui,
                egui::Id::new("opt-speed"),
                &mut self.speed_amount,
                1..=99_999,
                false,
                on,
            );
            ui.add_enabled_ui(on, |ui| {
                let units = ["KB/s", "MB/s"];
                let mut unit = self.speed_unit;
                controls::dropdown(ui, "Speed unit", units[unit.min(1)], 96.0, |ui| {
                    for (i, u) in units.iter().enumerate() {
                        if menu::item(ui, Lead::Radio(unit == i), u, None, true).clicked() {
                            unit = i;
                        }
                    }
                });
                self.speed_unit = unit;
            });
        });
        form::line(ui, |ui| {
            ui.add_space(26.0);
            ui.add_enabled_ui(on, |ui| {
                controls::checkbox(ui, &mut self.speed_hours, "Only during these hours");
            });
            form::info(
                ui,
                "The limit is used only between these times. Example: limit the \
                 speed during the day, and download at full speed at night.",
            );
        });
        let hours = on && self.speed_hours;
        for (label, id, t) in [
            ("From", "opt-speed-from", &mut self.speed_from),
            ("To", "opt-speed-to", &mut self.speed_to),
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
        let after = self.speed_value();
        if after != before {
            acts.push(Act::Settings(SettingsPatch {
                global_limit: Some(after),
                ..SettingsPatch::default()
            }));
        }
    }
}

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
                            _ => self.browsers_page(ui, &mut acts),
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
        assert_eq!(o.quota_value(), None);
        let five_gb_a_day = Quota {
            limit_bytes: 5_000_000_000,
            window_secs: 86_400,
        };
        o.load_quota(Some(&five_gb_a_day));
        assert!(o.quota_on);
        assert_eq!((o.quota_amount, o.quota_unit, o.quota_hours), (5, 1, 24));
        assert_eq!(o.quota_value(), Some(five_gb_a_day));
        o.load_quota(Some(&Quota {
            limit_bytes: 750_000_000,
            window_secs: 3_600,
        }));
        assert_eq!((o.quota_amount, o.quota_unit, o.quota_hours), (750, 0, 1));
        o.load_quota(None);
        assert_eq!(o.quota_value(), None);
    }
}
