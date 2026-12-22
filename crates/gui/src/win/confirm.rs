//! Questions before something that can't be undone: removing downloads, and
//! quitting while downloads run.

use egui::{Key, Ui};
use ldm_ipc::api::{ItemId, ItemReq};

use super::frame::{footer, heading, muted, pressed, size};
use super::{Act, Shared, Spec, Window, close_requested};
use crate::theme;
use crate::widgets::controls::{self, Kind};

pub(super) const DELETE_KEY: &str = "delete";
pub(super) const QUIT_KEY: &str = "quit";

/// "Remove downloads?"
#[derive(Debug)]
pub struct Delete {
    pub ids: Vec<ItemId>,
    pub unfinished: usize,
}

impl Delete {
    pub fn new(ids: Vec<ItemId>, unfinished: usize) -> Self {
        Self { ids, unfinished }
    }
}

impl Window for Delete {
    fn spec(&mut self, _sh: &Shared) -> Option<Spec> {
        Some(Spec::new(DELETE_KEY, "Remove downloads", size::DELETE))
    }

    fn show(&mut self, ui: &mut Ui, _sh: &Shared) -> Vec<Act> {
        let n = self.ids.len();
        let what = if n == 1 {
            "this download".to_string()
        } else {
            format!("{n} downloads")
        };
        ui.spacing_mut().item_spacing.y = theme::SP1 + 2.0;
        heading(ui, &format!("Remove {what} from the list?"));
        if self.unfinished > 0 {
            ui.label(if self.unfinished == 1 {
                "What it downloaded so far will be deleted.".to_string()
            } else {
                format!(
                    "What {} unfinished downloads got so far will be deleted.",
                    self.unfinished
                )
            });
        }
        muted(ui, "Finished files stay on disk.");
        match decide(ui, "Remove") {
            Some(true) => vec![
                Act::Close,
                Act::Send(
                    ItemReq::Remove {
                        ids: self.ids.clone(),
                        delete_files: false,
                    }
                    .into(),
                ),
            ],
            Some(false) => vec![Act::Close],
            None => Vec::new(),
        }
    }
}

/// "Quit LDM?" while downloads run. They stop and continue at the next start.
#[derive(Debug)]
pub struct Quit {
    /// Downloads running when it asked.
    pub running: usize,
}

impl Quit {}

impl Window for Quit {
    fn spec(&mut self, _sh: &Shared) -> Option<Spec> {
        Some(Spec::new(QUIT_KEY, "Quit LDM", size::QUIT))
    }

    fn show(&mut self, ui: &mut Ui, _sh: &Shared) -> Vec<Act> {
        let n = self.running;
        ui.spacing_mut().item_spacing.y = theme::SP1 + 2.0;
        heading(ui, "Quit LDM?");
        ui.label(if n == 1 {
            "1 download is running. It stops now and continues from the same point \
             when you open LDM again."
                .to_string()
        } else {
            format!(
                "{n} downloads are running. They stop now and continue from the same \
                 point when you open LDM again."
            )
        });
        match decide(ui, "Quit") {
            Some(true) => vec![Act::Close, Act::QuitNow],
            Some(false) => vec![Act::Close],
            None => Vec::new(),
        }
    }
}

/// The danger button and Cancel; Enter says yes, Esc and closing say no.
fn decide(ui: &mut Ui, yes: &str) -> Option<bool> {
    let mut decided = close_requested(ui).then_some(false);
    footer(ui, |ui| {
        if controls::button(ui, yes, Kind::Danger, true).clicked() {
            decided = Some(true);
        }
        if controls::button(ui, "Cancel", Kind::Secondary, true).clicked() {
            decided = Some(false);
        }
    });
    if pressed(ui, Key::Enter) {
        decided = Some(true);
    }
    decided
}
