//! "Already downloaded": the address is in the list, or the file is on disk.

use egui::{Key, Ui};
use ldm_ipc::api::{AddRequest, ApiError, DuplicateChoice, ItemId, ItemReq, Reply, Request};

use super::frame::{footer, heading, muted, pressed, size};
use super::{Act, Shared, Spec, Window, add_answer, close_requested};
use crate::theme;
use crate::widgets::controls::{self, Kind};

pub(super) const KEY: &str = "duplicate";

#[derive(Debug)]
pub struct Duplicate {
    pub request: AddRequest,
    pub existing: Option<ItemId>,
    pub path_exists: Option<String>,
    /// The choice was sent; waiting for the answer.
    busy: bool,
}

impl Duplicate {
    pub fn new(request: AddRequest, existing: Option<ItemId>, path_exists: Option<String>) -> Self {
        Self {
            request,
            existing,
            path_exists,
            busy: false,
        }
    }
}

impl Window for Duplicate {
    fn spec(&mut self, _sh: &Shared) -> Option<Spec> {
        Some(Spec::new(KEY, "Already downloaded", size::DUPLICATE))
    }

    fn show(&mut self, ui: &mut Ui, sh: &Shared) -> Vec<Act> {
        let mut choice: Option<Option<DuplicateChoice>> = None;
        if close_requested(ui) {
            choice = Some(None);
        }
        ui.spacing_mut().item_spacing.y = theme::SP1 + 2.0;
        if let Some(id) = self.existing {
            heading(ui, "This address is already in your list");
            match sh.store.items.get(&id) {
                Some(it) => muted(ui, &format!("Same address as {}.", it.name)),
                None => muted(ui, "A download with the same address exists."),
            }
        } else {
            heading(ui, "A file with this name already exists");
        }
        if let Some(p) = &self.path_exists {
            muted(ui, &format!("On disk: {p}"));
        }
        let (existing, on_disk) = (self.existing.is_some(), self.path_exists.is_some());
        footer(ui, |ui| {
            if controls::button(ui, "Add with a new name", Kind::Primary, true).clicked() {
                choice = Some(Some(DuplicateChoice::Rename));
            }
            if on_disk
                && controls::button(ui, "Replace the file", Kind::Secondary, true)
                    .on_hover_text("The old file is kept until the new one finishes")
                    .clicked()
            {
                choice = Some(Some(DuplicateChoice::Overwrite));
            }
            if existing && controls::button(ui, "Show existing", Kind::Secondary, true).clicked() {
                choice = Some(Some(DuplicateChoice::ShowExisting));
            }
            if controls::button(ui, "Cancel", Kind::Secondary, true).clicked() {
                choice = Some(None);
            }
        });
        if pressed(ui, Key::Enter) {
            choice = Some(Some(DuplicateChoice::Rename));
        }
        match choice {
            _ if self.busy => Vec::new(),
            Some(Some(c)) => {
                self.busy = true;
                let req = AddRequest {
                    on_duplicate: Some(c),
                    ..self.request.clone()
                };
                vec![Act::Send(ItemReq::Add(req).into())]
            }
            Some(None) => vec![Act::Close, Act::AddStopped(None)],
            None => Vec::new(),
        }
    }

    fn on_reply(&mut self, req: &Request, r: Result<Reply, ApiError>) -> Vec<Act> {
        self.busy = false;
        add_answer(req, r).unwrap_or_else(|e| vec![Act::Close, Act::AddStopped(Some(e))])
    }
}
