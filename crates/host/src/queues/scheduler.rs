//! Resident scheduler: while the host
//! runs, it starts queues at their start times and repeats synchronization passes.
//! Stop times are applied by [`Host::start_queue`] to every run, manual or not.
//!
//! Timers use the wall clock, re-checked at least every [`MAX_SLEEP`], so a clock
//! change or a suspended machine can't push a start far off. A start that was missed
//! while the machine slept still runs on wake-up, unless the queue's stop time for
//! that start has already passed.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use jiff::Zoned;
use rdm_catalog::Catalog;
use rdm_ipc::api::QueueId;
use rdm_model::schedule::Schedule;
use tracing::{info, warn};

use crate::host::Host;

/// Longest sleep between checks.
const MAX_SLEEP: Duration = Duration::from_secs(30);

/// A queue's schedule, if it has a valid one.
pub fn schedule_of(json: Option<&str>) -> Option<Schedule> {
    let s: Schedule = serde_json::from_str(json?).ok()?;
    s.is_set().then_some(s)
}

/// The next synchronization pass of a sync queue, and the start of the run window
/// it belongs to (the stop time is measured from there).
#[derive(Debug, Clone)]
pub struct SyncNext {
    pub at: Zoned,
    pub window_start: Zoned,
}

#[derive(Debug, Default)]
pub struct Timers {
    /// Next start per queue, with the schedule JSON it was computed from.
    armed: HashMap<QueueId, (String, Zoned)>,
    /// Pending sync passes.
    pub sync: HashMap<QueueId, SyncNext>,
}

impl Timers {
    /// When `q` starts next by itself (scheduled start or next sync pass).
    pub fn next_for(&self, q: QueueId) -> Option<&Zoned> {
        let a = self.armed.get(&q).map(|(_, z)| z);
        let s = self.sync.get(&q).map(|s| &s.at);
        match (a, s) {
            (Some(a), Some(s)) => Some(if a <= s { a } else { s }),
            (a, s) => a.or(s),
        }
    }
}

/// What a check decided.
#[derive(Debug, PartialEq, Eq)]
pub enum Fire {
    Start(QueueId),
    /// A sync pass inside the run window that started at the given time.
    Sync(QueueId, Zoned),
}

/// One pass over the queues: fire what is due, re-arm, and say how long to sleep.
/// `queues` = (id, schedule JSON, running).
pub fn check(
    t: &mut Timers,
    queues: &[(QueueId, Option<String>, bool)],
    now: &Zoned,
) -> (Vec<Fire>, Duration) {
    let mut fire = Vec::new();
    t.armed
        .retain(|id, _| queues.iter().any(|(q, _, _)| q == id));
    t.sync
        .retain(|id, _| queues.iter().any(|(q, _, _)| q == id));
    for (id, json, running) in queues {
        let Some(sch) = schedule_of(json.as_deref()) else {
            t.armed.remove(id);
            t.sync.remove(id);
            continue;
        };
        let key = json.clone().unwrap_or_default();
        match t.armed.get(id) {
            Some((k, at)) if *k == key && at <= now => {
                // Missed while asleep: still run unless this start's stop time passed.
                let over = sch.stop_after(at).is_some_and(|s| s <= *now);
                if !*running && !over {
                    fire.push(Fire::Start(*id));
                }
                t.armed.remove(id);
            }
            Some((k, _)) if *k != key => {
                t.armed.remove(id);
            }
            _ => {}
        }
        if !t.armed.contains_key(id)
            && let Some(at) = sch.next_start(now)
        {
            t.armed.insert(*id, (key, at));
        }
        if sch.sync_every.is_none() {
            t.sync.remove(id);
        }
        if t.sync.get(id).is_some_and(|s| s.at <= *now)
            && let Some(s) = t.sync.remove(id)
            && !*running
            && !fire.contains(&Fire::Start(*id))
            // Missed while asleep: skip the pass if its window's stop time passed.
            && sch.stop_after(&s.window_start).is_none_or(|x| x > *now)
        {
            fire.push(Fire::Sync(*id, s.window_start));
        }
    }
    let next = t
        .armed
        .values()
        .map(|(_, z)| z)
        .chain(t.sync.values().map(|s| &s.at))
        .map(|z| now.duration_until(z).unsigned_abs())
        .min()
        .unwrap_or(MAX_SLEEP)
        .min(MAX_SLEEP);
    (fire, next)
}

/// The scheduler task.
pub(crate) async fn run(host: Arc<Host>) {
    loop {
        let queues: Vec<(QueueId, Option<String>, bool)> =
            match host.ctx.call(Catalog::queues).await {
                Ok(rows) => rows
                    .into_iter()
                    .map(|q| {
                        let running = host.is_queue_running(q.id);
                        (q.id, q.schedule_json, running)
                    })
                    .collect(),
                Err(e) => {
                    warn!(%e, "scheduler: reading queues");
                    Vec::new()
                }
            };
        let now = Zoned::now();
        let (fire, sleep) = {
            let Ok(mut t) = host.queues.timers.lock() else {
                return;
            };
            check(&mut t, &queues, &now)
        };
        for f in fire {
            let (id, window_start) = match f {
                Fire::Start(id) => (id, None),
                Fire::Sync(id, w) => (id, Some(w)),
            };
            if host.defer_while_offline(id) {
                info!(queue = %id, "scheduled start waits for the network");
                continue;
            }
            info!(queue = %id, sync = window_start.is_some(), "scheduled start");
            if let Err(e) = host.start_queue_at(id, window_start).await {
                warn!(queue = %id, %e, "scheduled start failed");
            }
        }
        // Views carry the next start time: refresh them after re-arming.
        host.emit_queues_if_next_changed().await;
        tokio::select! {
            () = tokio::time::sleep(sleep + Duration::from_millis(5)) => {}
            () = host.queues.wake.notified() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::{date, time};
    use jiff::tz::TimeZone;
    use rdm_model::schedule::Days;

    fn at(h: i8, m: i8) -> Zoned {
        date(2026, 11, 13)
            .at(h, m, 0, 0)
            .to_zoned(TimeZone::UTC)
            .unwrap()
    }

    fn json(s: &Schedule) -> Option<String> {
        serde_json::to_string(s).ok()
    }

    #[test]
    fn arms_then_fires_once() {
        let s = Schedule {
            start: Some((time(2, 0, 0, 0), Days::Daily)),
            ..Default::default()
        };
        let q = vec![(QueueId(1), json(&s), false)];
        let mut t = Timers::default();
        let (f, sleep) = check(&mut t, &q, &at(1, 59));
        assert_eq!(f, Vec::<Fire>::new());
        assert_eq!(sleep, Duration::from_secs(30), "capped");
        assert_eq!(t.next_for(QueueId(1)), Some(&at(2, 0)));
        let (f, _) = check(&mut t, &q, &at(2, 0));
        assert_eq!(f, vec![Fire::Start(QueueId(1))]);
        let (f, _) = check(&mut t, &q, &at(2, 1));
        assert!(f.is_empty(), "re-armed for tomorrow");
        assert_eq!(t.next_for(QueueId(1)).unwrap().date(), date(2026, 11, 14));
    }

    #[test]
    fn missed_start_runs_unless_stop_passed() {
        let mut s = Schedule {
            start: Some((time(2, 0, 0, 0), Days::Daily)),
            stop: Some(time(6, 0, 0, 0)),
            ..Default::default()
        };
        let q = vec![(QueueId(1), json(&s), false)];
        let mut t = Timers::default();
        check(&mut t, &q, &at(1, 0));
        // Woke at 05:00 (suspended over 02:00): still inside the window.
        assert_eq!(
            check(&mut t, &q, &at(5, 0)).0,
            vec![Fire::Start(QueueId(1))]
        );
        let mut t = Timers::default();
        check(&mut t, &q, &at(1, 0));
        assert!(check(&mut t, &q, &at(7, 0)).0.is_empty(), "window over");
        // A changed schedule re-arms instead of firing the old time.
        s.start = Some((time(3, 0, 0, 0), Days::Daily));
        let mut t = Timers::default();
        check(&mut t, &q, &at(1, 0));
        let q2 = vec![(QueueId(1), json(&s), false)];
        assert_eq!(check(&mut t, &q2, &at(2, 30)).0, Vec::<Fire>::new());
        assert_eq!(t.next_for(QueueId(1)), Some(&at(3, 0)));
    }

    #[test]
    fn running_queue_is_not_started_again_and_removed_schedule_disarms() {
        let s = Schedule {
            start: Some((time(2, 0, 0, 0), Days::Daily)),
            ..Default::default()
        };
        let mut t = Timers::default();
        check(&mut t, &[(QueueId(1), json(&s), true)], &at(1, 0));
        assert_eq!(
            check(&mut t, &[(QueueId(1), json(&s), true)], &at(2, 0)).0,
            Vec::<Fire>::new()
        );
        check(&mut t, &[(QueueId(1), None, false)], &at(2, 1));
        assert_eq!(t.next_for(QueueId(1)), None);
    }

    #[test]
    fn sync_pass_fires_when_due() {
        let s = Schedule {
            sync_every: Some(jiff::SignedDuration::from_mins(30)),
            ..Default::default()
        };
        let mut t = Timers::default();
        t.sync.insert(
            QueueId(1),
            SyncNext {
                at: at(2, 30),
                window_start: at(2, 0),
            },
        );
        let q = vec![(QueueId(1), json(&s), false)];
        let (f, sleep) = check(&mut t, &q, &at(2, 29));
        assert_eq!(f, Vec::<Fire>::new());
        assert_eq!(sleep, Duration::from_secs(30));
        let (f, _) = check(&mut t, &q, &at(2, 30));
        assert_eq!(f, vec![Fire::Sync(QueueId(1), at(2, 0))]);
        assert!(check(&mut t, &q, &at(2, 31)).0.is_empty(), "fired once");
    }
}
