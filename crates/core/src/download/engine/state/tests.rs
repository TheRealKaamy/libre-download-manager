//! The coordinator's rules, with simulated time and no I/O.

use std::io;

use proptest::prelude::*;

use super::*;
use crate::alloc::AllocConfig;
use crate::transport::TransportError;

const MIB: u64 = 1 << 20;

fn addr(n: u8) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, n], 80))
}

fn table(total: u64) -> SegmentTable {
    SegmentTable::new(total, AllocConfig::default())
}

fn coordinator(
    cap: u32,
    resumable: bool,
    addrs: &[SocketAddr],
    t: &SegmentTable,
    t0: Instant,
) -> Coordinator {
    let ramp = Ramp::new(cap, None, false, t0, t.claimed_bytes());
    let start = Start {
        addrs,
        primary: addrs[0],
        resumable,
        ramp,
        latency: 0.05,
        commit_interval: Duration::from_secs(1),
    };
    Coordinator::new(start, t, Jitter::seeded(42), t0)
}

fn transient() -> Fault {
    Fault::Transient("connection closed early".into())
}

fn refused(at: SocketAddr) -> Fault {
    Fault::Connect(TransportError::Connect {
        addr: at,
        source: io::Error::from(io::ErrorKind::ConnectionRefused),
    })
}

/// A worker gets work and writes `n` bytes of it.
fn write(co: &mut Coordinator, t: &mut SegmentTable, w: WorkerId, n: u64, now: Instant) {
    let a = co.on_ready(w, None, t, None, now);
    let (Assignment::Continue { seg, from, to } | Assignment::Race { seg, from, to }) = a else {
        panic!("no work for {w}: {a:?}");
    };
    if let Some((off, len)) = t.claim(w, seg, from, n.min(to - from)).take {
        t.write_done(off, len);
    }
}

/// A worker fails with `f` and its task ends.
fn fail(co: &mut Coordinator, t: &mut SegmentTable, w: WorkerId, f: &Fault, now: Instant) -> bool {
    let stop = co.on_fault(w, f, t, now);
    co.on_exited(w);
    stop
}

#[test]
fn fills_free_slots_up_to_the_target() {
    let t0 = Instant::now();
    let t = table(64 * MIB);
    let mut co = coordinator(4, true, &[addr(1)], &t, t0);
    let s = co.fill(t0, &t, None);
    assert_eq!(s.iter().map(|s| s.w).collect::<Vec<_>>(), [2, 3, 4, 5]);
    assert!(co.fill(t0, &t, None).is_empty(), "all slots are taken");
    co.on_exited(3);
    assert_eq!(co.fill(t0, &t, None).len(), 1, "a slot came free");
}

#[test]
fn a_speed_limit_lowers_the_target() {
    let t0 = Instant::now();
    let t = table(64 * MIB);
    let mut co = coordinator(8, true, &[addr(1)], &t, t0);
    // Each connection is worth 256 KiB/s under a limit.
    assert_eq!(co.fill(t0, &t, Some(512 << 10)).len(), 2);
    let mut co = coordinator(8, true, &[addr(1)], &t, t0);
    assert_eq!(co.fill(t0, &t, Some(1)).len(), 1, "never below one");
}

#[test]
fn the_probe_connection_becomes_the_first_worker() {
    let t0 = Instant::now();
    let t = table(64 * MIB);
    let mut co = coordinator(2, true, &[addr(1)], &t, t0);
    let s = co.adopt_probe(true, t0);
    assert_eq!((s.w, s.addr), (PROBE_WORKER, addr(1)));
    assert_eq!(co.fill(t0, &t, None).len(), 1);
}

#[test]
fn first_fault_retries_at_once_then_backs_off() {
    let t0 = Instant::now();
    let mut t = table(64 * MIB);
    let mut co = coordinator(1, true, &[addr(1)], &t, t0);
    let w = co.fill(t0, &t, None)[0].w;
    assert!(!fail(&mut co, &mut t, w, &transient(), t0));
    let w = co.fill(t0, &t, None)[0].w;
    assert!(!fail(&mut co, &mut t, w, &transient(), t0));
    // The second fault in a row waits 0.75 to 1 s.
    let mut j = Jitter::seeded(42);
    let d = j.backoff(0, Duration::from_secs(1));
    assert!(d >= Duration::from_millis(750));
    assert!(
        co.fill(t0 + d.saturating_sub(Duration::from_millis(1)), &t, None)
            .is_empty()
    );
    assert_eq!(co.fill(t0 + d, &t, None).len(), 1);
}

#[test]
fn a_finished_range_resets_the_fault_streak() {
    let t0 = Instant::now();
    let mut t = table(64 * MIB);
    let mut co = coordinator(1, true, &[addr(1)], &t, t0);
    for _ in 0..3 {
        let w = co.fill(t0 + Duration::from_mins(10), &t, None)[0].w;
        fail(&mut co, &mut t, w, &transient(), t0);
    }
    let w = co.fill(t0 + Duration::from_mins(20), &t, None)[0].w;
    write(&mut co, &mut t, w, MIB, t0);
    let _ = co.on_ready(w, Some(MIB), &mut t, None, t0);
    assert_eq!(co.fault_streak, 0);
}

#[test]
fn throttling_lowers_the_target_and_waits_for_retry_after() {
    let t0 = Instant::now();
    let mut t = table(64 * MIB);
    let mut co = coordinator(4, true, &[addr(1)], &t, t0);
    let ws: Vec<_> = co.fill(t0, &t, None).iter().map(|s| s.w).collect();
    fail(&mut co, &mut t, ws[0], &Fault::Throttled(503, Some(30)), t0);
    assert_eq!((co.ramp.target, co.ramp.cap), (3, 3));
    // 3 workers are left, so the target is full.
    assert!(co.fill(t0 + Duration::from_secs(29), &t, None).is_empty());
    co.on_exited(ws[1]);
    // The backoff holds its slot for the full Retry-After.
    assert!(co.fill(t0 + Duration::from_secs(29), &t, None).is_empty());
    assert_eq!(co.fill(t0 + Duration::from_secs(30), &t, None).len(), 1);
}

#[test]
fn refusals_that_overlap_are_each_counted() {
    let t0 = Instant::now();
    let mut t = table(64 * MIB);
    let mut co = coordinator(5, true, &[addr(1)], &t, t0);
    let ws: Vec<_> = co.fill(t0, &t, None).iter().map(|s| s.w).collect();
    // The server takes 3. The second refusal comes in before the first
    // worker's task has ended.
    let busy = Fault::Throttled(503, Some(0));
    co.on_fault(ws[0], &busy, &mut t, t0);
    co.on_fault(ws[1], &busy, &mut t, t0);
    co.on_exited(ws[0]);
    co.on_exited(ws[1]);
    assert_eq!(co.learned(true, None), CapUpdate::Set(3));
}

#[test]
fn a_refused_connection_counts_as_throttling() {
    let t0 = Instant::now();
    let mut t = table(64 * MIB);
    let mut co = coordinator(4, true, &[addr(1)], &t, t0);
    let ws: Vec<_> = co.fill(t0, &t, None).iter().map(|s| s.w).collect();
    fail(&mut co, &mut t, ws[0], &refused(addr(1)), t0);
    assert_eq!(co.ramp.target, 3);
}

#[test]
fn an_address_that_never_worked_is_skipped_for_a_while() {
    let t0 = Instant::now();
    let mut t = table(64 * MIB);
    let (a, b) = (addr(1), addr(2));
    let mut co = coordinator(2, true, &[a, b], &t, t0);
    let s = co.fill(t0, &t, None);
    assert_eq!((s[0].addr, s[1].addr), (a, b), "spread over both");
    fail(&mut co, &mut t, s[1].w, &refused(b), t0);
    // No backoff, and not throttling: the address is dead, the host isn't busy.
    assert_eq!(co.ramp.target, 2);
    assert_eq!(co.fill(t0, &t, None)[0].addr, a);
    co.on_exited(s[0].w);
    let later = t0 + QUARANTINE;
    let addrs: Vec<_> = co.fill(later, &t, None).iter().map(|s| s.addr).collect();
    assert!(addrs.contains(&b), "back after the quarantine: {addrs:?}");
}

#[test]
fn an_address_serving_another_file_is_skipped_for_a_day() {
    let t0 = Instant::now();
    let mut t = table(64 * MIB);
    let (a, b) = (addr(1), addr(2));
    let mut co = coordinator(2, true, &[a, b], &t, t0);
    let s = co.fill(t0, &t, None);
    fail(
        &mut co,
        &mut t,
        s[1].w,
        &Fault::EndpointBad("other size".into()),
        t0,
    );
    let hour = t0 + Duration::from_secs(3600);
    assert_eq!(co.fill(hour, &t, None)[0].addr, a);
}

#[test]
fn a_server_without_ranges_ends_the_attempt_on_any_fault() {
    let t0 = Instant::now();
    let mut t = table(64 * MIB);
    let mut co = coordinator(8, false, &[addr(1)], &t, t0);
    let w = co.fill(t0, &t, None)[0].w;
    assert!(fail(&mut co, &mut t, w, &Fault::Stall, t0), "stop all");
    assert!(co.fill(t0, &t, None).is_empty());
    assert!(matches!(
        co.settle(&t),
        Some(End::Failed(DownloadError::ConnectionLost))
    ));
}

#[test]
fn ranges_ignored_twice_is_fatal() {
    let t0 = Instant::now();
    let mut t = table(64 * MIB);
    let mut co = coordinator(2, true, &[addr(1)], &t, t0);
    let s = co.fill(t0, &t, None);
    assert!(!fail(&mut co, &mut t, s[0].w, &Fault::NoRange, t0));
    assert!(fail(&mut co, &mut t, s[1].w, &Fault::NoRange, t0));
    assert!(matches!(
        co.settle(&t),
        Some(End::Failed(DownloadError::NotResumable(_)))
    ));
}

#[test]
fn eight_faults_without_progress_stall() {
    let t0 = Instant::now();
    let mut t = table(64 * MIB);
    let mut co = coordinator(1, true, &[addr(1)], &t, t0);
    let mut now = t0;
    for _ in 0..MAX_FAULTS_WITHOUT_PROGRESS {
        assert!(co.settle(&t).is_none());
        now += Duration::from_secs(61);
        let w = co.fill(now, &t, None)[0].w;
        fail(&mut co, &mut t, w, &transient(), now);
    }
    now += Duration::from_secs(61);
    assert!(co.fill(now, &t, None).is_empty(), "no more tries");
    match co.settle(&t) {
        Some(End::Stalled(last)) => assert_eq!(last, "connection closed early"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn progress_resets_the_fault_count() {
    let t0 = Instant::now();
    let mut t = table(64 * MIB);
    let mut co = coordinator(1, true, &[addr(1)], &t, t0);
    let mut now = t0;
    for _ in 0..MAX_FAULTS_WITHOUT_PROGRESS - 1 {
        now += Duration::from_secs(61);
        let w = co.fill(now, &t, None)[0].w;
        fail(&mut co, &mut t, w, &transient(), now);
    }
    now += Duration::from_secs(61);
    let w = co.fill(now, &t, None)[0].w;
    write(&mut co, &mut t, w, MIB, now);
    let _ = co.on_tick(now, &t);
    fail(&mut co, &mut t, w, &transient(), now);
    now += Duration::from_secs(61);
    assert_eq!(co.fill(now, &t, None).len(), 1, "still trying");
}

#[test]
fn stop_retires_workers_and_ends_paused() {
    let t0 = Instant::now();
    let mut t = table(64 * MIB);
    let mut co = coordinator(2, true, &[addr(1)], &t, t0);
    let s = co.fill(t0, &t, None);
    co.on_stop();
    assert_eq!(
        co.on_ready(s[0].w, None, &mut t, None, t0),
        Assignment::Retire
    );
    co.on_exited(s[0].w);
    assert!(co.fill(t0, &t, None).is_empty());
    assert!(!co.idle());
    co.on_exited(s[1].w);
    assert!(matches!(co.settle(&t), Some(End::Stopped)));
}

#[test]
fn a_fatal_error_wins_over_stop() {
    let t0 = Instant::now();
    let t = table(64 * MIB);
    let mut co = coordinator(1, true, &[addr(1)], &t, t0);
    let w = co.fill(t0, &t, None)[0].w;
    co.on_stop();
    co.on_fatal(DownloadError::DiskFull("full".into()));
    co.on_fatal(DownloadError::ConnectionLost);
    co.on_exited(w);
    assert!(matches!(
        co.settle(&t),
        Some(End::Failed(DownloadError::DiskFull(_)))
    ));
}

#[test]
fn complete_once_every_byte_is_written() {
    let t0 = Instant::now();
    let mut t = table(MIB);
    let mut co = coordinator(1, true, &[addr(1)], &t, t0);
    let w = co.fill(t0, &t, None)[0].w;
    write(&mut co, &mut t, w, MIB, t0);
    assert!(co.fill(t0, &t, None).is_empty(), "nothing left to give out");
    co.on_exited(w);
    assert!(matches!(co.settle(&t), Some(End::Complete)));
}

#[test]
fn commits_on_time_and_one_at_a_time() {
    let t0 = Instant::now();
    let mut t = table(64 * MIB);
    let mut co = coordinator(1, true, &[addr(1)], &t, t0);
    let w = co.fill(t0, &t, None)[0].w;
    write(&mut co, &mut t, w, MIB, t0);
    assert!(!co.on_tick(t0 + Duration::from_millis(200), &t).commit);
    let at = t0 + Duration::from_secs(1);
    assert!(co.on_tick(at, &t).commit);
    assert!(
        !co.on_tick(at + Duration::from_secs(5), &t).commit,
        "one runs"
    );
    let snap = t.snapshot();
    assert!(!co.on_commit_done(Ok(snap), &mut t, at + Duration::from_secs(5)));
    assert_eq!(t.durable_bytes(), MIB);
    assert!(!co.on_tick(at + Duration::from_secs(5), &t).commit);
    assert!(co.on_tick(at + Duration::from_secs(6), &t).commit);
}

#[test]
fn many_new_bytes_commit_early() {
    let t0 = Instant::now();
    let mut t = table(1024 * MIB);
    let mut co = coordinator(1, true, &[addr(1)], &t, t0);
    let w = co.fill(t0, &t, None)[0].w;
    write(&mut co, &mut t, w, COMMIT_DIRTY, t0);
    assert!(co.on_tick(t0 + Duration::from_millis(200), &t).commit);
}

#[test]
fn a_failed_commit_is_fatal() {
    let t0 = Instant::now();
    let mut t = table(64 * MIB);
    let mut co = coordinator(1, true, &[addr(1)], &t, t0);
    let w = co.fill(t0, &t, None)[0].w;
    assert!(co.on_tick(t0 + Duration::from_secs(1), &t).commit);
    let err = DownloadError::DiskFull("full".into());
    assert!(co.on_commit_done(Err(err), &mut t, t0), "stop all");
    co.on_exited(w);
    assert!(matches!(
        co.settle(&t),
        Some(End::Failed(DownloadError::DiskFull(_)))
    ));
}

#[test]
fn the_tick_reports_speed_and_time_left() {
    let t0 = Instant::now();
    let mut t = table(64 * MIB);
    let mut co = coordinator(1, true, &[addr(1)], &t, t0);
    let s = co.fill(t0, &t, None);
    let mut now = t0;
    let mut pos = 0;
    let mut v = DownloadView::default();
    let (seg, to) = match co.on_ready(s[0].w, None, &mut t, None, now) {
        Assignment::Continue { seg, to, .. } => (seg, to),
        a => panic!("{a:?}"),
    };
    // 1 MiB every 200 ms is 5 MiB/s.
    for _ in 0..50 {
        now += Duration::from_millis(200);
        if let Some((off, len)) = t.claim(s[0].w, seg, pos, MIB.min(to - pos)).take {
            t.write_done(off, len);
        }
        pos += MIB;
        s[0].bytes.fetch_add(MIB, Ordering::Relaxed);
        co.on_tick(now, &t).apply(&mut v);
    }
    assert_eq!(v.received, 50 * MIB);
    assert!(
        (v.speed - 5.0 * MIB as f64).abs() < 0.01 * MIB as f64,
        "{}",
        v.speed
    );
    let eta = v.eta.unwrap().as_secs_f64();
    assert!((2.0..3.5).contains(&eta), "14 MiB left at 5 MiB/s: {eta}");
    assert_eq!(v.connections.len(), 1);
    assert!(v.connections[0].speed > 4.0 * MIB as f64);
}

#[test]
fn retry_waits_are_1_2_4_8_then_15_s() {
    let mut j = Jitter::new();
    for (step, full) in [1, 2, 4, 8, 15, 15, 15].into_iter().enumerate() {
        let full = Duration::from_secs(full);
        for _ in 0..100 {
            let d = j.backoff(u32::try_from(step).unwrap(), Duration::from_secs(1));
            assert!(d <= full && d >= full * 3 / 4, "step {step}: {d:?}");
        }
    }
    assert!(j.backoff(u32::MAX, Duration::from_secs(1)) <= MAX_RETRY_WAIT);
}

#[test]
fn jitter_bounds() {
    let mut j = Jitter::new();
    for _ in 0..1000 {
        assert!(j.upto(Duration::from_millis(100)) < Duration::from_millis(100));
    }
}

/// A simulated worker: its range, and where it is.
#[derive(Default)]
struct SimWorker {
    work: Option<(crate::alloc::SegId, u64, u64)>,
    after: Option<u64>,
}

/// Runs a whole transfer on simulated time. Workers take random chunks, fail
/// at random, and the user may press Stop. Checks the rules that must always
/// hold, and returns how it ended.
fn simulate(total: u64, cap: u32, fault_pct: u64, stop_at: Option<u32>, seed: u64) -> End {
    let t0 = Instant::now();
    let mut t = table(total);
    let mut co = coordinator(cap, true, &[addr(1), addr(2)], &t, t0);
    let mut rng = Jitter::seeded(seed);
    let mut sims: HashMap<WorkerId, SimWorker> = HashMap::new();
    let mut now = t0;
    for step in 0..200_000u32 {
        if stop_at == Some(step) {
            co.on_stop();
        }
        for s in co.fill(now, &t, None) {
            assert!(
                sims.insert(s.w, SimWorker::default()).is_none(),
                "worker id used twice"
            );
        }
        assert!(sims.len() <= 32 && co.workers.len() == sims.len());
        let ids: Vec<WorkerId> = sims.keys().copied().collect();
        for w in ids {
            step_worker(&mut co, &mut t, &mut sims, w, fault_pct, &mut rng, now);
        }
        t.check_invariants().unwrap();
        if step % 4 == 0 {
            let tick = co.on_tick(now, &t);
            if tick.commit {
                let snap = t.snapshot();
                assert!(!co.on_commit_done(Ok(snap), &mut t, now));
            }
        }
        if co.idle() {
            if let Some(end) = co.settle(&t) {
                return end;
            }
            // Nothing runs and nothing waits: there must be a worker to start.
            if co.backoffs.is_empty() && !t.fully_claimed() {
                assert!(co.faults_no_progress >= MAX_FAULTS_WITHOUT_PROGRESS || co.stopping);
            }
        }
        now += Duration::from_millis(50);
    }
    panic!("the transfer never ended");
}

fn step_worker(
    co: &mut Coordinator,
    t: &mut SegmentTable,
    sims: &mut HashMap<WorkerId, SimWorker>,
    w: WorkerId,
    fault_pct: u64,
    rng: &mut Jitter,
    now: Instant,
) {
    if rng.next() % 100 < fault_pct {
        co.on_fault(w, &transient(), t, now);
        co.on_exited(w);
        sims.remove(&w);
        return;
    }
    let sim = sims.get_mut(&w).unwrap();
    let Some((seg, pos, to)) = sim.work else {
        match co.on_ready(w, sim.after.take(), t, None, now) {
            Assignment::Retire => {
                co.on_exited(w);
                sims.remove(&w);
            }
            Assignment::Continue { seg, from, to } | Assignment::Race { seg, from, to } => {
                sim.work = Some((seg, from, to));
            }
        }
        return;
    };
    let n = (rng.next() % (512 << 10)).max(1).min(to - pos);
    let c = t.claim(w, seg, pos, n);
    if let Some((off, len)) = c.take {
        t.write_done(off, len);
    }
    if c.done || pos + n >= to {
        sim.work = None;
        sim.after = t.segment(seg).map(|s| s.end);
    } else {
        sim.work = Some((seg, pos + n, to));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Without faults and without Stop, every transfer completes.
    #[test]
    fn a_clean_transfer_completes(
        total in 1u64..(48 * MIB),
        cap in 1u32..12,
        seed in any::<u64>(),
    ) {
        let end = simulate(total, cap, 0, None, seed);
        prop_assert!(matches!(end, End::Complete), "{end:?}");
    }

    /// With faults and Stop, a transfer still ends, and only in a way that
    /// matches what happened.
    #[test]
    fn faults_and_stop_still_end_the_transfer(
        total in 1u64..(16 * MIB),
        cap in 1u32..12,
        fault_pct in 0u64..40,
        stop_at in proptest::option::of(0u32..400),
        seed in any::<u64>(),
    ) {
        let end = simulate(total, cap, fault_pct, stop_at, seed);
        match end {
            End::Complete | End::Stopped => {}
            End::Stalled(_) => prop_assert!(fault_pct > 0),
            End::Failed(e) => prop_assert!(false, "failed: {e}"),
        }
    }
}
