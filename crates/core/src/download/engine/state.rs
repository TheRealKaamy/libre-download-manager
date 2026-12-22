//! What the transfer decides, as plain data: when to open another connection,
//! what to do after a fault, how fast it goes, when to save progress, and how
//! it ends.
//!
//! [`Coordinator`] starts no tasks, opens no sockets and reads no clock. The
//! loop in `engine/mod.rs` gives it each event with the current time and
//! carries out what it answers. That keeps every rule here testable with
//! simulated time and a plain [`SegmentTable`].

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ldm_model::num;
use tracing::{debug, info, warn};

use super::ramp::{CapUpdate, Ramp};
use crate::alloc::{Assignment, Estimates, SegSnap, SegmentTable, WorkerId};
use crate::download::worker::Fault;
use crate::download::{ConnView, DownloadError, DownloadView, SegmentView};

/// The worker that inherits the connection of the first request.
pub(in crate::download) const PROBE_WORKER: WorkerId = 1;

/// The longest wait between retries, for a connection and for a whole
/// attempt. A server's Retry-After can ask for longer.
pub(in crate::download) const MAX_RETRY_WAIT: Duration = Duration::from_secs(15);

/// Commit early after this many newly written bytes (bounded fsync bursts).
const COMMIT_DIRTY: u64 = 512 << 20;

/// Bytes per second one connection is worth under a speed limit: more connections
/// than `limit / this` only add overhead.
const LIMITED_PER_CONN: u64 = 256 << 10;

/// Faults in a row without a single new byte that end the attempt.
const MAX_FAULTS_WITHOUT_PROGRESS: u32 = 8;

/// How long a server address that never worked, or failed 3 times, is skipped.
const QUARANTINE: Duration = Duration::from_secs(300);

/// How long a server address that answered for a different file is skipped.
const QUARANTINE_BAD: Duration = Duration::from_hours(24);

/// A worker the loop should start.
pub(in crate::download) struct Spawn {
    pub(in crate::download) w: WorkerId,
    pub(in crate::download) addr: SocketAddr,
    /// Bytes this worker has taken, counted by the worker, read on each tick.
    pub(in crate::download) bytes: Arc<AtomicU64>,
}

/// How the transfer ends, once no worker is left.
#[derive(Debug)]
pub(in crate::download) enum End {
    /// A fatal error: save as paused, then report it.
    Failed(DownloadError),
    /// The user stopped it: save as paused.
    Stopped,
    /// Every byte is written.
    Complete,
    /// Too many faults without progress; holds the last one.
    Stalled(String),
}

/// What a tick produced: the progress to publish, and whether to start a
/// background commit now.
pub(in crate::download) struct Tick {
    received: u64,
    durable: u64,
    speed: f64,
    eta: Option<Duration>,
    live: u32,
    target: u32,
    cap: u32,
    segments: Vec<SegmentView>,
    connections: Vec<ConnView>,
    pub(in crate::download) commit: bool,
}

impl Tick {
    pub(in crate::download) fn apply(self, v: &mut DownloadView) {
        v.received = self.received;
        v.durable = self.durable;
        v.speed = self.speed;
        v.eta = self.eta;
        v.live = self.live;
        v.target = self.target;
        v.cap = self.cap;
        v.segments = self.segments;
        v.connections = self.connections;
    }
}

/// Where the transfer starts from.
pub(in crate::download) struct Start<'a> {
    /// The server's addresses, as resolved.
    pub(in crate::download) addrs: &'a [SocketAddr],
    /// The address of the first request's connection.
    pub(in crate::download) primary: SocketAddr,
    /// The server takes range requests, so a lost connection can be replaced.
    pub(in crate::download) resumable: bool,
    pub(in crate::download) ramp: Ramp,
    /// Seconds from connect to first byte, measured on the first request.
    pub(in crate::download) latency: f64,
    pub(in crate::download) commit_interval: Duration,
}

/// The transfer's bookkeeping. See the module comment.
pub(in crate::download) struct Coordinator {
    workers: HashMap<WorkerId, WorkerInfo>,
    endpoints: Vec<Endpoint>,
    primary_ep: usize,
    next_w: WorkerId,
    resumable: bool,
    ramp: Ramp,
    latency: f64,
    /// When each backed-off connection may come back; each holds a slot.
    backoffs: Vec<Instant>,
    fault_streak: u32,
    faults_no_progress: u32,
    no_range: u32,
    last_fault: String,
    fatal: Option<DownloadError>,
    stopping: bool,
    jitter: Jitter,
    speed: Ewma,
    speed_slow: Ewma,
    last_claimed: u64,
    last_tick: Instant,
    commit_interval: Duration,
    last_commit: Instant,
    written_at_commit: u64,
    commit_running: bool,
}

impl Coordinator {
    pub(in crate::download) fn new(
        s: Start<'_>,
        table: &SegmentTable,
        jitter: Jitter,
        now: Instant,
    ) -> Self {
        let mut endpoints: Vec<Endpoint> = s
            .addrs
            .iter()
            .map(|a| Endpoint::new(*a, u32::from(*a == s.primary)))
            .collect();
        if !endpoints.iter().any(|e| e.addr == s.primary) {
            endpoints.insert(0, Endpoint::new(s.primary, 1));
        }
        let primary_ep = endpoints
            .iter()
            .position(|e| e.addr == s.primary)
            .unwrap_or(0);
        Self {
            workers: HashMap::new(),
            endpoints,
            primary_ep,
            next_w: PROBE_WORKER + 1,
            resumable: s.resumable,
            ramp: s.ramp,
            latency: s.latency.max(0.001),
            backoffs: Vec::new(),
            fault_streak: 0,
            faults_no_progress: 0,
            no_range: 0,
            last_fault: String::new(),
            fatal: None,
            stopping: false,
            jitter,
            speed: Ewma::new(1.0),
            speed_slow: Ewma::new(5.0),
            last_claimed: table.claimed_bytes(),
            last_tick: now,
            commit_interval: s.commit_interval,
            last_commit: now,
            written_at_commit: table.written_bytes(),
            commit_running: false,
        }
    }

    /// The connection cap right now, for the first progress update.
    pub(in crate::download) fn cap(&self) -> u32 {
        self.ramp.cap
    }

    pub(in crate::download) fn stopping(&self) -> bool {
        self.stopping
    }

    /// No worker is running.
    pub(in crate::download) fn idle(&self) -> bool {
        self.workers.is_empty()
    }

    /// What to remember about this host's connection limit.
    pub(in crate::download) fn learned(&self, completed: bool, previous: Option<u32>) -> CapUpdate {
        self.ramp.learned(completed, previous)
    }

    /// The first request's connection becomes the first worker. `streaming`:
    /// it already delivers bytes.
    pub(in crate::download) fn adopt_probe(&mut self, streaming: bool, now: Instant) -> Spawn {
        let s = self.add_worker(PROBE_WORKER, self.primary_ep);
        if streaming && let Some(i) = self.workers.get_mut(&PROBE_WORKER) {
            i.first_byte_at = Some(now);
        }
        s
    }

    /// New workers for the free slots. `rate`: the speed limit, if one is set.
    pub(in crate::download) fn fill(
        &mut self,
        now: Instant,
        table: &SegmentTable,
        rate: Option<u64>,
    ) -> Vec<Spawn> {
        self.backoffs.retain(|t| *t > now);
        let mut out = Vec::new();
        if self.stopping
            || self.fatal.is_some()
            || self.faults_no_progress >= MAX_FAULTS_WITHOUT_PROGRESS
        {
            return out;
        }
        let est = estimates(&self.workers, self.latency, now);
        loop {
            let used = num::usize_to_u32(self.workers.len() + self.backoffs.len());
            if used >= limited_target(self.ramp.target, rate) {
                break;
            }
            if table.fully_claimed() || !table.has_work_for_new(&est) {
                break;
            }
            let ep = choose_endpoint(&mut self.endpoints, now, self.primary_ep);
            let w = self.next_w;
            self.next_w += 1;
            out.push(self.add_worker(w, ep));
        }
        out
    }

    fn add_worker(&mut self, w: WorkerId, ep: usize) -> Spawn {
        let bytes = Arc::new(AtomicU64::new(0));
        self.endpoints[ep].live += 1;
        self.workers.insert(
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
        Spawn {
            w,
            addr: self.endpoints[ep].addr,
            bytes,
        }
    }

    /// A worker asks for work. `after`: the end of the range it just finished.
    pub(in crate::download) fn on_ready(
        &mut self,
        w: WorkerId,
        after: Option<u64>,
        table: &mut SegmentTable,
        rate: Option<u64>,
        now: Instant,
    ) -> Assignment {
        let too_many = num::usize_to_u32(self.workers.len())
            > limited_target(self.ramp.target, rate)
            && after.is_some();
        let a = if self.stopping || self.fatal.is_some() || too_many {
            table.release(w);
            Assignment::Retire
        } else {
            let est = estimates(&self.workers, self.latency, now);
            table.assign(w, &est, after)
        };
        if after.is_some() {
            self.fault_streak = 0;
        }
        if let Assignment::Race { from, to, .. } = a {
            debug!(w, from, to, "endgame race");
        }
        a
    }

    /// A new connection answered after `secs` (connect and first byte).
    pub(in crate::download) fn on_connected(&mut self, w: WorkerId, secs: f64) {
        self.latency = 0.7 * self.latency + 0.3 * secs;
        if let Some(i) = self.workers.get(&w) {
            self.endpoints[i.ep].ok += 1;
            self.endpoints[i.ep].fails = 0;
        }
    }

    /// A worker hit a fault it can come back from. Returns true when all
    /// workers must stop.
    pub(in crate::download) fn on_fault(
        &mut self,
        w: WorkerId,
        fault: &Fault,
        table: &mut SegmentTable,
        now: Instant,
    ) -> bool {
        table.release(w);
        let ep = self.workers.get(&w).map(|i| i.ep);
        debug!(w, %fault, "worker fault");
        self.last_fault = fault.to_string();
        if !self.resumable {
            // The one connection of a download this server can't continue is
            // gone. No other connection can pick up mid-file, so the attempt
            // ends and `run` downloads the file again from the start.
            warn!(%fault, "connection lost; this server can't resume, starting over");
            self.fatal.get_or_insert(DownloadError::ConnectionLost);
            return true;
        }
        self.fault_streak += 1;
        self.faults_no_progress += 1;
        // First fault after good progress: reconnect at once (a dropped
        // connection is usually a one-off). Repeated faults wait 1, 2, 4, 8,
        // then 15 s.
        let mut delay = if self.fault_streak <= 1 {
            Duration::ZERO
        } else {
            self.jitter
                .backoff(self.fault_streak - 2, Duration::from_secs(1))
        };
        let mut stop = false;
        let live = num::usize_to_u32(self.workers.len());
        // This connection is closed. Its `Exited` can arrive after the next
        // fault, which must not count it again.
        self.on_exited(w);
        match fault {
            Fault::Throttled(_, retry_after) => {
                self.ramp.throttle(live, now);
                if let Some(s) = retry_after {
                    delay = delay.max(Duration::from_secs((*s).min(600)));
                }
            }
            Fault::Connect(e) => {
                if let Some(ep) = ep {
                    let epx = &mut self.endpoints[ep];
                    epx.fails += 1;
                    if epx.ok == 0 {
                        // Never worked (like an IPv6 address the server doesn't
                        // listen on): a dead endpoint, not a throttling host.
                        epx.quarantined_until = Some(now + QUARANTINE);
                        delay = Duration::ZERO;
                    } else {
                        if epx.fails >= 3 {
                            epx.quarantined_until = Some(now + QUARANTINE);
                        }
                        if e.is_refusal() {
                            self.ramp.throttle(live, now);
                        }
                    }
                }
            }
            Fault::EndpointBad(why) => {
                if let Some(ep) = ep {
                    warn!(addr = %self.endpoints[ep].addr, why, "quarantining endpoint");
                    self.endpoints[ep].quarantined_until = Some(now + QUARANTINE_BAD);
                }
                delay = Duration::ZERO;
            }
            Fault::NoRange => {
                self.no_range += 1;
                if self.no_range >= 2 {
                    self.fatal = Some(DownloadError::NotResumable(
                        "the server stopped honoring range requests".into(),
                    ));
                    stop = true;
                }
            }
            // Like any bad answer: retried with backoff, and 8 in a row
            // without progress end the attempt (`Stalled`).
            Fault::Stall | Fault::Transient(_) | Fault::WrongRange(_) => {}
        }
        self.backoffs.push(now + delay);
        stop
    }

    /// A worker hit an error that ends the attempt. All workers must stop.
    pub(in crate::download) fn on_fatal(&mut self, err: DownloadError) {
        warn!(%err, "fatal download error");
        self.fatal.get_or_insert(err);
    }

    /// A worker's task ended. After a fault the worker is already gone, and
    /// this does nothing.
    pub(in crate::download) fn on_exited(&mut self, w: WorkerId) {
        if let Some(i) = self.workers.remove(&w) {
            let ep = &mut self.endpoints[i.ep];
            ep.live = ep.live.saturating_sub(1);
        }
    }

    /// The user pressed Stop. All workers must stop.
    pub(in crate::download) fn on_stop(&mut self) {
        info!("stop requested; flushing and pausing");
        self.stopping = true;
    }

    /// The progress tick: speeds, the connection target, and whether a commit
    /// is due.
    pub(in crate::download) fn on_tick(&mut self, now: Instant, table: &SegmentTable) -> Tick {
        let dt = now.duration_since(self.last_tick).as_secs_f64().max(1e-3);
        self.last_tick = now;
        for i in self.workers.values_mut() {
            i.sample(now, dt);
        }
        let claimed = table.claimed_bytes();
        if claimed > self.last_claimed {
            self.faults_no_progress = 0;
        }
        let inst = claimed.saturating_sub(self.last_claimed) as f64 / dt;
        self.last_claimed = claimed;
        self.speed.update(inst, dt);
        self.speed_slow.update(inst, dt);
        let live = num::usize_to_u32(self.workers.len());
        self.ramp.tick(now, claimed, live, self.latency);
        let eta = (self.speed_slow.value > 1.0).then(|| {
            Duration::from_secs_f64(
                table.total().saturating_sub(claimed) as f64 / self.speed_slow.value,
            )
        });
        // Commit on time, or early after COMMIT_DIRTY bytes so each fsync flushes
        // a bounded amount (fast links would otherwise build multi-GB bursts).
        let written = table.written_bytes();
        let commit = !self.commit_running
            && (now.duration_since(self.last_commit) >= self.commit_interval
                || written.saturating_sub(self.written_at_commit) >= COMMIT_DIRTY);
        if commit {
            self.written_at_commit = written;
            self.commit_running = true;
        }
        Tick {
            received: claimed,
            durable: table.durable_bytes(),
            speed: self.speed.value,
            eta,
            live,
            target: self.ramp.target,
            cap: self.ramp.cap,
            segments: table.segments().iter().map(SegmentView::from).collect(),
            connections: self
                .workers
                .iter()
                .map(|(id, i)| ConnView {
                    id: *id,
                    peer: self.endpoints[i.ep].addr,
                    bytes: i.bytes.load(Ordering::Relaxed),
                    speed: i.rate,
                })
                .collect(),
            commit,
        }
    }

    /// A background commit finished. Returns true when all workers must stop.
    pub(in crate::download) fn on_commit_done(
        &mut self,
        result: Result<Vec<SegSnap>, DownloadError>,
        table: &mut SegmentTable,
        now: Instant,
    ) -> bool {
        self.commit_running = false;
        self.last_commit = now;
        match result {
            Ok(snap) => {
                table.mark_durable(&snap);
                table.compact();
                false
            }
            Err(e) => {
                self.fatal.get_or_insert(e);
                true
            }
        }
    }

    /// A background commit was waited for after the last worker left; a failed
    /// one is ignored, since the final commit runs next anyway.
    pub(in crate::download) fn on_commit_settled(
        &mut self,
        snap: Option<Vec<SegSnap>>,
        table: &mut SegmentTable,
    ) {
        self.commit_running = false;
        if let Some(snap) = snap {
            table.mark_durable(&snap);
            table.compact();
        }
    }

    /// With no worker left: how the transfer ends, or `None` while it goes on
    /// (connections are backed off and come back later).
    pub(in crate::download) fn settle(&mut self, table: &SegmentTable) -> Option<End> {
        if let Some(e) = self.fatal.take() {
            return Some(End::Failed(e));
        }
        if self.stopping {
            return Some(End::Stopped);
        }
        if table.fully_written() {
            return Some(End::Complete);
        }
        if self.backoffs.is_empty() && self.faults_no_progress >= MAX_FAULTS_WITHOUT_PROGRESS {
            return Some(End::Stalled(self.last_fault.clone()));
        }
        None
    }
}

struct WorkerInfo {
    ep: usize,
    bytes: Arc<AtomicU64>,
    last_bytes: u64,
    rate: f64,
    first_byte_at: Option<Instant>,
    bytes_at_first: u64,
}

impl WorkerInfo {
    /// Update the rate from the byte counter, `dt` seconds after the last tick.
    fn sample(&mut self, now: Instant, dt: f64) {
        let b = self.bytes.load(Ordering::Relaxed);
        let d = b.saturating_sub(self.last_bytes);
        if d > 0 && self.first_byte_at.is_none() {
            // Bytes of this first tick arrived during the previous interval.
            self.first_byte_at = now.checked_sub(Duration::from_secs_f64(dt)).or(Some(now));
            self.bytes_at_first = self.last_bytes;
        }
        self.last_bytes = b;
        // Plain average for the first 3 s, then a moving average over about
        // 3 s. A moving average that starts at 0 makes new connections look
        // slow, which skews splits and starts needless endgame races.
        match self
            .first_byte_at
            .map(|t| now.duration_since(t).as_secs_f64())
        {
            Some(el) if el < 3.0 => {
                self.rate = b.saturating_sub(self.bytes_at_first) as f64 / el.max(dt);
            }
            Some(_) => {
                let alpha = 1.0 - (-dt / 3.0f64).exp();
                self.rate += alpha * (d as f64 / dt - self.rate);
            }
            None => {}
        }
    }
}

/// One of the server's addresses.
struct Endpoint {
    addr: SocketAddr,
    live: u32,
    /// Successful connections so far.
    ok: u32,
    fails: u32,
    quarantined_until: Option<Instant>,
}

impl Endpoint {
    fn new(addr: SocketAddr, ok: u32) -> Self {
        Self {
            addr,
            live: 0,
            ok,
            fails: 0,
            quarantined_until: None,
        }
    }
}

/// Full-jitter random delays (no external RNG needed).
pub(in crate::download) struct Jitter(u64);

impl Jitter {
    pub(in crate::download) fn new() -> Self {
        let seed = SystemTime::now().duration_since(UNIX_EPOCH).map_or(7, |d| {
            d.as_secs().rotate_left(32) ^ u64::from(d.subsec_nanos())
        });
        Self::seeded(seed)
    }

    /// The same delays every time, for tests.
    pub(in crate::download) fn seeded(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub(in crate::download) fn upto(&mut self, max: Duration) -> Duration {
        let ms = u64::try_from(max.as_millis().max(1)).unwrap_or(u64::MAX);
        Duration::from_millis(self.next() % ms)
    }

    /// The wait before retry `step` (0 for the first): `first` doubled `step`
    /// times, never more than [`MAX_RETRY_WAIT`], and then 75% to 100% of
    /// that, so connections that failed together don't all come back at the
    /// same moment.
    pub(in crate::download) fn backoff(&mut self, step: u32, first: Duration) -> Duration {
        let full = first
            .saturating_mul(1u32 << step.min(16))
            .min(MAX_RETRY_WAIT);
        full.saturating_sub(self.upto(full / 4))
    }
}

/// The connection target, lowered while a speed limit is set.
fn limited_target(target: u32, rate: Option<u64>) -> u32 {
    match rate {
        Some(r) => target.min(u32::try_from((r / LIMITED_PER_CONN).max(1)).unwrap_or(u32::MAX)),
        None => target,
    }
}

struct Ewma {
    tau: f64,
    value: f64,
}

impl Ewma {
    fn new(tau: f64) -> Self {
        Self { tau, value: 0.0 }
    }

    fn update(&mut self, x: f64, dt: f64) {
        let a = 1.0 - (-dt / self.tau).exp();
        self.value += a * (x - self.value);
    }
}

/// Per-worker speeds for the allocator: only workers that have sent bytes for
/// at least a second count.
fn estimates(workers: &HashMap<WorkerId, WorkerInfo>, latency: f64, now: Instant) -> Estimates {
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

/// The healthy address with the fewest connections (the first one on a tie),
/// or the primary when all are quarantined.
fn choose_endpoint(eps: &mut [Endpoint], now: Instant, primary: usize) -> usize {
    let healthy = |e: &Endpoint| e.quarantined_until.is_none_or(|t| t <= now);
    eps.iter()
        .enumerate()
        .filter(|(_, e)| healthy(e))
        .min_by_key(|(i, e)| (e.live, *i))
        .map_or(primary, |(i, _)| i)
}

#[cfg(test)]
mod tests;
