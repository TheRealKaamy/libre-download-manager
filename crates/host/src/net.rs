//! Network awareness: when the network goes away, stop what runs (so it
//! doesn't burn its retries and fail overnight) and remember it; when the network
//! is back, start exactly that again.
//!
//! "Offline" is only believed after the network was seen once in this run: a
//! machine that never has a default route (only a local network) is never paused.
//! Downloads and queues the user starts by hand always start; only scheduled queue
//! starts wait for the network.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use rdm_ipc::api::{Event, ItemId, NoticeLevel, QueueId};
use tracing::info;

use crate::host::Host;

#[derive(Debug, Default)]
pub(crate) struct Net {
    seen_online: bool,
    offline: bool,
    items: BTreeSet<ItemId>,
    queues: BTreeSet<QueueId>,
}

impl Host {
    pub(crate) fn is_offline(&self) -> bool {
        self.net.lock().is_ok_and(|n| n.offline)
    }

    /// A scheduled queue start while offline: run it when the network is back.
    /// Returns true when the start was put off.
    pub(crate) fn defer_while_offline(&self, q: QueueId) -> bool {
        let Ok(mut n) = self.net.lock() else {
            return false;
        };
        if n.offline {
            n.queues.insert(q);
        }
        n.offline
    }

    /// The network watcher's verdict (true: there is a network).
    pub fn set_online(self: &Arc<Self>, online: bool) {
        let (items, queues) = {
            let Ok(mut n) = self.net.lock() else {
                return;
            };
            if online {
                n.seen_online = true;
                if !n.offline {
                    return;
                }
                n.offline = false;
                (std::mem::take(&mut n.items), std::mem::take(&mut n.queues))
            } else {
                if !n.seen_online || n.offline {
                    return;
                }
                n.offline = true;
                (BTreeSet::new(), BTreeSet::new())
            }
        };
        if online {
            info!(
                items = items.len(),
                queues = queues.len(),
                "network is back; resuming"
            );
            self.emit(Event::Network { online: true });
            for q in queues {
                let _ = self.start_queue_at(q, None);
            }
            for id in items {
                let _ = self.start_item(id);
            }
            return;
        }
        // Offline: stop queue runs and the downloads started by hand, and remember them.
        let running_queues: Vec<QueueId> = self.running_queues();
        let in_queue_runs = self.items_in_runs(&running_queues);
        let manual: Vec<ItemId> = self
            .manager()
            .handles()
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| !in_queue_runs.contains(id))
            .collect();
        info!(
            items = manual.len(),
            queues = running_queues.len(),
            "no network; pausing"
        );
        if let Ok(mut n) = self.net.lock() {
            n.items.extend(manual.iter().copied());
            n.queues.extend(running_queues.iter().copied());
        }
        for q in running_queues {
            self.stop_queue(q);
        }
        for id in manual {
            self.manager().stop(id);
        }
        self.emit(Event::Network { online: false });
        self.emit(Event::Notice {
            level: NoticeLevel::Warning,
            text: "No network. Downloads continue when it is back.".into(),
            item: None,
        });
    }
}

/// Poll the platform every 2 s. Offline needs two misses in a row (a short Wi-Fi
/// gap is not worth stopping for); online counts at once.
pub async fn watch(host: Arc<Host>) {
    let mut misses = 0u32;
    loop {
        match rdm_platform::net::has_default_route() {
            None => return,
            Some(true) => {
                misses = 0;
                host.set_online(true);
            }
            Some(false) => {
                misses += 1;
                if misses >= 2 {
                    host.set_online(false);
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
