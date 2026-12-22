//! Model-based property test of the segment allocator: random sequences of
//! events against a byte-level model, checking the table's rules after each step.

use std::collections::HashMap;

use ldm_core::alloc::{AllocConfig, Assignment, Estimates, SegId, SegSnap, SegmentTable, WorkerId};
use proptest::prelude::*;

#[derive(Debug, Clone)]
enum Op {
    Ready { w: WorkerId },
    Recv { w: WorkerId, n: u64 },
    Fault { w: WorkerId },
    WriteDone { k: usize },
    Commit,
    Crash,
    Rates { seed: u64 },
}

/// A byte offset as an index into the per-byte tables.
fn ix(b: u64) -> usize {
    usize::try_from(b).unwrap()
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (1u32..6).prop_map(|w| Op::Ready { w }),
        8 => (1u32..6, 1u64..400).prop_map(|(w, n)| Op::Recv { w, n }),
        1 => (1u32..6).prop_map(|w| Op::Fault { w }),
        4 => any::<usize>().prop_map(|k| Op::WriteDone { k }),
        1 => Just(Op::Commit),
        1 => Just(Op::Crash),
        1 => any::<u64>().prop_map(|seed| Op::Rates { seed }),
    ]
}

#[derive(Debug, Clone, Copy)]
struct Stream {
    seg: SegId,
    pos: u64,
    to: u64,
}

struct Model {
    t: SegmentTable,
    cfg: AllocConfig,
    total: u64,
    workers: HashMap<WorkerId, Stream>,
    after: HashMap<WorkerId, u64>,
    /// Session-local: claimed exactly once.
    claimed: Vec<bool>,
    /// Bytes whose write completed (survive "crash" only if durable).
    written: Vec<bool>,
    pending: Vec<(u64, u64)>,
    persisted: Vec<SegSnap>,
    est: Estimates,
}

impl Model {
    fn new(total: u64, cfg: AllocConfig) -> Self {
        let t = SegmentTable::new(total, cfg.clone());
        let persisted = vec![SegSnap {
            start: 0,
            end: total,
            mark: 0,
        }];
        Self {
            t,
            cfg,
            total,
            workers: HashMap::new(),
            after: HashMap::new(),
            claimed: vec![false; ix(total)],
            written: vec![false; ix(total)],
            pending: Vec::new(),
            persisted,
            est: Estimates {
                latency: 0.05,
                ..Estimates::default()
            },
        }
    }

    fn apply(&mut self, op: &Op) {
        match *op {
            Op::Rates { seed } => {
                let mut x = seed;
                self.est.rates.clear();
                for w in self.workers.keys() {
                    x = x
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    if x % 5 != 0 {
                        self.est.rates.insert(*w, 1.0 + (x >> 40) as f64 % 1000.0);
                    }
                }
                self.est.new_rate = (x % 3 != 0).then_some(1.0 + (x >> 20) as f64 % 1000.0);
            }
            Op::Ready { w } => {
                if self.workers.contains_key(&w) {
                    return;
                }
                let after = self.after.remove(&w);
                match self.t.assign(w, &self.est, after) {
                    Assignment::Continue { seg, from, to } | Assignment::Race { seg, from, to } => {
                        self.workers.insert(w, Stream { seg, pos: from, to });
                    }
                    Assignment::Retire => {}
                }
            }
            Op::Recv { w, n } => {
                let Some(mut s) = self.workers.get(&w).copied() else {
                    return;
                };
                let n = n.min(s.to.saturating_sub(s.pos));
                if n == 0 {
                    self.finish(w, s);
                    return;
                }
                let c = self.t.claim(w, s.seg, s.pos, n);
                if let Some((off, len)) = c.take {
                    for b in off..off + len {
                        assert!(!self.claimed[ix(b)], "byte {b} claimed twice");
                        self.claimed[ix(b)] = true;
                    }
                    self.pending.push((off, len));
                }
                s.pos += n;
                if c.done || s.pos >= s.to {
                    self.finish(w, s);
                } else {
                    self.workers.insert(w, s);
                }
            }
            Op::Fault { w } => {
                if self.workers.remove(&w).is_some() {
                    self.t.release(w);
                }
            }
            Op::WriteDone { k } => {
                if self.pending.is_empty() {
                    return;
                }
                let (off, len) = self.pending.remove(k % self.pending.len());
                for b in off..off + len {
                    self.written[ix(b)] = true;
                }
                self.t.write_done(off, len);
            }
            Op::Commit => {
                let snap = self.t.snapshot();
                // Saved marks never go past bytes that were really written.
                for r in &snap {
                    for b in r.start..r.mark {
                        assert!(self.written[ix(b)], "commit claims unwritten byte {b}");
                    }
                }
                self.t.mark_durable(&snap);
                self.t.compact();
                self.persisted = SegmentTable::coalesce(&snap);
            }
            Op::Crash => {
                self.t = SegmentTable::restore(self.total, &self.persisted, self.cfg.clone())
                    .expect("persisted state must restore");
                self.workers.clear();
                self.after.clear();
                self.pending.clear();
                // New session: only durable bytes survive.
                let mut durable = vec![false; ix(self.total)];
                for r in &self.persisted {
                    for b in r.start..r.mark {
                        durable[ix(b)] = true;
                    }
                }
                self.written = durable.clone();
                self.claimed = durable;
            }
        }
    }

    fn finish(&mut self, w: WorkerId, s: Stream) {
        self.workers.remove(&w);
        let end = self.t.segment(s.seg).map_or(s.to, |x| x.end);
        self.after.insert(w, end);
    }

    fn check(&self) {
        self.t.check_invariants().unwrap();
        for s in self.t.segments() {
            for b in s.start..s.cursor {
                assert!(self.claimed[ix(b)], "below cursor but unclaimed: {b}");
            }
            for b in s.cursor..s.end {
                assert!(!self.claimed[ix(b)], "above cursor but claimed: {b}");
            }
            for b in s.start..s.written {
                assert!(self.written[ix(b)], "below written but not written: {b}");
            }
        }
        for (w, st) in &self.workers {
            let seg = self.t.segment_of(*w).expect("active worker has a segment");
            assert_eq!(seg.id, st.seg);
        }
    }

    /// Drive to completion: every idle worker asks for work, every active one receives.
    fn drain(&mut self) {
        for _ in 0..100_000 {
            if self.t.fully_claimed() {
                break;
            }
            for w in 1..6 {
                if !self.workers.contains_key(&w) {
                    self.apply(&Op::Ready { w });
                }
            }
            // Nobody got work although bytes remain: only allowed if every
            // remaining range is owned by... nobody, which is a liveness bug.
            assert!(
                !self.workers.is_empty(),
                "livelock: work remains but no worker can take it"
            );
            let ws: Vec<_> = self.workers.keys().copied().collect();
            for w in ws {
                self.apply(&Op::Recv { w, n: 97 });
            }
            self.check();
        }
        assert!(self.t.fully_claimed(), "did not finish");
        while !self.pending.is_empty() {
            self.apply(&Op::WriteDone { k: 0 });
        }
        self.apply(&Op::Commit);
        assert!(self.t.is_complete());
        assert!(self.written.iter().all(|b| *b));
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(512),
        ..ProptestConfig::default()
    })]

    #[test]
    fn allocator_invariants(
        total in 1u64..3000,
        min_segment in 1u64..300,
        align in 1u64..32,
        probe in any::<bool>(),
        ops in proptest::collection::vec(op(), 0..300),
    ) {
        let cfg = AllocConfig { min_segment, min_gain: 0.0, endgame_max_bytes: 500, endgame_min_t: 0.0, align };
        let mut m = Model::new(total, cfg);
        if probe
            && let Some(Assignment::Continue { seg, from, to }) = m.t.assign_probe(1) {
                m.workers.insert(1, Stream { seg, pos: from, to });
            }
        m.check();
        for o in &ops {
            m.apply(o);
            m.check();
        }
        m.drain();
    }
}
