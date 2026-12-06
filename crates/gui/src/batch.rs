//! Batch download: many addresses at once, either from a
//! template with a `*` placeholder and a range (`part*.rar`, 01–16 or a–z), or from
//! pasted text (any number of links). One review list with check boxes, then one
//! folder and queue for all of them.

use std::path::PathBuf;
use std::sync::mpsc;

use egui::{Key, RichText, Ui, vec2};
use egui_phosphor::regular as icon;
use rdm_ipc::api::{AddRequest, QueueId, Request};

use crate::app::{Pending, RdmApp};
use crate::dialogs::{Spec, close_requested, footer, muted, pick_folder, pressed};
use crate::theme;
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;
use crate::widgets::menu::{self, Lead};

/// More than this is almost certainly a typo in the range.
pub const MAX_ADDRESSES: usize = 10_000;

/// Why a template doesn't expand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchError {
    NoPlaceholder,
    BadRange,
    TooMany(usize),
}

impl std::fmt::Display for BatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPlaceholder => write!(f, "Put a * where the number or letter goes."),
            Self::BadRange => write!(
                f,
                "From and To must both be numbers (like 1 and 16, or 01 and 16) or both \
                 single letters (like a and z)."
            ),
            Self::TooMany(n) => write!(f, "That makes {n} addresses; the most is {MAX_ADDRESSES}."),
        }
    }
}

/// The values a range stands for, as text. Numbers are zero-padded to the
/// longer bound when either bound is written with a leading zero (`01`-`16`
/// gives `01`, `02` and so on); `step` is at least 1; a range may count down
/// (`16`-`1`).
pub fn range(from: &str, to: &str, step: u32) -> Result<Vec<String>, BatchError> {
    let (from, to) = (from.trim(), to.trim());
    let step = u64::from(step.max(1));
    let digits = |s: &str| !s.is_empty() && s.len() <= 18 && s.bytes().all(|b| b.is_ascii_digit());
    let count = |a: u64, b: u64| a.abs_diff(b) / step + 1;
    if digits(from) && digits(to) {
        let (a, b) = (
            from.parse::<u64>().map_err(|_| BatchError::BadRange)?,
            to.parse::<u64>().map_err(|_| BatchError::BadRange)?,
        );
        let n = count(a, b);
        if n > MAX_ADDRESSES as u64 {
            return Err(BatchError::TooMany(
                usize::try_from(n).unwrap_or(usize::MAX),
            ));
        }
        let padded = |s: &str| s.len() > 1 && s.starts_with('0');
        let width = if padded(from) || padded(to) {
            from.len().max(to.len())
        } else {
            0
        };
        let down = a > b;
        return Ok((0..n)
            .map(|i| {
                let v = if down { a - i * step } else { a + i * step };
                format!("{v:0width$}")
            })
            .collect());
    }
    let letter = |s: &str| {
        let mut c = s.chars();
        match (c.next(), c.next()) {
            (Some(ch), None) if ch.is_ascii_alphabetic() => Some(ch),
            _ => None,
        }
    };
    if let (Some(a), Some(b)) = (letter(from), letter(to))
        && a.is_ascii_lowercase() == b.is_ascii_lowercase()
    {
        let (a, b) = (a as u8, b as u8);
        let n = count(u64::from(a), u64::from(b));
        let down = a > b;
        return Ok((0..n)
            .map(|i| {
                let i = i * step;
                let v = if down {
                    u64::from(a) - i
                } else {
                    u64::from(a) + i
                };
                char::from(v as u8).to_string()
            })
            .collect());
    }
    Err(BatchError::BadRange)
}

/// The addresses a template makes: every `*` replaced by each value of the range.
pub fn expand(template: &str, from: &str, to: &str, step: u32) -> Result<Vec<String>, BatchError> {
    let t = template.trim();
    if !t.contains('*') {
        return Err(BatchError::NoPlaceholder);
    }
    Ok(range(from, to, step)?
        .into_iter()
        .map(|v| t.replace('*', &v))
        .collect())
}

/// Web addresses in pasted text (one per line, or separated by spaces), in order,
/// without repeats. Quotes and angle brackets around them are dropped.
pub fn links_in(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in text.split(|c: char| c.is_whitespace() || c == '"' || c == '<' || c == '>') {
        let w = w.trim_matches(|c: char| matches!(c, '\'' | ',' | ';' | '(' | ')'));
        if (w.starts_with("http://") || w.starts_with("https://"))
            && w.len() > 8
            && !out.iter().any(|x| x == w)
        {
            out.push(w.to_string());
        }
    }
    out
}

/// Where the addresses come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Template,
    Pasted,
}

#[derive(Debug)]
pub struct Batch {
    pub source: Source,
    pub template: String,
    pub from: String,
    pub to: String,
    pub step: u32,
    pub pasted: String,
    /// Empty: each file's category folder, else the default folder.
    pub dest_dir: String,
    /// `None`: not in a queue.
    pub queue: Option<QueueId>,
    pub start: bool,
    /// The list as last generated, with check marks.
    pub list: Vec<(String, bool)>,
    /// Inputs the list was generated from.
    made_from: Option<(Source, String, String, String, u32, String)>,
    pub error: Option<String>,
    /// Adds sent and not answered yet.
    pub waiting: usize,
    pub added: usize,
    pub skipped: usize,
    pub failed: Vec<String>,
    picking: Option<mpsc::Receiver<Option<PathBuf>>>,
    focused: bool,
}

impl Batch {
    pub fn new(queue: Option<QueueId>) -> Self {
        Self {
            source: Source::Template,
            template: String::new(),
            from: "1".into(),
            to: "10".into(),
            step: 1,
            pasted: String::new(),
            dest_dir: String::new(),
            queue,
            start: false,
            list: Vec::new(),
            made_from: None,
            error: None,
            waiting: 0,
            added: 0,
            skipped: 0,
            failed: Vec::new(),
            picking: None,
            focused: false,
        }
    }

    /// Opened with pasted links.
    pub fn from_links(text: &str, queue: Option<QueueId>) -> Self {
        Self {
            source: Source::Pasted,
            pasted: text.trim().to_string(),
            ..Self::new(queue)
        }
    }

    /// Regenerate the list when an input changed; keeps check marks of addresses
    /// that are still there.
    fn refresh(&mut self) {
        let key = (
            self.source,
            self.template.clone(),
            self.from.clone(),
            self.to.clone(),
            self.step,
            self.pasted.clone(),
        );
        if self.made_from.as_ref() == Some(&key) {
            return;
        }
        self.made_from = Some(key);
        let made = match self.source {
            Source::Template if self.template.trim().is_empty() => Ok(Vec::new()),
            Source::Template => expand(&self.template, &self.from, &self.to, self.step),
            Source::Pasted => Ok(links_in(&self.pasted)),
        };
        match made {
            Ok(urls) => {
                let old = std::mem::take(&mut self.list);
                self.list = urls
                    .into_iter()
                    .map(|u| {
                        let on = old.iter().find(|(x, _)| *x == u).is_none_or(|(_, on)| *on);
                        (u, on)
                    })
                    .collect();
                self.error = None;
            }
            Err(e) => {
                self.list.clear();
                self.error = Some(e.to_string());
            }
        }
    }

    pub fn chosen(&self) -> Vec<String> {
        self.list
            .iter()
            .filter(|(_, on)| *on)
            .map(|(u, _)| u.clone())
            .collect()
    }
}

/// The window's size (logical px); the height fits the content.
const SIZE: (f32, f32) = (680.0, 560.0);
/// Height of the review list.
const LIST_H: f32 = 200.0;

impl RdmApp {
    pub(crate) fn open_batch(&mut self, links: Option<&str>) {
        let queue = self.default_batch_queue();
        match (&mut self.batch, links) {
            (Some(b), Some(t)) => {
                b.source = Source::Pasted;
                b.pasted = t.trim().to_string();
            }
            (Some(_), None) => {}
            (None, Some(t)) => self.batch = Some(Batch::from_links(t, queue)),
            (None, None) => self.batch = Some(Batch::new(queue)),
        }
        self.focus_dialog("batch");
    }

    /// The queue the user is looking at, else the main queue.
    fn default_batch_queue(&self) -> Option<QueueId> {
        match self.store.view() {
            crate::store::View::Queue(q) => Some(*q),
            _ => self
                .store
                .queues
                .iter()
                .find(|q| q.builtin && q.name == "main")
                .map(|q| q.id),
        }
    }

    /// One add of a batch was answered.
    pub(crate) fn batch_reply(&mut self, outcome: Result<bool, String>) {
        let Some(b) = self.batch.as_mut() else {
            return;
        };
        b.waiting = b.waiting.saturating_sub(1);
        match outcome {
            Ok(true) => b.added += 1,
            Ok(false) => b.skipped += 1,
            Err(e) => b.failed.push(e),
        }
        if b.waiting > 0 {
            return;
        }
        let (added, skipped, failed) = (b.added, b.skipped, b.failed.clone());
        let start_queue = b.start.then_some(b.queue).flatten();
        if failed.is_empty() {
            self.batch = None;
        } else if let Some(b) = self.batch.as_mut() {
            b.error = Some(format!(
                "{} couldn't be added: {}",
                failed.len(),
                failed.first().cloned().unwrap_or_default()
            ));
            b.added = 0;
            b.skipped = 0;
            b.failed.clear();
        }
        if added > 0
            && let Some(id) = start_queue
        {
            self.request(
                Request::StartQueue { id },
                Pending::Other("Couldn't start the queue"),
            );
        }
        let mut text = format!(
            "Added {added} download{}",
            if added == 1 { "" } else { "s" }
        );
        if skipped > 0 {
            text.push_str(&format!(" ({skipped} already in the list)"));
        }
        self.notify(rdm_ipc::api::NoticeLevel::Info, text);
    }

    pub(crate) fn batch_dialog(&mut self, ctx: &egui::Context, inline: &mut Option<&mut Ui>) {
        let spec = Spec::new("batch", "Add many downloads", SIZE);
        let queues: Vec<(QueueId, String)> = self
            .store
            .queues
            .iter()
            .filter(|q| q.kind == rdm_ipc::api::QueueKind::Download)
            .map(|q| (q.id, crate::sidebar::display_queue_name(&q.name)))
            .collect();
        let repaint = ctx.clone();
        self.window(ctx, inline, spec, |app, ui| {
            let Some(b) = app.batch.as_mut() else {
                return;
            };
            if let Some(rx) = &b.picking
                && let Ok(pick) = rx.try_recv()
            {
                if let Some(p) = pick {
                    b.dest_dir = p.to_string_lossy().into_owned();
                }
                b.picking = None;
            }
            let pal = theme::palette(ui.ctx());
            let busy = b.waiting > 0;
            let mut cancel = close_requested(ui) && !busy;
            let mut add = false;
            ui.spacing_mut().item_spacing.y = theme::SP2;
            let mut tab = match b.source {
                Source::Template => 0,
                Source::Pasted => 1,
            };
            if form::tabs(
                ui,
                "batch-tabs",
                &mut tab,
                &["From a pattern", "Pasted links"],
            ) {
                b.focused = false;
            }
            b.source = if tab == 0 {
                Source::Template
            } else {
                Source::Pasted
            };
            ui.add_space(theme::SP1);
            match b.source {
                Source::Template => {
                    let r = controls::field_row(
                        ui,
                        "Address",
                        egui::Id::new("batch-template"),
                        &mut b.template,
                        "https://example.com/file.part*.rar",
                    );
                    if !b.focused {
                        b.focused = true;
                        r.request_focus();
                    }
                    form::hint(
                        ui,
                        controls::FACT_LABEL_W + theme::SP2,
                        "Put a * where the number or letter goes.",
                    );
                    controls::row(ui, "From", |ui| {
                        ui.spacing_mut().item_spacing.x = theme::SP2;
                        ui.allocate_ui(vec2(90.0, theme::CONTROL_H + 4.0), |ui| {
                            controls::field(ui, egui::Id::new("batch-from"), &mut b.from, "1")
                        });
                        ui.label(RichText::new("to").color(pal.text2));
                        ui.allocate_ui(vec2(90.0, theme::CONTROL_H + 4.0), |ui| {
                            controls::field(ui, egui::Id::new("batch-to"), &mut b.to, "16")
                        });
                        ui.add_space(theme::SP3);
                        ui.label(RichText::new("every").color(pal.text2));
                        form::spin(
                            ui,
                            egui::Id::new("batch-step"),
                            &mut b.step,
                            1..=1000,
                            false,
                            true,
                        );
                    });
                    form::hint(
                        ui,
                        controls::FACT_LABEL_W + theme::SP2,
                        "Numbers or letters. Write 01 to 16 for two digits (01, 02, …).",
                    );
                }
                Source::Pasted => {
                    controls::row(ui, "Links", |ui| {
                        let r = ui.add_sized(
                            vec2(ui.available_width(), 84.0),
                            egui::TextEdit::multiline(&mut b.pasted)
                                .id(egui::Id::new("batch-pasted"))
                                .hint_text("Paste links here, one per line")
                                .font(egui::TextStyle::Monospace),
                        );
                        if !b.focused {
                            b.focused = true;
                            r.request_focus();
                        }
                    });
                }
            }
            b.refresh();

            // -- review list ------------------------------------------------------
            ui.add_space(theme::SP1);
            let n = b.list.len();
            let chosen = b.list.iter().filter(|(_, on)| *on).count();
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if n == 0 {
                        "No addresses yet".to_string()
                    } else {
                        format!("{chosen} of {n} addresses")
                    })
                    .font(theme::font_bold(theme::BODY)),
                );
                if n > 0 {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if controls::flat_button(ui, icon::SQUARE, "None").clicked() {
                            b.list.iter_mut().for_each(|(_, on)| *on = false);
                        }
                        if controls::flat_button(ui, icon::CHECK_SQUARE, "All").clicked() {
                            b.list.iter_mut().for_each(|(_, on)| *on = true);
                        }
                    });
                }
            });
            let frame = egui::Frame::NONE
                .fill(pal.bg_sunken)
                .corner_radius(egui::CornerRadius::same(theme::RADIUS_CONTROL))
                .inner_margin(egui::Margin::same(theme::SP2 as i8));
            frame.show(ui, |ui| {
                ui.set_min_size(vec2(ui.available_width(), LIST_H));
                ui.set_max_height(LIST_H);
                if let Some(e) = &b.error {
                    controls::message(ui, icon::WARNING_CIRCLE, e, pal.error);
                } else if n == 0 {
                    muted(
                        ui,
                        match b.source {
                            Source::Template => "The addresses appear here as you type.",
                            Source::Pasted => "The links you paste appear here.",
                        },
                    );
                } else {
                    let row_h = 24.0;
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .max_height(LIST_H)
                        .show_rows(ui, row_h, n, |ui, rows| {
                            for i in rows {
                                let (u, on) = &mut b.list[i];
                                let label = u.clone();
                                controls::checkbox(ui, on, &label);
                            }
                        });
                }
            });

            // -- where ------------------------------------------------------------
            ui.add_space(theme::SP2);
            let picking = b.picking.is_some();
            let (_, browse) = form::folder_row(
                ui,
                "Save to",
                egui::Id::new("batch-dir"),
                &mut b.dest_dir,
                "Category folder, else the default folder",
                !picking,
            );
            if browse {
                b.picking = Some(pick_folder(&repaint, b.dest_dir.trim()));
            }
            let current = b
                .queue
                .and_then(|q| queues.iter().find(|(id, _)| *id == q))
                .map_or("No queue".to_string(), |(_, n)| n.clone());
            controls::row(ui, "Queue", |ui| {
                controls::dropdown(ui, "Queue", &current, 240.0, |ui| {
                    if menu::item(ui, Lead::Radio(b.queue.is_none()), "No queue", None, true)
                        .clicked()
                    {
                        b.queue = None;
                    }
                    for (id, name) in &queues {
                        if menu::item(ui, Lead::Radio(b.queue == Some(*id)), name, None, true)
                            .clicked()
                        {
                            b.queue = Some(*id);
                        }
                    }
                });
                ui.add_space(theme::SP3);
                controls::checkbox(
                    ui,
                    &mut b.start,
                    if b.queue.is_some() {
                        "Start the queue"
                    } else {
                        "Start now"
                    },
                );
            });
            let can_add = chosen > 0 && !busy;
            footer(ui, |ui| {
                let label = if busy {
                    "Adding…".to_string()
                } else {
                    format!("Add {chosen}")
                };
                if controls::button(ui, &label, Kind::Primary, can_add).clicked() {
                    add = true;
                }
                if controls::button(ui, "Cancel", Kind::Secondary, !busy).clicked() {
                    cancel = true;
                }
            });
            if can_add && pressed(ui, Key::Enter) && ui.ctx().memory(|m| m.focused().is_none()) {
                add = true;
            }
            if cancel {
                app.batch = None;
            } else if add {
                app.send_batch();
            }
        });
    }

    fn send_batch(&mut self) {
        let Some(b) = self.batch.as_mut() else {
            return;
        };
        let urls = b.chosen();
        b.waiting = urls.len();
        b.added = 0;
        b.skipped = 0;
        b.failed.clear();
        b.error = None;
        let dest_dir = Some(b.dest_dir.trim().to_string()).filter(|d| !d.is_empty());
        let (queue, start) = (b.queue, b.start);
        for url in urls {
            let req = AddRequest {
                url,
                dest_dir: dest_dir.clone(),
                queue,
                // In a queue the queue starts them (in order, at its pace).
                start: start && queue.is_none(),
                ..AddRequest::default()
            };
            self.request(Request::Add(req), Pending::BatchAdd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_pad_when_written_with_a_leading_zero() {
        assert_eq!(range("1", "3", 1).unwrap(), ["1", "2", "3"]);
        assert_eq!(range("01", "3", 1).unwrap(), ["01", "02", "03"]);
        assert_eq!(range("8", "010", 1).unwrap(), ["008", "009", "010"]);
        assert_eq!(range("001", "100", 1).unwrap().len(), 100);
        assert_eq!(
            range("0", "2", 1).unwrap(),
            ["0", "1", "2"],
            "a lone 0 isn't padding"
        );
    }

    #[test]
    fn steps_and_counting_down() {
        assert_eq!(range("0", "10", 5).unwrap(), ["0", "5", "10"]);
        assert_eq!(range("0", "9", 5).unwrap(), ["0", "5"]);
        assert_eq!(range("3", "1", 1).unwrap(), ["3", "2", "1"]);
        assert_eq!(range("5", "5", 1).unwrap(), ["5"]);
    }

    #[test]
    fn letters_keep_their_case() {
        assert_eq!(range("a", "c", 1).unwrap(), ["a", "b", "c"]);
        assert_eq!(range("X", "Z", 1).unwrap(), ["X", "Y", "Z"]);
        assert_eq!(range("z", "x", 1).unwrap(), ["z", "y", "x"]);
        assert_eq!(range("a", "Z", 1), Err(BatchError::BadRange));
        assert_eq!(range("a", "3", 1), Err(BatchError::BadRange));
        assert_eq!(range("ab", "c", 1), Err(BatchError::BadRange));
        assert_eq!(range("", "3", 1), Err(BatchError::BadRange));
    }

    #[test]
    fn templates_expand_every_star() {
        assert_eq!(
            expand("http://h/f.part*.rar", "01", "03", 1).unwrap(),
            [
                "http://h/f.part01.rar",
                "http://h/f.part02.rar",
                "http://h/f.part03.rar"
            ]
        );
        assert_eq!(
            expand("http://h/s*/e*.mp4", "1", "2", 1).unwrap(),
            ["http://h/s1/e1.mp4", "http://h/s2/e2.mp4"]
        );
        assert_eq!(
            expand("http://h/f.zip", "1", "2", 1),
            Err(BatchError::NoPlaceholder)
        );
    }

    #[test]
    fn huge_ranges_are_refused() {
        assert!(matches!(
            range("1", "99999999", 1),
            Err(BatchError::TooMany(99_999_999))
        ));
        assert_eq!(range("1", "10000", 1).unwrap().len(), MAX_ADDRESSES);
    }

    #[test]
    fn pasted_text_yields_each_link_once() {
        let t = "Part 1: https://h/a.part1.rar\n\
                 https://h/a.part2.rar, \"https://h/a.part3.rar\"\n\
                 <https://h/a.part1.rar> not-a-link ftp://x/y http://";
        assert_eq!(
            links_in(t),
            [
                "https://h/a.part1.rar",
                "https://h/a.part2.rar",
                "https://h/a.part3.rar"
            ]
        );
    }
}
