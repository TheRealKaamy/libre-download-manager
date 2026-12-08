//! The Save to page: categories and their folders.

use egui::{Key, RichText, Ui};
use rdm_ipc::api::{CategoryView, QueueReq};

use super::PickFor;
use crate::theme;
use crate::widgets::controls;
use crate::widgets::form;
use crate::win::frame::pick_folder;
use crate::win::{Act, OptionsWin, Shared};

impl OptionsWin {
    pub(super) fn save_to_page(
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
}
