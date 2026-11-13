//! Speed limiter: a token bucket shared by all connections of one
//! download, changeable while it runs.
//!
//! Debt model: a connection reads a chunk, *then* accounts for it ([`Limiter::consume`]),
//! then waits until the bucket is out of debt ([`Limiter::delay`]) before reading again.
//! Waiting before the next read (not inside it) keeps the stall timeout meaningful,
//! and TCP slows the server down. Drained bytes count too.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Smallest bucket: one or two chunks, so low limits don't stutter.
const MIN_BURST: f64 = 64.0 * 1024.0;
/// Bucket capacity in seconds of the rate.
const BURST_SECS: f64 = 0.25;
/// Rates below this are raised to it (a 0 B/s limit would never finish).
pub const MIN_RATE: u64 = 1024;

#[derive(Debug, Default)]
struct Inner {
    /// Bytes per second; 0 = unlimited.
    rate: AtomicU64,
    bucket: Mutex<Bucket>,
}

#[derive(Debug, Default)]
struct Bucket {
    tokens: f64,
    last: Option<Instant>,
}

/// A shared, cheap-to-clone limiter handle. The default is unlimited.
#[derive(Debug, Clone, Default)]
pub struct Limiter(Arc<Inner>);

impl Limiter {
    pub fn new(rate: Option<u64>) -> Self {
        let l = Self::default();
        l.set_rate(rate);
        l
    }

    /// Change the limit (`None` = unlimited). Debt from the old rate is kept but
    /// capped at one burst, so lowering the limit takes effect at once and raising
    /// it doesn't leave connections waiting on old debt.
    pub fn set_rate(&self, rate: Option<u64>) {
        let r = rate.map_or(0, |r| r.max(MIN_RATE));
        self.0.rate.store(r, Ordering::Relaxed);
        let mut b = self.bucket();
        let cap = burst(r as f64);
        b.tokens = b.tokens.clamp(-cap, cap);
        if r == 0 {
            b.tokens = 0.0;
        }
    }

    pub fn rate(&self) -> Option<u64> {
        Some(self.0.rate.load(Ordering::Relaxed)).filter(|r| *r > 0)
    }

    fn bucket(&self) -> std::sync::MutexGuard<'_, Bucket> {
        self.0.bucket.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn refill(b: &mut Bucket, rate: f64, now: Instant) {
        if let Some(t) = b.last {
            b.tokens = (b.tokens + rate * now.duration_since(t).as_secs_f64()).min(burst(rate));
        } else {
            b.tokens = burst(rate);
        }
        b.last = Some(now);
    }

    /// Account for `n` bytes just received.
    pub fn consume(&self, n: u64) {
        self.consume_at(n, Instant::now());
    }

    fn consume_at(&self, n: u64, now: Instant) {
        let rate = self.0.rate.load(Ordering::Relaxed);
        if rate == 0 {
            return;
        }
        let mut b = self.bucket();
        Self::refill(&mut b, rate as f64, now);
        b.tokens -= n as f64;
    }

    /// How long to wait before reading more; `None` when there is no debt. Waiters
    /// should sleep at most about 100 ms and ask again, so a changed limit applies soon.
    pub fn delay(&self) -> Option<Duration> {
        self.delay_at(Instant::now())
    }

    fn delay_at(&self, now: Instant) -> Option<Duration> {
        let rate = self.0.rate.load(Ordering::Relaxed);
        if rate == 0 {
            return None;
        }
        let mut b = self.bucket();
        Self::refill(&mut b, rate as f64, now);
        (b.tokens < 0.0).then(|| Duration::from_secs_f64(-b.tokens / rate as f64))
    }

    /// Wait out the debt in short slices (re-reading the rate each time).
    pub async fn wait(&self) {
        while let Some(d) = self.delay() {
            tokio::time::sleep(d.min(Duration::from_millis(100))).await;
        }
    }
}

fn burst(rate: f64) -> f64 {
    (rate * BURST_SECS).max(MIN_BURST)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlimited_never_waits() {
        let l = Limiter::default();
        l.consume(1 << 30);
        assert_eq!(l.delay(), None);
        assert_eq!(l.rate(), None);
    }

    #[test]
    fn debt_turns_into_delay_and_rate_changes_apply() {
        let l = Limiter::new(Some(100_000));
        // First use fills one burst (64 KiB); 164 KiB more is about 1 s of debt.
        l.consume(64 * 1024 + 100_000);
        let d = l.delay().unwrap();
        assert!(
            d > Duration::from_millis(900) && d <= Duration::from_millis(1000),
            "{d:?}"
        );
        // Raising the limit caps the old debt at one burst of the new rate.
        l.set_rate(Some(10_000_000));
        assert!(l.delay().unwrap() <= Duration::from_millis(250));
        l.set_rate(None);
        assert_eq!(l.delay(), None);
    }

    #[test]
    fn tiny_limits_are_raised() {
        let l = Limiter::new(Some(1));
        assert_eq!(l.rate(), Some(MIN_RATE));
    }

    #[test]
    fn long_run_rate_holds() {
        // 4 connections pulling 16 KiB chunks for 10 simulated seconds at 200 kB/s:
        // each reads when its wait is over.
        let l = Limiter::new(Some(200_000));
        let t0 = Instant::now();
        let mut next = [t0; 4];
        let mut got = 0u64;
        loop {
            let (i, at) = next
                .iter()
                .copied()
                .enumerate()
                .min_by_key(|(_, t)| *t)
                .unwrap();
            if at.duration_since(t0) >= Duration::from_secs(10) {
                break;
            }
            l.consume_at(16 * 1024, at);
            got += 16 * 1024;
            next[i] = at + l.delay_at(at).unwrap_or(Duration::from_millis(1));
        }
        let per_sec = got as f64 / 10.0;
        assert!((190_000.0..215_000.0).contains(&per_sec), "{per_sec}");
    }
}
