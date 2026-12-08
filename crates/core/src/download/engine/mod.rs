//! The transfer: runs workers until the file is complete, the user stops it,
//! or an error ends it.
//!
//! The decisions live in [`state::Coordinator`]; this loop only does the I/O:
//! it starts worker tasks, passes their events on, publishes progress, and runs
//! the journal commits.

use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use http::{HeaderMap, HeaderValue};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{MissedTickBehavior, interval};
use tracing::debug;
use url::Url;

use self::ramp::Ramp;
use self::state::{Coordinator, End, Spawn, Start};
use super::checksum::{Frontier, HashState, hash_algo, hash_frontier};
use super::journal_io::{
    blocking, commit, host_key, journal_commit, journal_host_cap, remember_host,
};
use super::worker::{Active, Fault, Shared, WorkerEnd, until_stopped, worker};
use super::{DownloadError, DownloadView, Phase, Policy};
use crate::alloc::{Assignment, SegSnap, SegmentTable, WorkerId};
use crate::journal::{Journal, JournalRecord, RecordState};
use crate::proto::Identity;
use crate::storage::{self, PartFile};
use crate::transport::{HttpConn, HttpTransport};

pub(in crate::download) mod ramp;
mod state;

pub(in crate::download) use state::{Jitter, PROBE_WORKER};

/// Coordinator tick: progress is published at this rate (5 times a second).
const PROGRESS_TICK: Duration = Duration::from_millis(200);

pub(in crate::download) struct EngineCtx {
    pub(in crate::download) url: Url,
    pub(in crate::download) addrs: Vec<SocketAddr>,
    pub(in crate::download) headers: HeaderMap,
    pub(in crate::download) identity: Identity,
    pub(in crate::download) total: u64,
    pub(in crate::download) resumable: bool,
    pub(in crate::download) latency: f64,
}

pub(in crate::download) enum FirstConn {
    Streaming { conn: HttpConn, active: Active },
    Idle(HttpConn),
    None,
}

pub(in crate::download) enum EngineEnd {
    Complete { hash: Option<HashState> },
    Stopped { durable: u64 },
}

pub(in crate::download) enum Ev {
    Ready {
        w: WorkerId,
        after: Option<u64>,
        reply: oneshot::Sender<Assignment>,
    },
    /// A fresh connection delivered response headers after `secs` (connect + TTFB).
    Connected {
        w: WorkerId,
        secs: f64,
    },
    Fault {
        w: WorkerId,
        fault: Fault,
    },
    Fatal {
        err: DownloadError,
    },
    Exited {
        w: WorkerId,
    },
}

/// A background commit: the segments it saved, once they are on disk.
type Inflight = JoinHandle<Result<Vec<SegSnap>, DownloadError>>;

#[allow(clippy::too_many_arguments)]
pub(in crate::download) async fn engine(
    ctx: EngineCtx,
    table: SegmentTable,
    part: Arc<PartFile>,
    first: FirstConn,
    policy: &Policy,
    journal: &Arc<dyn Journal>,
    rec: &mut JournalRecord,
    progress: &watch::Sender<DownloadView>,
    mut ext_stop: watch::Receiver<bool>,
) -> Result<EngineEnd, DownloadError> {
    let transport = HttpTransport::new(policy.http.clone())?.with_limiter(policy.limiter.clone());
    let (stop_tx, stop_rx) = watch::channel(false);
    let primary = primary_addr(&first, &ctx);
    let sh = Arc::new(shared(
        &ctx, table, part, policy, transport, stop_rx, primary,
    ));
    let host = host_key(&ctx.url);
    let learned = learned_cap(&ctx, journal, &host).await;
    let mut co = coordinator(&ctx, policy, primary, learned, &sh.table());
    // Hash frontier: hash the contiguous prefix while downloading.
    // Aborted on every exit path (the task holds the part file open and polls).
    let mut frontier = Frontier(
        (rec.expected_digest.is_some() || policy.compute_sha256)
            .then(|| tokio::spawn(hash_frontier(sh.clone(), hash_algo(rec)))),
    );
    let (ev_tx, mut ev_rx) = mpsc::channel::<Ev>(256);
    adopt_first(first, &mut co, &sh, &ev_tx);
    progress.send_modify(|v| {
        v.phase = Phase::Downloading;
        v.cap = co.cap();
    });

    let mut tick = interval(PROGRESS_TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut inflight: Option<Inflight> = None;
    let end = loop {
        let spawns = co.fill(Instant::now(), &sh.table(), sh.limiter.rate());
        for s in spawns {
            spawn(s, None, None, &sh, &ev_tx);
        }
        if co.idle() {
            if let Some(h) = inflight.take() {
                let snap = h.await.ok().and_then(Result::ok);
                co.on_commit_settled(snap, &mut sh.table());
            }
            if let Some(end) = co.settle(&sh.table()) {
                break end;
            }
        }
        let stop = tokio::select! {
            ev = ev_rx.recv() => ev.is_some_and(|ev| on_event(&mut co, ev, &sh)),
            _ = tick.tick() => {
                let t = co.on_tick(Instant::now(), &sh.table());
                if t.commit {
                    // Periodic commits run in the background: a slow fsync (busy
                    // disk, lots of dirty pages) must not stall work assignment.
                    inflight = Some(start_commit(&sh, journal, rec));
                }
                progress.send_modify(|v| t.apply(v));
                false
            }
            done = async { match inflight.as_mut() { Some(h) => h.await, None => std::future::pending().await } }, if inflight.is_some() => {
                inflight = None;
                let r = done.unwrap_or_else(|e| Err(DownloadError::Io(io::Error::other(e.to_string()))));
                co.on_commit_done(r, &mut sh.table(), Instant::now())
            }
            () = until_stopped(&mut ext_stop), if !co.stopping() => {
                co.on_stop();
                true
            }
        };
        if stop {
            let _ = stop_tx.send(true);
        }
    };
    let saved = Saved {
        sh: &sh,
        journal,
        host: &host,
        learned,
    };
    saved.end(end, &co, rec, &mut frontier).await
}

/// The address of the first connection, or the first resolved one.
fn primary_addr(first: &FirstConn, ctx: &EngineCtx) -> SocketAddr {
    match first {
        FirstConn::Streaming { conn, .. } | FirstConn::Idle(conn) => conn.peer(),
        FirstConn::None => ctx
            .addrs
            .first()
            .copied()
            .unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 0))),
    }
}

/// The connection count that worked for this host last time, if any.
async fn learned_cap(ctx: &EngineCtx, journal: &Arc<dyn Journal>, host: &str) -> Option<u32> {
    if !ctx.resumable {
        return None;
    }
    let learned = journal_host_cap(journal, host).await;
    if let Some(l) = learned {
        debug!(
            host,
            learned = l,
            "starting at the connection count learned for this host"
        );
    }
    learned
}

/// The first worker takes over the connection of the first request.
fn adopt_first(first: FirstConn, co: &mut Coordinator, sh: &Arc<Shared>, ev: &mpsc::Sender<Ev>) {
    match first {
        FirstConn::Streaming { conn, active } => {
            let s = co.adopt_probe(true, Instant::now());
            spawn(s, Some(conn), Some(active), sh, ev);
        }
        FirstConn::Idle(conn) => {
            let s = co.adopt_probe(false, Instant::now());
            spawn(s, Some(conn), None, sh, ev);
        }
        FirstConn::None => {}
    }
}

/// What a worker task needs, shared by all of them.
fn shared(
    ctx: &EngineCtx,
    table: SegmentTable,
    part: Arc<PartFile>,
    policy: &Policy,
    transport: HttpTransport,
    stop: watch::Receiver<bool>,
    primary: SocketAddr,
) -> Shared {
    Shared {
        table: Mutex::new(table),
        part,
        url: ctx.url.clone(),
        headers: ctx.headers.clone(),
        if_range: ctx
            .identity
            .if_range()
            .and_then(|v| HeaderValue::from_str(&v).ok()),
        identity: ctx.identity.clone(),
        resumable: ctx.resumable,
        ignore_mtime: policy.ignore_mtime,
        total: ctx.total,
        transport,
        stall: policy.stall_timeout,
        drain_max: policy.drain_max,
        buffer_size: policy.buffer_size.max(64 << 10),
        stop,
        limiter: policy.limiter.clone(),
        primary,
        written: tokio::sync::Notify::new(),
    }
}

fn coordinator(
    ctx: &EngineCtx,
    policy: &Policy,
    primary: SocketAddr,
    learned: Option<u32>,
    table: &SegmentTable,
) -> Coordinator {
    let now = Instant::now();
    // A server without ranges gets one connection: nothing else can help.
    let cap = if ctx.resumable {
        policy.max_connections
    } else {
        1
    };
    let adaptive = policy.adaptive && ctx.resumable;
    let ramp = Ramp::new(cap, learned, adaptive, now, table.claimed_bytes());
    let start = Start {
        addrs: &ctx.addrs,
        primary,
        resumable: ctx.resumable,
        ramp,
        latency: ctx.latency,
        commit_interval: policy.commit_interval,
    };
    Coordinator::new(start, table, Jitter::new(), now)
}

/// Pass a worker's event to the coordinator. Returns true when all workers
/// must stop.
fn on_event(co: &mut Coordinator, ev: Ev, sh: &Shared) -> bool {
    match ev {
        Ev::Ready { w, after, reply } => {
            let rate = sh.limiter.rate();
            let a = co.on_ready(w, after, &mut sh.table(), rate, Instant::now());
            let _ = reply.send(a);
            false
        }
        Ev::Connected { w, secs } => {
            co.on_connected(w, secs);
            false
        }
        Ev::Fault { w, fault } => co.on_fault(w, &fault, &mut sh.table(), Instant::now()),
        Ev::Fatal { err } => {
            co.on_fatal(err);
            true
        }
        Ev::Exited { w } => {
            co.on_exited(w);
            false
        }
    }
}

/// Start a worker task. It reports a fault or a fatal error, then always
/// `Exited`.
fn spawn(
    s: Spawn,
    conn: Option<HttpConn>,
    active: Option<Active>,
    sh: &Arc<Shared>,
    ev: &mpsc::Sender<Ev>,
) {
    let sh = sh.clone();
    let ev = ev.clone();
    tokio::spawn(async move {
        let w = s.w;
        match worker(w, s.addr, conn, active, &sh, &ev, &s.bytes).await {
            Ok(()) => {}
            Err(WorkerEnd::Fault(fault)) => {
                let _ = ev.send(Ev::Fault { w, fault }).await;
            }
            Err(WorkerEnd::Fatal(err)) => {
                let _ = ev.send(Ev::Fatal { err }).await;
            }
        }
        let _ = ev.send(Ev::Exited { w }).await;
    });
}

/// A background commit, in the same order as [`commit`]: snapshot, sync the
/// part file, write the journal. The table marks the bytes durable when it
/// is done.
fn start_commit(sh: &Shared, journal: &Arc<dyn Journal>, rec: &JournalRecord) -> Inflight {
    let snap = sh.table().snapshot();
    let mut r = rec.clone();
    r.state = RecordState::Downloading;
    r.segments = SegmentTable::coalesce(&snap);
    let (part, j) = (sh.part.clone(), journal.clone());
    tokio::spawn(async move {
        let permit = storage::io_gate::sync().await;
        blocking(move || part.sync_data()).await?;
        drop(permit);
        journal_commit(&j, &r).await?;
        Ok::<_, DownloadError>(snap)
    })
}

/// The last save of a transfer, and what it learned about the host.
struct Saved<'a> {
    sh: &'a Shared,
    journal: &'a Arc<dyn Journal>,
    host: &'a str,
    learned: Option<u32>,
}

impl Saved<'_> {
    async fn end(
        &self,
        end: End,
        co: &Coordinator,
        rec: &mut JournalRecord,
        frontier: &mut Frontier,
    ) -> Result<EngineEnd, DownloadError> {
        match end {
            End::Failed(e) => {
                commit(self.sh, self.journal, rec, RecordState::Paused).await?;
                remember_host(self.journal, self.host, co.learned(false, self.learned)).await;
                Err(e)
            }
            End::Stopped => {
                commit(self.sh, self.journal, rec, RecordState::Paused).await?;
                remember_host(self.journal, self.host, co.learned(false, self.learned)).await;
                Ok(EngineEnd::Stopped {
                    durable: self.sh.table().durable_bytes(),
                })
            }
            End::Complete => {
                commit(self.sh, self.journal, rec, RecordState::Downloading).await?;
                remember_host(self.journal, self.host, co.learned(true, self.learned)).await;
                let hash = match frontier.0.take() {
                    Some(h) => h.await.ok().flatten(),
                    None => None,
                };
                Ok(EngineEnd::Complete { hash })
            }
            End::Stalled(last_fault) => {
                commit(self.sh, self.journal, rec, RecordState::Paused).await?;
                Err(DownloadError::Stalled(last_fault))
            }
        }
    }
}
