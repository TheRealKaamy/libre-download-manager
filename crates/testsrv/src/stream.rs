//! Sending a body at a set rate, with drops and stalls: shared by HTTP and FTP.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ldm_model::num;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, sleep_until};

use crate::content;
use crate::state::{AggBucket, State};

#[derive(Debug, Clone)]
pub(crate) struct StreamPlan {
    pub seed: u64,
    pub version: u64,
    pub from: u64,
    pub len: u64,
    pub rate: Option<u64>,
    pub agg: Option<Arc<AggBucket>>,
    pub drop_after: Option<u64>,
    pub stall_after: Option<u64>,
    pub stall_ms: Option<u64>,
}

pub(crate) enum Sink {
    Http(mpsc::Sender<io::Result<Bytes>>),
    Tcp(tokio::net::TcpStream),
}

impl Sink {
    async fn send(&mut self, b: Bytes) -> bool {
        match self {
            Sink::Http(tx) => tx.send(Ok(b)).await.is_ok(),
            Sink::Tcp(s) => tokio::io::AsyncWriteExt::write_all(s, &b).await.is_ok(),
        }
    }

    async fn closed(&self) {
        match self {
            Sink::Http(tx) => tx.closed().await,
            Sink::Tcp(_) => std::future::pending().await,
        }
    }

    async fn abort(&mut self) {
        if let Sink::Http(tx) = self {
            // hyper drops its write buffer when the body errors. Wait until it has taken
            // every queued chunk and had a chance to flush, so the client really receives
            // exactly `drop_after` bytes before the connection dies.
            for _ in 0..1000 {
                if tx.capacity() == tx.max_capacity() || tx.is_closed() {
                    break;
                }
                sleep(Duration::from_millis(1)).await;
            }
            sleep(Duration::from_millis(20)).await;
            let e = io::Error::new(io::ErrorKind::ConnectionAborted, "testsrv: drop_after");
            let _ = tx.send(Err(e)).await;
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PumpEnd {
    Complete,
    Dropped,
    Gone,
}

pub(crate) async fn pump(sink: &mut Sink, p: &StreamPlan, mut on_sent: impl FnMut(u64)) -> PumpEnd {
    let chunk_max: u64 = match p.rate {
        Some(r) => (r / 20).clamp(1024, 16 * 1024),
        None => 64 * 1024,
    };
    let start = Instant::now();
    let mut sent = 0u64;
    let mut stalled = false;
    while sent < p.len {
        let mut n = chunk_max.min(p.len - sent);
        if let Some(d) = p.drop_after {
            if sent >= d {
                sink.abort().await;
                return PumpEnd::Dropped;
            }
            n = n.min(d - sent);
        }
        if let Some(s) = p.stall_after {
            if !stalled && sent >= s {
                stalled = true;
                if let Some(ms) = p.stall_ms {
                    tokio::select! {
                        () = sleep(Duration::from_millis(ms)) => {}
                        () = sink.closed() => return PumpEnd::Gone,
                    }
                } else {
                    sink.closed().await;
                    return PumpEnd::Gone;
                }
            } else if !stalled {
                n = n.min(s - sent);
            }
        }
        if let Some(r) = p.rate {
            let due = start + Duration::from_secs_f64(sent as f64 / r.max(1) as f64);
            tokio::select! {
                () = sleep_until(due) => {}
                () = sink.closed() => return PumpEnd::Gone,
            }
        }
        if let Some(a) = &p.agg {
            let at = a.reserve(n);
            tokio::select! {
                () = sleep_until(at) => {}
                () = sink.closed() => return PumpEnd::Gone,
            }
        }
        let mut buf = vec![0u8; num::u64_to_usize(n)];
        content::fill(p.seed, p.version, p.from + sent, &mut buf);
        if !sink.send(Bytes::from(buf)).await {
            return PumpEnd::Gone;
        }
        sent += n;
        on_sent(n);
    }
    PumpEnd::Complete
}

pub(crate) fn record_sent(st: &State, key: &str, idx: usize, n: u64) {
    let mut g = st.lock();
    if let Some(ks) = g.keys.get_mut(key) {
        ks.bytes_sent += n;
        if let Some(l) = ks.log.get_mut(idx) {
            l.bytes_sent += n;
        }
    }
}
