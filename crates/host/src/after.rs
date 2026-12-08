//! "When done" actions: after a queue finishes (a queue setting, kept for every
//! run) or after one download completes (one time), quit rdm, or shut down, sleep
//! or hibernate the computer.
//!
//! **One at a time**: at most one queue or download holds such
//! an action; setting one clears the others, so two of them can never contradict
//! each other (the GUI asks before moving it). Every action runs after a cancelable
//! countdown ([`Event::Countdown`]); a host without a power backend (headless)
//! refuses power actions.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rdm_ipc::api::{CountdownView, ErrorCode, Event, ItemId, NoticeLevel, WhenDone};
use rdm_sched::actions::{ActionPlan, CompletionAction};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::host::{ApiResult, Host, err};

/// Runs a batch's action on its first file (opens it or its folder, or runs a
/// program).
pub type GroupFn =
    Arc<dyn Fn(&rdm_ipc::api::GroupAction, &Path) -> std::io::Result<()> + Send + Sync>;

/// Runs a power action for real (`rdm-platform`); tests pass a recorder.
pub type PowerFn = Arc<dyn Fn(WhenDone) -> std::io::Result<()> + Send + Sync>;

/// Settings key: the download that holds a "when done" action, saved so it
/// survives a restart (`[[id, action]]`; at most one entry by the one-at-a-time rule).
pub(crate) const ITEM_WHEN_DONE_KEY: &str = "when_done.items";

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
    /// One-shot actions after a download completes (at most one entry).
    items: HashMap<ItemId, WhenDone>,
    countdown: Option<(CountdownView, watch::Sender<Option<Verdict>>)>,
}

/// Queue completion kinds that are "when done" actions (the one-at-a-time ones).
const EXCLUSIVE_KINDS: [&str; 4] = ["shutdown", "sleep", "hibernate", "exit_app"];

/// True when a queue's actions JSON holds a power or exit action.
pub(crate) fn has_exclusive(actions_json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(actions_json)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .is_some_and(|a| {
            a.iter().any(|x| {
                x.get("kind")
                    .and_then(|k| k.as_str())
                    .is_some_and(|k| EXCLUSIVE_KINDS.contains(&k))
            })
        })
}

/// The actions JSON without power/exit actions (programs to run stay).
fn without_exclusive(actions_json: &str) -> String {
    let v: Vec<serde_json::Value> = serde_json::from_str(actions_json).unwrap_or_default();
    let kept: Vec<serde_json::Value> = v
        .into_iter()
        .filter(|x| {
            !x.get("kind")
                .and_then(|k| k.as_str())
                .is_some_and(|k| EXCLUSIVE_KINDS.contains(&k))
        })
        .collect();
    serde_json::Value::Array(kept).to_string()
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
    /// Save the per-download actions (call after every change).
    fn save_item_actions(&self) {
        let list: Vec<(ItemId, WhenDone)> = match self.after.lock() {
            Ok(s) => s.items.iter().map(|(i, a)| (*i, *a)).collect(),
            Err(_) => return,
        };
        if let Err(e) = self.catalog().set_setting(ITEM_WHEN_DONE_KEY, &list) {
            warn!(%e, "could not save the download's \"when done\" action");
        }
    }

    /// At start: bring back the saved per-download action, if its download is
    /// still in the list and not finished.
    pub(crate) fn load_item_actions(&self) {
        let list: Vec<(ItemId, WhenDone)> = self
            .catalog()
            .setting(ITEM_WHEN_DONE_KEY)
            .ok()
            .flatten()
            .unwrap_or_default();
        let keep: Vec<(ItemId, WhenDone)> = list
            .into_iter()
            .filter(|(id, _)| {
                self.catalog()
                    .item(*id)
                    .ok()
                    .flatten()
                    .is_some_and(|it| it.status != rdm_catalog::queues::ItemStatus::Completed)
            })
            .collect();
        if let Ok(mut s) = self.after.lock() {
            s.items = keep.into_iter().collect();
        }
        self.save_item_actions();
    }

    pub(crate) fn when_done_of(&self, id: ItemId) -> Option<WhenDone> {
        self.after.lock().ok()?.items.get(&id).copied()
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

    pub(crate) fn check_supported_pub(&self, a: Option<WhenDone>) -> ApiResult<()> {
        self.check_supported(a)
    }

    /// `actions.set_when_done`: the download's one-shot action. Setting one takes it
    /// away from any other download or queue.
    pub(crate) fn set_when_done(&self, id: ItemId, a: Option<WhenDone>) -> ApiResult<()> {
        self.check_supported(a)?;
        let it = self.item(id)?;
        if a.is_some() && it.status == rdm_catalog::queues::ItemStatus::Completed {
            return Err(err(
                ErrorCode::InvalidRequest,
                "this download has already finished",
            ));
        }
        if a.is_some() {
            self.clear_when_done_except(Some(id), None);
        }
        if let Ok(mut s) = self.after.lock() {
            match a {
                Some(a) => s.items.insert(id, a),
                None => s.items.remove(&id),
            };
        }
        self.save_item_actions();
        self.emit_item(id);
        Ok(())
    }

    /// Take the "when done" action away from every download except `keep_item` and
    /// every queue except `keep_queue` (the one-at-a-time rule).
    pub(crate) fn clear_when_done_except(
        &self,
        keep_item: Option<ItemId>,
        keep_queue: Option<rdm_ipc::api::QueueId>,
    ) {
        let cleared: Vec<ItemId> = match self.after.lock() {
            Ok(mut s) => {
                let ids: Vec<ItemId> = s
                    .items
                    .keys()
                    .copied()
                    .filter(|i| Some(*i) != keep_item)
                    .collect();
                for i in &ids {
                    s.items.remove(i);
                }
                ids
            }
            Err(_) => Vec::new(),
        };
        if !cleared.is_empty() {
            self.save_item_actions();
        }
        for i in cleared {
            self.emit_item(i);
        }
        let Ok(rows) = self.catalog().queues() else {
            return;
        };
        for mut q in rows {
            if Some(q.id) == keep_queue || !has_exclusive(&q.actions_json) {
                continue;
            }
            q.actions_json = without_exclusive(&q.actions_json);
            match self.catalog().update_queue(&q) {
                Ok(()) => self.emit_queue(q.id),
                Err(e) => warn!(queue = %q.id, %e, "could not clear the queue's action"),
            }
        }
    }

    /// The download was removed from the list: forget its action.
    pub(crate) fn forget_when_done(&self, id: ItemId) {
        let had = self
            .after
            .lock()
            .is_ok_and(|mut s| s.items.remove(&id).is_some());
        if had {
            self.save_item_actions();
        }
        // Its batch membership went with the catalog row.
    }

    /// `actions.set_group`: saved in the catalog, so it survives a restart.
    pub(crate) fn set_group_action(
        self: &Arc<Self>,
        ids: &[ItemId],
        action: &rdm_ipc::api::GroupAction,
    ) -> ApiResult<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let json =
            serde_json::to_string(action).map_err(|e| err(ErrorCode::Internal, e.to_string()))?;
        self.catalog()
            .add_batch(ids, &json)
            .map_err(|e| err(ErrorCode::Internal, e.to_string()))?;
        // Small files may have finished before the action was set.
        self.groups_completed(None);
        Ok(())
    }

    /// `id` completed (`None`: just check, like at start): run the action of
    /// every saved batch that is now all done. A host that can't run them
    /// (headless) leaves them for the next desktop host.
    pub(crate) fn groups_completed(self: &Arc<Self>, id: Option<ItemId>) {
        let Some(run) = self.cfg.group.clone() else {
            return;
        };
        let done = |i: &ItemId| {
            Some(*i) == id
                || self
                    .catalog()
                    .item(*i)
                    .ok()
                    .flatten()
                    .is_some_and(|it| it.status == rdm_catalog::queues::ItemStatus::Completed)
        };
        let batches = match self.catalog().batches() {
            Ok(b) => b,
            Err(e) => {
                warn!(%e, "could not read saved batches");
                return;
            }
        };
        for b in batches {
            if !(id.is_none_or(|id| b.items.contains(&id)) && b.items.iter().all(done)) {
                continue;
            }
            // Whoever removes the row runs the action (two parts may finish at once).
            if !self.catalog().remove_batch(b.id).unwrap_or(false) {
                continue;
            }
            let action: rdm_ipc::api::GroupAction = match serde_json::from_str(&b.action_json) {
                Ok(a) => a,
                Err(e) => {
                    warn!(batch = b.id, %e, "unreadable batch action, dropped");
                    continue;
                }
            };
            let ids = b.items;
            let run = run.clone();
            let Some(first) = ids
                .first()
                .and_then(|i| self.item_view(*i).ok().flatten())
                .and_then(|v| v.path)
                .map(PathBuf::from)
            else {
                continue;
            };
            info!(files = ids.len(), first = %first.display(), ?action, "batch finished");
            let me = self.clone();
            tokio::task::spawn_blocking(move || {
                if let Err(e) = run(&action, &first) {
                    me.emit(Event::Notice {
                        level: NoticeLevel::Error,
                        text: format!("The batch finished, but the action failed: {e}"),
                        item: None,
                    });
                }
            });
        }
    }

    /// Download `id` completed: its own action and its batch's, if any.
    pub(crate) fn item_completed(self: &Arc<Self>, id: ItemId) {
        self.check_after_finish(id);
        self.groups_completed(Some(id));
        let a = self.after.lock().ok().and_then(|mut s| s.items.remove(&id));
        if let Some(a) = a {
            self.save_item_actions();
            let name = self
                .item_view(id)
                .ok()
                .flatten()
                .map_or_else(|| "The download".into(), |v| v.name);
            self.begin_countdown(a, format!("{name} finished"));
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
        let deadline_unix =
            jiff::Timestamp::now().as_second() + rdm_model::num::u64_to_i64(grace.as_secs());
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
                () = tokio::time::sleep(grace) => Verdict::RunNow,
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

    /// The forms the GUI writes into a queue's actions (`queues_win.rs`).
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
    fn exclusive_kinds_are_found_and_stripped() {
        let j = r#"[{"kind":"run_program","program":"x","args":[]},{"kind":"sleep"}]"#;
        assert!(has_exclusive(j));
        let s = without_exclusive(j);
        assert!(!has_exclusive(&s));
        assert!(s.contains("run_program"));
        assert!(!has_exclusive("[]"));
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
