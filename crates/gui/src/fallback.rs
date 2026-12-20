//! Fonts for scripts the UI font doesn't have, taken from the system when
//! text needs them.
//!
//! Text the app draws is checked with [`note`] (plain ASCII returns at once,
//! and each text is checked once). A character no loaded font has is looked
//! up on a background thread: fontconfig on Linux, the fonts Windows ships
//! for each script on Windows. The font file is read and added behind the UI
//! font, and the window redraws. Nothing is read for text the bundled fonts
//! cover, so most people never load one. Big fonts (Chinese and Japanese ones
//! are near 20 MB) only cost memory once such a name shows up.

use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
use egui::{FontData, FontFamily, FontId};

/// Texts remembered as checked before the memory starts over.
const SEEN_MAX: usize = 8192;

#[derive(Default)]
struct State {
    /// Hashes of texts already checked.
    seen: HashSet<u64>,
    /// Characters already looked up, found or not.
    asked: HashSet<char>,
    /// Font files added: (path, face index).
    files: HashSet<(PathBuf, u32)>,
    /// The fonts added, to add again after the fonts are rebuilt.
    added: Vec<(String, Arc<FontData>)>,
}

type Shared = Arc<Mutex<State>>;

fn state(ctx: &egui::Context) -> Shared {
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<Shared>(egui::Id::new("rdm-font-fallback"))
            .clone()
    })
}

/// Characters that never need a glyph: controls, invisible format marks,
/// variation selectors.
fn invisible(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2069}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
        )
}

/// Make sure `text` can be drawn: look up fonts for characters no loaded
/// font has. Cheap when there is nothing to do.
pub fn note(ctx: &egui::Context, text: &str) {
    if text.is_ascii() {
        return;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    let key = h.finish();
    let st = state(ctx);
    let Ok(mut s) = st.lock() else { return };
    if s.seen.len() >= SEEN_MAX {
        s.seen.clear();
    }
    if !s.seen.insert(key) {
        return;
    }
    let probe = FontId::proportional(14.0);
    let mut wanted: Vec<char> = Vec::new();
    for c in text.chars() {
        if c.is_ascii() || c.is_whitespace() || invisible(c) || s.asked.contains(&c) {
            continue;
        }
        if !ctx.fonts_mut(|f| f.has_glyph(&probe, c)) {
            s.asked.insert(c);
            wanted.push(c);
        }
    }
    drop(s);
    if wanted.is_empty() {
        return;
    }
    let ctx = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("rdm-fonts".into())
        .spawn(move || load(&ctx, &st, &wanted));
    if let Err(e) = spawned {
        tracing::warn!(%e, "couldn't look for fonts");
    }
}

/// Find, read and add fonts for `chars` (on a background thread).
fn load(ctx: &egui::Context, st: &Shared, chars: &[char]) {
    // One lookup per 128-character block is enough: a script's letters sit
    // together. The others of a block are not marked as looked up, so the
    // next text checks them again if the font found doesn't have them.
    let mut blocks = HashSet::new();
    let mut skipped = Vec::new();
    for &c in chars {
        if !blocks.insert(u32::from(c) >> 7) {
            skipped.push(c);
            continue;
        }
        let Some((path, index)) = font_for(c) else {
            continue;
        };
        let file = (path.clone(), index);
        // Taken here, before reading: two lookups at once read a file once.
        if !st.lock().is_ok_and(|mut s| s.files.insert(file.clone())) {
            continue;
        }
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                tracing::debug!(%e, path = %path.display(), "couldn't read a fallback font");
                continue;
            }
        };
        let mut data = FontData::from_owned(bytes);
        data.index = index;
        let name = format!("fallback:{}#{index}", path.display());
        let data = Arc::new(data);
        if let Ok(mut s) = st.lock() {
            s.added.push((name.clone(), data.clone()));
            // Texts checked before this font came may now draw; check again.
            s.seen.clear();
        }
        tracing::info!(font = %path.display(), "added a fallback font");
        add(ctx, name, &data);
    }
    if !skipped.is_empty()
        && let Ok(mut s) = st.lock()
    {
        for c in skipped {
            s.asked.remove(&c);
        }
        // Check the texts again: a skipped character still missing gets a
        // lookup of its own.
        s.seen.clear();
    }
    ctx.request_repaint();
}

/// Add one font behind every font of the text families.
fn add(ctx: &egui::Context, name: String, data: &FontData) {
    ctx.add_font(FontInsert {
        name,
        data: data.clone(),
        families: [FontFamily::Proportional, crate::theme::bold()]
            .into_iter()
            .map(|family| InsertFontFamily {
                family,
                priority: FontPriority::Lowest,
            })
            .collect(),
    });
}

/// `defs` (another UI font was chosen) with the fallback fonts found so far
/// behind its text families. They must go into the new definitions:
/// `Context::add_font` skips a font the current fonts already have, and the
/// new definitions then replace the current fonts, fallbacks and all.
pub fn with_found(ctx: &egui::Context, mut defs: egui::FontDefinitions) -> egui::FontDefinitions {
    let added = state(ctx)
        .lock()
        .map(|s| s.added.clone())
        .unwrap_or_default();
    for (name, data) in added {
        for family in [FontFamily::Proportional, crate::theme::bold()] {
            defs.families.entry(family).or_default().push(name.clone());
        }
        defs.font_data.insert(name, data);
    }
    defs
}

/// A font file on this system that has `c`, and its face index.
fn font_for(c: char) -> Option<(PathBuf, u32)> {
    #[cfg(windows)]
    return windows_font(c);
    #[cfg(all(unix, not(target_os = "macos")))]
    return fontconfig_font(c);
    #[allow(unreachable_code)]
    {
        let _ = c;
        None
    }
}

/// Ask fontconfig for the sans-serif font it prefers for `c`, and check that
/// the font it answers really has `c` (it answers its best match anyway).
#[cfg(all(unix, not(target_os = "macos")))]
fn fontconfig_font(c: char) -> Option<(PathBuf, u32)> {
    let pattern = format!("sans-serif:charset={:x}", u32::from(c));
    let out = std::process::Command::new("fc-match")
        .args(["-f", "%{file}\n%{index}\n%{charset}", &pattern])
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let mut lines = text.splitn(3, '\n');
    let file = lines.next().filter(|f| !f.is_empty())?;
    let index = lines.next()?.trim().parse().ok()?;
    charset_has(lines.next()?, c).then(|| (PathBuf::from(file), index))
}

/// Whether a fontconfig charset ("20-7e a0-17f 2010") has `c`.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
fn charset_has(charset: &str, c: char) -> bool {
    let c = u32::from(c);
    charset.split_whitespace().any(|r| {
        let (a, b) = r.split_once('-').unwrap_or((r, r));
        match (u32::from_str_radix(a, 16), u32::from_str_radix(b, 16)) {
            (Ok(a), Ok(b)) => (a..=b).contains(&c),
            _ => false,
        }
    })
}

/// The font Windows ships for the script of `c`, first one present.
#[cfg(windows)]
fn windows_font(c: char) -> Option<(PathBuf, u32)> {
    let dir = PathBuf::from(std::env::var_os("WINDIR")?).join("Fonts");
    windows_candidates(c)
        .iter()
        .map(|f| dir.join(f))
        .find(|p| p.is_file())
        .map(|p| (p, 0))
}

/// Windows font files for the script of `c`, best first.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_candidates(c: char) -> &'static [&'static str] {
    match u32::from(c) {
        0x0900..=0x0DFF => &["Nirmala.ttf", "Nirmala.ttc"],
        0x0E00..=0x0E7F => &["LeelawUI.ttf", "leelawad.ttf"],
        0x1200..=0x139F => &["ebrima.ttf"],
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => &["malgun.ttf"],
        0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF => {
            &["YuGothR.ttc", "msyh.ttc", "meiryo.ttc", "msgothic.ttc"]
        }
        0x2000..=0x2BFF | 0x1F000..=0x1FAFF => &["seguisym.ttf"],
        // Everything else, Hebrew, Arabic and Persian, Armenian and Georgian
        // included: Segoe UI has them.
        _ => &["segoeui.ttf"],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fontconfig_charsets_are_read() {
        let cs = "20-7e a0-17f 600-6ff fb50-fdff";
        assert!(charset_has(cs, 'a'));
        assert!(charset_has(cs, 'گ'));
        assert!(!charset_has(cs, '日'));
        assert!(!charset_has("", 'a'));
    }

    #[test]
    fn windows_has_a_font_for_each_common_script() {
        assert_eq!(windows_candidates('گ'), ["segoeui.ttf"]);
        assert_eq!(windows_candidates('日')[0], "YuGothR.ttc");
        assert_eq!(windows_candidates('한'), ["malgun.ttf"]);
        assert_eq!(windows_candidates('ก')[0], "LeelawUI.ttf");
    }

    #[test]
    fn invisible_marks_need_no_font() {
        assert!(invisible('\u{200C}'));
        assert!(invisible('\u{2067}'));
        assert!(!invisible('گ'));
    }

    #[test]
    fn fonts_found_stay_when_the_ui_font_changes() {
        let ctx = egui::Context::default();
        let name = "fallback:test#0".to_string();
        state(&ctx)
            .lock()
            .unwrap()
            .added
            .push((name.clone(), Arc::new(FontData::from_static(&[]))));
        let defs = with_found(&ctx, crate::theme::fonts(crate::theme::UiFont::default()));
        assert!(defs.font_data.contains_key(&name));
        for family in [FontFamily::Proportional, crate::theme::bold()] {
            assert_eq!(defs.families[&family].last(), Some(&name), "{family:?}");
        }
    }
}
