//! The transfer: runs workers until the file is complete, the user stops it,
//! or an error ends it.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use http::{HeaderMap, HeaderValue};
use rdm_model::num;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{MissedTickBehavior, interval};
use tracing::{debug, info, warn};
use url::Url;

use self::ramp::Ramp;
use super::checksum::{Frontier, HashState, hash_algo, hash_frontier};
use super::journal_io::{
    blocking, commit, host_key, journal_commit, journal_host_cap, remember_host,
};
use super::worker::{Active, Fault, Shared, WorkerEnd, until_stopped, worker};
use super::{ConnView, DownloadError, DownloadView, Phase, Policy, SegmentView};
use crate::alloc::{Assignment, Estimates, SegSnap, SegmentTable, WorkerId};
use crate::journal::{Journal, JournalRecord, RecordState};
use crate::limit::Limiter;
use crate::proto::Identity;
use crate::storage::{self, PartFile};
use crate::transport::{HttpConn, HttpTransport};

pub(in crate::download) mod ramp;

/// Commit early after this many newly written bytes (bounded fsync bursts).
const COMMIT_DIRTY: u64 = 512 << 20;

pub(in crate::download) const PROBE_WORKER: WorkerId = 1;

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

struct WorkerInfo {
    ep: usize,
    pub(in crate::download) bytes: Arc<AtomicU64>,
    last_bytes: u64,
    pub(in crate::download) rate: f64,
    first_byte_at: Option<Instant>,
    bytes_at_first: u64,
}

struct Endpoint {
    pub(in crate::download) addr: SocketAddr,
    pub(in crate::download) live: u32,
    /// Successful connections so far.
    pub(in crate::download) ok: u32,
    pub(in crate::download) fails: u32,
    quarantined_until: Option<Instant>,
}

/// Full-jitter random delays (no external RNG needed).
pub(in crate::download) struct Jitter(pub(in crate::download) u64);

impl Jitter {
    pub(in crate::download) fn new() -> Self {
        let seed = SystemTime::now().duration_since(UNIX_EPOCH).map_or(7, |d| {
            d.as_secs().rotate_left(32) ^ u64::from(d.subsec_nanos())
        });
        Self(seed | 1)
    }

    pub(in crate::download) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub(in crate::download) fn upto(&mut self, max: Duration) -> Duration {
        let ms = u64::try_from(max.as_millis().max(1)).unwrap_or(u64::MAX);
        Duration::from_millis(self.next() % ms)
    }
}

#[allow(clippy::too_many_arguments)]
#[expect(clippy::too_many_lines, reason = "split in pass 2 (engine)")]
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
    let primary = match &first {
        FirstConn::Streaming { conn, .. } | FirstConn::Idle(conn) => conn.peer(),
        FirstConn::None => ctx
            .addrs
            .first()
            .copied()
            .unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 0))),
    };
    let sh = Arc::new(Shared {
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
        stop: stop_rx,
        limiter: policy.limiter.clone(),
        primary,
        written: tokio::sync::Notify::new(),
    });
    let mut endpoints: Vec<Endpoint> = ctx
        .addrs
        .iter()
        .map(|a| Endpoint {
            addr: *a,
            live: 0,
            ok: u32::from(*a == primary),
            fails: 0,
            quarantined_until: None,
        })
        .collect();
    if !endpoints.iter().any(|e| e.addr == primary) {
        endpoints.insert(
            0,
            Endpoint {
                addr: primary,
                live: 0,
                ok: 1,
                fails: 0,
                quarantined_until: None,
            },
        );
    }
    let (ev_tx, mut ev_rx) = mpsc::channel::<Ev>(256);
    let mut workers: HashMap<WorkerId, WorkerInfo> = HashMap::new();
    let mut next_w: WorkerId = PROBE_WORKER + 1;
    let now = Instant::now();
    let host = host_key(&ctx.url);
    let learned = if ctx.resumable {
        journal_host_cap(journal, &host).await
    } else {
        None
    };
    let mut ramp = Ramp::new(
        if ctx.resumable {
            policy.max_connections
        } else {
            1
        },
        learned,
        policy.adaptive && ctx.resumable,
        now,
        sh.table().claimed_bytes(),
    );
    if let Some(l) = learned {
        debug!(
            host,
            learned = l,
            "starting at the connection count learned for this host"
        );
    }
    let mut latency = ctx.latency.max(0.001);
    let mut backoffs: Vec<Instant> = Vec::new();
    let mut fault_streak = 0u32;
    let mut faults_no_progress = 0u32;
    let mut no_range = 0u32;
    let mut last_fault = String::new();
    let mut fatal: Option<DownloadError> = None;
    let mut stopping = false;
    let mut jitter = Jitter::new();
    let mut last_claimed = sh.table().claimed_bytes();
    let mut speed = Ewma::new(1.0);
    let mut speed_slow = Ewma::new(5.0);
    let mut last_tick = Instant::now();
    let mut last_commit = Instant::now();
    let mut inflight: Option<tokio::task::JoinHandle<Result<Vec<SegSnap>, DownloadError>>> = None;
    let mut written_at_commit = sh.table().written_bytes();
    // Hash frontier: hash the contiguous prefix while downloading.
    // Aborted on every exit path (the task holds the part file open and polls).
    let mut frontier = Frontier(
        (rec.expected_digest.is_some() || policy.compute_sha256)
            .then(|| tokio::spawn(hash_frontier(sh.clone(), hash_algo(rec)))),
    );

    // Spawn the first worker from the probe/validation connection.
    let primary_ep = endpoints
        .iter()
        .position(|e| e.addr == primary)
        .unwrap_or(0);
    match first {
        FirstConn::Streaming { conn, active } => {
            spawn_worker(
                PROBE_WORKER,
                primary_ep,
                &mut endpoints,
                Some(conn),
                Some(active),
                &sh,
                &ev_tx,
                &mut workers,
            );
            if let Some(i) = workers.get_mut(&PROBE_WORKER) {
                i.first_byte_at = Some(Instant::now());
            }
        }
        FirstConn::Idle(conn) => {
            spawn_worker(
                PROBE_WORKER,
                primary_ep,
                &mut endpoints,
                Some(conn),
                None,
                &sh,
                &ev_tx,
                &mut workers,
            );
        }
        FirstConn::None => {}
    }
    progress.send_modify(|v| {
        v.phase = Phase::Downloading;
        v.cap = ramp.cap;
    });

    let mut tick = interval(PROGRESS_TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        // Fill free slots.
        let now = Instant::now();
        backoffs.retain(|t| *t > now);
        if !stopping && fatal.is_none() && faults_no_progress < 8 {
            let est = estimates(&workers, latency);
            loop {
                let used = num::usize_to_u32(workers.len() + backoffs.len());
                if used >= limited_target(ramp.target, &sh.limiter) {
                    break;
                }
                let has_work = {
                    let t = sh.table();
                    !t.fully_claimed() && t.has_work_for_new(&est)
                };
                if !has_work {
                    break;
                }
                let ep = choose_endpoint(&mut endpoints, now, primary_ep);
                let w = next_w;
                next_w += 1;
                spawn_worker(w, ep, &mut endpoints, None, None, &sh, &ev_tx, &mut workers);
            }
        }
        if workers.is_empty() {
            if let Some(h) = inflight.take()
                && let Ok(Ok(snap)) = h.await
            {
                let mut t = sh.table();
                t.mark_durable(&snap);
                t.compact();
            }
            if let Some(e) = fatal.take() {
                commit(&sh, journal, rec, RecordState::Paused).await?;
                remember_host(journal, &host, ramp.learned(false, learned)).await;
                return Err(e);
            }
            if stopping {
                commit(&sh, journal, rec, RecordState::Paused).await?;
                remember_host(journal, &host, ramp.learned(false, learned)).await;
                return Ok(EngineEnd::Stopped {
                    durable: sh.table().durable_bytes(),
                });
            }
            if sh.table().fully_written() {
                commit(&sh, journal, rec, RecordState::Downloading).await?;
                remember_host(journal, &host, ramp.learned(true, learned)).await;
                let hash = match frontier.0.take() {
                    Some(h) => h.await.ok().flatten(),
                    None => None,
                };
                return Ok(EngineEnd::Complete { hash });
            }
            if backoffs.is_empty() && faults_no_progress >= 8 {
                commit(&sh, journal, rec, RecordState::Paused).await?;
                return Err(DownloadError::Stalled(last_fault));
            }
        }

        tokio::select! {
            ev = ev_rx.recv() => {
                let Some(ev) = ev else { continue };
                match ev {
                    Ev::Ready { w, after, reply } => {
                        let a = if stopping || fatal.is_some() || (num::usize_to_u32(workers.len()) > limited_target(ramp.target, &sh.limiter) && after.is_some()) {
                            sh.table().release(w);
                            Assignment::Retire
                        } else {
                            let est = estimates(&workers, latency);
                            sh.table().assign(w, &est, after)
                        };
                        if after.is_some() {
                            fault_streak = 0;
                        }
                        if let Assignment::Race { from, to, .. } = a {
                            debug!(w, from, to, "endgame race");
                        }
                        let _ = reply.send(a);
                    }
                    Ev::Connected { w, secs } => {
                        latency = 0.7 * latency + 0.3 * secs;
                        if let Some(i) = workers.get(&w) {
                            endpoints[i.ep].ok += 1;
                            endpoints[i.ep].fails = 0;
                        }
                    }
                    Ev::Fault { w, fault } => {
                        sh.table().release(w);
                        let ep = workers.get(&w).map(|i| i.ep);
                        debug!(w, %fault, "worker fault");
                        last_fault = fault.to_string();
                        if !sh.resumable {
                            // The one connection of a download this server can't
                            // continue is gone. No other connection can pick up
                            // mid-file, so the attempt ends and `run` downloads the
                            // file again from the start.
                            warn!(%fault, "connection lost; this server can't resume, starting over");
                            if fatal.is_none() {
                                fatal = Some(DownloadError::ConnectionLost);
                            }
                            let _ = stop_tx.send(true);
                            continue;
                        }
                        fault_streak += 1;
                        faults_no_progress += 1;
                        // First fault after good progress: reconnect at once (a dropped
                        // connection is usually a one-off). Repeated faults back off.
                        let mut delay = if fault_streak <= 1 {
                            Duration::ZERO
                        } else {
                            jitter.upto(Duration::from_secs(60).min(Duration::from_millis(500) * 2u32.pow(fault_streak.min(7))))
                        };
                        match &fault {
                            Fault::Throttled(_, ra) => {
                                ramp.throttle(num::usize_to_u32(workers.len()), Instant::now());
                                if let Some(s) = ra {
                                    delay = delay.max(Duration::from_secs((*s).min(600)));
                                }
                            }
                            Fault::Connect(e) => {
                                if let Some(ep) = ep {
                                    let epx = &mut endpoints[ep];
                                    epx.fails += 1;
                                    if epx.ok == 0 {
                                        // Never worked (like an IPv6 address the server doesn't
                                        // listen on): a dead endpoint, not a throttling host.
                                        epx.quarantined_until = Some(Instant::now() + Duration::from_secs(300));
                                        delay = Duration::ZERO;
                                    } else {
                                        if epx.fails >= 3 {
                                            epx.quarantined_until = Some(Instant::now() + Duration::from_secs(300));
                                        }
                                        if e.is_refusal() {
                                            ramp.throttle(num::usize_to_u32(workers.len()), Instant::now());
                                        }
                                    }
                                }
                            }
                            Fault::EndpointBad(why) => {
                                if let Some(ep) = ep {
                                    warn!(addr = %endpoints[ep].addr, why, "quarantining endpoint");
                                    endpoints[ep].quarantined_until = Some(Instant::now() + Duration::from_hours(24));
                                }
                                delay = Duration::ZERO;
                            }
                            Fault::NoRange => {
                                no_range += 1;
                                if no_range >= 2 {
                                    fatal = Some(DownloadError::NotResumable("the server stopped honoring range requests".into()));
                                    let _ = stop_tx.send(true);
                                }
                            }
                            // Like any bad answer: retried with backoff, and 8 in a row
                            // without progress end the attempt (`Stalled`).
                            Fault::Stall | Fault::Transient(_) | Fault::WrongRange(_) => {}
                        }
                        backoffs.push(Instant::now() + delay);
                    }
                    Ev::Fatal { err } => {
                        warn!(%err, "fatal download error");
                        if fatal.is_none() {
                            fatal = Some(err);
                        }
                        let _ = stop_tx.send(true);
                    }
                    Ev::Exited { w } => {
                        if let Some(i) = workers.remove(&w) {
                            endpoints[i.ep].live = endpoints[i.ep].live.saturating_sub(1);
                        }
                    }
                }
            }
            _ = tick.tick() => {
                let now = Instant::now();
                let dt = now.duration_since(last_tick).as_secs_f64().max(1e-3);
                last_tick = now;
                for i in workers.values_mut() {
                    let b = i.bytes.load(Ordering::Relaxed);
                    let d = b.saturating_sub(i.last_bytes);
                    if d > 0 && i.first_byte_at.is_none() {
                        // Bytes of this first tick arrived during the previous interval.
                        i.first_byte_at = now.checked_sub(Duration::from_secs_f64(dt)).or(Some(now));
                        i.bytes_at_first = i.last_bytes;
                    }
                    i.last_bytes = b;
                    // Plain average for the first 3 s, then a moving average over about
                    // 3 s. A moving average that starts at 0 makes new connections look
                    // slow, which skews splits and starts needless endgame races.
                    match i.first_byte_at.map(|t| now.duration_since(t).as_secs_f64()) {
                        Some(el) if el < 3.0 => i.rate = b.saturating_sub(i.bytes_at_first) as f64 / el.max(dt),
                        Some(_) => {
                            let alpha = 1.0 - (-dt / 3.0f64).exp();
                            i.rate += alpha * (d as f64 / dt - i.rate);
                        }
                        None => {}
                    }
                }
                let (claimed, durable, views, total) = {
                    let t = sh.table();
                    let views = t.segments().iter().map(|s| SegmentView {
                        start: s.start, end: s.end, cursor: s.cursor, durable: s.durable, claimers: s.claimers.clone(),
                    }).collect::<Vec<_>>();
                    (t.claimed_bytes(), t.durable_bytes(), views, t.total())
                };
                if claimed > last_claimed {
                    faults_no_progress = 0;
                }
                let inst = claimed.saturating_sub(last_claimed) as f64 / dt;
                last_claimed = claimed;
                speed.update(inst, dt);
                speed_slow.update(inst, dt);
                ramp.tick(now, claimed, num::usize_to_u32(workers.len()), latency);
                let conns = workers.iter().map(|(id, i)| ConnView {
                    id: *id,
                    peer: endpoints[i.ep].addr,
                    bytes: i.bytes.load(Ordering::Relaxed),
                    speed: i.rate,
                }).collect();
                let eta = (speed_slow.value > 1.0).then(|| Duration::from_secs_f64(total.saturating_sub(claimed) as f64 / speed_slow.value));
                progress.send_modify(|v| {
                    v.received = claimed;
                    v.durable = durable;
                    v.speed = speed.value;
                    v.eta = eta;
                    v.live = num::usize_to_u32(workers.len());
                    v.target = ramp.target;
                    v.cap = ramp.cap;
                    v.segments = views;
                    v.connections = conns;
                });
                // Commit on time, or early after COMMIT_DIRTY bytes so each fsync flushes
                // a bounded amount (fast links would otherwise build multi-GB bursts).
                let written_now = sh.table().written_bytes();
                if inflight.is_none()
                    && (now.duration_since(last_commit) >= policy.commit_interval
                        || written_now.saturating_sub(written_at_commit) >= COMMIT_DIRTY)
                {
                    written_at_commit = written_now;
                    // Periodic commits run in the background: a slow fsync (busy disk,
                    // lots of dirty pages) must not stall work assignment.
                    let snap = sh.table().snapshot();
                    let mut r = rec.clone();
                    r.state = RecordState::Downloading;
                    r.segments = SegmentTable::coalesce(&snap);
                    let (part, j) = (sh.part.clone(), journal.clone());
                    inflight = Some(tokio::spawn(async move {
                        let permit = storage::io_gate::sync().await;
                        blocking(move || part.sync_data()).await?;
                        drop(permit);
                        journal_commit(&j, &r).await?;
                        Ok::<_, DownloadError>(snap)
                    }));
                }
            }
            done = async { match inflight.as_mut() { Some(h) => h.await, None => std::future::pending().await } }, if inflight.is_some() => {
                inflight = None;
                last_commit = Instant::now();
                match done {
                    Ok(Ok(snap)) => {
                        let mut t = sh.table();
                        t.mark_durable(&snap);
                        t.compact();
                    }
                    Ok(Err(e)) => {
                        fatal.get_or_insert(e);
                        let _ = stop_tx.send(true);
                    }
                    Err(e) => {
                        fatal.get_or_insert(DownloadError::Io(io::Error::other(e.to_string())));
                        let _ = stop_tx.send(true);
                    }
                }
            }
            () = until_stopped(&mut ext_stop), if !stopping => {
                info!("stop requested; flushing and pausing");
                stopping = true;
                let _ = stop_tx.send(true);
            }
        }
    }
}

/// Coordinator tick: progress is published at this rate (5 times a second).
const PROGRESS_TICK: Duration = Duration::from_millis(200);

/// Bytes per second one connection is worth under a speed limit: more connections
/// than `limit / this` only add overhead.
const LIMITED_PER_CONN: u64 = 256 << 10;

/// The connection target, lowered while a speed limit is set.
fn limited_target(target: u32, limiter: &Limiter) -> u32 {
    match limiter.rate() {
        Some(r) => target.min(u32::try_from((r / LIMITED_PER_CONN).max(1)).unwrap_or(u32::MAX)),
        None => target,
    }
}

struct Ewma {
    tau: f64,
    pub(in crate::download) value: f64,
}

impl Ewma {
    pub(in crate::download) fn new(tau: f64) -> Self {
        Self { tau, value: 0.0 }
    }

    fn update(&mut self, x: f64, dt: f64) {
        let a = 1.0 - (-dt / self.tau).exp();
        self.value += a * (x - self.value);
    }
}

fn estimates(workers: &HashMap<WorkerId, WorkerInfo>, latency: f64) -> Estimates {
    let now = Instant::now();
    let rates: HashMap<WorkerId, f64> = workers
        .iter()
        .filter(|(_, i)| {
            i.first_byte_at
                .is_some_and(|t| now.duration_since(t) >= Duration::from_secs(1))
                && i.rate > 0.0
        })
        .map(|(w, i)| (*w, i.rate))
        .collect();
    let mut v: Vec<f64> = rates.values().copied().collect();
    v.sort_by(f64::total_cmp);
    let new_rate = (!v.is_empty()).then(|| v[v.len() / 2]);
    Estimates {
        rates,
        new_rate,
        latency,
    }
}

fn choose_endpoint(eps: &mut [Endpoint], now: Instant, primary: usize) -> usize {
    let healthy = |e: &Endpoint| e.quarantined_until.is_none_or(|t| t <= now);
    eps.iter()
        .enumerate()
        .filter(|(_, e)| healthy(e))
        .min_by_key(|(i, e)| (e.live, *i))
        .map_or(primary, |(i, _)| i)
}

#[allow(clippy::too_many_arguments)]
fn spawn_worker(
    w: WorkerId,
    ep: usize,
    endpoints: &mut [Endpoint],
    conn: Option<HttpConn>,
    active: Option<Active>,
    sh: &Arc<Shared>,
    ev: &mpsc::Sender<Ev>,
    workers: &mut HashMap<WorkerId, WorkerInfo>,
) {
    let bytes = Arc::new(AtomicU64::new(0));
    endpoints[ep].live += 1;
    workers.insert(
        w,
        WorkerInfo {
            ep,
            bytes: bytes.clone(),
            last_bytes: 0,
            rate: 0.0,
            first_byte_at: None,
            bytes_at_first: 0,
        },
    );
    let addr = endpoints[ep].addr;
    let sh = sh.clone();
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = worker(w, addr, conn, active, &sh, &ev, &bytes).await;
        match r {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_bounds() {
        let mut j = Jitter::new();
        for _ in 0..1000 {
            assert!(j.upto(Duration::from_millis(100)) < Duration::from_millis(100));
        }
    }
}
