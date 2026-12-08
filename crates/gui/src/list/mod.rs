//! The download list: header with sort and column chooser,
//! virtualized rows (only visible rows are laid out), hover card, selection fill.

use egui::Ui;

use crate::app::{RdmApp, default_width};
use crate::store::Col;
use crate::theme;

mod header;
mod rows;
mod text;

pub(crate) use text::{bar_state, galley, status_text, type_icon};

const PAD: f32 = theme::SP3;
const HEADER_H: f32 = theme::HEADER_H;
const MIN_COL: f32 = 48.0;
const NAME_MIN: f32 = 180.0;
/// Below this, low-priority columns make way for the name.
const NAME_WANT: f32 = 300.0;

impl RdmApp {
    fn col_width(&self, c: Col) -> f32 {
        self.widths
            .get(&c)
            .copied()
            .unwrap_or_else(|| default_width(c))
    }

    /// Column x-ranges: fixed columns at their widths, Name takes what's left.
    fn layout_cols(&self, left: f32, width: f32) -> Vec<(Col, f32, f32)> {
        let mut cols = self.columns.clone();
        let total = |cols: &[Col]| -> f32 {
            cols.iter()
                .map(|c| {
                    if *c == Col::Name {
                        NAME_WANT
                    } else {
                        self.col_width(*c)
                    }
                })
                .sum()
        };
        // Too narrow for the name to get a readable width: hide low-priority columns
        // (the user's column choice is unchanged; they come back when the window
        // grows). The Queue column goes first: the sidebar already groups by queue.
        for hide in [
            Col::Url,
            Col::Description,
            Col::LastTry,
            Col::Queue,
            Col::Added,
            Col::Eta,
            Col::Size,
        ] {
            if total(&cols) <= width {
                break;
            }
            cols.retain(|c| *c != hide);
        }
        let mut w: Vec<(Col, f32)> = cols
            .iter()
            .map(|c| {
                (
                    *c,
                    if *c == Col::Name {
                        NAME_MIN
                    } else {
                        self.col_width(*c)
                    },
                )
            })
            .collect();
        let fixed: f32 = w
            .iter()
            .filter(|(c, _)| *c != Col::Name)
            .map(|(_, x)| x)
            .sum();
        if let Some(n) = w.iter_mut().find(|(c, _)| *c == Col::Name) {
            n.1 = (width - fixed).max(NAME_MIN);
        }
        // Still over: wide columns give way down to their minimums.
        let mut over = w.iter().map(|(_, x)| x).sum::<f32>() - width;
        for shrink in [
            Col::Progress,
            Col::Status,
            Col::Added,
            Col::LastTry,
            Col::Url,
            Col::Description,
        ] {
            if over <= 0.0 {
                break;
            }
            let min = self.col_min(shrink);
            if let Some(x) = w.iter_mut().find(|(c, _)| *c == shrink) {
                let give = (x.1 - min).clamp(0.0, over);
                x.1 -= give;
                over -= give;
            }
        }
        let mut x = left;
        w.into_iter()
            .map(|(c, cw)| {
                let r = (c, x, x + cw);
                x += cw;
                r
            })
            .collect()
    }

    fn col_min(&self, c: Col) -> f32 {
        let min = match c {
            Col::Progress => 110.0,
            Col::Status => 100.0,
            Col::Added | Col::LastTry => 92.0,
            Col::Url => 140.0,
            Col::Description => 120.0,
            Col::Name => NAME_MIN,
            _ => return self.col_width(c),
        };
        min.min(self.col_width(c))
    }

    pub(crate) fn list(&mut self, ui: &mut Ui) {
        let pal = theme::palette(ui.ctx());
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(pal.bg_app)
                    .inner_margin(egui::Margin {
                        left: theme::margin(theme::SP2),
                        right: theme::margin(theme::SP2),
                        top: theme::margin(theme::SP1),
                        bottom: 0,
                    }),
            )
            .show(ui, |ui| {
                let full = ui.available_rect_before_wrap();
                let content_w = full.width().max(400.0);
                let cols = self.layout_cols(full.left(), content_w);
                let hscroll_w = cols.last().map_or(content_w, |c| c.2 - full.left());
                egui::ScrollArea::horizontal()
                    .id_salt("list-h")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_min_width(hscroll_w);
                        let left = ui.min_rect().left();
                        let cols = self.layout_cols(left, content_w);
                        self.header(ui, &cols, pal);
                        self.rows(ui, &cols, pal);
                    });
            });
    }
}
