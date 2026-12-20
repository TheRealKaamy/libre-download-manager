//! Forms from a list of fields. A form edits a draft value `T`: each field
//! reaches into it with a small function (`|s| &mut s.max_total`), and one
//! function, [`draw`], draws the list. The window turns the draft into a patch
//! (what differs from the saved value) and saves it by its own rule ([`Save`]).

use std::ops::RangeInclusive;

use egui::{Align, Id, Key, Layout, RichText, Ui};

use super::controls;
use super::form;
use super::menu::{self, Lead};
use crate::theme;

/// When a window saves what was changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Save {
    /// Settings and queues: each change is saved at once. A text field counts
    /// as changed when you leave it or press Enter, not on each key.
    AtOnce,
    /// Dialogs that create or change a download: nothing is saved until OK,
    /// so text fields write to the draft as you type.
    OnOk,
}

/// The "i" text of a field.
#[derive(Debug)]
pub enum Info<T> {
    None,
    Text(&'static str),
    /// Depends on the draft (like the checksum's source).
    Of(fn(&T) -> String),
}

/// The control of a field: what it shows and edits.
#[derive(Debug)]
pub enum Control<T> {
    /// A check box; the field's label is the box's text.
    Check(fn(&mut T) -> &mut bool),
    /// A number in a spin box, with a few words after it.
    Number {
        value: fn(&mut T) -> &mut u32,
        range: RangeInclusive<u32>,
        unit: &'static str,
    },
    /// A check box and a number on one line: off is `None`. The label is the
    /// box's text; `off` is shown in the greyed spin box.
    Optional {
        value: fn(&mut T) -> &mut Option<u32>,
        off: u32,
        range: RangeInclusive<u32>,
        unit: &'static str,
    },
    /// A line of text. `required`: an empty field is never saved.
    Text {
        value: fn(&mut T) -> &mut String,
        hint: &'static str,
        required: bool,
    },
    /// One of a list, in a drop-down menu named `menu`. A line is drawn before
    /// item `split`.
    Choice {
        menu: &'static str,
        width: f32,
        names: fn(&T) -> Vec<String>,
        /// The item shown as picked, if any.
        picked: fn(&T) -> Option<usize>,
        /// The text on the closed menu.
        shown: fn(&T) -> String,
        pick: fn(&mut T, usize),
        split: Option<usize>,
    },
    /// Text that can't be changed.
    Fact(fn(&T) -> String),
    /// A heading over the fields after it.
    Group,
    /// Empty space.
    Space(f32),
}

/// One row of a form.
#[derive(Debug)]
pub struct Field<T> {
    pub label: &'static str,
    pub info: Info<T>,
    /// Whether the control can be used; `None`: always.
    pub when: Option<fn(&T) -> bool>,
    pub control: Control<T>,
}

impl<T> Field<T> {
    fn of(label: &'static str, control: Control<T>) -> Self {
        Self {
            label,
            info: Info::None,
            when: None,
            control,
        }
    }

    pub fn check(label: &'static str, value: fn(&mut T) -> &mut bool) -> Self {
        Self::of(label, Control::Check(value))
    }

    pub fn number(
        label: &'static str,
        value: fn(&mut T) -> &mut u32,
        range: RangeInclusive<u32>,
        unit: &'static str,
    ) -> Self {
        Self::of(label, Control::Number { value, range, unit })
    }

    pub fn optional(
        label: &'static str,
        value: fn(&mut T) -> &mut Option<u32>,
        off: u32,
        range: RangeInclusive<u32>,
        unit: &'static str,
    ) -> Self {
        Self::of(
            label,
            Control::Optional {
                value,
                off,
                range,
                unit,
            },
        )
    }

    pub fn text(label: &'static str, value: fn(&mut T) -> &mut String, hint: &'static str) -> Self {
        Self::of(
            label,
            Control::Text {
                value,
                hint,
                required: false,
            },
        )
    }

    pub fn fact(label: &'static str, value: fn(&T) -> String) -> Self {
        Self::of(label, Control::Fact(value))
    }

    pub fn group(label: &'static str) -> Self {
        Self::of(label, Control::Group)
    }

    pub fn space(h: f32) -> Self {
        Self::of("", Control::Space(h))
    }

    #[must_use]
    pub fn info(mut self, text: &'static str) -> Self {
        self.info = Info::Text(text);
        self
    }

    #[must_use]
    pub fn info_of(mut self, f: fn(&T) -> String) -> Self {
        self.info = Info::Of(f);
        self
    }

    #[must_use]
    pub fn when(mut self, f: fn(&T) -> bool) -> Self {
        self.when = Some(f);
        self
    }

    /// A text field that is never saved empty.
    #[must_use]
    pub fn required(mut self) -> Self {
        if let Control::Text { required, .. } = &mut self.control {
            *required = true;
        }
        self
    }
}

/// The id of the control of the field labelled `label` in the form `salt`
/// (to give it focus).
pub fn id(salt: impl std::hash::Hash + std::fmt::Debug, label: &str) -> Id {
    Id::new(("form", salt, label))
}

/// Draw `fields` over `t`. Controls only write to `t` when they are used.
pub fn draw<T>(
    ui: &mut Ui,
    salt: impl std::hash::Hash + std::fmt::Debug + Copy,
    save: Save,
    fields: &[Field<T>],
    t: &mut T,
) {
    for f in fields {
        let on = f.when.is_none_or(|w| w(t));
        let info = match &f.info {
            Info::None => None,
            Info::Text(s) => Some((*s).to_string()),
            Info::Of(g) => Some(g(t)),
        };
        let id = id(salt, f.label);
        match &f.control {
            Control::Check(value) => check(ui, f.label, info.as_deref(), on, value(t)),
            Control::Number { value, range, unit } => controls::row(ui, f.label, |ui| {
                let v = value(t);
                let mut n = (*v).clamp(*range.start(), *range.end());
                if form::spin(ui, id, &mut n, range.clone(), false, on) {
                    *v = n;
                }
                after(ui, unit, info.as_deref());
            }),
            Control::Optional {
                value,
                off,
                range,
                unit,
            } => optional(
                ui,
                id,
                f.label,
                info.as_deref(),
                on,
                value(t),
                *off,
                range,
                unit,
            ),
            Control::Text {
                value,
                hint,
                required,
            } => text(
                ui,
                id,
                f.label,
                info.as_deref(),
                on,
                (save, *required),
                hint,
                value(t),
            ),
            Control::Choice {
                menu,
                width,
                names,
                picked,
                shown,
                pick,
                split,
            } => {
                let (all, cur, label) = (names(t), picked(t), shown(t));
                let mut chosen = None;
                controls::row(ui, f.label, |ui| {
                    ui.add_enabled_ui(on, |ui| {
                        controls::dropdown(ui, menu, &label, *width, |ui| {
                            for (i, n) in all.iter().enumerate() {
                                if *split == Some(i) {
                                    menu::separator(ui);
                                }
                                if menu::item(ui, Lead::Radio(cur == Some(i)), n, None, true)
                                    .clicked()
                                    && cur != Some(i)
                                {
                                    chosen = Some(i);
                                }
                            }
                        });
                    });
                    if let Some(i) = &info {
                        form::info(ui, i);
                    }
                });
                if let Some(i) = chosen {
                    pick(t, i);
                }
            }
            Control::Fact(value) => controls::fact(ui, f.label, &value(t)),
            Control::Group => form::group(ui, f.label),
            Control::Space(h) => ui.add_space(*h),
        }
    }
}

/// The words after a number, then the "i".
fn after(ui: &mut Ui, unit: &str, info: Option<&str>) {
    if !unit.is_empty() {
        let pal = theme::palette(ui.ctx());
        ui.label(RichText::new(unit).color(pal.text2));
    }
    if let Some(i) = info {
        form::info(ui, i);
    }
}

fn check(ui: &mut Ui, label: &str, info: Option<&str>, on: bool, v: &mut bool) {
    let mut b = *v;
    let changed = match info {
        Some(i) => {
            ui.horizontal(|ui| {
                let c = ui
                    .add_enabled_ui(on, |ui| controls::checkbox(ui, &mut b, label).changed())
                    .inner;
                form::info(ui, i);
                c
            })
            .inner
        }
        None => {
            ui.add_enabled_ui(on, |ui| controls::checkbox(ui, &mut b, label).changed())
                .inner
        }
    };
    if changed {
        *v = b;
    }
}

#[expect(clippy::too_many_arguments, reason = "the parts of one field")]
fn optional(
    ui: &mut Ui,
    id: Id,
    label: &str,
    info: Option<&str>,
    on: bool,
    v: &mut Option<u32>,
    off: u32,
    range: &RangeInclusive<u32>,
    unit: &str,
) {
    let mut set = v.is_some();
    let mut n = v.unwrap_or(off).clamp(*range.start(), *range.end());
    let mut changed = false;
    form::line(ui, |ui| {
        ui.add_enabled_ui(on, |ui| {
            changed |= controls::checkbox(ui, &mut set, label).changed();
        });
        changed |= form::spin(ui, id, &mut n, range.clone(), false, on && set);
        after(ui, unit, info);
    });
    if changed {
        *v = set.then_some(n);
    }
}

#[expect(clippy::too_many_arguments, reason = "the parts of one field")]
fn text(
    ui: &mut Ui,
    id: Id,
    label: &str,
    info: Option<&str>,
    on: bool,
    (save, required): (Save, bool),
    hint: &str,
    v: &mut String,
) {
    let typing = Id::new(("typing", id));
    // Saved at once: what is typed waits here until you leave the field.
    let mut s = match save {
        Save::AtOnce => ui
            .data(|d| d.get_temp::<String>(typing))
            .unwrap_or_else(|| v.clone()),
        Save::OnOk => v.clone(),
    };
    let r = controls::row_with_id(ui, label, |ui, lid| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some(i) = info {
                form::info(ui, i);
            }
            ui.add_enabled_ui(on, |ui| {
                controls::field(ui, id, &mut s, hint).labelled_by(lid)
            })
            .inner
        })
        .inner
    });
    match save {
        Save::OnOk => {
            if r.changed() {
                *v = s;
            }
        }
        Save::AtOnce => {
            let done = r.lost_focus() || (r.has_focus() && ui.input(|i| i.key_pressed(Key::Enter)));
            if done {
                ui.data_mut(|d| d.remove::<String>(typing));
                let t = s.trim();
                if t != v.trim() && !(required && t.is_empty()) {
                    *v = t.to_string();
                }
            } else if r.has_focus() {
                ui.data_mut(|d| d.insert_temp(typing, s));
            } else {
                // The field lost its focus while it wasn't drawn (another tab
                // or page, the window closed): what was typed was never saved,
                // so show the saved value again instead of the old typing.
                ui.data_mut(|d| d.remove::<String>(typing));
            }
        }
    }
}
