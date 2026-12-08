//! How many connections to use, and what to remember about a host's limit.

use std::time::{Duration, Instant};

use tracing::debug;

/// How many connections to use: start at the cap (or the cap learned for this
/// host), back off fast when the server pushes back, and try more again while
/// below the cap.
pub(in crate::download) struct Ramp {
    /// Upper bound for this download: the policy cap, lowered by throttling.
    pub(in crate::download) cap: u32,
    /// The policy cap; probing never exceeds it.
    policy_cap: u32,
    pub(in crate::download) target: u32,
    pub(in crate::download) adaptive: bool,
    probing: Option<(u32, f64)>, // (previous target, previous throughput) while probing
    window_start: Instant,
    window_bytes: u64,
    last_change: Instant,
    pub(in crate::download) throttled: bool,
}

/// Measurement window, seconds.
const RAMP_WINDOW: f64 = 1.5;

/// Probe upward after this long without throttling.
const RAMP_PROBE_AFTER: Duration = Duration::from_secs(60);

/// A probe is kept if throughput improves by at least this much.
const G_HOLD: f64 = 0.05;

impl Ramp {
    pub(in crate::download) fn new(
        policy_cap: u32,
        learned: Option<u32>,
        adaptive: bool,
        now: Instant,
        claimed: u64,
    ) -> Self {
        let policy_cap = policy_cap.clamp(1, 32);
        let start = if adaptive {
            learned.unwrap_or(policy_cap).clamp(1, policy_cap)
        } else {
            policy_cap
        };
        Self {
            cap: policy_cap,
            policy_cap,
            target: start,
            adaptive,
            probing: None,
            window_start: now,
            // Resumed downloads start with bytes already claimed; they aren't throughput.
            window_bytes: claimed,
            last_change: now,
            throttled: false,
        }
    }

    pub(in crate::download) fn tick(
        &mut self,
        now: Instant,
        claimed: u64,
        live: u32,
        latency: f64,
    ) {
        if !self.adaptive {
            return;
        }
        let w = Duration::from_secs_f64((4.0 * latency).max(RAMP_WINDOW));
        let el = now.duration_since(self.window_start);
        if el < w {
            return;
        }
        let thr = claimed.saturating_sub(self.window_bytes) as f64 / el.as_secs_f64();
        self.window_start = now;
        self.window_bytes = claimed;
        let before = self.target;
        match self.probing.take() {
            Some((prev_target, prev_thr)) => {
                if live >= self.target && thr < prev_thr * (1.0 + G_HOLD) {
                    self.target = prev_target;
                }
                self.last_change = now;
            }
            None if self.target < self.cap
                && live >= self.target
                && now.duration_since(self.last_change) >= RAMP_PROBE_AFTER =>
            {
                self.probing = Some((self.target, thr));
                self.target = (self.target + (self.target / 4).max(1)).min(self.cap);
                self.last_change = now;
            }
            None => {}
        }
        if before != self.target {
            debug!(
                from = before,
                to = self.target,
                thr_mib_s = thr / 1_048_576.0,
                "connection target changed"
            );
        }
    }

    /// 429 / 503 / refused connections: drop below the current level and stay there
    /// for this download (and remember it for the host).
    pub(in crate::download) fn throttle(&mut self, live: u32, now: Instant) {
        self.target = live.saturating_sub(1).max(1).min(self.target);
        self.cap = self.target;
        self.probing = None;
        self.last_change = now;
        self.throttled = true;
        debug!(to = self.target, "throttled; lowering connection target");
    }

    /// What to remember for the host after this download.
    pub(in crate::download) fn learned(&self, completed: bool, previous: Option<u32>) -> CapUpdate {
        if self.throttled {
            CapUpdate::Set(self.cap)
        } else if completed {
            // A clean download from a host with a learned limit earns one more slot.
            match previous {
                Some(p) if p + 1 >= self.policy_cap => CapUpdate::Clear,
                Some(p) => CapUpdate::Set(p + 1),
                None => CapUpdate::Keep,
            }
        } else {
            CapUpdate::Keep
        }
    }
}

/// What a download learned about a host's connection limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::download) enum CapUpdate {
    /// Nothing new: leave the stored limit as it is.
    Keep,
    /// Remember this limit.
    Set(u32),
    /// The host takes the full number again: forget the limit.
    Clear,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_at_cap_or_learned_and_backs_off() {
        let t0 = Instant::now();
        assert_eq!(Ramp::new(16, None, true, t0, 0).target, 16);
        assert_eq!(Ramp::new(16, Some(4), true, t0, 0).target, 4);
        assert_eq!(Ramp::new(16, Some(40), true, t0, 0).target, 16);
        let mut r = Ramp::new(16, None, true, t0, 0);
        r.throttle(16, t0);
        assert_eq!((r.target, r.cap), (15, 15));
        r.throttle(4, t0);
        assert_eq!((r.target, r.cap), (3, 3));
        assert_eq!(r.learned(true, None), CapUpdate::Set(3));
    }

    #[test]
    fn probes_upward_from_a_learned_cap_and_keeps_gains() {
        let t0 = Instant::now();
        let mut r = Ramp::new(16, Some(4), true, t0, 0);
        let mut now = t0;
        let mut claimed = 0u64;
        // Throughput scales linearly with connections (per-connection throttle).
        for _ in 0..120 {
            now += Duration::from_secs(2);
            claimed += 2 * 1_000_000 * u64::from(r.target);
            r.tick(now, claimed, r.target, 0.05);
        }
        assert!(r.target > 4, "never probed up: {}", r.target);
        // A clean finish from a learned host earns one more slot next time.
        assert_eq!(r.learned(true, Some(4)), CapUpdate::Set(5));
        assert_eq!(r.learned(true, Some(15)), CapUpdate::Clear);
    }

    #[test]
    fn fixed_mode_never_moves() {
        let t0 = Instant::now();
        let mut r = Ramp::new(8, Some(2), false, t0, 0);
        assert_eq!(r.target, 8);
        r.tick(t0 + Duration::from_secs(100), 1, 8, 0.1);
        assert_eq!(r.target, 8);
    }
}
