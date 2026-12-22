//! The Browsers page: what to take from the browser, and setting up the add-on.

use egui::{RichText, Ui};
use egui_phosphor::regular as icon;
use ldm_ipc::api::{BrowserReq, BrowserSetup, BrowserView, Settings};

use crate::theme;
use crate::widgets::binder::{self, Field, Save};
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;
use crate::win::{Act, OptionsWin, Shared};

impl OptionsWin {
    pub(super) fn browsers_page(&mut self, ui: &mut Ui, sh: &Shared, acts: &mut Vec<Act>) {
        let pal = theme::palette(ui.ctx());
        let mut d = sh.store.settings.clone();
        binder::draw(ui, "opt-br", Save::AtOnce, &browser_fields(), &mut d);
        let save = sh.store.settings.changes(&d);

        ui.add_space(theme::SP3);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Connect a browser")
                    .font(theme::font_bold(theme::BODY))
                    .color(pal.text),
            );
            form::info(
                ui,
                "Your browser needs a small add-on to send downloads to LDM. It isn't \
                 in the Chrome or Firefox add-on store yet, so you add it yourself. \
                 Click Set up, and LDM shows you what to do.",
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
}

/// The Browsers page above the list of browsers.
pub(super) fn browser_fields() -> Vec<Field<Settings>> {
    type F = Field<Settings>;
    let capturing = |s: &Settings| s.browser_capture;
    vec![
        F::check("Take downloads from the browser", |s| {
            &mut s.browser_capture
        })
        .info(
            "When you download one of these file types in your browser, LDM \
             downloads it instead of the browser.\n\n\
             For any other link, right-click it in the browser and choose \
             \"Download with LDM\".",
        ),
        F::text("File types", |s| &mut s.browser_types, "")
            .when(capturing)
            .info(
                "The file types LDM takes from the browser: the ending of the file \
                 name, with spaces between them. Example: zip exe mp4",
            ),
        F::text("Skip sites", |s| &mut s.browser_skip_sites, "")
            .when(capturing)
            .info(
                "Downloads from these sites stay in the browser. Put spaces between the \
                 sites.\n\n\
                 Use * for any part of a name: *.example.com means every site that ends \
                 in .example.com.",
            ),
    ]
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
        steps.push(format!("{name} asks to add LDM. Click Add."));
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
        ui.label(format!("Done. Downloads from {name} now come to LDM."));
    });
    copy
}
