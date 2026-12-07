//! Turns catalog and engine state into API views.

use std::path::Path;

use rdm_catalog::queues::{Category, Item, ItemFacts, ItemStatus as CatStatus, QueueRow};
use rdm_core::download::{DownloadView, Phase as EnginePhase};
use rdm_core::journal::{JournalRecord, RecordState};
use rdm_ipc::api::{
    CategoryView, ConnectionView, DetailView, ItemStatus, ItemView, Phase, ProgressView, QueueKind,
    QueueView, Span,
};

/// Spans per item in list updates.
pub const LIST_SPANS: usize = 64;
/// Spans in the watched item's detail.
pub const DETAIL_SPANS: usize = 4096;

pub fn status(s: CatStatus) -> ItemStatus {
    match s {
        CatStatus::Queued => ItemStatus::Queued,
        CatStatus::Downloading => ItemStatus::Downloading,
        CatStatus::Paused => ItemStatus::Paused,
        CatStatus::Completed => ItemStatus::Completed,
        CatStatus::Failed => ItemStatus::Failed,
    }
}

pub fn display_name(it: &Item, facts: Option<&ItemFacts>) -> String {
    if let Some(n) = it.file_name.as_deref().filter(|n| !n.is_empty()) {
        return n.to_string();
    }
    if let Some(n) = facts
        .and_then(|f| f.dest_path.as_deref())
        .and_then(Path::file_name)
    {
        return n.to_string_lossy().into_owned();
    }
    url::Url::parse(&it.url)
        .ok()
        .and_then(|u| rdm_core::proto::filename_from_url(&u))
        .map_or_else(
            || "download".into(),
            |n| rdm_core::proto::sanitize_filename(&n),
        )
}

pub fn referer(headers: &[(String, String)]) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("referer"))
        .map(|(_, v)| v.clone())
}

pub fn item_view(it: &Item, facts: Option<&ItemFacts>, queue: Option<i64>) -> ItemView {
    let status = status(it.status);
    let total = facts.and_then(|f| f.total);
    let mut done = facts.map_or(0, |f| f.durable);
    if status == ItemStatus::Completed {
        done = total.unwrap_or(done);
    }
    ItemView {
        id: it.id,
        url: it.url.clone(),
        name: display_name(it, facts),
        dest_dir: it.dest_dir.to_string_lossy().into_owned(),
        path: facts
            .and_then(|f| f.dest_path.as_ref())
            .map(|p| p.to_string_lossy().into_owned()),
        category: it.category.clone(),
        description: it.description.clone(),
        status,
        total,
        done,
        resumable: facts.is_some_and(|f| f.resumable),
        added_unix: it.added_unix,
        last_try_unix: it.last_try_unix,
        last_error: it.last_error.clone(),
        queue,
        referer: referer(&it.headers),
        speed_limit: it.speed_limit,
        when_done: None,
        checksum: it.checksum.clone(),
        verified: it.verified,
        checksum_source: it.checksum_source.clone(),
    }
}

/// Built-in queues are stored as `main`/`sync`; user-facing text uses words.
pub fn queue_display_name(name: &str) -> &str {
    match name {
        "main" => "Main queue",
        "sync" => "Synchronization",
        n => n,
    }
}

pub fn queue_view(
    q: &QueueRow,
    running: bool,
    items: Vec<i64>,
    next_start_unix: Option<i64>,
) -> QueueView {
    QueueView {
        id: q.id,
        name: q.name.clone(),
        kind: if q.kind == "sync" {
            QueueKind::Sync
        } else {
            QueueKind::Download
        },
        builtin: q.builtin,
        max_parallel: q.max_parallel,
        retry_cap: q.retry_cap,
        schedule: q
            .schedule_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok()),
        actions: serde_json::from_str(&q.actions_json).unwrap_or(serde_json::Value::Array(vec![])),
        running,
        items,
        next_start_unix,
    }
}

pub fn category_view(c: &Category) -> CategoryView {
    CategoryView {
        name: c.name.clone(),
        extensions: c.extensions.clone(),
        folder: c.folder.as_ref().map(|p| p.to_string_lossy().into_owned()),
    }
}

fn phase(p: EnginePhase) -> Phase {
    match p {
        EnginePhase::Probing => Phase::Probing,
        EnginePhase::Downloading => Phase::Downloading,
        EnginePhase::Finalizing => Phase::Finalizing,
        EnginePhase::Completed => Phase::Completed,
        EnginePhase::Paused => Phase::Paused,
        EnginePhase::Retrying => Phase::Retrying,
        EnginePhase::WaitingForSpace => Phase::WaitingForSpace,
    }
}

/// Live view of a running download; spans coalesced to at most `max_spans`.
pub fn progress_view(id: i64, v: &DownloadView, has_slot: bool, max_spans: usize) -> ProgressView {
    let spans: Vec<Span> = v
        .segments
        .iter()
        .map(|s| Span {
            start: s.start,
            end: s.end,
            cursor: s.cursor.clamp(s.start, s.end),
            durable: s.durable.clamp(s.start, s.end),
            live: u8::try_from(s.claimers.len()).unwrap_or(u8::MAX),
        })
        .collect();
    ProgressView {
        id,
        phase: if has_slot {
            phase(v.phase)
        } else {
            Phase::Waiting
        },
        name: v.file_name.clone(),
        total: v.total,
        received: v.received,
        durable: v.durable,
        speed: if v.speed.is_finite() {
            v.speed.max(0.0)
        } else {
            0.0
        },
        eta_secs: v.eta.map(|d| d.as_secs()),
        resumable: v.resumable,
        live: v.live,
        attempt: v.attempt,
        spans: coalesce(spans, max_spans),
    }
}

/// Detail of a stopped download from its journal record: what is on disk.
pub fn stored_detail(id: i64, rec: &JournalRecord, total: Option<u64>) -> DetailView {
    let spans: Vec<Span> = rec
        .segments
        .iter()
        .map(|s| {
            let mark = s.mark.clamp(s.start, s.end);
            Span {
                start: s.start,
                end: s.end,
                cursor: mark,
                durable: mark,
                live: 0,
            }
        })
        .collect();
    let done = if rec.state == RecordState::Completed {
        total.unwrap_or_else(|| rec.durable_bytes())
    } else {
        rec.durable_bytes()
    };
    DetailView {
        progress: ProgressView {
            id,
            phase: if rec.state == RecordState::Completed {
                Phase::Completed
            } else {
                Phase::Paused
            },
            name: None,
            total,
            received: done,
            durable: done,
            speed: 0.0,
            eta_secs: None,
            resumable: rec.resumable,
            live: 0,
            attempt: 0,
            spans: coalesce(spans, DETAIL_SPANS),
        },
        connections: Vec::new(),
        avg_speed: 0.0,
    }
}

pub fn connections(v: &DownloadView) -> Vec<ConnectionView> {
    v.connections
        .iter()
        .map(|c| ConnectionView {
            id: c.id,
            peer: c.peer.to_string(),
            bytes: c.bytes,
            speed: c.speed,
        })
        .collect()
}

/// Merge neighbouring spans until at most `max` remain. A merged span keeps its
/// received and durable byte counts (packed to the left), so the bar stays honest
/// about how much is done in that region.
pub fn coalesce(mut spans: Vec<Span>, max: usize) -> Vec<Span> {
    spans.sort_by_key(|s| s.start);
    if spans.len() <= max || max == 0 {
        return spans;
    }
    let per = spans.len().div_ceil(max);
    spans
        .chunks(per)
        .filter_map(|g| {
            let first = g.first()?;
            let last = g.last()?;
            let recv: u64 = g.iter().map(|s| s.cursor - s.start).sum();
            let dur: u64 = g.iter().map(|s| s.durable - s.start).sum();
            Some(Span {
                start: first.start,
                end: last.end,
                cursor: (first.start + recv).min(last.end),
                durable: (first.start + dur).min(last.end),
                live: g.iter().map(|s| s.live).fold(0u8, u8::saturating_add),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(start: u64, end: u64, cursor: u64) -> Span {
        Span {
            start,
            end,
            cursor,
            durable: cursor,
            live: 1,
        }
    }

    #[test]
    fn coalesce_keeps_totals_and_bounds() {
        let spans: Vec<Span> = (0..200)
            .map(|i| span(i * 10, i * 10 + 10, i * 10 + 5))
            .collect();
        let out = coalesce(spans, 64);
        assert!(out.len() <= 64);
        assert_eq!(out.first().unwrap().start, 0);
        assert_eq!(out.last().unwrap().end, 2000);
        let recv: u64 = out.iter().map(|s| s.cursor - s.start).sum();
        assert_eq!(recv, 1000);
        for w in out.windows(2) {
            assert_eq!(w[0].end, w[1].start);
        }
    }

    #[test]
    fn coalesce_small_is_identity() {
        let spans = vec![span(10, 20, 15), span(0, 10, 10)];
        let out = coalesce(spans, 64);
        assert_eq!(out[0].start, 0);
        assert_eq!(out.len(), 2);
    }
}
