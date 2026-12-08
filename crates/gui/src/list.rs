//! The download list: header with sort and column chooser,
//! virtualized rows (only visible rows are laid out), hover card, selection fill.

use std::sync::Arc;

use egui::text::LayoutJob;
use egui::{
    Color32, CornerRadius, CursorIcon, FontId, Galley, Painter, Rect, Sense, Stroke, Ui, pos2, vec2,
};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{ItemId, ItemStatus, ItemView, ProgressView, QueueId};

use crate::app::{Action, Density, RdmApp, default_width};
use crate::fmt;
use crate::store::{Col, Shown, View, shown};
use crate::theme::{self, Palette};
use crate::widgets::menu::{self, Lead};
use crate::widgets::segbar::{self, Bar, BarState};

const PAD: f32 = theme::SP3;
const HEADER_H: f32 = theme::HEADER_H;
const MIN_COL: f32 = 48.0;
const NAME_MIN: f32 = 180.0;
/// Below this, low-priority columns make way for the name.
const NAME_WANT: f32 = 300.0;

pub(crate) fn galley(
    painter: &Painter,
    text: impl Into<String>,
    font: FontId,
    color: Color32,
    max_w: f32,
) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(text.into(), font, color);
    job.wrap.max_width = max_w.max(0.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    painter.layout_job(job)
}

/// Draw `text` inside `cell`, vertically centred, aligned left or right.
fn cell_text(
    painter: &Painter,
    cell: Rect,
    text: impl Into<String>,
    font: FontId,
    color: Color32,
    right: bool,
) {
    let g = galley(painter, text, font, color, cell.width());
    let y = cell.center().y - g.size().y / 2.0;
    let x = if right {
        cell.right() - g.size().x
    } else {
        cell.left()
    };
    painter.galley(pos2(x, y), g, color);
}

/// Upper and lower text lines of a two-line cell, centred as a block.
fn two_lines(cell: Rect) -> (Rect, Rect) {
    let h = 20.0;
    let top = cell.center().y - h;
    (
        Rect::from_min_max(pos2(cell.left(), top), pos2(cell.right(), top + h)),
        Rect::from_min_max(
            pos2(cell.left(), top + h),
            pos2(cell.right(), top + 2.0 * h),
        ),
    )
}

pub(crate) fn type_icon(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "zip" | "rar" | "7z" | "gz" | "bz2" | "xz" | "zst" | "tar" | "tgz" => icon::FILE_ZIP,
        "iso" | "img" | "dmg" => icon::DISC,
        "pdf" => icon::FILE_PDF,
        "doc" | "docx" | "odt" | "rtf" | "epub" => icon::FILE_DOC,
        "txt" | "md" | "csv" | "json" | "xml" | "log" => icon::FILE_TEXT,
        "mp3" | "flac" | "wav" | "ogg" | "oga" | "m4a" | "aac" | "opus" | "wma" => icon::FILE_AUDIO,
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "m4v" | "wmv" | "flv" | "mpg" | "mpeg" | "ts" => {
            icon::FILE_VIDEO
        }
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "avif" => icon::FILE_IMAGE,
        "exe" | "msi" | "deb" | "rpm" | "appimage" | "pkg" | "apk" | "flatpak" | "snap" => {
            icon::PACKAGE
        }
        "rs" | "py" | "js" | "ts_" | "c" | "cpp" | "h" | "go" | "java" | "sh" => icon::FILE_CODE,
        _ => icon::FILE,
    }
}

/// Status glyph, word, optional detail and colour (never colour alone).
pub(crate) struct StatusText {
    pub glyph: &'static str,
    pub word: String,
    pub detail: Option<String>,
    pub color: Color32,
}

impl StatusText {
    /// Full form: "Downloading (16 connections)", "Waiting for a free slot",
    /// "Failed: reason".
    pub fn line_long(&self) -> String {
        match &self.detail {
            Some(d) if self.word == "Failed" => format!("Failed: {d}"),
            Some(d) if d.starts_with("for ") => format!("{} {d}", self.word),
            Some(d) => format!("{} ({d})", self.word),
            None => self.word.clone(),
        }
    }

    /// One line: "Failed: reason", "16 connections".
    pub fn line(&self) -> String {
        match &self.detail {
            Some(d) if self.word == "Downloading" => d.clone(),
            Some(d) => format!("{}: {d}", self.word),
            None => self.word.clone(),
        }
    }
}

pub(crate) fn status_text(it: &ItemView, p: Option<&ProgressView>, pal: &Palette) -> StatusText {
    let st = |glyph, word: &str, detail: Option<String>, color| StatusText {
        glyph,
        word: word.to_string(),
        detail,
        color,
    };
    match shown(it, p) {
        Shown::Waiting => st(
            icon::HOURGLASS_MEDIUM,
            "Waiting",
            Some("for a free slot".into()),
            pal.queued,
        ),
        Shown::Probing => st(icon::CIRCLE_DASHED, "Connecting", None, pal.text2),
        Shown::Downloading => {
            let n = p.map_or(0, |p| p.live);
            let d = match n {
                0 => None,
                1 => Some("1 connection".to_string()),
                n => Some(format!("{n} connections")),
            };
            st(icon::DOWNLOAD_SIMPLE, "Downloading", d, pal.text)
        }
        Shown::Finalizing => st(icon::CHECKS, "Finishing", None, pal.text),
        Shown::Retrying => {
            let a = p.map_or(0, |p| p.attempt);
            st(
                icon::ARROWS_CLOCKWISE,
                "Retrying",
                Some(format!("attempt {a}")),
                pal.paused,
            )
        }
        Shown::WaitingForSpace => st(
            icon::WARNING,
            "Waiting",
            Some("for disk space".into()),
            pal.paused,
        ),
        Shown::Queued => st(icon::CLOCK, "Queued", None, pal.queued),
        Shown::Paused => st(icon::PAUSE, "Paused", None, pal.paused),
        Shown::Completed => st(icon::CHECK_CIRCLE, "Completed", None, pal.done),
        Shown::Failed => st(
            icon::WARNING_CIRCLE,
            "Failed",
            it.last_error.clone(),
            pal.error,
        ),
    }
}

pub(crate) fn bar_state(s: Shown) -> BarState {
    match s {
        Shown::Completed => BarState::Done,
        Shown::Failed => BarState::Failed,
        Shown::Paused | Shown::Queued => BarState::Paused,
        Shown::Waiting => BarState::Waiting,
        _ => BarState::Active,
    }
}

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

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn header(&mut self, ui: &mut Ui, cols: &[(Col, f32, f32)], pal: &Palette) {
        let width = cols.last().map_or(0.0, |c| c.2) - cols.first().map_or(0.0, |c| c.1);
        let (rect, resp) = ui.allocate_exact_size(vec2(width, HEADER_H), Sense::click());
        let painter = ui.painter_at(rect);
        painter.line_segment(
            [
                pos2(rect.left(), rect.bottom() - 0.5),
                pos2(rect.right(), rect.bottom() - 0.5),
            ],
            Stroke::new(1.0, pal.hairline),
        );
        let sort = self.store.sort();
        let font = theme::font(theme::SMALL);
        let mut clicked = None;
        // Right-click anywhere on the header opens the column chooser; the cells sit
        // on top of the header's own response, so collect theirs too.
        let mut any = resp.clone();
        let mut resized: Option<(Col, f32)> = None;
        let mut dragging: Option<(Col, bool)> = None;
        for (i, (c, x0, x1)) in cols.iter().enumerate() {
            let cell = Rect::from_min_max(pos2(*x0, rect.top()), pos2(*x1, rect.bottom()));
            let id = ui.id().with(("hdr", *c));
            let r = ui.interact(cell.shrink2(vec2(3.0, 0.0)), id, Sense::click_and_drag());
            any = any.union(r.clone());
            if r.dragged() || r.drag_stopped() {
                dragging = Some((*c, r.drag_stopped()));
                painter.rect_filled(
                    cell.shrink2(vec2(2.0, 4.0)),
                    CornerRadius::same(theme::RADIUS_CONTROL),
                    pal.row_selected,
                );
            } else if r.hovered() {
                painter.rect_filled(
                    cell.shrink2(vec2(2.0, 4.0)),
                    CornerRadius::same(theme::RADIUS_CONTROL),
                    pal.row_hover,
                );
            }
            if r.clicked() {
                clicked = Some(*c);
            }
            let right = matches!(c, Col::Size | Col::Speed | Col::Eta);
            let mut label = c.title().to_string();
            if sort.col == *c {
                label = if right {
                    format!(
                        "{} {label}",
                        if sort.asc {
                            icon::CARET_UP
                        } else {
                            icon::CARET_DOWN
                        }
                    )
                } else {
                    format!(
                        "{label} {}",
                        if sort.asc {
                            icon::CARET_UP
                        } else {
                            icon::CARET_DOWN
                        }
                    )
                };
            }
            let color = if sort.col == *c { pal.text } else { pal.text2 };
            cell_text(
                &painter,
                cell.shrink2(vec2(PAD, 0.0)),
                label,
                font.clone(),
                color,
                right,
            );
            r.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    true,
                    format!("Sort by {}", c.title()),
                )
            });
            // Resize handle on the right edge (not for the last column).
            if i + 1 < cols.len() && *c != Col::Name {
                let h =
                    Rect::from_min_max(pos2(x1 - 3.0, rect.top()), pos2(x1 + 3.0, rect.bottom()));
                let hr = ui.interact(h, id.with("resize"), Sense::drag());
                if hr.hovered() || hr.dragged() {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                    painter.line_segment(
                        [pos2(*x1, rect.top() + 6.0), pos2(*x1, rect.bottom() - 6.0)],
                        Stroke::new(1.0, pal.accent_b),
                    );
                }
                if hr.dragged() {
                    let w = (x1 - x0 + hr.drag_delta().x).max(MIN_COL);
                    resized = Some((*c, w));
                }
            }
        }
        if let Some((c, w)) = resized {
            self.widths.insert(c, w);
            self.columns_changed();
        }
        // Drag a header to reorder: an accent line marks where it will land.
        if let Some((c, dropped)) = dragging
            && let Some(px) = ui.ctx().pointer_latest_pos()
        {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            let at = cols
                .iter()
                .filter(|x| f32::midpoint(x.1, x.2) < px.x)
                .count();
            let x = cols
                .get(at)
                .map(|x| x.1)
                .or(cols.last().map(|x| x.2))
                .unwrap_or(px.x);
            painter.vline(
                x,
                rect.y_range().shrink(theme::SP1),
                Stroke::new(2.0, pal.accent_b),
            );
            if dropped {
                self.move_column(c, cols, at);
            }
        }
        if let Some(c) = clicked {
            self.store.sort_by(c);
        }
        let mut changed = false;
        egui::Popup::context_menu(&any)
            .style(menu::style())
            .show(|ui| {
                menu::heading(ui, "Columns");
                for c in Col::ALL {
                    if c == Col::Name {
                        continue;
                    }
                    let on = self.columns.contains(&c);
                    let hidden = on && !cols.iter().any(|x| x.0 == c);
                    // Toggling keeps the menu open so several columns can be changed.
                    let r = menu::item(
                        ui,
                        Lead::Check(on),
                        c.title(),
                        hidden.then_some("no room"),
                        true,
                    );
                    if r.clicked() {
                        if on {
                            self.columns.retain(|x| *x != c);
                        } else {
                            let pos = Col::ALL.iter().position(|x| *x == c).unwrap_or(0);
                            let at = self
                                .columns
                                .iter()
                                .position(|x| {
                                    Col::ALL.iter().position(|y| y == x).unwrap_or(0) > pos
                                })
                                .unwrap_or(self.columns.len());
                            self.columns.insert(at, c);
                        }
                        changed = true;
                    }
                }
                menu::separator(ui);
                if menu::item(
                    ui,
                    Lead::Icon(icon::ARROW_COUNTER_CLOCKWISE),
                    "Reset columns",
                    None,
                    true,
                )
                .clicked()
                {
                    self.columns = crate::app::DEFAULT_COLUMNS.to_vec();
                    self.widths.clear();
                    changed = true;
                }
            });
        if changed {
            self.columns_changed();
        }
    }

    /// Move `c` to visible slot `at` (0..=len); hidden columns keep their place.
    fn move_column(&mut self, c: Col, cols: &[(Col, f32, f32)], at: usize) {
        let mut vis: Vec<Col> = cols.iter().map(|x| x.0).collect();
        let Some(from) = vis.iter().position(|x| *x == c) else {
            return;
        };
        let to = if at > from { at - 1 } else { at };
        if to == from {
            return;
        }
        vis.remove(from);
        vis.insert(to, c);
        self.columns.retain(|x| *x != c);
        let pos = vis
            .get(to + 1)
            .and_then(|next| self.columns.iter().position(|x| x == next))
            .unwrap_or(self.columns.len());
        self.columns.insert(pos, c);
        self.columns_changed();
    }

    fn rows(&mut self, ui: &mut Ui, cols: &[(Col, f32, f32)], pal: &Palette) {
        let row_h = self.row_h();
        let ids: Vec<ItemId> = self.store.index().to_vec();
        if ids.is_empty() {
            self.empty_state(ui, pal);
            return;
        }
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("list-v")
            .auto_shrink([false, false]);
        if self.scroll_to_cursor {
            self.scroll_to_cursor = false;
            if let Some(i) = self.cursor.and_then(|c| ids.iter().position(|x| *x == c)) {
                let (off, h) = self.list_viewport;
                let top = i as f32 * row_h;
                let bottom = top + row_h;
                if top < off {
                    scroll = scroll.vertical_scroll_offset(top);
                } else if h > 0.0 && bottom > off + h {
                    scroll = scroll.vertical_scroll_offset(bottom - h);
                }
            }
        }
        let width = cols.last().map_or(0.0, |c| c.2) - cols.first().map_or(0.0, |c| c.1);
        let out = scroll.show_rows(ui, row_h, ids.len(), |ui, range| {
            for i in range {
                let id = ids[i];
                let Some(it) = self.store.items.get(&id).cloned() else {
                    continue;
                };
                let p = self.store.progress.get(&id).cloned();
                self.row(ui, cols, width, row_h, &it, p.as_ref(), pal);
            }
        });
        self.list_viewport = (out.state.offset.y, out.inner_rect.height());
        // Click on empty space below the rows clears the selection.
        let below = ui.interact(
            ui.available_rect_before_wrap(),
            ui.id().with("below"),
            Sense::click(),
        );
        if below.clicked() {
            self.sel.clear();
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    fn row(
        &mut self,
        ui: &mut Ui,
        cols: &[(Col, f32, f32)],
        width: f32,
        row_h: f32,
        it: &ItemView,
        p: Option<&ProgressView>,
        pal: &Palette,
    ) {
        let (rect, resp) = ui.allocate_exact_size(vec2(width, row_h), Sense::click());
        let selected = self.sel.contains(&it.id);
        let painter = ui.painter_at(rect);
        let card = rect.shrink2(vec2(0.0, 2.0));
        let radius = CornerRadius::same(theme::RADIUS_CARD);
        // Flat fills (a desktop list, not cards lifting off a web page).
        if selected {
            painter.rect_filled(card, radius, pal.row_selected);
        } else if resp.hovered() {
            painter.rect_filled(card, radius, pal.row_hover);
        }
        if self.cursor == Some(it.id) && ui.ctx().memory(|m| m.focused().is_none()) && selected {
            // Keyboard cursor: a thin accent edge on the left.
            painter.line_segment(
                [
                    pos2(card.left() + 1.5, card.top() + theme::SP2),
                    pos2(card.left() + 1.5, card.bottom() - theme::SP2),
                ],
                Stroke::new(3.0, pal.accent_b),
            );
        }

        let s = shown(it, p);
        let body = theme::font(theme::BODY);
        let small = theme::font(theme::SMALL);
        let comfy = self.density == Density::Comfortable;
        for (c, x0, x1) in cols {
            let cell =
                Rect::from_min_max(pos2(*x0 + PAD, rect.top()), pos2(*x1 - PAD, rect.bottom()));
            let painter = painter.with_clip_rect(cell.intersect(rect));
            match c {
                Col::Name => {
                    let tx = if comfy {
                        // Type glyph on a soft tile.
                        let tile = Rect::from_min_size(
                            pos2(cell.left(), cell.center().y - 18.0),
                            vec2(36.0, 36.0),
                        );
                        let tile_bg = if selected {
                            theme::lerp(pal.row_selected, pal.text, 0.07)
                        } else {
                            pal.bg_pill
                        };
                        painter.rect_filled(
                            tile,
                            CornerRadius::same(theme::RADIUS_CONTROL + 1),
                            tile_bg,
                        );
                        let g = galley(
                            &painter,
                            type_icon(&it.name),
                            theme::font(theme::ICON),
                            pal.text2,
                            30.0,
                        );
                        painter.galley(tile.center() - g.size() / 2.0, g, pal.text2);
                        Rect::from_min_max(pos2(tile.right() + theme::SP3, cell.top()), cell.max)
                    } else {
                        let ic = Rect::from_min_size(
                            pos2(cell.left(), cell.top()),
                            vec2(theme::ICON + theme::SP2, cell.height()),
                        );
                        cell_text(
                            &painter,
                            ic,
                            type_icon(&it.name),
                            theme::font(theme::ICON_SM),
                            pal.text2,
                            false,
                        );
                        Rect::from_min_max(pos2(ic.right(), cell.top()), cell.max)
                    };
                    if comfy {
                        let (top, bottom) = two_lines(tx);
                        cell_text(&painter, top, &it.name, body.clone(), pal.text, false);
                        let host = url::Url::parse(&it.url)
                            .ok()
                            .and_then(|u| u.host_str().map(str::to_string))
                            .unwrap_or_default();
                        let sub = match &it.category {
                            Some(c) => format!("{host} ({c})"),
                            None => host,
                        };
                        cell_text(&painter, bottom, sub, small.clone(), pal.text2, false);
                    } else {
                        cell_text(&painter, tx, &it.name, body.clone(), pal.text, false);
                    }
                }
                Col::Size => {
                    let t = p
                        .and_then(|p| p.total)
                        .or(it.total)
                        .map(fmt::size)
                        .unwrap_or_default();
                    cell_text(&painter, cell, t, body.clone(), pal.text2, true);
                }
                Col::Progress => {
                    let (done, total, spans): (u64, Option<u64>, &[rdm_ipc::api::Span]) = match p {
                        Some(p) => (p.received, p.total.or(it.total), &p.spans),
                        None => (it.done, it.total, &[]),
                    };
                    let pct = if s == Shown::Completed {
                        Some(100.0)
                    } else {
                        fmt::percent(done, total)
                    };
                    let t = pct.map(|v| format!("{v:.0}%")).unwrap_or_default();
                    let bar = if comfy {
                        // Percentage above a full-width bar.
                        let (top, bottom) = two_lines(cell);
                        cell_text(&painter, top, &t, small.clone(), pal.text2, false);
                        Rect::from_min_size(
                            pos2(cell.left(), bottom.center().y - theme::BAR_H / 2.0),
                            vec2(cell.width(), theme::BAR_H),
                        )
                    } else {
                        let pct_w = 40.0;
                        cell_text(&painter, cell, &t, small.clone(), pal.text2, true);
                        Rect::from_min_size(
                            pos2(cell.left(), cell.center().y - theme::BAR_H / 2.0),
                            vec2((cell.width() - pct_w - theme::SP2).max(10.0), theme::BAR_H),
                        )
                    };
                    segbar::paint(
                        &painter,
                        bar,
                        &Bar {
                            total: if s == Shown::Completed {
                                total.or(Some(1))
                            } else {
                                total
                            },
                            done: if s == Shown::Completed {
                                total.unwrap_or(1)
                            } else {
                                done
                            },
                            spans,
                            state: bar_state(s),
                            ticks: false,
                        },
                        pal,
                    );
                }
                Col::Speed => {
                    let t = if s.is_active() {
                        p.map(|p| fmt::speed(p.speed)).unwrap_or_default()
                    } else {
                        String::new()
                    };
                    cell_text(&painter, cell, t, body.clone(), pal.text, true);
                }
                Col::Eta => {
                    let t = if s.is_active() {
                        p.and_then(|p| p.eta_secs).map(fmt::eta).unwrap_or_default()
                    } else {
                        String::new()
                    };
                    cell_text(&painter, cell, t, body.clone(), pal.text2, true);
                }
                Col::Status => {
                    let st = status_text(it, p, pal);
                    let (line1, line2) = if comfy && st.detail.is_some() {
                        let (a, b) = two_lines(cell);
                        (a, Some(b))
                    } else {
                        (cell, None)
                    };
                    let ic = Rect::from_min_size(
                        line1.min,
                        vec2(theme::ICON_SM + theme::SP2, line1.height()),
                    );
                    cell_text(
                        &painter,
                        ic,
                        st.glyph,
                        theme::font(theme::ICON_SM),
                        st.color,
                        false,
                    );
                    let tx = Rect::from_min_max(pos2(ic.right(), line1.top()), line1.max);
                    let tc = if s == Shown::Downloading {
                        pal.text2
                    } else {
                        st.color
                    };
                    match line2 {
                        Some(l2) => {
                            cell_text(&painter, tx, &st.word, small.clone(), tc, false);
                            if let Some(d) = &st.detail {
                                let l2 = Rect::from_min_max(pos2(tx.left(), l2.top()), l2.max);
                                cell_text(&painter, l2, d, small.clone(), pal.text2, false);
                            }
                        }
                        None => cell_text(&painter, tx, st.line(), small.clone(), tc, false),
                    }
                }
                Col::Queue => {
                    let t = it
                        .queue
                        .and_then(|q| self.store.queue_name(q))
                        .unwrap_or("")
                        .to_string();
                    cell_text(&painter, cell, t, small.clone(), pal.text2, false);
                }
                Col::Added => cell_text(
                    &painter,
                    cell,
                    fmt::relative_date(it.added_unix, &self.now),
                    small.clone(),
                    pal.text2,
                    false,
                ),
                Col::LastTry => {
                    let t = it
                        .last_try_unix
                        .map(|t| fmt::relative_date(t, &self.now))
                        .unwrap_or_default();
                    cell_text(&painter, cell, t, small.clone(), pal.text2, false);
                }
                Col::Description => cell_text(
                    &painter,
                    cell,
                    it.description.clone().unwrap_or_default(),
                    small.clone(),
                    pal.text2,
                    false,
                ),
                Col::Url => cell_text(&painter, cell, &it.url, small.clone(), pal.text2, false),
            }
        }

        let name = it.name.clone();
        resp.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, &name)
        });
        if resp.clicked() {
            let m = ui.input(|i| i.modifiers);
            self.click_row(it.id, m);
        }
        if resp.double_clicked() {
            self.activate(it.id);
        }
        if resp.secondary_clicked() && !selected {
            self.select_only(it.id);
        }
        let resp = if s == Shown::Failed {
            match &it.last_error {
                Some(e) => resp.on_hover_text(e),
                None => resp,
            }
        } else {
            resp
        };
        let id = it.id;
        let finished = it.status == ItemStatus::Completed;
        let active = s.is_active();
        egui::Popup::context_menu(&resp)
            .style(menu::style())
            .show(|ui| self.row_menu(ui, id, finished, active));
    }

    fn row_menu(&mut self, ui: &mut Ui, id: ItemId, finished: bool, active: bool) {
        if finished
            && menu::item(
                ui,
                Lead::Icon(icon::ARROW_SQUARE_OUT),
                "Open",
                Some("Enter"),
                true,
            )
            .clicked()
        {
            self.act(Action::Open(id));
        }
        if menu::item(ui, Lead::Icon(icon::FOLDER_OPEN), "Open folder", None, true).clicked() {
            self.act(Action::OpenFolder(id));
        }
        menu::separator(ui);
        if !finished
            && !active
            && menu::item(ui, Lead::Icon(icon::PLAY), "Resume", Some("Space"), true).clicked()
        {
            self.act(Action::Resume);
        }
        if active && menu::item(ui, Lead::Icon(icon::PAUSE), "Stop", Some("Space"), true).clicked()
        {
            self.act(Action::Stop);
        }
        if !finished
            && menu::item(ui, Lead::Icon(icon::GAUGE), "Show progress", None, true).clicked()
        {
            self.act(Action::ShowProgress(id));
        }
        if !finished
            && !active
            && menu::item(ui, Lead::Icon(icon::LINK), "New address...", None, true).clicked()
        {
            self.act(Action::NewAddress(id));
        }
        if !finished {
            menu::submenu(
                ui,
                Lead::Icon(icon::POWER),
                "When this download finishes",
                |ui| self.when_done_items(ui, crate::store::Holder::Item(id)),
            );
        }
        if menu::item(ui, Lead::Icon(icon::COPY), "Copy address", None, true).clicked() {
            self.act(Action::CopyUrl(id));
        }
        let queues: Vec<(QueueId, String)> = self
            .store
            .queues
            .iter()
            .map(|q| (q.id, q.name.clone()))
            .collect();
        let current = self.store.items.get(&id).and_then(|i| i.queue);
        menu::submenu(ui, Lead::Icon(icon::QUEUE), "Move to queue", |ui| {
            for (q, name) in queues {
                let label = crate::sidebar::display_queue_name(&name);
                if menu::item(ui, Lead::Radio(current == Some(q)), &label, None, true).clicked() {
                    self.act(Action::MoveToQueue(Some(q)));
                }
            }
            menu::separator(ui);
            if menu::item(ui, Lead::Radio(current.is_none()), "No queue", None, true).clicked() {
                self.act(Action::MoveToQueue(None));
            }
        });
        menu::separator(ui);
        if menu::item(ui, Lead::Icon(icon::TRASH), "Delete...", Some("Del"), true).clicked() {
            self.act(Action::Delete);
        }
        menu::separator(ui);
        if menu::item(ui, Lead::Icon(icon::INFO), "Properties...", None, true).clicked() {
            self.act(Action::Properties(id));
        }
    }

    fn empty_state(&mut self, ui: &mut Ui, pal: &Palette) {
        let rect = ui.available_rect_before_wrap();
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((rect.height() * 0.3).max(24.0));
                ui.label(
                    egui::RichText::new(icon::CLOUD_ARROW_DOWN)
                        .size(44.0)
                        .color(pal.text2),
                );
                ui.add_space(theme::SP3);
                let filtering = !self.store.filter().is_empty();
                let msg = if filtering {
                    "Nothing matches the filter."
                } else if !self.store.ready {
                    "Loading..."
                } else if *self.store.view() != View::All {
                    "Nothing here yet."
                } else {
                    "No downloads yet. Add an address with Ctrl+N, or paste one with Ctrl+V."
                };
                ui.label(egui::RichText::new(msg).color(pal.text2));
                if !filtering && self.store.ready {
                    ui.add_space(theme::SP4);
                    if crate::widgets::controls::button(
                        ui,
                        &format!("{}  Add URL", icon::PLUS),
                        crate::widgets::controls::Kind::Secondary,
                        true,
                    )
                    .clicked()
                    {
                        self.act(Action::AddUrl(None));
                    }
                }
            });
        });
    }
}
