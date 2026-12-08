//! "The computer shuts down in 42 s" with Cancel (the default) and "now". Closing
//! the window cancels too: the safe answer when in doubt.

use std::time::Duration;

use egui::{Key, RichText, Ui};
use egui_phosphor::regular as icon;

use super::frame::{footer, heading, muted, pressed, size};
use super::{Act, Shared, Spec, Window, close_requested};
use crate::fmt;
use crate::theme;
use crate::widgets::controls::{self, Kind};

pub(super) const KEY: &str = "countdown";

/// Open while the host counts down; the app opens and closes it.
#[derive(Debug, Default)]
pub struct Countdown {
    /// The deadline the window last asked attention for.
    seen: Option<i64>,
}

impl Countdown {}

impl Window for Countdown {
    fn spec(&mut self, sh: &Shared) -> Option<Spec> {
        let c = sh.store.countdown.as_ref()?;
        Some(Spec::new(KEY, fmt::when_done(c.action), size::COUNTDOWN))
    }

    fn show(&mut self, ui: &mut Ui, sh: &Shared) -> Vec<Act> {
        let Some(c) = &sh.store.countdown else {
            return Vec::new();
        };
        let mut acts = vec![Act::RepaintAfter(Duration::from_millis(500))];
        if self.seen != Some(c.deadline_unix) {
            self.seen = Some(c.deadline_unix);
            acts.push(Act::Attention);
        }
        let left = (c.deadline_unix - jiff::Timestamp::now().as_second()).max(0);
        let pal = theme::palette(ui.ctx());
        let mut verdict: Option<bool> = None;
        if close_requested(ui) || pressed(ui, Key::Enter) {
            verdict = Some(false);
        }
        ui.spacing_mut().item_spacing.y = theme::SP1 + 2.0;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(icon::POWER)
                    .size(theme::ICON_TOOL + 2.0)
                    .color(pal.paused),
            );
            heading(ui, &format!("{} {left} s", fmt::countdown_lead(c.action)));
        });
        muted(ui, &format!("{}.", c.reason));
        footer(ui, |ui| {
            if controls::button(ui, "Cancel", Kind::Primary, true).clicked() {
                verdict = Some(false);
            }
            let now = format!("{} now", fmt::when_done(c.action));
            if controls::button(ui, &now, Kind::Secondary, true).clicked() {
                verdict = Some(true);
            }
        });
        acts.extend(verdict.map(Act::Countdown));
        acts
    }
}
