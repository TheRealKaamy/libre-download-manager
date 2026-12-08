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

use rdm_catalog::queues::ItemStatus as CatStatus;
use std::time::Duration;

use rdm_ipc::api::{
    CountdownView, ErrorCode, Event, GroupAction, ItemId, NoticeLevel, QueueId, WhenDone,
};
use rdm_model::actions::{when_done_of, with_when_done};
use rdm_sched::actions::{ActionPlan, CompletionAction};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::ctx::{ApiResult, err};
use crate::host::Host;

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

/// A queue's stored actions. Unreadable JSON counts as none.
fn parse_actions(actions_json: &str) -> Vec<CompletionAction> {
    serde_json::from_str(actions_json).unwrap_or_default()
}

/// True when a queue's actions hold a power or exit action.
pub(crate) fn has_exclusive(actions_json: &str) -> bool {
    when_done_of(&parse_actions(actions_json)).is_some()
}

/// The actions JSON without power/exit actions (programs to run stay).
fn without_exclusive(actions_json: &str) -> String {
    let kept = with_when_done(&parse_actions(actions_json), None);
    serde_json::to_string(&kept).unwrap_or_else(|_| "[]".into())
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
    let power = plan.power.as_ref().and_then(|(a, _)| a.when_done());
    let exit = when_done_of(&plan.immediate);
    let rest = with_when_done(&plan.immediate, None);
    (power.or(exit), rest)
}

impl Host {
    /// Save the per-download actions (call after every change).
    async fn save_item_actions(&self) {
        let list: Vec<(ItemId, WhenDone)> = match self.app.after.lock() {
            Ok(s) => s.items.iter().map(|(i, a)| (*i, *a)).collect(),
            Err(_) => return,
        };
        let r = self
            .ctx
            .call(move |c| c.set_setting(ITEM_WHEN_DONE_KEY, &list))
            .await;
        if let Err(e) = r {
            warn!(%e, "could not save the download's \"when done\" action");
        }
    }

    /// At start: bring back the saved per-download action, if its download is
    /// still in the list and not finished.
    pub(crate) async fn load_item_actions(&self) {
        let keep = self
            .ctx
            .call(|c| {
                let list: Vec<(ItemId, WhenDone)> =
                    c.setting(ITEM_WHEN_DONE_KEY)?.unwrap_or_default();
                let mut keep = Vec::new();
                for (id, a) in list {
                    if c.item(id)?
                        .is_some_and(|it| it.status != CatStatus::Completed)
                    {
                        keep.push((id, a));
                    }
                }
                Ok(keep)
            })
            .await
            .unwrap_or_default();
        if let Ok(mut s) = self.app.after.lock() {
            s.items = keep.into_iter().collect();
        }
        self.save_item_actions().await;
    }

    pub(crate) fn when_done_of(&self, id: ItemId) -> Option<WhenDone> {
        self.app.after.lock().ok()?.items.get(&id).copied()
    }

    pub(crate) fn countdown(&self) -> Option<CountdownView> {
        self.app
            .after
            .lock()
            .ok()?
            .countdown
            .as_ref()
            .map(|(v, _)| v.clone())
    }

    /// A headless host refuses power actions.
    pub(crate) fn check_supported(&self, a: Option<WhenDone>) -> ApiResult<()> {
        if a.is_some_and(WhenDone::is_power) && self.ctx.cfg.power.is_none() {
            return Err(err(
                ErrorCode::Unsupported,
                "this rdm runs without a desktop session, so it doesn't sleep or shut down \
                 the computer",
            ));
        }
        Ok(())
    }

    /// The download's one-shot action. Setting one takes it away from any other
    /// download or queue.
    pub(crate) async fn set_when_done(&self, id: ItemId, a: Option<WhenDone>) -> ApiResult<()> {
        self.check_supported(a)?;
        let it = self.ctx.item(id).await?;
        if a.is_some() && it.status == CatStatus::Completed {
            return Err(err(
                ErrorCode::InvalidRequest,
                "this download has already finished",
            ));
        }
        if a.is_some() {
            self.clear_when_done_except(Some(id), None).await;
        }
        if let Ok(mut s) = self.app.after.lock() {
            match a {
                Some(a) => s.items.insert(id, a),
                None => s.items.remove(&id),
            };
        }
        self.save_item_actions().await;
        self.emit_item(id).await;
        Ok(())
    }

    /// Take the "when done" action away from every download except `keep_item` and
    /// every queue except `keep_queue` (the one-at-a-time rule).
    pub(crate) async fn clear_when_done_except(
        &self,
        keep_item: Option<ItemId>,
        keep_queue: Option<QueueId>,
    ) {
        let cleared: Vec<ItemId> = match self.app.after.lock() {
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
            self.save_item_actions().await;
        }
        for i in cleared {
            self.emit_item(i).await;
        }
        let changed = self
            .ctx
            .call(move |c| {
                let mut changed = Vec::new();
                for mut q in c.queues()? {
                    if Some(q.id) == keep_queue || !has_exclusive(&q.actions_json) {
                        continue;
                    }
                    q.actions_json = without_exclusive(&q.actions_json);
                    c.update_queue(&q)?;
                    changed.push(q.id);
                }
                Ok(changed)
            })
            .await;
        match changed {
            Ok(ids) => {
                for q in ids {
                    self.emit_queue(q).await;
                }
            }
            Err(e) => warn!(%e, "could not clear a queue's action"),
        }
    }

    /// The download was removed from the list: forget its action. Its batch
    /// membership went with the catalog row.
    pub(crate) async fn forget_when_done(&self, id: ItemId) {
        let had = self
            .app
            .after
            .lock()
            .is_ok_and(|mut s| s.items.remove(&id).is_some());
        if had {
            self.save_item_actions().await;
        }
    }

    /// Saved in the catalog, so it survives a restart.
    pub(crate) async fn set_group_action(
        self: &Arc<Self>,
        ids: &[ItemId],
        action: &GroupAction,
    ) -> ApiResult<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let json =
            serde_json::to_string(action).map_err(|e| err(ErrorCode::Internal, e.to_string()))?;
        let ids = ids.to_vec();
        self.ctx.call(move |c| c.add_batch(&ids, &json)).await?;
        // Small files may have finished before the action was set.
        self.groups_completed(None).await;
        Ok(())
    }

    /// `id` completed (`None`: just check, like at start): run the action of
    /// every saved batch that is now all done. A host that can't run them
    /// (headless) leaves them for the next desktop host.
    pub(crate) async fn groups_completed(self: &Arc<Self>, id: Option<ItemId>) {
        let Some(run) = self.ctx.cfg.group.clone() else {
            return;
        };
        // Whoever removes the row runs the action (two parts may finish at once).
        let due = self
            .ctx
            .call(move |c| {
                let mut due = Vec::new();
                for b in c.batches()? {
                    let mut all = id.is_none_or(|id| b.items.contains(&id));
                    for i in &b.items {
                        all = all
                            && (Some(*i) == id
                                || c.item(*i)?
                                    .is_some_and(|it| it.status == CatStatus::Completed));
                    }
                    if all && c.remove_batch(b.id)? {
                        due.push(b);
                    }
                }
                Ok(due)
            })
            .await;
        let due = match due {
            Ok(d) => d,
            Err(e) => {
                warn!(%e, "could not read saved batches");
                return;
            }
        };
        for b in due {
            let action: GroupAction = match serde_json::from_str(&b.action_json) {
                Ok(a) => a,
                Err(e) => {
                    warn!(batch = b.id, %e, "unreadable batch action, dropped");
                    continue;
                }
            };
            let Some(first) = self.first_path(&b.items).await else {
                continue;
            };
            info!(files = b.items.len(), first = %first.display(), ?action, "batch finished");
            let (me, run) = (self.clone(), run.clone());
            tokio::task::spawn_blocking(move || {
                if let Err(e) = run(&action, &first) {
                    me.ctx.notice(
                        NoticeLevel::Error,
                        format!("The batch finished, but the action failed: {e}"),
                        None,
                    );
                }
            });
        }
    }

    /// Where the first file of a batch is.
    async fn first_path(&self, ids: &[ItemId]) -> Option<PathBuf> {
        let first = *ids.first()?;
        self.item_view(first)
            .await
            .ok()
            .flatten()
            .and_then(|v| v.path)
            .map(PathBuf::from)
    }

    /// Download `id` completed: its own action and its batch's, if any.
    pub(crate) async fn item_completed(self: &Arc<Self>, id: ItemId) {
        self.check_after_finish(id).await;
        self.groups_completed(Some(id)).await;
        let a = self
            .app
            .after
            .lock()
            .ok()
            .and_then(|mut s| s.items.remove(&id));
        if let Some(a) = a {
            self.save_item_actions().await;
            let name = self
                .item_view(id)
                .await
                .ok()
                .flatten()
                .map_or_else(|| "The download".into(), |v| v.name);
            self.begin_countdown(a, format!("{name} finished"));
        }
    }

    /// A queue drained by itself: run its programs and its action.
    pub(crate) async fn queue_finished(self: &Arc<Self>, queue_name: &str, plan: &ActionPlan) {
        let (action, rest) = from_plan(plan);
        for a in rest {
            match a {
                CompletionAction::RunProgram { program, args } => {
                    info!(program = %program.display(), "queue finished: running program");
                    let r = tokio::task::spawn_blocking(move || {
                        rdm_sched::actions::run_program(&program, &args, None)
                            .map_err(|e| format!("Couldn't run {}: {e}", program.display()))
                    })
                    .await;
                    if let Ok(Err(text)) = r {
                        self.ctx.notice(NoticeLevel::Error, text, None);
                    }
                }
                other => warn!(?other, "queue completion action not supported here"),
            }
        }
        let Some(a) = action else {
            return;
        };
        if self.check_supported(Some(a)).is_err() {
            self.ctx.notice(
                NoticeLevel::Warning,
                format!(
                    "{queue_name} finished. rdm runs without a desktop session, so it \
                     didn't {}.",
                    describe(a)
                ),
                None,
            );
            return;
        }
        self.begin_countdown(a, format!("{queue_name} finished"));
    }

    /// Announce `a` and run it when the countdown ends unless cancelled. A second
    /// action while one counts down is dropped (the first one stands).
    pub(crate) fn begin_countdown(self: &Arc<Self>, a: WhenDone, reason: String) {
        if a.is_power() && self.ctx.cfg.power.is_none() {
            return;
        }
        let grace = self.ctx.cfg.countdown;
        let deadline_unix =
            jiff::Timestamp::now().as_second() + rdm_model::num::u64_to_i64(grace.as_secs());
        let view = CountdownView {
            action: a,
            reason,
            deadline_unix,
        };
        let (tx, mut rx) = watch::channel(None);
        {
            let Ok(mut s) = self.app.after.lock() else {
                return;
            };
            if s.countdown.is_some() {
                info!(?a, "a countdown is already running; this action is dropped");
                return;
            }
            s.countdown = Some((view.clone(), tx));
        }
        info!(?a, reason = %view.reason, "countdown started");
        self.ctx.emit(Event::Countdown(view));
        let me = self.clone();
        tokio::spawn(async move {
            let verdict = tokio::select! {
                () = tokio::time::sleep(grace) => Verdict::RunNow,
                r = rx.wait_for(Option::is_some) => match r {
                    Ok(v) => (*v).unwrap_or(Verdict::Cancel),
                    Err(_) => Verdict::Cancel,
                },
            };
            if let Ok(mut s) = me.app.after.lock() {
                s.countdown = None;
            }
            me.ctx.emit(Event::CountdownCancelled);
            if verdict == Verdict::RunNow {
                me.run_when_done(a).await;
            } else {
                info!(?a, "countdown cancelled");
            }
        });
    }

    /// Cancel the countdown, or run its action now.
    pub(crate) fn end_countdown(&self, run_now: bool) {
        if let Ok(s) = self.app.after.lock()
            && let Some((_, tx)) = &s.countdown
        {
            let _ = tx.send(Some(if run_now {
                Verdict::RunNow
            } else {
                Verdict::Cancel
            }));
        }
    }

    async fn run_when_done(&self, a: WhenDone) {
        if a == WhenDone::Exit {
            self.request_quit();
            return;
        }
        let Some(power) = self.ctx.cfg.power.clone() else {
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
        self.ctx.notice(
            NoticeLevel::Error,
            format!("Couldn't {}: {e}", describe(a)),
            None,
        );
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
