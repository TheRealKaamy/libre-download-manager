//! "When done" actions: after one
//! download completes, after a queue drains, or after everything has finished,
//! exit rdm or shut down / sleep / hibernate the computer. Every action runs after a
//! cancelable countdown ([`Event::Countdown`]); a host without a power backend
//! (headless) refuses power actions.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use rdm_ipc::api::{CountdownView, ErrorCode, Event, ItemId, NoticeLevel, WhenDone};
use rdm_sched::actions::{ActionPlan, CompletionAction};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::host::{ApiResult, Host, err};

/// Runs a power action for real (`rdm-platform`); tests pass a recorder.
pub type PowerFn = Arc<dyn Fn(WhenDone) -> std::io::Result<()> + Send + Sync>;

/// Default countdown before an action runs.
pub const COUNTDOWN: Duration = Duration::from_secs(60);

/// How a countdown ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Cancel,
    RunNow,
}

#[derive(Default)]
pub(crate) struct After {
    /// One-shot actions after a download completes.
    items: HashMap<ItemId, WhenDone>,
    /// One-shot action after nothing runs any more.
    all: Option<WhenDone>,
    countdown: Option<(CountdownView, watch::Sender<Option<Verdict>>)>,
}

/// User-facing words for an action ("shut down the computer").
pub fn describe(a: WhenDone) -> &'static str {
    match a {
        WhenDone::Exit => "quit rdm",
        WhenDone::Sleep => "put the computer to sleep",
        WhenDone::Hibernate => "hibernate the computer",
        WhenDone::Shutdown | WhenDone::ForceShutdown => "shut down the computer",
    }
}

/// The queue's configured actions as one "when done" action plus the programs to
/// run (a power action wins over Exit).
pub(crate) fn from_plan(plan: &ActionPlan) -> (Option<WhenDone>, Vec<CompletionAction>) {
    let power = plan.power.as_ref().and_then(|(a, _)| match a {
        CompletionAction::Shutdown { force: true } => Some(WhenDone::ForceShutdown),
        CompletionAction::Shutdown { force: false } => Some(WhenDone::Shutdown),
        CompletionAction::Sleep => Some(WhenDone::Sleep),
        CompletionAction::Hibernate => Some(WhenDone::Hibernate),
        _ => None,
    });
    let exit = plan
        .immediate
        .iter()
        .any(|a| matches!(a, CompletionAction::ExitApp));
    let rest = plan
        .immediate
        .iter()
        .filter(|a| !matches!(a, CompletionAction::ExitApp))
        .cloned()
        .collect();
    (power.or(exit.then_some(WhenDone::Exit)), rest)
}

impl Host {
    pub(crate) fn when_done_of(&self, id: ItemId) -> Option<WhenDone> {
        self.after.lock().ok()?.items.get(&id).copied()
    }

    pub(crate) fn when_all_done(&self) -> Option<WhenDone> {
        self.after.lock().ok()?.all
    }

    pub(crate) fn countdown(&self) -> Option<CountdownView> {
        self.after
            .lock()
            .ok()?
            .countdown
            .as_ref()
            .map(|(v, _)| v.clone())
    }

    fn check_supported(&self, a: Option<WhenDone>) -> ApiResult<()> {
        if a.is_some_and(WhenDone::is_power) && self.cfg.power.is_none() {
            return Err(err(
                ErrorCode::Unsupported,
                "this rdm runs without a desktop session, so it doesn't sleep or shut down \
                 the computer",
            ));
        }
        Ok(())
    }

    /// `actions.set_when_done`.
    pub(crate) fn set_when_done(&self, id: Option<ItemId>, a: Option<WhenDone>) -> ApiResult<()> {
        self.check_supported(a)?;
        match id {
            Some(id) => {
                let it = self.item(id)?;
                if a.is_some() && it.status == rdm_catalog::queues::ItemStatus::Completed {
                    return Err(err(
                        ErrorCode::InvalidRequest,
                        "this download has already finished",
                    ));
                }
                if let Ok(mut s) = self.after.lock() {
                    match a {
                        Some(a) => s.items.insert(id, a),
                        None => s.items.remove(&id),
                    };
                }
                self.emit_item(id);
            }
            None => {
                if let Ok(mut s) = self.after.lock() {
                    s.all = a;
                }
                self.emit(Event::WhenAllDone(a));
            }
        }
        Ok(())
    }

    /// The download was removed from the list: forget its action.
    pub(crate) fn forget_when_done(&self, id: ItemId) {
        if let Ok(mut s) = self.after.lock() {
            s.items.remove(&id);
        }
    }

    /// Download `id` completed: its own action, if any.
    pub(crate) fn item_completed(self: &Arc<Self>, id: ItemId) {
        let a = self.after.lock().ok().and_then(|mut s| s.items.remove(&id));
        if let Some(a) = a {
            let name = self
                .item_view(id)
                .ok()
                .flatten()
                .map(|v| v.name)
                .unwrap_or_else(|| "The download".into());
            self.begin_countdown(a, format!("{name} finished"));
        }
    }

    /// Something stopped running: if nothing runs any more, the "when all
    /// downloads finish" action starts.
    pub(crate) fn check_all_done(self: &Arc<Self>) {
        if !self.manager.handles().is_empty() || self.any_session() {
            return;
        }
        let a = self.after.lock().ok().and_then(|mut s| s.all.take());
        if let Some(a) = a {
            self.emit(Event::WhenAllDone(None));
            self.begin_countdown(a, "All downloads finished".into());
        }
    }

    /// A queue drained by itself: run its programs and its action.
    pub(crate) fn queue_finished(self: &Arc<Self>, queue_name: &str, plan: &ActionPlan) {
        let (action, rest) = from_plan(plan);
        for a in rest {
            match a {
                CompletionAction::RunProgram { program, args } => {
                    info!(program = %program.display(), "queue finished: running program");
                    if let Err(e) = rdm_sched::actions::run_program(&program, &args, None) {
                        self.emit(Event::Notice {
                            level: NoticeLevel::Error,
                            text: format!("Couldn't run {}: {e}", program.display()),
                            item: None,
                        });
                    }
                }
                other => warn!(?other, "queue completion action not supported here"),
            }
        }
        if let Some(a) = action {
            if self.check_supported(Some(a)).is_err() {
                self.emit(Event::Notice {
                    level: NoticeLevel::Warning,
                    text: format!(
                        "{queue_name} finished. rdm runs without a desktop session, so it \
                         didn't {}.",
                        describe(a)
                    ),
                    item: None,
                });
                return;
            }
            self.begin_countdown(a, format!("{queue_name} finished"));
        }
    }

    /// Announce `a` and run it when the countdown ends unless cancelled. A second
    /// action while one counts down is dropped (the first one stands).
    pub(crate) fn begin_countdown(self: &Arc<Self>, a: WhenDone, reason: String) {
        if a.is_power() && self.cfg.power.is_none() {
            return;
        }
        let grace = self.cfg.countdown;
        let deadline_unix = jiff::Timestamp::now().as_second() + grace.as_secs() as i64;
        let view = CountdownView {
            action: a,
            reason,
            deadline_unix,
        };
        let (tx, mut rx) = watch::channel(None);
        {
            let Ok(mut s) = self.after.lock() else {
                return;
            };
            if s.countdown.is_some() {
                info!(?a, "a countdown is already running; this action is dropped");
                return;
            }
            s.countdown = Some((view.clone(), tx));
        }
        info!(?a, reason = %view.reason, "countdown started");
        self.emit(Event::Countdown(view));
        let me = self.clone();
        tokio::spawn(async move {
            let verdict = tokio::select! {
                _ = tokio::time::sleep(grace) => Verdict::RunNow,
                r = rx.wait_for(Option::is_some) => match r {
                    Ok(v) => (*v).unwrap_or(Verdict::Cancel),
                    Err(_) => Verdict::Cancel,
                },
            };
            if let Ok(mut s) = me.after.lock() {
                s.countdown = None;
            }
            me.emit(Event::CountdownCancelled);
            if verdict == Verdict::RunNow {
                me.run_when_done(a).await;
            } else {
                info!(?a, "countdown cancelled");
            }
        });
    }

    /// `actions.cancel_countdown` / `actions.run_countdown_now`.
    pub(crate) fn end_countdown(&self, run_now: bool) {
        if let Ok(s) = self.after.lock()
            && let Some((_, tx)) = &s.countdown
        {
            let _ = tx.send(Some(if run_now {
                Verdict::RunNow
            } else {
                Verdict::Cancel
            }));
        }
    }

    async fn run_when_done(self: &Arc<Self>, a: WhenDone) {
        if a == WhenDone::Exit {
            self.request_quit();
            return;
        }
        let Some(power) = self.cfg.power.clone() else {
            return;
        };
        if matches!(a, WhenDone::Shutdown | WhenDone::ForceShutdown) {
            // Everything saved before the machine goes down.
            self.pause_everything().await;
        }
        info!(?a, "running the power action");
        let r = tokio::task::spawn_blocking(move || power(a)).await;
        let e = match r {
            Ok(Ok(())) => return,
            Ok(Err(e)) => e.to_string(),
            Err(e) => e.to_string(),
        };
        warn!(?a, %e, "power action failed");
        self.emit(Event::Notice {
            level: NoticeLevel::Error,
            text: format!("Couldn't {}: {e}", describe(a)),
            item: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The forms the GUI writes into a queue's actions (queues_win.rs).
    #[test]
    fn gui_action_json_is_the_sched_form() {
        let v: Vec<CompletionAction> = serde_json::from_value(serde_json::json!([
            {"kind": "exit_app"},
            {"kind": "sleep"},
            {"kind": "hibernate"},
            {"kind": "shutdown", "force": false},
            {"kind": "shutdown", "force": true},
            {"kind": "run_program", "program": "av", "args": []},
        ]))
        .unwrap();
        assert_eq!(v[4], CompletionAction::Shutdown { force: true });
    }

    #[test]
    fn power_wins_over_exit_and_programs_stay() {
        let plan = rdm_sched::actions::plan(&[
            CompletionAction::ExitApp,
            CompletionAction::RunProgram {
                program: "x".into(),
                args: vec![],
            },
            CompletionAction::Shutdown { force: true },
        ]);
        let (a, rest) = from_plan(&plan);
        assert_eq!(a, Some(WhenDone::ForceShutdown));
        assert_eq!(rest.len(), 1);
        let (a, _) = from_plan(&rdm_sched::actions::plan(&[CompletionAction::ExitApp]));
        assert_eq!(a, Some(WhenDone::Exit));
    }
}
