//! Right-to-left text (Persian, Arabic, Hebrew) in reading order.
//!
//! egui shapes text but doesn't order it by direction yet. It cuts a section
//! into runs by font, shapes each run, and guesses a run's direction from its
//! script. So a Persian word comes out right inside itself, but the words of a
//! name, and Persian digits, end up in typing order.
//!
//! [`job`] fixes this for text the app shows. It runs the Unicode
//! bidirectional algorithm (unicode-bidi) and hands egui the pieces in the
//! order they appear on screen, one section each, so egui never shapes across
//! a change of direction:
//!
//! - a right-to-left word goes in as typed, since egui's shaper turns it around;
//! - Persian and Arabic digits go in reversed, since they count as Arabic
//!   script and the shaper turns them around too;
//! - spaces and signs between right-to-left words go in one by one, in screen
//!   order, with brackets mirrored.
//!
//! Text without right-to-left letters takes the plain path. Text fields keep
//! egui's own behavior: it edits text in typing order.

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId, WidgetText};
use unicode_bidi::{BidiClass, BidiInfo, bidi_class};

/// True when `s` has a right-to-left letter. Plain ASCII returns at once.
pub fn has_rtl(s: &str) -> bool {
    !s.is_ascii() && s.chars().any(is_rtl_letter)
}

fn is_rtl_letter(c: char) -> bool {
    matches!(bidi_class(c), BidiClass::R | BidiClass::AL)
}

/// Characters egui's shaper lays out right to left: right-to-left letters, and
/// everything in the Hebrew and Arabic blocks (Arabic digits and punctuation
/// count as Arabic script).
fn shaped_rtl(c: char) -> bool {
    matches!(u32::from(c), 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF) || is_rtl_letter(c)
}

/// Marks and joiners, which stay with the letter before them.
fn joins(c: char) -> bool {
    bidi_class(c) == BidiClass::NSM || matches!(c, '\u{200C}' | '\u{200D}')
}

/// The mirror image of a bracket, for right-to-left text.
fn mirror(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        c => c,
    }
}

/// `text` as the pieces egui should lay out left to right, one section each.
/// A paragraph's direction comes from its first strong letter.
pub(crate) fn pieces(text: &str) -> Vec<String> {
    let info = BidiInfo::new(text, None);
    let mut out = Vec::new();
    for para in &info.paragraphs {
        // The line break that ends a paragraph stays at its end. Inside a
        // right-to-left run it would be turned around to the front, and the
        // paragraph would join the next line.
        let range = para.range.clone();
        let body = text[range.clone()].trim_end_matches(|c| bidi_class(c) == BidiClass::B);
        let end = range.start + body.len();
        if end > range.start {
            let (levels, runs) = info.visual_runs(para, range.start..end);
            for run in runs {
                let rtl = levels[run.start].is_rtl();
                run_pieces(&text[run], rtl, &mut out);
            }
        }
        if end < range.end {
            out.push(text[end..range.end].to_string());
        }
    }
    out
}

/// One run of a single direction, cut into pieces in screen order.
fn run_pieces(s: &str, rtl: bool, out: &mut Vec<String>) {
    // (text, shaped right to left). In a right-to-left run every other
    // character is a piece of its own, since the run's order is reversed.
    let mut chunks: Vec<(String, bool)> = Vec::new();
    for c in s.chars() {
        let word = shaped_rtl(c);
        match chunks.last_mut() {
            Some((t, true)) if word || joins(c) => t.push(c),
            Some((t, false)) if !word && !rtl => t.push(c),
            _ => chunks.push((c.to_string(), word)),
        }
    }
    if rtl {
        for (t, word) in chunks.into_iter().rev() {
            out.push(if word {
                t
            } else {
                t.chars().map(mirror).collect()
            });
        }
    } else {
        // Arabic digits at a left-to-right level: the shaper reverses them.
        for (t, word) in chunks {
            out.push(if word { t.chars().rev().collect() } else { t });
        }
    }
}

/// A one-line layout of `text`, in reading order when it has right-to-left
/// letters.
pub fn job(text: String, font: FontId, color: Color32) -> LayoutJob {
    if !has_rtl(&text) {
        return LayoutJob::simple_singleline(text, font, color);
    }
    let format = TextFormat::simple(font, color);
    let mut job = LayoutJob {
        break_on_newline: false,
        ..LayoutJob::default()
    };
    for p in pieces(&text) {
        job.append(&p, 0.0, format.clone());
    }
    job
}

/// Label text in reading order (see [`job`]).
pub fn label(text: &str, font: FontId, color: Color32) -> WidgetText {
    if has_rtl(text) {
        let mut j = job(text.to_owned(), font, color);
        j.break_on_newline = true;
        j.into()
    } else {
        egui::RichText::new(text).font(font).color(color).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What egui then draws, left to right: each piece the shaper sees as
    /// right to left comes out reversed.
    fn drawn(pieces: &[String]) -> String {
        pieces
            .iter()
            .map(|p| {
                if p.chars().next().is_some_and(shaped_rtl) {
                    p.chars().rev().collect()
                } else {
                    p.clone()
                }
            })
            .collect()
    }

    /// The text as it must look, left to right: the Unicode algorithm's
    /// order, brackets mirrored in right-to-left runs.
    fn expected(text: &str) -> String {
        let info = BidiInfo::new(text, None);
        let mut out = String::new();
        for para in &info.paragraphs {
            let (levels, runs) = info.visual_runs(para, para.range.clone());
            for run in runs {
                let s = &text[run.clone()];
                if levels[run.start].is_rtl() {
                    out.extend(s.chars().rev().map(mirror));
                } else {
                    out.push_str(s);
                }
            }
        }
        out
    }

    #[test]
    fn names_come_out_in_reading_order() {
        for name in [
            "گزارش نهایی.pdf",
            "فیلم سفر شمال ۱۴۰۳.mp4",
            "کتاب برنامه‌نویسی راست.zip",
            "Final report - گزارش پروژه v2.docx",
            "الف ۱۲۳ ب.txt",
            "الف 123 ب.txt",
            "قسمت۱۲ (نسخه ۲).mkv",
            "تاریخ ۱۴۰۳/۰۱/۲۵ و ١٢٣.txt",
            "שלום עולם.txt",
            "مَدرسه، کلاس؛ درس؟",
            "plain-name.iso",
        ] {
            assert_eq!(drawn(&pieces(name)), expected(name), "{name}");
        }
    }

    #[test]
    fn persian_words_and_digits_land_where_a_reader_expects() {
        // Right-to-left line: ".pdf" on the left, the first word on the right.
        assert_eq!(
            pieces("گزارش نهایی.pdf"),
            ["pdf", ".", "نهایی", " ", "گزارش"]
        );
        // Inside left-to-right text the words swap, and digits keep their
        // order once the shaper has turned them around.
        assert_eq!(
            pieces("v2 گزارش پروژه ۱۴۰۳"),
            ["v2 ", "۳۰۴۱", " ", "پروژه", " ", "گزارش"]
        );
        // Brackets in right-to-left text are mirrored, so "(۲)" still reads
        // as an opening and a closing bracket.
        let flipped: String = "فیلم".chars().rev().collect();
        assert_eq!(drawn(&pieces("فیلم (۲)")), format!("(۲) {flipped}"));
    }

    #[test]
    fn a_line_break_stays_at_the_end_of_its_line() {
        assert_eq!(pieces("سلام\nدنیا"), ["سلام", "\n", "دنیا"]);
        assert_eq!(pieces("سلام\r\nدنیا").concat(), "سلام\r\nدنیا");
    }

    #[test]
    fn plain_text_takes_the_plain_path() {
        assert!(!has_rtl("naïve 日本語 🎵"));
        assert!(has_rtl("a گ"));
        let j = job("hello".into(), FontId::proportional(14.0), Color32::WHITE);
        assert_eq!(j.sections.len(), 1);
    }
}
