//! Segment allocator: decides which connection downloads which part of the file.
//!
//! A pure, synchronous data structure: no I/O and no clock. Time-dependent inputs
//! (per-worker rates, connection latency) are passed in through [`Estimates`]. At
//! runtime the table sits behind one mutex per download, shared by the coordinator,
//! the workers and the writer.

use std::collections::HashMap;

use rdm_model::num;

/// Identifies a worker (one connection).
pub type WorkerId = u32;
/// Identifies a segment (stable for the segment's lifetime).
pub type SegId = u64;

/// Tunables.
#[derive(Debug, Clone, PartialEq)]
pub struct AllocConfig {
    /// Smallest piece a split may hand to a new connection, in bytes.
    pub min_segment: u64,
    /// Minimum predicted saving for a split, in seconds.
    pub min_gain: f64,
    /// Endgame: only race segments with at most this many bytes left.
    pub endgame_max_bytes: u64,
    /// Endgame: only race segments predicted to need longer than this (seconds).
    pub endgame_min_t: f64,
    /// Split points are aligned down to this many bytes.
    pub align: u64,
}

impl Default for AllocConfig {
    fn default() -> Self {
        Self {
            min_segment: 1 << 20,
            min_gain: 0.5,
            endgame_max_bytes: 8 << 20,
            endgame_min_t: 2.0,
            align: 64 << 10,
        }
    }
}

/// Inputs from the measuring side of the engine.
#[derive(Debug, Clone, Default)]
pub struct Estimates {
    /// Current throughput (bytes/s) of each worker that has a usable estimate.
    pub rates: HashMap<WorkerId, f64>,
    /// Expected throughput of a newly connected worker (median of live workers).
    pub new_rate: Option<f64>,
    /// Expected latency from "new connection" to "first body byte", in seconds.
    pub latency: f64,
}

impl Estimates {
    fn rate(&self, w: WorkerId) -> Option<f64> {
        self.rates.get(&w).copied().filter(|r| *r > 0.0)
    }
}

/// One segment `[start, end)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// The segment's id, unique within the table.
    pub id: SegId,
    /// Immutable.
    pub start: u64,
    /// Only ever decreases.
    pub end: u64,
    /// Claim frontier: every byte below has been claimed by some worker.
    pub cursor: u64,
    /// Contiguous prefix whose writes have completed.
    pub written: u64,
    /// Completed writes above `written` (merged as the gap closes).
    pending: Vec<(u64, u64)>,
    /// Covered by a completed `sync_data` (the journal value).
    pub durable: u64,
    /// 0 = orphan, 1 = owner, 2 = endgame race.
    pub claimers: Vec<WorkerId>,
}

impl Segment {
    /// Bytes not claimed yet.
    pub fn remaining(&self) -> u64 {
        self.end - self.cursor
    }
}

/// What a ready worker should do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Assignment {
    /// Download `[from, to)` of segment `seg` (owner).
    Continue {
        /// The segment.
        seg: SegId,
        /// First byte.
        from: u64,
        /// One past the last byte.
        to: u64,
    },
    /// Endgame: download `[from, to)` of `seg` in competition with its owner.
    Race {
        /// The segment.
        seg: SegId,
        /// First byte.
        from: u64,
        /// One past the last byte.
        to: u64,
    },
    /// Nothing useful left for this worker.
    Retire,
}

/// Result of a claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Claim {
    /// Absolute byte range `[off, off+len)` the caller now owns and must write.
    pub take: Option<(u64, u64)>,
    /// The worker's range is finished (segment fully claimed, or its end reached).
    pub done: bool,
}

/// Snapshot of one segment for a journal commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegSnap {
    /// First byte.
    pub start: u64,
    /// One past the last byte.
    pub end: u64,
    /// For a commit snapshot: `written`. For a persisted record: `durable`.
    pub mark: u64,
}

/// Errors restoring a table from persisted state.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RestoreError {
    /// The segments leave gaps or overlap.
    #[error("segments do not cover [0, {total}) exactly")]
    Coverage {
        /// The file size.
        total: u64,
    },
    /// A segment's durable mark is outside the segment.
    #[error("segment [{start}, {end}) has durable {durable} out of range")]
    BadDurable {
        /// The segment's first byte.
        start: u64,
        /// One past its last byte.
        end: u64,
        /// The durable mark.
        durable: u64,
    },
}

/// The segment table of one download.
#[derive(Debug, Clone)]
pub struct SegmentTable {
    total: u64,
    segs: Vec<Segment>, // sorted by start; disjoint; covering [0, total)
    next_id: SegId,
    cfg: AllocConfig,
}

impl SegmentTable {
    /// A fresh table: one unclaimed segment `[0, total)`.
    pub fn new(total: u64, cfg: AllocConfig) -> Self {
        let mut t = Self {
            total,
            segs: Vec::new(),
            next_id: 1,
            cfg,
        };
        if total > 0 {
            t.push_new(0, total, 0);
        }
        t
    }

    /// Rebuild from persisted `(start, end, durable)` records.
    pub fn restore(total: u64, recs: &[SegSnap], cfg: AllocConfig) -> Result<Self, RestoreError> {
        let mut recs = recs.to_vec();
        recs.sort_by_key(|r| r.start);
        let mut expect = 0;
        for r in &recs {
            if r.start != expect || r.end <= r.start {
                return Err(RestoreError::Coverage { total });
            }
            if r.mark < r.start || r.mark > r.end {
                return Err(RestoreError::BadDurable {
                    start: r.start,
                    end: r.end,
                    durable: r.mark,
                });
            }
            expect = r.end;
        }
        if expect != total {
            return Err(RestoreError::Coverage { total });
        }
        let mut t = Self {
            total,
            segs: Vec::new(),
            next_id: 1,
            cfg,
        };
        for r in recs {
            t.push_new(r.start, r.end, r.mark);
        }
        Ok(t)
    }

    fn push_new(&mut self, start: u64, end: u64, at: u64) -> SegId {
        let id = self.next_id;
        self.next_id += 1;
        let seg = Segment {
            id,
            start,
            end,
            cursor: at,
            written: at,
            pending: Vec::new(),
            durable: at,
            claimers: Vec::new(),
        };
        let pos = self.segs.partition_point(|s| s.start < start);
        self.segs.insert(pos, seg);
        id
    }

    /// The file size.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// How the table splits segments.
    pub fn config(&self) -> &AllocConfig {
        &self.cfg
    }

    /// Every segment, by start.
    pub fn segments(&self) -> &[Segment] {
        &self.segs
    }

    /// The segment with this id.
    pub fn segment(&self, id: SegId) -> Option<&Segment> {
        self.segs.iter().find(|s| s.id == id)
    }

    fn idx(&self, id: SegId) -> Option<usize> {
        self.segs.iter().position(|s| s.id == id)
    }

    /// The segment a worker currently claims for, if any.
    pub fn segment_of(&self, w: WorkerId) -> Option<&Segment> {
        self.segs.iter().find(|s| s.claimers.contains(&w))
    }

    /// Bytes claimed so far (received from the network).
    pub fn claimed_bytes(&self) -> u64 {
        self.segs.iter().map(|s| s.cursor - s.start).sum()
    }

    /// Bytes whose writes have completed.
    pub fn written_bytes(&self) -> u64 {
        self.segs.iter().map(|s| s.written - s.start).sum()
    }

    /// Bytes safely on disk.
    pub fn durable_bytes(&self) -> u64 {
        self.segs.iter().map(|s| s.durable - s.start).sum()
    }

    /// End of the contiguous written prefix `[0, n)` (input for the hash frontier).
    pub fn contiguous_written(&self) -> u64 {
        for s in &self.segs {
            if s.written < s.end {
                return s.written;
            }
        }
        self.total
    }

    /// Merge runs of adjacent fully durable, unclaimed segments into one, so the table
    /// stays small over long downloads (thousands of splits on huge files). Safe: no
    /// worker references such segments.
    pub fn compact(&mut self) {
        let done = |s: &Segment| s.durable == s.end && s.claimers.is_empty();
        let mut out: Vec<Segment> = Vec::with_capacity(self.segs.len());
        for s in self.segs.drain(..) {
            match out.last_mut() {
                Some(prev) if done(prev) && done(&s) && prev.end == s.start => {
                    prev.end = s.end;
                    prev.cursor = s.end;
                    prev.written = s.end;
                    prev.durable = s.end;
                }
                _ => out.push(s),
            }
        }
        self.segs = out;
    }

    /// Every byte claimed (no network work left).
    pub fn fully_claimed(&self) -> bool {
        self.segs.iter().all(|s| s.cursor == s.end)
    }

    /// Every byte written.
    pub fn fully_written(&self) -> bool {
        self.segs.iter().all(|s| s.written == s.end)
    }

    /// Every byte durable.
    pub fn is_complete(&self) -> bool {
        self.segs.iter().all(|s| s.durable == s.end)
    }

    /// Give the whole first segment to `w` (the probe connection, which streams from
    /// offset 0 with an open-ended request).
    pub fn assign_probe(&mut self, w: WorkerId) -> Option<Assignment> {
        let s = self.segs.first_mut()?;
        if !s.claimers.is_empty() || s.cursor != 0 {
            return None;
        }
        s.claimers.push(w);
        Some(Assignment::Continue {
            seg: s.id,
            from: s.cursor,
            to: s.end,
        })
    }

    /// Choose work for a ready worker. `after` is the end offset of the range the
    /// worker just finished (enables the absorb rule). Priority: absorb an adjacent
    /// orphan, then the largest orphan, then a split, then an endgame race, else
    /// retire.
    pub fn assign(&mut self, w: WorkerId, est: &Estimates, after: Option<u64>) -> Assignment {
        self.release(w);

        // 1) absorb: adjacent unclaimed segment
        if let Some(pos) = after
            && let Some(s) = self
                .segs
                .iter_mut()
                .find(|s| s.start == pos && s.cursor < s.end && s.claimers.is_empty())
        {
            s.claimers.push(w);
            return Assignment::Continue {
                seg: s.id,
                from: s.cursor,
                to: s.end,
            };
        }
        // 2) largest orphan
        if let Some(s) = self
            .segs
            .iter_mut()
            .filter(|s| s.cursor < s.end && s.claimers.is_empty())
            .max_by(|a, b| {
                a.remaining()
                    .cmp(&b.remaining())
                    .then(b.start.cmp(&a.start))
            })
        {
            s.claimers.push(w);
            return Assignment::Continue {
                seg: s.id,
                from: s.cursor,
                to: s.end,
            };
        }
        // 3) split
        if let Some((i, mid)) = self.pick_split(est) {
            let old_end = self.segs[i].end;
            self.segs[i].end = mid;
            let id = self.push_new(mid, old_end, mid);
            if let Some(j) = self.idx(id) {
                self.segs[j].claimers.push(w);
            }
            return Assignment::Continue {
                seg: id,
                from: mid,
                to: old_end,
            };
        }
        // 4) endgame
        if let Some(i) = self.endgame_candidate(w, est) {
            let s = &mut self.segs[i];
            s.claimers.push(w);
            return Assignment::Race {
                seg: s.id,
                from: s.cursor,
                to: s.end,
            };
        }
        Assignment::Retire
    }

    /// Would a newly connected worker get anything to do right now?
    pub fn has_work_for_new(&self, est: &Estimates) -> bool {
        self.segs
            .iter()
            .any(|s| s.cursor < s.end && s.claimers.is_empty())
            || self.pick_split(est).is_some()
            || self.endgame_candidate(WorkerId::MAX, est).is_some()
    }

    /// Detach `w` from whatever segment it claims for (fault, retire, or finish).
    pub fn release(&mut self, w: WorkerId) {
        for s in &mut self.segs {
            s.claimers.retain(|c| *c != w);
        }
    }

    /// Claim bytes `[o, o+n)` that worker `w` received for segment `seg`. Only
    /// claimed bytes get written, and each byte can be claimed once.
    pub fn claim(&mut self, w: WorkerId, seg: SegId, o: u64, n: u64) -> Claim {
        let Some(i) = self.idx(seg) else {
            return Claim {
                take: None,
                done: true,
            };
        };
        let s = &mut self.segs[i];
        if !s.claimers.contains(&w) {
            return Claim {
                take: None,
                done: true,
            };
        }
        let lo = o.max(s.cursor);
        let hi = (o + n).min(s.end);
        let take = if hi > lo && o <= s.cursor {
            s.cursor = hi;
            Some((lo, hi - lo))
        } else {
            None
        };
        // Done when the segment is fully claimed or this stream has passed its end.
        let done = s.cursor >= s.end || o + n >= s.end;
        Claim { take, done }
    }

    /// Record a completed write of `[off, off+len)`.
    pub fn write_done(&mut self, off: u64, len: u64) {
        if len == 0 {
            return;
        }
        let i = self.segs.partition_point(|s| s.start <= off);
        if i == 0 {
            return;
        }
        let s = &mut self.segs[i - 1];
        debug_assert!(off + len <= s.cursor, "write beyond the claim frontier");
        if off == s.written {
            s.written += len;
        } else if off > s.written {
            s.pending.push((off, off + len));
        }
        s.pending.sort_unstable();
        while let Some(&(a, b)) = s.pending.first() {
            if a <= s.written {
                s.written = s.written.max(b);
                s.pending.remove(0);
            } else {
                break;
            }
        }
    }

    /// Structure and `written` for a commit (the first step of a commit).
    pub fn snapshot(&self) -> Vec<SegSnap> {
        self.segs
            .iter()
            .map(|s| SegSnap {
                start: s.start,
                end: s.end,
                mark: s.written,
            })
            .collect()
    }

    /// After the snapshot's data is synced and committed: advance `durable` (the
    /// last step).
    pub fn mark_durable(&mut self, snap: &[SegSnap]) {
        for r in snap {
            if let Some(s) = self.segs.iter_mut().find(|s| s.start == r.start) {
                s.durable = s.durable.max(r.mark.min(s.end));
            }
        }
    }

    /// Coalesce a snapshot for persistence: a fully durable segment followed by its
    /// neighbour merges into one record.
    pub fn coalesce(snap: &[SegSnap]) -> Vec<SegSnap> {
        let mut out: Vec<SegSnap> = Vec::with_capacity(snap.len());
        for r in snap {
            match out.last_mut() {
                Some(prev) if prev.mark == prev.end && prev.end == r.start => {
                    prev.end = r.end;
                    prev.mark = r.mark;
                }
                _ => out.push(*r),
            }
        }
        out
    }

    // -- split policy -------------------------------------------------------------

    fn align_down(&self, x: u64) -> u64 {
        let a = self.cfg.align.max(1);
        x - x % a
    }

    /// Where to split, if anywhere.
    pub fn pick_split(&self, est: &Estimates) -> Option<(usize, u64)> {
        let owned: Vec<usize> = (0..self.segs.len())
            .filter(|&i| self.segs[i].claimers.len() == 1 && self.segs[i].remaining() > 0)
            .collect();
        if owned.is_empty() {
            return None;
        }
        let have_rates = est.new_rate.is_some()
            && owned
                .iter()
                .all(|&i| est.rate(self.segs[i].claimers[0]).is_some());
        if have_rates {
            self.pick_split_predicted(&owned, est)
        } else {
            self.pick_split_halving(&owned, est)
        }
    }

    fn pick_split_predicted(&self, owned: &[usize], est: &Estimates) -> Option<(usize, u64)> {
        let vn = est.new_rate?;
        let l = est.latency.max(0.0);
        let mut cands: Vec<(f64, usize)> = owned
            .iter()
            .filter_map(|&i| {
                let v = est.rate(self.segs[i].claimers[0])?;
                Some((self.segs[i].remaining() as f64 / v, i))
            })
            .collect();
        // Latest predicted finish first; on a tie, the lowest start.
        cands.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then(self.segs[a.1].start.cmp(&self.segs[b.1].start))
        });
        for (t, i) in cands {
            let s = &self.segs[i];
            let v = est.rate(s.claimers[0])?;
            if let Some(mid) = split_point(s.cursor, s.end, v, vn, l) {
                let mid = self.align_down(mid).max(s.cursor);
                if mid <= s.cursor || mid >= s.end {
                    continue;
                }
                let new_len = s.end - mid;
                let gain = t - (mid - s.cursor) as f64 / v;
                if new_len >= self.cfg.min_segment && gain >= (2.0 * l).max(self.cfg.min_gain) {
                    return Some((i, mid));
                }
            }
        }
        None
    }

    fn pick_split_halving(&self, owned: &[usize], est: &Estimates) -> Option<(usize, u64)> {
        let &i = owned.iter().max_by(|&&a, &&b| {
            self.segs[a]
                .remaining()
                .cmp(&self.segs[b].remaining())
                .then(self.segs[b].start.cmp(&self.segs[a].start))
        })?;
        let s = &self.segs[i];
        let rem = s.remaining();
        let half = rem / 2;
        let rate = est.rate(s.claimers[0]).unwrap_or(0.0);
        let min_half = (self.cfg.min_segment as f64).max(rate * est.latency * 2.0);
        if (half as f64) < min_half {
            return None;
        }
        // Aligning down only grows the newcomer's part, so it stays at least half,
        // and at least min_half.
        let mid = self.align_down(s.cursor + (rem - half));
        (mid > s.cursor && mid < s.end).then_some((i, mid))
    }

    fn endgame_candidate(&self, w: WorkerId, est: &Estimates) -> Option<usize> {
        let l = est.latency.max(0.0);
        let vw = est.rate(w).or(est.new_rate)?;
        let threshold = (2.0 * l + 1.0).max(self.cfg.endgame_min_t);
        (0..self.segs.len())
            .filter_map(|i| {
                let s = &self.segs[i];
                if s.claimers.len() != 1 || s.claimers[0] == w {
                    return None;
                }
                let rem = s.remaining();
                if rem == 0 || rem > self.cfg.endgame_max_bytes {
                    return None;
                }
                let v = est.rate(s.claimers[0])?;
                let t = rem as f64 / v;
                let mine = l + rem as f64 / vw;
                // Race only for a clear win: duplicated bytes are wasted bandwidth.
                (t > threshold && mine * 1.5 < t).then_some((t, i))
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, i)| i)
    }

    /// Check the table's rules (segments sorted, no overlaps, full coverage, marks
    /// in order, at most two claimers). Used by tests and debug builds.
    pub fn check_invariants(&self) -> Result<(), String> {
        let mut expect = 0;
        for s in &self.segs {
            if s.start != expect {
                return Err(format!(
                    "gap/overlap at {expect}: segment starts at {}",
                    s.start
                ));
            }
            if !(s.start <= s.durable
                && s.durable <= s.written
                && s.written <= s.cursor
                && s.cursor <= s.end)
            {
                return Err(format!("cursor order violated: {s:?}"));
            }
            if s.end <= s.start {
                return Err(format!("empty segment: {s:?}"));
            }
            if s.claimers.len() > 2 {
                return Err(format!("too many claimers: {s:?}"));
            }
            expect = s.end;
        }
        if expect != self.total {
            return Err(format!("coverage ends at {expect}, total {}", self.total));
        }
        let mut seen = std::collections::HashSet::new();
        for s in &self.segs {
            for c in &s.claimers {
                if !seen.insert(*c) {
                    return Err(format!("worker {c} claims more than one segment"));
                }
            }
        }
        Ok(())
    }
}

/// Split point where an owner at rate `v` and a newcomer at rate `vn` (after latency
/// `l`) finish `[c, e)` together: `(mid - c) / v = l + (e - mid) / vn`. Returns `None` when
/// the owner would finish before the newcomer could start.
pub fn split_point(c: u64, e: u64, v: f64, vn: f64, l: f64) -> Option<u64> {
    if v <= 0.0 || vn <= 0.0 || e <= c {
        return None;
    }
    let (cf, ef) = (c as f64, e as f64);
    let mid = (l * v * vn + ef * v + cf * vn) / (v + vn);
    if !(mid > cf && mid < ef) {
        return None;
    }
    Some(num::f64_to_u64(mid.floor()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> AllocConfig {
        AllocConfig {
            min_segment: 100,
            min_gain: 0.0,
            endgame_max_bytes: 1000,
            endgame_min_t: 0.0,
            align: 1,
        }
    }

    fn est(rates: &[(WorkerId, f64)], new_rate: Option<f64>, latency: f64) -> Estimates {
        Estimates {
            rates: rates.iter().copied().collect(),
            new_rate,
            latency,
        }
    }

    #[test]
    fn split_point_properties() {
        // Equal rates, no latency: midpoint.
        assert_eq!(split_point(0, 1000, 10.0, 10.0, 0.0), Some(500));
        // Faster newcomer takes more.
        assert!(split_point(0, 1000, 10.0, 30.0, 0.0).unwrap() < 500);
        // Latency shifts the split toward the newcomer's end (it starts later).
        assert!(split_point(0, 1000, 10.0, 10.0, 10.0).unwrap() > 500);
        // Owner finishes before a newcomer could start: no split.
        assert_eq!(split_point(0, 100, 10.0, 10.0, 20.0), None);
    }

    #[test]
    fn probe_then_halving_then_predicted() {
        let mut t = SegmentTable::new(10_000, cfg());
        assert!(matches!(
            t.assign_probe(1),
            Some(Assignment::Continue {
                from: 0,
                to: 10_000,
                ..
            })
        ));
        // No estimates yet: halve.
        let a = t.assign(2, &Estimates::default(), None);
        assert_eq!(
            a,
            Assignment::Continue {
                seg: 2,
                from: 5000,
                to: 10_000
            }
        );
        t.check_invariants().unwrap();
        // Worker 1 is slow, worker 2 fast: the next split targets worker 1's segment.
        let e = est(&[(1, 10.0), (2, 100.0)], Some(100.0), 0.0);
        match t.assign(3, &e, None) {
            Assignment::Continue { from, to, .. } => {
                assert_eq!(to, 5000, "split the slow owner's segment");
                assert!(from < 2000, "fast newcomer takes most of it: from={from}");
            }
            other => panic!("unexpected {other:?}"),
        }
        t.check_invariants().unwrap();
    }

    #[test]
    fn claims_are_exclusive_and_respect_end() {
        let mut t = SegmentTable::new(1000, cfg());
        t.assign_probe(1);
        let c = t.claim(1, 1, 0, 300);
        assert_eq!(
            c,
            Claim {
                take: Some((0, 300)),
                done: false
            }
        );
        let a = t.assign(2, &Estimates::default(), None);
        let Assignment::Continue { seg, from, .. } = a else {
            panic!()
        };
        assert_eq!(from, 650);
        // Worker 1 receives a chunk crossing the new end: only up to 650.
        let c = t.claim(1, 1, 300, 1000);
        assert_eq!(
            c,
            Claim {
                take: Some((300, 350)),
                done: true
            }
        );
        let c = t.claim(2, seg, 650, 350);
        assert_eq!(
            c,
            Claim {
                take: Some((650, 350)),
                done: true
            }
        );
        t.check_invariants().unwrap();
        assert!(t.fully_claimed());
    }

    #[test]
    fn absorb_adjacent_orphan_and_retire() {
        let mut t = SegmentTable::new(1000, cfg());
        t.assign_probe(1);
        let Assignment::Continue { seg: s2, .. } = t.assign(2, &Estimates::default(), None) else {
            panic!()
        };
        // Worker 2 faults immediately: its segment becomes an orphan.
        t.release(2);
        t.claim(1, 1, 0, 500);
        // Worker 1 finished [0,500): absorbs [500,1000).
        let a = t.assign(1, &Estimates::default(), Some(500));
        assert_eq!(
            a,
            Assignment::Continue {
                seg: s2,
                from: 500,
                to: 1000
            }
        );
        t.claim(1, s2, 500, 500);
        assert_eq!(
            t.assign(1, &Estimates::default(), Some(1000)),
            Assignment::Retire
        );
    }

    #[test]
    fn endgame_race_first_claim_wins() {
        let c = AllocConfig {
            min_segment: 10_000,
            ..cfg()
        };
        let mut t = SegmentTable::new(1000, c);
        t.assign_probe(1);
        t.claim(1, 1, 0, 200);
        // Worker 1 is very slow; worker 2 is fast and idle: race.
        let e = est(&[(1, 1.0), (2, 1000.0)], Some(1000.0), 0.0);
        let a = t.assign(2, &e, None);
        assert_eq!(
            a,
            Assignment::Race {
                seg: 1,
                from: 200,
                to: 1000
            }
        );
        // Racer streams from 200 and claims everything.
        assert_eq!(
            t.claim(2, 1, 200, 800),
            Claim {
                take: Some((200, 800)),
                done: true
            }
        );
        // Owner's late bytes are discarded.
        assert_eq!(
            t.claim(1, 1, 200, 10),
            Claim {
                take: None,
                done: true
            }
        );
        t.check_invariants().unwrap();
    }

    #[test]
    fn writes_out_of_order_and_durable_commit() {
        let mut t = SegmentTable::new(100, cfg());
        t.assign_probe(1);
        t.claim(1, 1, 0, 100);
        t.write_done(50, 50);
        assert_eq!(t.segments()[0].written, 0);
        t.write_done(0, 50);
        assert_eq!(t.segments()[0].written, 100);
        let snap = t.snapshot();
        t.mark_durable(&snap);
        assert!(t.is_complete());
    }

    #[test]
    fn huge_file_simulation_keeps_the_table_small() {
        // 80 GiB with 16 connections at mixed speeds, default tunables: no bytes are
        // stored anywhere, only offsets (like a single 80 GB archive).
        let total: u64 = 80 << 30;
        let mut t = SegmentTable::new(total, AllocConfig::default());
        let workers: Vec<WorkerId> = (1..=16).collect();
        let rate = |w: WorkerId| 2.0e6 * f64::from(1 + w % 5);
        let est = Estimates {
            rates: workers.iter().map(|w| (*w, rate(*w))).collect(),
            new_rate: Some(6.0e6),
            latency: 0.05,
        };
        let mut pos: HashMap<WorkerId, (SegId, u64)> = HashMap::new();
        t.assign_probe(1);
        pos.insert(1, (1, 0));
        let mut steps = 0u64;
        let mut max_segments = 0;
        while !t.fully_claimed() {
            steps += 1;
            for &w in &workers {
                let Some(&(seg, p)) = pos.get(&w) else {
                    match t.assign(w, &est, None) {
                        Assignment::Continue { seg, from, .. }
                        | Assignment::Race { seg, from, .. } => {
                            pos.insert(w, (seg, from));
                        }
                        Assignment::Retire => {}
                    }
                    continue;
                };
                // Each step, a worker receives one second of data at its rate.
                let n = num::f64_to_u64(rate(w));
                let c = t.claim(w, seg, p, n);
                if let Some((off, len)) = c.take {
                    t.write_done(off, len);
                }
                if c.done {
                    let end = t.segment(seg).map(|s| s.end);
                    pos.remove(&w);
                    if let Assignment::Continue { seg, from, .. }
                    | Assignment::Race { seg, from, .. } = t.assign(w, &est, end)
                    {
                        pos.insert(w, (seg, from));
                    }
                } else {
                    pos.insert(w, (seg, p + n));
                }
            }
            if steps.is_multiple_of(3) {
                let snap = t.snapshot();
                t.mark_durable(&snap);
                t.compact();
            }
            max_segments = max_segments.max(t.segments().len());
            t.check_invariants().unwrap();
            assert!(steps < 100_000, "did not converge");
        }
        let snap = t.snapshot();
        t.mark_durable(&snap);
        t.compact();
        assert!(t.is_complete());
        assert_eq!(
            t.segments().len(),
            1,
            "finished table compacts to one segment"
        );
        assert!(max_segments <= 64, "segment table grew to {max_segments}");
    }

    #[test]
    fn contiguous_prefix_and_compaction() {
        let mut t = SegmentTable::new(
            100,
            AllocConfig {
                min_segment: 10,
                ..cfg()
            },
        );
        t.assign_probe(1);
        let Assignment::Continue { seg, .. } = t.assign(2, &Estimates::default(), None) else {
            panic!()
        };
        t.claim(2, seg, 50, 50);
        t.write_done(50, 50);
        assert_eq!(t.contiguous_written(), 0);
        t.claim(1, 1, 0, 30);
        t.write_done(0, 30);
        assert_eq!(t.contiguous_written(), 30);
        t.claim(1, 1, 30, 20);
        t.write_done(30, 20);
        assert_eq!(t.contiguous_written(), 100);
        let snap = t.snapshot();
        t.mark_durable(&snap);
        t.compact();
        assert_eq!(t.segments().len(), 2, "claimed segments are not merged");
        t.release(1);
        t.release(2);
        t.compact();
        assert_eq!(t.segments().len(), 1);
        t.check_invariants().unwrap();
    }

    #[test]
    fn coalesce_and_restore() {
        let snap = vec![
            SegSnap {
                start: 0,
                end: 10,
                mark: 10,
            },
            SegSnap {
                start: 10,
                end: 20,
                mark: 15,
            },
            SegSnap {
                start: 20,
                end: 30,
                mark: 20,
            },
        ];
        let c = SegmentTable::coalesce(&snap);
        assert_eq!(
            c,
            vec![
                SegSnap {
                    start: 0,
                    end: 20,
                    mark: 15
                },
                SegSnap {
                    start: 20,
                    end: 30,
                    mark: 20
                }
            ]
        );
        let t = SegmentTable::restore(30, &c, cfg()).unwrap();
        assert_eq!(t.durable_bytes(), 15);
        assert!(SegmentTable::restore(31, &c, cfg()).is_err());
    }
}
