//! The Settings page of a queue: name, how many at once, retries, when done.

use egui::Ui;
use ldm_ipc::api::{QueueKind, QueuePatch, QueueReq, QueueView};
use ldm_model::actions::when_done_of;
use ldm_model::queue_display_name;

use super::when_done_tip;
use crate::app::Action;
use crate::store::Holder;
use crate::widgets::binder::{self, Field, Save};
use crate::widgets::controls::{self, Kind};
use crate::win::{Act, QueuesWin, Shared};
use crate::{fmt, theme};

impl QueuesWin {
    pub(super) fn settings_page(
        &mut self,
        ui: &mut Ui,
        q: &QueueView,
        sh: &Shared,
        acts: &mut Vec<Act>,
    ) {
        ui.spacing_mut().item_spacing.y = theme::SP2;
        let before = QueueForm::of(q, sh);
        let mut d = before.clone();
        binder::draw(ui, q.id, Save::AtOnce, &queue_fields(q.builtin), &mut d);
        if self.focus_name {
            self.focus_name = false;
            ui.memory_mut(|m| m.request_focus(binder::id(q.id, "Name")));
        }
        let patch = QueuePatch {
            name: (d.name != before.name).then(|| d.name.clone()),
            max_parallel: (d.max_parallel != before.max_parallel).then_some(d.max_parallel),
            retry_cap: (d.retry_cap != before.retry_cap).then_some(d.retry_cap),
            ..QueuePatch::default()
        };
        if patch != QueuePatch::default() {
            acts.push(Act::PatchQueue(q.id, patch));
        }
        if d.finish != before.finish {
            let a = fmt::WHEN_DONE_CHOICES[d.finish].0;
            acts.push(Act::Do(Action::SetWhenDone(Holder::Queue(q.id), a)));
        }

        let mut delete = false;
        if !q.builtin {
            ui.add_space(theme::SP4);
            if self.confirm_delete {
                ui.horizontal(|ui| {
                    ui.label(format!(
                        "Delete {}? Its downloads stay in your list.",
                        q.name
                    ));
                });
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = theme::SP2;
                    if controls::button(ui, "Delete queue", Kind::Danger, true).clicked() {
                        delete = true;
                    }
                    if controls::button(ui, "Keep it", Kind::Secondary, true).clicked() {
                        self.confirm_delete = false;
                    }
                });
            } else if controls::button(ui, "Delete queue...", Kind::Secondary, true).clicked() {
                self.confirm_delete = true;
            }
        }
        if delete {
            self.confirm_delete = false;
            acts.push(Act::Send(QueueReq::Delete { id: q.id }.into()));
        }
    }
}

/// What the Settings page of a queue shows and edits.
#[derive(Debug, Clone)]
struct QueueForm {
    name: String,
    sync: bool,
    max_parallel: u32,
    retry_cap: Option<u32>,
    /// Index in [`fmt::WHEN_DONE_CHOICES`].
    finish: usize,
    /// The "i" of When done: it says what is set elsewhere.
    tip: String,
}

impl QueueForm {
    fn of(q: &QueueView, sh: &Shared) -> Self {
        let finish = when_done_of(&q.actions);
        Self {
            name: q.name.clone(),
            sync: q.kind == QueueKind::Sync,
            max_parallel: q.max_parallel,
            retry_cap: q.retry_cap,
            finish: fmt::WHEN_DONE_CHOICES
                .iter()
                .position(|(a, _)| *a == finish)
                .unwrap_or(0),
            tip: when_done_tip(sh.store.armed(), Holder::Queue(q.id)),
        }
    }
}

fn queue_fields(builtin: bool) -> Vec<Field<QueueForm>> {
    type F = Field<QueueForm>;
    let name = if builtin {
        F::fact("Name", |f| queue_display_name(&f.name).to_string())
    } else {
        F::text("Name", |f| &mut f.name, "queue name").required()
    };
    vec![
        name,
        F::fact("Kind", |f| {
            if f.sync {
                "Sync queue (checks finished files for updates)"
            } else {
                "Download queue"
            }
            .to_string()
        }),
        F::space(theme::SP2),
        F::number(
            "At once",
            |f| &mut f.max_parallel,
            1..=16,
            "downloads at the same time",
        ),
        F::space(theme::SP2),
        F::optional(
            "Give up on a file after",
            |f| &mut f.retry_cap,
            5,
            1..=99,
            "failed tries",
        )
        .info(
            "LDM stops trying a file after it fails this many times. If this is \
             off, LDM keeps trying: the file moves to the end of the queue and is \
             tried again later.",
        ),
        F::space(theme::SP2),
        F {
            label: "When done",
            info: binder::Info::Of(|f| f.tip.clone()),
            when: None,
            control: binder::Control::Choice {
                menu: "When the queue finishes",
                width: 280.0,
                names: |_| {
                    fmt::WHEN_DONE_CHOICES
                        .iter()
                        .map(|(_, l)| (*l).to_string())
                        .collect()
                },
                picked: |f| Some(f.finish),
                shown: |f| fmt::WHEN_DONE_CHOICES[f.finish].1.to_string(),
                pick: |f, i| f.finish = i,
                split: None,
            },
        },
    ]
}
