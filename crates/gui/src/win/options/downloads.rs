//! The Downloads page: folder, connections, windows.

use egui::{Key, Ui};
use rdm_ipc::api::Settings;
use rdm_model::settings::MAX_PARALLEL;

use super::PickFor;
use crate::theme;
use crate::widgets::binder::{self, Field, Save};
use crate::widgets::form;
use crate::win::frame::pick_folder;
use crate::win::{Act, OptionsWin, Shared};

impl OptionsWin {
    pub(super) fn downloads_page(
        &mut self,
        ui: &mut Ui,
        repaint: &egui::Context,
        picked: &mut Option<(PickFor, String)>,
        sh: &Shared,
        acts: &mut Vec<Act>,
    ) {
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
        let dir = self.default_dir.trim().to_string();
        let mut d = sh.store.settings.clone();
        binder::draw(ui, "opt", Save::AtOnce, &download_fields(), &mut d);
        let mut p = sh.store.settings.changes(&d);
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
}

/// A text field with a caption and an info icon; true when it should be saved
/// (focus left it, or Enter).
/// The Downloads page after the folder.
pub(super) fn download_fields() -> Vec<Field<Settings>> {
    type F = Field<Settings>;
    vec![
        F::number(
            "Connections",
            |s| &mut s.max_connections,
            1..=MAX_PARALLEL,
            "per download, at most",
        )
        .info(
            "rdm splits each file into parts and downloads the parts at the same \
             time. More parts is usually faster. If a server allows fewer, rdm uses \
             fewer.",
        ),
        F::space(theme::SP2),
        F::number(
            "At once",
            |s| &mut s.max_total,
            1..=MAX_PARALLEL,
            "downloads in total, all queues together",
        ),
        F::space(theme::SP2),
        F::check("Keep the computer from sleeping while downloading", |s| {
            &mut s.keep_awake
        })
        .info(
            "Your computer won't go to sleep by itself while something is \
             downloading. The screen can still turn off.",
        ),
        F::check("Offer to download links I copy", |s| &mut s.clipboard_watch).info(
            "When you copy a link to a file, like a .zip or .mp4, rdm asks if \
             you want to download it. If you copy many links at once, rdm shows \
             them in a list so you can pick.",
        ),
        F::check("Look for a checksum file next to each download", |s| {
            &mut s.checksum_files
        })
        .info(
            "Many sites put a small file with the checksum next to a download, \
             like file.iso.sha256 or SHA256SUMS. When the server doesn't send a \
             checksum itself, rdm looks for such a file and uses it to check \
             that the download is complete and not damaged.\n\n\
             This makes a few small extra requests for each download.",
        ),
        F::space(theme::SP3),
        F::group("Windows"),
        F::check("Ask where to save before downloading", |s| {
            &mut s.show_file_info
        })
        .info(
            "Before a download starts, rdm shows a window where you can change \
             the name and the folder. If this is off, downloads start at once \
             and go to the usual folder.",
        ),
        F::check("Open the download window when a download starts", |s| {
            &mut s.show_progress
        }),
        F::check("Show a window when a download finishes", |s| {
            &mut s.show_complete
        })
        .info("Downloads that run in a queue don't show this window."),
    ]
}
