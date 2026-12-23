//! Network awareness: when the network goes away, stop what runs (so it
//! doesn't burn its retries and fail overnight) and remember it; when the network
//! is back, start exactly that again.
//!
//! "Offline" is only believed after the network was seen once in this run: a
//! machine that never has a default route (only a local network) is never paused.
//! Downloads and queues the user starts by hand always start; only scheduled queue
//! starts wait for the network.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ldm_ipc::api::{Event, NoticeLevel, QueueId};
use tracing::info;

use crate::host::Host;
use crate::running::Running;

#[derive(Debug, Default)]
pub(crate) struct Net(Mutex<State>);

#[derive(Debug, Default)]
struct State {
    seen_online: bool,
    offline: bool,
    /// Stopped until the network is back.
    held: Running,
}

impl Host {
    pub(crate) fn is_offline(&self) -> bool {
        self.net.0.lock().is_ok_and(|n| n.offline)
    }

    /// What starts again when the network is back.
    pub(crate) fn held(&self) -> Running {
        self.net
            .0
            .lock()
            .map(|n| n.held.clone())
            .unwrap_or_default()
    }

    pub(crate) fn waits_for_network(&self) -> bool {
        !self.held().is_empty()
    }

    /// A scheduled queue start while offline: run it when the network is back.
    /// Returns true when the start was put off.
    pub(crate) fn defer_while_offline(&self, q: QueueId) -> bool {
        let Ok(mut n) = self.net.0.lock() else {
            return false;
        };
        if n.offline {
            n.held.queues.insert(q);
        }
        n.offline
    }

    /// The network watcher's verdict (true: there is a network).
    pub async fn set_online(self: &Arc<Self>, online: bool) {
        let held = {
            let Ok(mut n) = self.net.0.lock() else {
                return;
            };
            if online {
                n.seen_online = true;
                if !n.offline {
                    return;
                }
                n.offline = false;
                std::mem::take(&mut n.held)
            } else {
                if !n.seen_online || n.offline {
                    return;
                }
                n.offline = true;
                Running::default()
            }
        };
        if !online {
            self.hold_running().await;
            self.ctx.emit(Event::Network { online: false });
            self.ctx.notice(
                NoticeLevel::Warning,
                "No network. Downloads continue when it is back.".into(),
                None,
            );
            return;
        }
        info!(?held, "network is back; resuming");
        self.ctx.emit(Event::Network { online: true });
        self.resume(held).await;
    }

    /// The computer woke from sleep: connections from before are dead, so
    /// stop what runs now and start exactly that again once there is a network
    /// ([`Host::set_online`]`(true)`, called by [`after_wake`]). Better than letting
    /// each download wait out a read timeout and spend its retries.
    pub async fn woke(self: &Arc<Self>) {
        let first = match self.net.0.lock() {
            Ok(mut n) => {
                let first = !n.offline;
                n.offline = true;
                first
            }
            Err(_) => return,
        };
        info!("woke from sleep; restarting what ran");
        if first {
            self.hold_running().await;
        }
    }

    /// Stop queue runs and the downloads started by hand, and remember them for
    /// when the network is back.
    async fn hold_running(&self) {
        let running = self.running_now().await;
        info!(?running, "no network; pausing");
        if let Ok(mut n) = self.net.0.lock() {
            n.held.add(running.clone());
        }
        for q in running.queues {
            self.stop_queue(q);
        }
        for id in running.items {
            self.manager().stop(id);
        }
    }
}

/// Wall-clock time that passed during one tick of `tick` beyond what the tick
/// should take: the process didn't run (the computer slept). A clock change can
/// look the same; that only costs a quick restart of the transfers.
pub fn slept(tick: Duration, wall: Duration) -> bool {
    wall > tick + Duration::from_secs(20)
}

/// Notice waking from sleep: every 2 s compare the wall clock with the tick. On
/// wake, hold what runs ([`Host::woke`]) and resume it in [`after_wake`].
pub async fn watch_sleep(host: Arc<Host>) {
    let tick = Duration::from_secs(2);
    let mut last = std::time::SystemTime::now();
    loop {
        tokio::time::sleep(tick).await;
        let now = std::time::SystemTime::now();
        let wall = now.duration_since(last).unwrap_or_default();
        last = now;
        if slept(tick, wall) {
            info!(secs = wall.as_secs(), "the computer slept");
            host.woke().await;
            after_wake(&host, ldm_platform::net::has_default_route).await;
            last = std::time::SystemTime::now();
        }
    }
}

/// After waking: give the network a moment (Wi-Fi reconnects), then resume as
/// soon as there is a route (or at once where the system can't tell).
pub async fn after_wake(host: &Arc<Host>, probe: fn() -> Option<bool>) {
    tokio::time::sleep(Duration::from_secs(3)).await;
    // Up to 10 minutes; the network watcher resumes later ones by itself.
    for _ in 0..300 {
        if probe() != Some(false) {
            host.set_online(true).await;
            return;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Poll the platform every 2 s. Offline needs two misses in a row (a short Wi-Fi
/// gap is not worth stopping for); online counts at once.
pub async fn watch(host: Arc<Host>) {
    let mut misses = 0u32;
    loop {
        match ldm_platform::net::has_default_route() {
            None => return,
            Some(true) => {
                misses = 0;
                host.set_online(true).await;
            }
            Some(false) => {
                misses += 1;
                if misses >= 2 {
                    host.set_online(false).await;
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_gap_between_ticks_means_the_computer_slept() {
        let t = Duration::from_secs(2);
        assert!(!slept(t, Duration::from_secs(2)));
        assert!(
            !slept(t, Duration::from_secs(15)),
            "a slow tick is not sleep"
        );
        assert!(slept(t, Duration::from_secs(600)));
    }
}
