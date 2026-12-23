//! What runs now, remembered to start it again: when the network is back
//! (`net.rs`) and after an update (`updates/install.rs`).

use std::collections::BTreeSet;
use std::sync::Arc;

use ldm_ipc::api::{ItemId, QueueId};
use serde::{Deserialize, Serialize};

use crate::host::Host;

/// Queues, and the downloads that run outside one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Running {
    pub items: BTreeSet<ItemId>,
    pub queues: BTreeSet<QueueId>,
}

impl Running {
    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty() && self.queues.is_empty()
    }

    pub(crate) fn add(&mut self, other: Running) {
        self.items.extend(other.items);
        self.queues.extend(other.queues);
    }
}

impl Host {
    /// What runs, or would if there was a network.
    pub(crate) async fn running_now(&self) -> Running {
        let queues = self.running_queues();
        let in_queues = self.items_in_runs(&queues).await;
        let mut running = Running {
            items: self
                .manager()
                .handles()
                .into_iter()
                .map(|(id, _)| id)
                .filter(|id| !in_queues.contains(id))
                .collect(),
            queues: queues.into_iter().collect(),
        };
        running.add(self.held());
        running
    }

    /// Start it again. What can't start (deleted meanwhile) is left out.
    pub(crate) async fn resume(self: &Arc<Self>, running: Running) {
        for q in running.queues {
            let _ = self.start_queue_at(q, None).await;
        }
        for id in running.items {
            let _ = self.start_item(id).await;
        }
    }
}
