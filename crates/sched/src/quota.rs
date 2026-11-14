//! Download limits: at most `limit` bytes per sliding `window`.
//! Accounting uses wall-clock time (UTC unix seconds) so it survives restarts.
//!
//! The window is a list of `(minute start, bytes)` buckets. To keep it small for
//! long windows, bytes are recorded at a coarser step (at most about 1440 buckets per
//! window) and attributed to the *last* minute of their step: usage then leaves the
//! window slightly late, never early, so the limit is never exceeded.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// Settings key of the configured [`Quota`] (`null` = off).
pub const QUOTA_KEY: &str = "quota";
/// Settings key of the persisted [`QuotaWindow`].
pub const QUOTA_WINDOW_KEY: &str = "quota_window";

/// Longest window that can be configured (30 days); also how long usage is
/// remembered while no limit is set, so a limit turned on later counts recent use.
pub const MAX_WINDOW_SECS: i64 = 720 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quota {
    pub limit_bytes: u64,
    pub window_secs: i64,
}

impl Quota {
    /// The window length, kept within sane bounds whatever was stored.
    pub fn window(&self) -> i64 {
        self.window_secs.clamp(60, MAX_WINDOW_SECS)
    }
}

/// How long usage is kept: the limit's window, or the longest possible one.
fn retention(q: Option<&Quota>) -> i64 {
    q.map_or(MAX_WINDOW_SECS, Quota::window)
}

/// Recording step for a window of `window` seconds: whole minutes, at most about
/// 1440 steps.
fn step(window: i64) -> i64 {
    ((window / 1440 + 59) / 60).max(1) * 60
}

/// Sliding window of byte counts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaWindow {
    /// (minute start in unix seconds, bytes), oldest first.
    buckets: VecDeque<(i64, u64)>,
}

impl QuotaWindow {
    pub fn len(&self) -> usize {
        self.buckets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }

    /// Record `bytes` downloaded at unix time `t` under the current limit (if any).
    /// Returns whether the window changed.
    pub fn record(&mut self, t: i64, bytes: u64, q: Option<&Quota>) -> bool {
        if bytes == 0 {
            return false;
        }
        let step = step(retention(q));
        // Last minute of the step containing `t`.
        let m = (t.div_euclid(step) + 1) * step - 60;
        match self.buckets.back_mut() {
            // Also covers a clock that stepped back, or a step that just got finer:
            // buckets stay ordered and the bytes count no earlier than they should.
            Some((bm, b)) if *bm >= m => *b = b.saturating_add(bytes),
            _ => self.buckets.push_back((m, bytes)),
        }
        true
    }

    /// Drop buckets that left the window (or, without a limit, the longest window).
    /// Returns whether anything was dropped.
    pub fn prune(&mut self, q: Option<&Quota>, now: i64) -> bool {
        let keep = retention(q);
        let before = self.buckets.len();
        while self
            .buckets
            .front()
            .is_some_and(|(m, _)| *m + 60 <= now - keep)
        {
            self.buckets.pop_front();
        }
        self.buckets.len() != before
    }

    /// Bytes counted in the window ending at `now`.
    pub fn used(&mut self, q: &Quota, now: i64) -> u64 {
        self.prune(Some(q), now);
        self.buckets
            .iter()
            .fold(0u64, |a, (_, b)| a.saturating_add(*b))
    }

    /// `None` if downloading may continue; otherwise the unix time at which the window
    /// will have freed enough (`max(1% of the limit, 1 MiB)` of headroom).
    pub fn blocked_until(&mut self, q: &Quota, now: i64) -> Option<i64> {
        let used = self.used(q, now);
        if used < q.limit_bytes {
            return None;
        }
        let headroom = (q.limit_bytes / 100).max(1 << 20);
        let target = q.limit_bytes.saturating_sub(headroom);
        let mut remaining = used;
        for (m, b) in &self.buckets {
            remaining = remaining.saturating_sub(*b);
            if remaining <= target {
                // This bucket leaves the window once now - window passes its end.
                return Some(*m + 60 + q.window());
            }
        }
        Some(now + q.window())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn blocks_at_limit_and_frees_as_the_window_slides() {
        let q = Quota {
            limit_bytes: 100 * MB,
            window_secs: 3600,
        };
        let mut w = QuotaWindow::default();
        let t0 = 1_800_000_000;
        w.record(t0, 60 * MB, Some(&q));
        assert_eq!(w.blocked_until(&q, t0 + 10), None);
        w.record(t0 + 600, 40 * MB, Some(&q));
        let until = w.blocked_until(&q, t0 + 601).unwrap();
        // The first 60 MB (minute of t0) must leave the window.
        assert_eq!(until, t0.div_euclid(60) * 60 + 60 + 3600);
        assert_eq!(w.blocked_until(&q, until), None);
        assert_eq!(w.used(&q, until), 40 * MB);
    }

    #[test]
    fn persists_as_json() {
        let mut w = QuotaWindow::default();
        w.record(1_800_000_000, 5, None);
        let j = serde_json::to_string(&w).unwrap();
        assert_eq!(serde_json::from_str::<QuotaWindow>(&j).unwrap(), w);
    }

    #[test]
    fn stays_small_and_never_frees_early() {
        // A 30-day window with downloading in every minute: bounded bucket count.
        let q = Quota {
            limit_bytes: u64::MAX,
            window_secs: MAX_WINDOW_SECS,
        };
        let mut w = QuotaWindow::default();
        let t0 = 1_800_000_000;
        for min in 0..(40 * 24 * 60) {
            let t = t0 + min * 60;
            w.record(t, 1, Some(&q));
            w.prune(Some(&q), t);
        }
        assert!(w.len() <= 1442, "{} buckets", w.len());
        // Nothing recorded within the window has been dropped.
        let now = t0 + 40 * 24 * 3600;
        let in_window = (MAX_WINDOW_SECS / 60) as u64;
        assert!(w.used(&q, now) >= in_window);

        // Without a limit: same bound, zero-byte ticks add nothing, old use expires.
        let mut w = QuotaWindow::default();
        assert!(!w.record(t0, 0, None));
        assert!(w.is_empty());
        w.record(t0, 7, None);
        assert!(!w.prune(None, t0 + MAX_WINDOW_SECS - 3600));
        assert!(w.prune(None, t0 + MAX_WINDOW_SECS + 3600));
        assert!(w.is_empty());
    }

    #[test]
    fn a_limit_turned_on_later_counts_recent_use() {
        let mut w = QuotaWindow::default();
        let t0 = 1_800_000_000;
        w.record(t0, 90 * MB, None);
        let q = Quota {
            limit_bytes: 100 * MB,
            window_secs: 6 * 3600,
        };
        w.record(t0 + 3600, 20 * MB, Some(&q));
        assert!(w.blocked_until(&q, t0 + 3601).is_some());
        // A clock that steps back keeps the buckets ordered.
        w.record(t0 - 7200, MB, Some(&q));
        assert_eq!(w.used(&q, t0 + 3601), 111 * MB);
    }

    #[test]
    fn odd_stored_windows_are_clamped() {
        let q = Quota {
            limit_bytes: 1,
            window_secs: -5,
        };
        assert_eq!(q.window(), 60);
        let q = Quota {
            limit_bytes: 1,
            window_secs: i64::MAX,
        };
        assert_eq!(q.window(), MAX_WINDOW_SECS);
    }
}
