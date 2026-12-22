//! Text in the list: laid out galleys (in reading order, with fonts found for
//! any script, see `bidi` and `fallback`), a cell's one or two lines, file type icons, and the status line of a download.

use std::sync::Arc;

use egui::{Color32, FontId, Galley, Painter, Rect, pos2};
use egui_phosphor::regular as icon;
use ldm_ipc::api::{ItemView, ProgressView};

use crate::store::{Shown, shown};
use crate::theme::Palette;
use crate::widgets::segbar::BarState;

pub(crate) fn galley(
    painter: &Painter,
    text: impl Into<String>,
    font: FontId,
    color: Color32,
    max_w: f32,
) -> Arc<Galley> {
    let text = text.into();
    crate::fallback::note(painter.ctx(), &text);
    let line = move |t: String| {
        let mut job = crate::bidi::job(t, font.clone(), color);
        job.wrap.max_width = max_w.max(0.0);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        painter.layout_job(job)
    };
    if !crate::bidi::has_rtl(&text) {
        return line(text);
    }
    let whole = line(text.clone());
    if !whole.elided {
        return whole;
    }
    // egui cuts what doesn't fit on the right, and in right-to-left text that
    // is the beginning. Cut the end in reading order instead: the longest
    // start that fits with an ellipsis after it.
    let cuts: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    let cut = |n: usize| format!("{}…", &text[..cuts[n]]);
    let (mut fits, mut too_long) = (0, cuts.len());
    while fits + 1 < too_long {
        let mid = usize::midpoint(fits, too_long);
        if line(cut(mid)).elided {
            too_long = mid;
        } else {
            fits = mid;
        }
    }
    line(cut(fits))
}

/// Draw `text` inside `cell`, vertically centred, aligned left or right.
pub(super) fn cell_text(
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
pub(super) fn two_lines(cell: Rect) -> (Rect, Rect) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_right_to_left_name_loses_its_end_not_its_start() {
        let ctx = egui::Context::default();
        let name = "گزارش نهایی پروژه سال گذشته با همه پیوست‌ها.pdf";
        let mut shown = String::new();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let g = galley(
                ui.painter(),
                name,
                FontId::proportional(14.0),
                Color32::WHITE,
                120.0,
            );
            shown = g.text().to_string();
        });
        // Nothing draws this frame; egui wants its textures handled or cleared.
        out.textures_delta.clear();
        assert!(shown.contains("گزارش"), "{shown}");
        assert!(shown.contains('…'), "{shown}");
        assert!(!shown.contains("pdf"), "{shown}");
    }
}
