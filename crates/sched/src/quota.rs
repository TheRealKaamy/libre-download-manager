//! Download limits: at most `limit` bytes per sliding `window`.
//! Accounting uses wall-clock minutes (UTC unix seconds) so it survives restarts.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quota {
    pub limit_bytes: u64,
    pub window_secs: i64,
}

/// Sliding window of per-minute byte counts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaWindow {
    /// (minute start in unix seconds, bytes), oldest first.
    buckets: VecDeque<(i64, u64)>,
}

impl QuotaWindow {
    fn minute(t: i64) -> i64 {
        t.div_euclid(60) * 60
    }

    /// Record `bytes` downloaded at unix time `t`.
    pub fn record(&mut self, t: i64, bytes: u64) {
        let m = Self::minute(t);
        match self.buckets.back_mut() {
            Some((bm, b)) if *bm == m => *b += bytes,
            _ => self.buckets.push_back((m, bytes)),
        }
    }

    fn prune(&mut self, q: &Quota, now: i64) {
        while self
            .buckets
            .front()
            .is_some_and(|(m, _)| *m + 60 <= now - q.window_secs)
        {
            self.buckets.pop_front();
        }
    }

    /// Bytes counted in the window ending at `now`.
    pub fn used(&mut self, q: &Quota, now: i64) -> u64 {
        self.prune(q, now);
        self.buckets.iter().map(|(_, b)| b).sum()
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
            remaining -= b;
            if remaining <= target {
                // This bucket leaves the window once now - window passes its end.
                return Some(*m + 60 + q.window_secs);
            }
        }
        Some(now + q.window_secs)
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
        w.record(t0, 60 * MB);
        assert_eq!(w.blocked_until(&q, t0 + 10), None);
        w.record(t0 + 600, 40 * MB);
        let until = w.blocked_until(&q, t0 + 601).unwrap();
        // The first 60 MB (minute of t0) must leave the window.
        assert_eq!(until, QuotaWindow::minute(t0) + 60 + 3600);
        assert_eq!(w.blocked_until(&q, until), None);
        assert_eq!(w.used(&q, until), 40 * MB);
    }

    #[test]
    fn persists_as_json() {
        let mut w = QuotaWindow::default();
        w.record(1_800_000_000, 5);
        let j = serde_json::to_string(&w).unwrap();
        assert_eq!(serde_json::from_str::<QuotaWindow>(&j).unwrap(), w);
    }
}
