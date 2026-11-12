//! The download list: header with sort and column chooser,
//! virtualized rows (only visible rows are laid out), hover card, selection fill.

use std::sync::Arc;

use egui::text::LayoutJob;
use egui::{
    Color32, CornerRadius, CursorIcon, FontId, Galley, Painter, Rect, Sense, Stroke, Ui, pos2, vec2,
};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{ItemStatus, ItemView, ProgressView};

use crate::app::{Action, Density, RdmApp, default_width};
use crate::fmt;
use crate::store::{Col, Shown, View, shown};
use crate::theme::{self, Palette};
use crate::widgets::segbar::{self, Bar, BarState};

const PAD: f32 = 8.0;
const HEADER_H: f32 = 30.0;
const MIN_COL: f32 = 48.0;
const NAME_MIN: f32 = 170.0;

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

/// Status glyph, words and colour (never colour alone).
pub(crate) fn status_text(
    it: &ItemView,
    p: Option<&ProgressView>,
    pal: &Palette,
) -> (&'static str, String, Color32) {
    match shown(it, p) {
        Shown::Waiting => (
            icon::HOURGLASS_MEDIUM,
            "Waiting for a slot".into(),
            pal.queued,
        ),
        Shown::Probing => (icon::CIRCLE_DASHED, "Connecting".into(), pal.text2),
        Shown::Downloading => {
            let n = p.map(|p| p.live).unwrap_or(0);
            let s = match n {
                0 => "Downloading".to_string(),
                1 => "1 connection".to_string(),
                n => format!("{n} connections"),
            };
            (icon::DOWNLOAD_SIMPLE, s, pal.text)
        }
        Shown::Finalizing => (icon::CHECKS, "Finishing".into(), pal.text),
        Shown::Retrying => {
            let a = p.map(|p| p.attempt).unwrap_or(0);
            (
                icon::ARROWS_CLOCKWISE,
                format!("Retrying ({a})"),
                pal.paused,
            )
        }
        Shown::WaitingForSpace => (icon::WARNING, "Waiting for disk space".into(), pal.paused),
        Shown::Queued => (icon::CLOCK, "Queued".into(), pal.queued),
        Shown::Paused => (icon::PAUSE, "Paused".into(), pal.paused),
        Shown::Completed => (icon::CHECK_CIRCLE, "Completed".into(), pal.done),
        Shown::Failed => (
            icon::WARNING_CIRCLE,
            match it.last_error.as_deref() {
                Some(e) => format!("Failed: {e}"),
                None => "Failed".into(),
            },
            pal.error,
        ),
    }
}

fn bar_state(s: Shown) -> BarState {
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
                        NAME_MIN
                    } else {
                        self.col_min(*c)
                    }
                })
                .sum()
        };
        // Too narrow even at minimum widths: hide low-priority columns (the user's
        // column choice is unchanged; they come back when the window grows).
        for hide in [
            Col::Url,
            Col::Description,
            Col::LastTry,
            Col::Added,
            Col::Queue,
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
            Col::Progress => 130.0,
            Col::Status => 118.0,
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
                        left: 4,
                        right: 8,
                        top: 0,
                        bottom: 0,
                    }),
            )
            .show(ui, |ui| {
                let full = ui.available_rect_before_wrap();
                let content_w = full.width().max(400.0);
                let cols = self.layout_cols(full.left(), content_w);
                let hscroll_w = cols.last().map(|c| c.2 - full.left()).unwrap_or(content_w);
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

    fn header(&mut self, ui: &mut Ui, cols: &[(Col, f32, f32)], pal: &Palette) {
        let width =
            cols.last().map(|c| c.2).unwrap_or(0.0) - cols.first().map(|c| c.1).unwrap_or(0.0);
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
        let font = FontId::proportional(theme::SMALL);
        let mut clicked = None;
        let mut resized: Option<(Col, f32)> = None;
        for (i, (c, x0, x1)) in cols.iter().enumerate() {
            let cell = Rect::from_min_max(pos2(*x0, rect.top()), pos2(*x1, rect.bottom()));
            let id = ui.id().with(("hdr", *c));
            let r = ui.interact(cell.shrink2(vec2(3.0, 0.0)), id, Sense::click());
            if r.hovered() {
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
        }
        if let Some(c) = clicked {
            self.store.sort_by(c);
        }
        resp.context_menu(|ui| {
            ui.label(egui::RichText::new("Columns").small().color(pal.text2));
            for c in Col::ALL {
                if c == Col::Name {
                    continue;
                }
                let mut on = self.columns.contains(&c);
                if ui.checkbox(&mut on, c.title()).changed() {
                    if on {
                        let pos = Col::ALL.iter().position(|x| *x == c).unwrap_or(0);
                        let at = self
                            .columns
                            .iter()
                            .position(|x| Col::ALL.iter().position(|y| y == x).unwrap_or(0) > pos)
                            .unwrap_or(self.columns.len());
                        self.columns.insert(at, c);
                    } else {
                        self.columns.retain(|x| *x != c);
                    }
                }
            }
            ui.separator();
            if ui.button("Reset columns").clicked() {
                self.columns = crate::app::DEFAULT_COLUMNS.to_vec();
                self.widths.clear();
                ui.close();
            }
        });
    }

    fn rows(&mut self, ui: &mut Ui, cols: &[(Col, f32, f32)], pal: &Palette) {
        let row_h = self.row_h();
        let ids: Vec<i64> = self.store.index().to_vec();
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
        let width =
            cols.last().map(|c| c.2).unwrap_or(0.0) - cols.first().map(|c| c.1).unwrap_or(0.0);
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
        let card = rect.shrink2(vec2(2.0, 1.0));
        let radius = CornerRadius::same(theme::RADIUS_CONTROL);
        if selected {
            painter.rect_filled(card, radius, pal.row_selected);
        } else if resp.hovered() {
            painter.rect(
                card,
                radius,
                pal.row_hover,
                Stroke::new(1.0, pal.hairline),
                egui::StrokeKind::Inside,
            );
        }
        if self.cursor == Some(it.id) && ui.ctx().memory(|m| m.focused().is_none()) && selected {
            // Keyboard cursor: a thin accent edge on the left.
            painter.line_segment(
                [
                    pos2(card.left() + 1.0, card.top() + 5.0),
                    pos2(card.left() + 1.0, card.bottom() - 5.0),
                ],
                Stroke::new(2.0, pal.accent_b),
            );
        }

        let s = shown(it, p);
        let body = FontId::proportional(theme::BODY);
        let small = FontId::proportional(theme::SMALL);
        for (c, x0, x1) in cols {
            let cell =
                Rect::from_min_max(pos2(*x0 + PAD, rect.top()), pos2(*x1 - PAD, rect.bottom()));
            let painter = painter.with_clip_rect(cell.intersect(rect));
            match c {
                Col::Name => {
                    let ic = Rect::from_min_size(
                        pos2(cell.left(), cell.top()),
                        vec2(theme::ICON + 6.0, cell.height()),
                    );
                    cell_text(
                        &painter,
                        ic,
                        type_icon(&it.name),
                        FontId::proportional(theme::ICON),
                        pal.text2,
                        false,
                    );
                    let tx = Rect::from_min_max(pos2(ic.right(), cell.top()), cell.max);
                    if self.density == Density::Comfortable {
                        let (top, bottom) = tx.split_top_bottom_at_fraction(0.52);
                        cell_text(
                            &painter,
                            top.translate(vec2(0.0, 2.0)),
                            &it.name,
                            body.clone(),
                            pal.text,
                            false,
                        );
                        let host = url::Url::parse(&it.url)
                            .ok()
                            .and_then(|u| u.host_str().map(str::to_string))
                            .unwrap_or_default();
                        let sub = match &it.category {
                            Some(c) => format!("{c} · {host}"),
                            None => host,
                        };
                        cell_text(
                            &painter,
                            bottom.translate(vec2(0.0, -2.0)),
                            sub,
                            small.clone(),
                            pal.text2,
                            false,
                        );
                    } else {
                        cell_text(&painter, tx, &it.name, body.clone(), pal.text, false);
                    }
                }
                Col::Size => {
                    let t = p
                        .and_then(|p| p.total)
                        .or(it.total)
                        .map(fmt::size)
                        .unwrap_or_else(|| "—".into());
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
                    let pct_w = 40.0;
                    let bar = Rect::from_center_size(
                        pos2((cell.left() + cell.right() - pct_w) / 2.0, cell.center().y),
                        vec2((cell.width() - pct_w - 6.0).max(10.0), theme::BAR_H),
                    );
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
                    let t = pct.map(|v| format!("{v:.0}%")).unwrap_or_default();
                    cell_text(&painter, cell, t, small.clone(), pal.text2, true);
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
                    let (g, t, color) = status_text(it, p, pal);
                    let ic = Rect::from_min_size(cell.min, vec2(theme::ICON + 4.0, cell.height()));
                    cell_text(
                        &painter,
                        ic,
                        g,
                        FontId::proportional(theme::ICON - 2.0),
                        color,
                        false,
                    );
                    let tx = Rect::from_min_max(pos2(ic.right(), cell.top()), cell.max);
                    let tc = if s == Shown::Downloading {
                        pal.text2
                    } else {
                        color
                    };
                    cell_text(&painter, tx, t, small.clone(), tc, false);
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
        resp.context_menu(|ui| self.row_menu(ui, id, finished, active));
    }

    fn row_menu(&mut self, ui: &mut Ui, id: i64, finished: bool, active: bool) {
        if finished
            && ui
                .button(format!("{}  Open", icon::ARROW_SQUARE_OUT))
                .clicked()
        {
            self.act(Action::Open(id));
            ui.close();
        }
        if ui
            .button(format!("{}  Open folder", icon::FOLDER_OPEN))
            .clicked()
        {
            self.act(Action::OpenFolder(id));
            ui.close();
        }
        ui.separator();
        if !finished && !active && ui.button(format!("{}  Resume", icon::PLAY)).clicked() {
            self.act(Action::Resume);
            ui.close();
        }
        if active && ui.button(format!("{}  Stop", icon::PAUSE)).clicked() {
            self.act(Action::Stop);
            ui.close();
        }
        if ui.button(format!("{}  Copy address", icon::COPY)).clicked() {
            self.act(Action::CopyUrl(id));
            ui.close();
        }
        ui.menu_button(format!("{}  Move to queue", icon::QUEUE), |ui| {
            let queues: Vec<(i64, String)> = self
                .store
                .queues
                .iter()
                .map(|q| (q.id, q.name.clone()))
                .collect();
            for (q, name) in queues {
                if ui.button(name).clicked() {
                    self.act(Action::MoveToQueue(Some(q)));
                    ui.close();
                }
            }
            ui.separator();
            if ui.button("No queue").clicked() {
                self.act(Action::MoveToQueue(None));
                ui.close();
            }
        });
        ui.separator();
        if ui.button(format!("{}  Delete…", icon::TRASH)).clicked() {
            self.act(Action::Delete);
            ui.close();
        }
    }

    fn empty_state(&mut self, ui: &mut Ui, pal: &Palette) {
        let rect = ui.available_rect_before_wrap();
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((rect.height() * 0.3).max(24.0));
                ui.label(
                    egui::RichText::new(icon::CLOUD_ARROW_DOWN)
                        .size(40.0)
                        .color(pal.text2),
                );
                ui.add_space(8.0);
                let filtering = !self.store.filter().is_empty();
                let msg = if filtering {
                    "Nothing matches the filter."
                } else if !self.store.ready {
                    "Loading…"
                } else if *self.store.view() != View::All {
                    "Nothing here yet."
                } else {
                    "No downloads yet. Add an address with Ctrl+N, or paste one with Ctrl+V."
                };
                ui.label(egui::RichText::new(msg).color(pal.text2));
                if !filtering && self.store.ready {
                    ui.add_space(12.0);
                    if ui.button(format!("{}  Add URL", icon::PLUS)).clicked() {
                        self.act(Action::AddUrl(None));
                    }
                }
            });
        });
    }
}
