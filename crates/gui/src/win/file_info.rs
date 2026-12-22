//! File Info: name, folder, category and queue of a new download, with what the
//! server said about it.

use std::path::PathBuf;
use std::sync::mpsc;

use egui::{Key, RichText, Ui};
use egui_phosphor::regular as icon;
use ldm_ipc::api::{
    AddRequest, ApiError, ChecksumSource, ProbeView, QueueId, QueueReq, Reply, Request,
};

use super::frame::{FIELD_X, footer, pick_folder, picked, pressed, size};
use super::{Act, AddUrl, BrowserContext, Shared, Spec, Window, add_answer, close_requested};
use crate::fmt;
use crate::theme;
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;
use crate::widgets::menu::{self, Lead};

pub(super) const KEY: &str = "file-info";

#[derive(Debug)]
pub struct FileInfo {
    /// The address as entered.
    pub source: String,
    pub referer: Option<String>,
    /// `None` when added without checking the address.
    pub probe: Option<ProbeView>,
    pub name: String,
    pub category: Option<String>,
    pub dest_dir: String,
    pub description: String,
    pub checksum: String,
    /// The checksum the server offered (hex) and from where, filled into
    /// `checksum`; left unchanged, the engine finds it again itself.
    pub server_checksum: Option<(String, ChecksumSource)>,
    pub remember_folder: bool,
    pub queue: Option<QueueId>,
    pub browser: Option<BrowserContext>,
    pub busy: bool,
    pub error: Option<String>,
    picking: Option<mpsc::Receiver<Option<PathBuf>>>,
    focused: bool,
}

impl FileInfo {
    pub fn new(a: &AddUrl, probe: Option<ProbeView>, default_dir: &str) -> Self {
        let browser_name = a
            .browser
            .as_ref()
            .and_then(|b| b.file_name.as_deref())
            .map(|n| {
                // Browsers give a full path; keep the name.
                n.rsplit(['/', '\\']).next().unwrap_or(n).to_string()
            });
        let name = probe
            .as_ref()
            .map(|p| p.file_name.clone())
            .or(browser_name.filter(|n| !n.is_empty()))
            .or_else(|| {
                url::Url::parse(a.url.trim()).ok().and_then(|u| {
                    u.path_segments()
                        .and_then(|mut s| s.next_back().map(str::to_string))
                        .filter(|s| !s.is_empty())
                })
            })
            .unwrap_or_else(|| "download".into());
        let server_checksum = probe.as_ref().and_then(|p| {
            let c = p.checksum.as_deref()?;
            Some((
                form::checksum_hex(c).to_string(),
                p.checksum_source.unwrap_or(ChecksumSource::Server),
            ))
        });
        Self {
            source: a.url.trim().to_string(),
            referer: Some(a.referer.trim().to_string()).filter(|r| !r.is_empty()),
            browser: a.browser.clone(),
            category: probe.as_ref().and_then(|p| p.category.clone()),
            dest_dir: probe
                .as_ref()
                .map_or_else(|| default_dir.to_string(), |p| p.dest_dir.clone()),
            probe,
            name,
            description: String::new(),
            checksum: server_checksum
                .as_ref()
                .map(|(h, _)| h.clone())
                .unwrap_or_default(),
            server_checksum,
            remember_folder: false,
            queue: a.queue,
            busy: false,
            error: None,
            picking: None,
            focused: false,
        }
    }

    /// The checksum field still holds the server's checksum.
    fn is_server_checksum(&self) -> bool {
        self.server_checksum
            .as_ref()
            .is_some_and(|(h, _)| self.checksum.trim().eq_ignore_ascii_case(h))
    }

    fn request(&self, start: bool) -> AddRequest {
        AddRequest {
            url: self.source.clone(),
            dest_dir: Some(self.dest_dir.trim().to_string()).filter(|d| !d.is_empty()),
            file_name: Some(self.name.trim().to_string()).filter(|n| !n.is_empty()),
            description: Some(self.description.trim().to_string()).filter(|d| !d.is_empty()),
            referer: self.referer.clone(),
            category: self.category.clone(),
            queue: if start { None } else { self.queue },
            start,
            on_duplicate: None,
            // The server's own checksum, unchanged, isn't sent as the user's: the
            // engine reads it from the server again and records where it came from.
            checksum: Some(self.checksum.trim().to_string())
                .filter(|c| !c.is_empty() && !self.is_server_checksum()),
            cookies: self.browser.as_ref().and_then(|b| b.cookies.clone()),
            user_agent: self.browser.as_ref().and_then(|b| b.user_agent.clone()),
            headers: Vec::new(),
        }
    }

    fn name_and_facts(&mut self, ui: &mut Ui) {
        let shown_url = self
            .probe
            .as_ref()
            .map_or_else(|| self.source.clone(), |p| p.final_url.clone());
        controls::fact(ui, "Address", &shown_url);
        ui.add_space(theme::SP1);
        let r = controls::field_row(
            ui,
            "File name",
            egui::Id::new("fi-name"),
            &mut self.name,
            "file name",
        );
        if !self.focused {
            self.focused = true;
            r.request_focus();
        }
        let facts = match &self.probe {
            Some(p) => {
                let mut v = vec![p.size.map_or_else(|| "Size unknown".into(), fmt::size)];
                if let Some(t) = &p.content_type {
                    v.push(t.clone());
                }
                v.push(if p.resumable {
                    "resumable".into()
                } else {
                    "can't be resumed".into()
                });
                v.join(", ")
            }
            None => "Size unknown until the download starts".into(),
        };
        let pal = theme::palette(ui.ctx());
        ui.horizontal(|ui| {
            ui.add_space(FIELD_X);
            ui.label(RichText::new(facts).size(theme::SMALL).color(pal.text2));
        });
    }

    /// Category, folder, description, checksum, queue, and the error.
    fn where_rows(&mut self, ui: &mut Ui, sh: &Shared) {
        controls::row(ui, "Category", |ui| {
            let cur = self.category.clone().unwrap_or_else(|| "None".into());
            controls::dropdown(ui, "Category", &cur, 220.0, |ui| {
                if menu::item(ui, Lead::Radio(self.category.is_none()), "None", None, true)
                    .clicked()
                {
                    self.category = None;
                }
                menu::separator(ui);
                for c in &sh.store.categories {
                    let on = self.category.as_ref() == Some(&c.name);
                    if menu::item(ui, Lead::Radio(on), &c.name, None, true).clicked() {
                        self.category = Some(c.name.clone());
                    }
                }
            });
        });
        let (_, browse) = form::folder_row(
            ui,
            "Save to",
            egui::Id::new("fi-dir"),
            &mut self.dest_dir,
            "folder",
            self.picking.is_none(),
            None,
        );
        if browse {
            self.picking = Some(pick_folder(ui.ctx(), self.dest_dir.trim()));
        }
        if let Some(c) = self.category.clone() {
            ui.horizontal(|ui| {
                ui.add_space(FIELD_X);
                controls::checkbox(
                    ui,
                    &mut self.remember_folder,
                    &format!("Use this folder for {c} from now on"),
                );
            });
        }
        controls::field_row(
            ui,
            "Description",
            egui::Id::new("fi-desc"),
            &mut self.description,
            "optional",
        );
        let sum_info = self
            .server_checksum
            .as_ref()
            .filter(|_| self.is_server_checksum())
            .map_or(form::CHECKSUM_INFO, |(_, src)| {
                form::server_checksum_info(*src)
            });
        form::field_info_row(
            ui,
            "Checksum",
            egui::Id::new("fi-sum"),
            &mut self.checksum,
            "optional",
            sum_info,
        );
        self.queue_row(ui, sh);
        if let Some(e) = &self.error {
            let pal = theme::palette(ui.ctx());
            ui.horizontal(|ui| {
                ui.add_space(FIELD_X);
                controls::message(ui, icon::WARNING_CIRCLE, e, pal.error);
            });
        }
    }

    fn queue_row(&mut self, ui: &mut Ui, sh: &Shared) {
        let queues = &sh.store.queues;
        controls::row(ui, "Later into", |ui| {
            let cur = self
                .queue
                .and_then(|q| queues.iter().find(|x| x.id == q))
                .map_or_else(
                    || "No queue".into(),
                    |x| ldm_model::queue_display_name(&x.name).to_string(),
                );
            controls::dropdown(ui, "Queue", &cur, 220.0, |ui| {
                for q in queues {
                    let name = ldm_model::queue_display_name(&q.name);
                    if menu::item(ui, Lead::Radio(self.queue == Some(q.id)), name, None, true)
                        .clicked()
                    {
                        self.queue = Some(q.id);
                    }
                }
            });
        });
    }

    /// Add the download (and remember the category's folder if asked).
    fn add(&mut self, start: bool, sh: &Shared) -> Vec<Act> {
        self.busy = true;
        self.error = None;
        let mut acts = Vec::new();
        if let (Some(cat), true) = (&self.category, self.remember_folder)
            && let Some(mut c) = sh.store.categories.iter().find(|c| &c.name == cat).cloned()
        {
            c.folder = Some(self.dest_dir.trim().to_string());
            acts.push(Act::Send(QueueReq::SetCategory(c).into()));
        }
        acts.push(Act::Send(
            ldm_ipc::api::ItemReq::Add(self.request(start)).into(),
        ));
        acts
    }

    /// The add stopped: ready to try again, with the error if there was one.
    pub(super) fn stopped(&mut self, error: Option<&str>) {
        self.busy = false;
        if let Some(e) = error {
            self.error = Some(e.to_string());
        }
    }
}

impl Window for FileInfo {
    fn spec(&mut self, _sh: &Shared) -> Option<Spec> {
        Some(Spec::new(KEY, "Download file info", size::FILE_INFO))
    }

    fn show(&mut self, ui: &mut Ui, sh: &Shared) -> Vec<Act> {
        if let Some(p) = picked(&mut self.picking) {
            self.dest_dir = p;
        }
        if self.queue.is_none() {
            self.queue = sh.store.queues.iter().find(|q| q.is_main()).map(|q| q.id);
        }
        let mut cancel = close_requested(ui);
        ui.spacing_mut().item_spacing.y = theme::SP2;
        self.name_and_facts(ui);
        ui.add_space(theme::SP1);
        self.where_rows(ui, sh);
        let mut start: Option<bool> = None;
        let can = !self.busy && !self.name.trim().is_empty() && !self.dest_dir.trim().is_empty();
        footer(ui, |ui| {
            if controls::button(ui, "Start download", Kind::Primary, can).clicked() {
                start = Some(true);
            }
            if controls::button(ui, "Download later", Kind::Secondary, can).clicked() {
                start = Some(false);
            }
            if controls::button(ui, "Cancel", Kind::Secondary, true).clicked() {
                cancel = true;
            }
        });
        if can && pressed(ui, Key::Enter) {
            start = Some(true);
        }
        if cancel {
            return vec![Act::Close];
        }
        start.map_or_else(Vec::new, |s| self.add(s, sh))
    }

    fn on_reply(&mut self, req: &Request, r: Result<Reply, ApiError>) -> Vec<Act> {
        add_answer(req, r).unwrap_or_else(|e| {
            self.stopped(Some(&e));
            Vec::new()
        })
    }
}
