//! Queue runner: a pure state machine. Feed it events, carry out the commands it
//! returns. Time is passed in (`std::time::Instant`).
//!
//! How it behaves:
//! - up to `max_parallel` items download at once, in queue order;
//! - a failed item moves to the end of the queue and the queue continues;
//! - a lone failing item retries no sooner than every 15 s;
//! - optional per-item retry cap; when hit, the item is marked failed and skipped;
//! - completion actions run only when the queue finishes by itself, never after a
//!   manual stop or a scheduled stop.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::time::{Duration, Instant};

pub use ldm_model::{ItemId, QueueKind};

/// Minimum delay before re-trying a lone failing item (the engine already
/// retried it for about a minute).
pub const LONE_RETRY: Duration = Duration::from_secs(15);

/// How a queue runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueConfig {
    /// Download queue or synchronization queue.
    pub kind: QueueKind,
    /// How many of its downloads run at once.
    pub max_parallel: u32,
    /// Failed attempts allowed per item (None = unlimited).
    pub retry_cap: Option<u32>,
}

impl Default for QueueConfig {
    fn default() -> Self {
        Self {
            kind: QueueKind::Download,
            max_parallel: 4,
            retry_cap: None,
        }
    }
}

/// How a started item ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemOutcome {
    /// The file is complete.
    Completed,
    /// Paused by us (stop) or by the user: back to pending, no retry counted.
    Paused,
    /// Failure worth retrying (network, server 5xx and so on).
    Transient,
    /// Failure that retrying won't fix (gone, file changed, bad checksum).
    Permanent,
}

/// Why a queue run stopped before it drained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// The user stopped it.
    Manual,
    /// Its schedule reached the stop time.
    Scheduled,
    /// A condition (metered network, battery, quota) is not met.
    Condition,
}

/// What the runner asks its caller to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Start this download.
    Start(ItemId),
    /// Pause this download.
    Pause(ItemId),
    /// The queue drained. `run_actions` is true only for a natural finish.
    Finished {
        /// Run the queue's completion actions.
        run_actions: bool,
    },
}

/// Where one download stands in a queue run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemState {
    /// Waiting for its turn.
    Pending,
    /// Running now.
    Active,
    /// Done in this run.
    Completed,
    /// Gave up: it failed for good, or used up its tries.
    Failed,
}

/// One queue's runtime state.
#[derive(Debug, Clone)]
pub struct QueueRunner {
    /// How the queue runs.
    pub cfg: QueueConfig,
    order: VecDeque<ItemId>,
    active: BTreeSet<ItemId>,
    completed: BTreeSet<ItemId>,
    failed: BTreeSet<ItemId>,
    attempts: HashMap<ItemId, u32>,
    not_before: HashMap<ItemId, Instant>,
    running: bool,
}

impl QueueRunner {
    /// An empty runner, not running.
    pub fn new(cfg: QueueConfig) -> Self {
        Self {
            cfg,
            order: VecDeque::new(),
            active: BTreeSet::new(),
            completed: BTreeSet::new(),
            failed: BTreeSet::new(),
            attempts: HashMap::new(),
            not_before: HashMap::new(),
            running: false,
        }
    }

    /// The queue is running.
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Items in queue order (pending and active ones; completed sync items too).
    pub fn order(&self) -> impl Iterator<Item = ItemId> + '_ {
        self.order.iter().copied()
    }

    /// Where a download stands; `None` when it isn't in the queue.
    pub fn state(&self, id: ItemId) -> Option<ItemState> {
        if self.active.contains(&id) {
            Some(ItemState::Active)
        } else if self.failed.contains(&id) {
            Some(ItemState::Failed)
        } else if self.completed.contains(&id) {
            Some(ItemState::Completed)
        } else if self.order.contains(&id) {
            Some(ItemState::Pending)
        } else {
            None
        }
    }

    /// Failed tries of a download in this run.
    pub fn attempts(&self, id: ItemId) -> u32 {
        self.attempts.get(&id).copied().unwrap_or(0)
    }

    // -- editing ----------------------------------------------------------------

    /// Add a download at the end (a fresh start if it had finished or failed).
    pub fn push(&mut self, id: ItemId) {
        if !self.order.contains(&id) {
            self.order.push_back(id);
            self.failed.remove(&id);
            self.completed.remove(&id);
        }
    }

    /// Remove an item; returns a Pause command if it was downloading.
    pub fn remove(&mut self, id: ItemId) -> Vec<Command> {
        self.order.retain(|x| *x != id);
        self.completed.remove(&id);
        self.failed.remove(&id);
        self.not_before.remove(&id);
        if self.active.remove(&id) {
            vec![Command::Pause(id)]
        } else {
            vec![]
        }
    }

    /// Move an item to `index` (clamped); used by arrow buttons and drag-reorder.
    pub fn move_to(&mut self, id: ItemId, index: usize) {
        if let Some(pos) = self.order.iter().position(|x| *x == id) {
            self.order.remove(pos);
            let i = index.min(self.order.len());
            self.order.insert(i, id);
        }
    }

    /// Give a failed item another chance (user "retry"/"redownload").
    pub fn reset(&mut self, id: ItemId) {
        self.failed.remove(&id);
        self.attempts.remove(&id);
        self.not_before.remove(&id);
        self.push(id);
    }

    // -- running ------------------------------------------------------------------

    /// Start running; returns the downloads to start now.
    pub fn start(&mut self, now: Instant) -> Vec<Command> {
        self.running = true;
        self.tick(now)
    }

    /// Stop: pause everything active. Completion actions never run after a stop.
    pub fn stop(&mut self, _why: StopReason) -> Vec<Command> {
        self.running = false;
        let cmds = self.active.iter().map(|id| Command::Pause(*id)).collect();
        self.active.clear();
        cmds
    }

    fn pending(&self) -> impl Iterator<Item = ItemId> + '_ {
        self.order.iter().copied().filter(|id| {
            !self.active.contains(id) && !self.failed.contains(id) && !self.completed.contains(id)
        })
    }

    /// Fill free slots with eligible items, in order.
    pub fn tick(&mut self, now: Instant) -> Vec<Command> {
        let mut cmds = Vec::new();
        if !self.running {
            return cmds;
        }
        let slots = (self.cfg.max_parallel.max(1) as usize).saturating_sub(self.active.len());
        let eligible: Vec<ItemId> = self
            .pending()
            .filter(|id| self.not_before.get(id).is_none_or(|t| *t <= now))
            .take(slots)
            .collect();
        for id in eligible {
            self.active.insert(id);
            self.not_before.remove(&id);
            cmds.push(Command::Start(id));
        }
        if self.active.is_empty() && self.pending().next().is_none() {
            self.running = false;
            cmds.push(Command::Finished { run_actions: true });
        }
        cmds
    }

    /// An item ended. Returns follow-up commands (new starts, finish).
    pub fn on_finished(&mut self, id: ItemId, outcome: ItemOutcome, now: Instant) -> Vec<Command> {
        let was_active = self.active.remove(&id);
        match outcome {
            ItemOutcome::Completed => {
                self.attempts.remove(&id);
                match self.cfg.kind {
                    QueueKind::Download => {
                        self.order.retain(|x| *x != id);
                    }
                    QueueKind::Sync => {
                        self.completed.insert(id);
                    }
                }
            }
            ItemOutcome::Paused => {}
            ItemOutcome::Transient => {
                let n = self.attempts.entry(id).or_insert(0);
                *n += 1;
                if self.cfg.retry_cap.is_some_and(|cap| *n >= cap) {
                    self.failed.insert(id);
                } else {
                    // To the end of the queue; a lone item waits 15 s first.
                    self.order.retain(|x| *x != id);
                    self.order.push_back(id);
                    let others = self.pending().any(|x| x != id) || !self.active.is_empty();
                    if !others {
                        self.not_before.insert(id, now + LONE_RETRY);
                    }
                }
            }
            ItemOutcome::Permanent => {
                self.failed.insert(id);
            }
        }
        if was_active || outcome != ItemOutcome::Paused {
            self.tick(now)
        } else {
            Vec::new()
        }
    }

    /// When the runner next needs a `tick` (a retry delay expiring), if idle-waiting.
    pub fn next_wakeup(&self) -> Option<Instant> {
        if !self.running {
            return None;
        }
        self.pending()
            .filter_map(|id| self.not_before.get(&id).copied())
            .min()
    }

    /// Sync queues: start a new pass (completed items become pending again).
    pub fn begin_sync_pass(&mut self, now: Instant) -> Vec<Command> {
        self.completed.clear();
        self.start(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(n: &[i64]) -> Vec<ItemId> {
        n.iter().copied().map(ItemId).collect()
    }

    fn runner(n: i64, par: u32) -> QueueRunner {
        let mut r = QueueRunner::new(QueueConfig {
            max_parallel: par,
            ..QueueConfig::default()
        });
        for i in 1..=n {
            r.push(ItemId(i));
        }
        r
    }

    #[test]
    fn respects_parallelism_and_order() {
        let t = Instant::now();
        let mut r = runner(5, 2);
        assert_eq!(
            r.start(t),
            vec![Command::Start(ItemId(1)), Command::Start(ItemId(2))]
        );
        assert_eq!(
            r.on_finished(ItemId(1), ItemOutcome::Completed, t),
            vec![Command::Start(ItemId(3))]
        );
        assert_eq!(
            r.state(ItemId(1)),
            None,
            "completed items leave a download queue"
        );
    }

    #[test]
    fn failed_item_goes_to_the_end() {
        let t = Instant::now();
        let mut r = runner(3, 1);
        r.start(t);
        assert_eq!(
            r.on_finished(ItemId(1), ItemOutcome::Transient, t),
            vec![Command::Start(ItemId(2))]
        );
        assert_eq!(r.order().collect::<Vec<_>>(), ids(&[2, 3, 1]));
    }

    #[test]
    fn lone_failing_item_waits_before_its_retry() {
        let t = Instant::now();
        let mut r = runner(1, 1);
        r.start(t);
        assert_eq!(
            r.on_finished(ItemId(1), ItemOutcome::Transient, t),
            Vec::<Command>::new()
        );
        assert_eq!(r.next_wakeup(), Some(t + LONE_RETRY));
        assert_eq!(
            r.tick(t + LONE_RETRY.saturating_sub(Duration::from_secs(1))),
            Vec::<Command>::new()
        );
        assert_eq!(r.tick(t + LONE_RETRY), vec![Command::Start(ItemId(1))]);
    }

    #[test]
    fn retry_cap_marks_failed_and_queue_finishes() {
        let t = Instant::now();
        let mut r = QueueRunner::new(QueueConfig {
            max_parallel: 1,
            retry_cap: Some(2),
            ..QueueConfig::default()
        });
        r.push(ItemId(1));
        r.start(t);
        r.on_finished(ItemId(1), ItemOutcome::Transient, t);
        let cmds = r.tick(t + LONE_RETRY);
        assert_eq!(cmds, vec![Command::Start(ItemId(1))]);
        let cmds = r.on_finished(ItemId(1), ItemOutcome::Transient, t + LONE_RETRY);
        assert_eq!(r.state(ItemId(1)), Some(ItemState::Failed));
        assert_eq!(cmds, vec![Command::Finished { run_actions: true }]);
    }

    #[test]
    fn manual_stop_pauses_and_never_runs_actions() {
        let t = Instant::now();
        let mut r = runner(3, 2);
        r.start(t);
        let cmds = r.stop(StopReason::Manual);
        assert_eq!(
            cmds,
            vec![Command::Pause(ItemId(1)), Command::Pause(ItemId(2))]
        );
        assert!(!r.is_running());
        // Late completion events after a stop don't start anything or finish the queue.
        assert_eq!(
            r.on_finished(ItemId(1), ItemOutcome::Paused, t),
            Vec::<Command>::new()
        );
        assert_eq!(r.tick(t), Vec::<Command>::new());
    }

    #[test]
    fn natural_finish_runs_actions_once() {
        let t = Instant::now();
        let mut r = runner(2, 2);
        r.start(t);
        assert_eq!(
            r.on_finished(ItemId(1), ItemOutcome::Completed, t),
            Vec::<Command>::new()
        );
        assert_eq!(
            r.on_finished(ItemId(2), ItemOutcome::Completed, t),
            vec![Command::Finished { run_actions: true }]
        );
        assert!(r.tick(t).is_empty(), "finished queues stay stopped");
    }

    #[test]
    fn permanent_failure_is_skipped() {
        let t = Instant::now();
        let mut r = runner(2, 1);
        r.start(t);
        assert_eq!(
            r.on_finished(ItemId(1), ItemOutcome::Permanent, t),
            vec![Command::Start(ItemId(2))]
        );
        assert_eq!(r.state(ItemId(1)), Some(ItemState::Failed));
        r.reset(ItemId(1));
        assert_eq!(r.state(ItemId(1)), Some(ItemState::Pending));
    }

    #[test]
    fn reorder_and_remove() {
        let t = Instant::now();
        let mut r = runner(4, 1);
        r.move_to(ItemId(4), 0);
        assert_eq!(r.order().collect::<Vec<_>>(), ids(&[4, 1, 2, 3]));
        assert_eq!(r.start(t), vec![Command::Start(ItemId(4))]);
        assert_eq!(r.remove(ItemId(4)), vec![Command::Pause(ItemId(4))]);
    }

    #[test]
    fn sync_queue_keeps_completed_items_for_the_next_pass() {
        let t = Instant::now();
        let mut r = QueueRunner::new(QueueConfig {
            kind: QueueKind::Sync,
            max_parallel: 2,
            retry_cap: None,
        });
        r.push(ItemId(1));
        r.push(ItemId(2));
        r.start(t);
        r.on_finished(ItemId(1), ItemOutcome::Completed, t);
        let c = r.on_finished(ItemId(2), ItemOutcome::Completed, t);
        assert_eq!(c, vec![Command::Finished { run_actions: true }]);
        assert_eq!(r.state(ItemId(1)), Some(ItemState::Completed));
        assert_eq!(
            r.begin_sync_pass(t),
            vec![Command::Start(ItemId(1)), Command::Start(ItemId(2))]
        );
    }
}
