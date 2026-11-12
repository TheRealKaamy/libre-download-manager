//! In-process client: the GUI talks to the host through the same typed API as
//! remote clients, without serialization.

use std::sync::{Arc, Mutex, mpsc as std_mpsc};

use rdm_ipc::api::{Client, Event, EventMsg, Incoming, Request};
use tokio::sync::{broadcast, mpsc};

use crate::host::Host;

type Waker = Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>;

pub struct LocalClient {
    tx: mpsc::UnboundedSender<(u64, Request)>,
    rx: Mutex<std_mpsc::Receiver<Incoming>>,
    waker: Waker,
}

impl std::fmt::Debug for LocalClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalClient").finish_non_exhaustive()
    }
}

fn wake(w: &Waker) {
    if let Ok(g) = w.lock()
        && let Some(f) = g.as_ref()
    {
        f();
    }
}

impl LocalClient {
    /// Connect to `host`. Subscribes to events before any request can be made, so a
    /// later `List` snapshot plus the events after it never miss a change.
    pub fn connect(host: Arc<Host>, rt: &tokio::runtime::Handle) -> Self {
        let (in_tx, in_rx) = std_mpsc::channel::<Incoming>();
        let (req_tx, mut req_rx) = mpsc::unbounded_channel::<(u64, Request)>();
        let waker: Waker = Arc::new(Mutex::new(None));

        let mut events = host.subscribe();
        let (etx, ew) = (in_tx.clone(), waker.clone());
        rt.spawn(async move {
            loop {
                let msg = match events.recv().await {
                    Ok(m) => m,
                    Err(broadcast::error::RecvError::Lagged(_)) => EventMsg {
                        seq: 0,
                        event: Event::Resync,
                    },
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                if etx.send(Incoming::Event(Box::new(msg))).is_err() {
                    return;
                }
                wake(&ew);
            }
        });

        let (rtx, rw) = (in_tx, waker.clone());
        rt.spawn(async move {
            // In order: a request's effects are visible to the next one.
            while let Some((tag, req)) = req_rx.recv().await {
                let result = host.handle(req).await;
                if rtx.send(Incoming::Reply { tag, result }).is_err() {
                    return;
                }
                wake(&rw);
            }
        });

        Self {
            tx: req_tx,
            rx: Mutex::new(in_rx),
            waker,
        }
    }
}

impl Client for LocalClient {
    fn send(&self, tag: u64, req: Request) {
        let _ = self.tx.send((tag, req));
    }

    fn try_recv(&self) -> Option<Incoming> {
        self.rx.lock().ok()?.try_recv().ok()
    }

    fn set_waker(&self, waker: Box<dyn Fn() + Send + Sync>) {
        if let Ok(mut g) = self.waker.lock() {
            *g = Some(waker);
        }
        // Anything already queued must not wait for the next event.
        wake(&self.waker);
    }
}
