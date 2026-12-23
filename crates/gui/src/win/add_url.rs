//! Add URL: the address of a new download, checked with the server before File
//! Info opens.

use egui::{Key, RichText, Ui, vec2};
use egui_phosphor::regular as icon;
use ldm_ipc::api::{AddRequest, ApiError, ItemReq, QueueId, Reply, Request, SettingsPatch};

use super::frame::{FIELD_X, disclosure, footer, pressed, size};
use super::{Act, FileInfo, Shared, Spec, Win, Window, add_answer, close_requested};
use crate::app::Action;
use crate::theme;
use crate::widgets::controls::{self, Kind};

pub(super) const KEY: &str = "add-url";

/// Recent addresses listed under the Add URL field.
const HISTORY_SHOWN: usize = 8;

#[derive(Debug, Default)]
pub struct AddUrl {
    pub url: String,
    pub referer: String,
    pub more: bool,
    /// "Download later" target suggested by the view the user came from.
    pub queue: Option<QueueId>,
    pub error: Option<String>,
    pub probing: bool,
    /// The address is a link the user copied, not changed since.
    pub copied: bool,
    pub show_history: bool,
    /// From the browser: its cookies, User-Agent and file name (not shown).
    pub browser: Option<BrowserContext>,
    focused: bool,
}

/// What the browser knew about a download it handed over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrowserContext {
    pub cookies: Option<String>,
    pub user_agent: Option<String>,
    pub file_name: Option<String>,
}

/// What the user did this frame.
#[derive(Default)]
struct Choice {
    ok: bool,
    anyway: bool,
    cancel: bool,
    clear: bool,
    pick: Option<String>,
}

impl AddUrl {
    pub fn new(url: String, queue: Option<QueueId>) -> Self {
        Self {
            url,
            queue,
            ..Self::default()
        }
    }

    fn valid(&self) -> bool {
        let t = self.url.trim();
        (t.starts_with("http://") || t.starts_with("https://")) && t.len() > 8
    }

    fn address_row(&mut self, ui: &mut Ui, has_history: bool) -> egui::Response {
        controls::row_with_id(ui, "Address", |ui, lid| {
            let hist_w = theme::CONTROL_H + 4.0;
            let field_w = ui.available_width() - hist_w - theme::SP2;
            let r = ui
                .allocate_ui(vec2(field_w, theme::CONTROL_H + 4.0), |ui| {
                    controls::field(
                        ui,
                        egui::Id::new("add-url-field"),
                        &mut self.url,
                        "https://...",
                    )
                    .labelled_by(lid)
                })
                .inner;
            if controls::icon_button(
                ui,
                icon::CLOCK_COUNTER_CLOCKWISE,
                "Recent addresses",
                self.show_history,
                has_history,
            )
            .clicked()
            {
                self.show_history = !self.show_history;
            }
            r
        })
    }

    /// The Referer field, and the check in progress or its error.
    fn more_and_status(&mut self, ui: &mut Ui) {
        if self.more {
            ui.add_space(theme::SP2);
            controls::field_row(
                ui,
                "Referer",
                egui::Id::new("add-url-referer"),
                &mut self.referer,
                "Page the link came from (optional)",
            );
        }
        let pal = theme::palette(ui.ctx());
        if self.probing {
            ui.add_space(theme::SP2);
            ui.horizontal(|ui| {
                ui.add_space(FIELD_X);
                ui.add(egui::Spinner::new().size(14.0).color(pal.text2));
                ui.label(
                    RichText::new("Checking the address...")
                        .size(theme::SMALL + 0.5)
                        .color(pal.text2),
                );
            });
        } else if let Some(e) = &self.error {
            ui.horizontal(|ui| {
                ui.add_space(FIELD_X);
                controls::message(ui, icon::WARNING_CIRCLE, e, pal.error);
            });
        }
    }

    fn buttons(&mut self, ui: &mut Ui, valid: bool, c: &mut Choice) {
        footer(ui, |ui| {
            let primary = if self.error.is_some() {
                "Try again"
            } else {
                "OK"
            };
            if controls::button(ui, primary, Kind::Primary, valid).clicked() {
                c.ok = true;
            }
            if self.error.is_some()
                && controls::button(ui, "Add anyway", Kind::Secondary, valid)
                    .on_hover_text("Fill in the details yourself")
                    .clicked()
            {
                c.anyway = true;
            }
            if controls::button(ui, "Cancel", Kind::Secondary, true).clicked() {
                c.cancel = true;
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                if disclosure(ui, self.more, "Fewer options", "More options") {
                    self.more = !self.more;
                }
            });
        });
    }

    /// Check the address with the server (File Info opens with the answer), or,
    /// with File Info switched off, add and start it with the defaults.
    pub(crate) fn probe(&mut self, file_info: bool) -> Vec<Act> {
        self.probing = true;
        self.error = None;
        let url = self.url.trim().to_string();
        let referer = Some(self.referer.trim().to_string()).filter(|r| !r.is_empty());
        let b = self.browser.clone().unwrap_or_default();
        let req = if file_info {
            ItemReq::Probe {
                url,
                referer,
                cookies: b.cookies,
                user_agent: b.user_agent,
            }
        } else {
            ItemReq::Add(AddRequest {
                url,
                referer,
                file_name: b
                    .file_name
                    .map(|n| n.rsplit(['/', '\\']).next().unwrap_or(&n).to_string()),
                cookies: b.cookies,
                user_agent: b.user_agent,
                start: true,
                ..AddRequest::default()
            })
        };
        vec![Act::Send(req.into())]
    }

    /// Go on to File Info (with what the server said, if it answered).
    fn to_file_info(&self, probe: Option<ldm_ipc::api::ProbeView>, dir: &str) -> Vec<Act> {
        let f = FileInfo::new(self, probe, dir);
        vec![Act::Close, Act::Open(Box::new(Win::FileInfo(Box::new(f))))]
    }

    /// The add flow stopped: ready to try again, with the error if there was one.
    pub(super) fn stopped(&mut self, error: Option<&str>) {
        self.probing = false;
        if let Some(e) = error {
            self.error = Some(e.to_string());
        }
    }
}

impl Window for AddUrl {
    fn spec(&mut self, _sh: &Shared) -> Option<Spec> {
        Some(Spec::new(KEY, "Add a download", size::ADD_URL))
    }

    fn show(&mut self, ui: &mut Ui, sh: &Shared) -> Vec<Act> {
        let history = &sh.store.settings.add_url_history;
        let mut c = Choice {
            cancel: close_requested(ui),
            ..Choice::default()
        };
        let r = self.address_row(ui, !history.is_empty());
        // Inline, not a popup: popups can't leave this small window, and the
        // window grows to fit the list.
        if self.show_history && !history.is_empty() {
            history_list(ui, history, &mut c);
        }
        if !self.focused {
            self.focused = true;
            r.request_focus();
        }
        if r.changed() {
            self.error = None;
            self.copied = false;
        }
        // Several links pasted at once: they go to the batch list.
        let several = r.changed() && crate::win::batch::links_in(&self.url).len() > 1;
        if let Some(u) = c.pick.take() {
            self.url = u;
            self.copied = false;
            self.error = None;
            self.show_history = false;
        }
        if c.clear {
            self.show_history = false;
        }
        self.more_and_status(ui);
        let valid = self.valid() && !self.probing;
        self.buttons(ui, valid, &mut c);
        if valid && pressed(ui, Key::Enter) {
            c.ok = true;
        }
        let mut acts = Vec::new();
        if c.clear {
            acts.push(Act::Settings(SettingsPatch {
                add_url_history: Some(Vec::new()),
                ..SettingsPatch::default()
            }));
        }
        if several {
            acts.extend([Act::Close, Act::Do(Action::Batch(Some(self.url.clone())))]);
        } else if c.cancel {
            acts.push(Act::Close);
        } else if c.ok {
            acts.extend(self.probe(sh.flow().file_info));
        } else if c.anyway {
            acts.extend(self.to_file_info(None, &sh.default_dir()));
        }
        acts
    }

    fn on_reply(&mut self, req: &Request, r: Result<Reply, ApiError>) -> Vec<Act> {
        if let Request::Items(ItemReq::Probe { .. }) = req {
            return match r {
                // Cancelled or changed while the server was asked.
                _ if !self.probing => Vec::new(),
                // With a probe, File Info takes the folder from it.
                Ok(Reply::Probed(p)) => self.to_file_info(Some(p), ""),
                Ok(_) => Vec::new(),
                Err(e) => {
                    self.stopped(Some(&e.message));
                    Vec::new()
                }
            };
        }
        add_answer(req, r).unwrap_or_else(|e| {
            self.stopped(Some(&e));
            Vec::new()
        })
    }
}

fn history_list(ui: &mut Ui, history: &[String], c: &mut Choice) {
    ui.add_space(theme::SP1);
    ui.horizontal(|ui| {
        ui.add_space(FIELD_X);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for u in history.iter().take(HISTORY_SHOWN) {
                if controls::list_entry(ui, u).clicked() {
                    c.pick = Some(u.clone());
                }
            }
            ui.add_space(theme::SP1);
            if controls::flat_button(ui, icon::TRASH, "Clear history").clicked() {
                c.clear = true;
            }
        });
    });
}
