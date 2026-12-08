//! Continuing a download: the saved state is checked against the server and
//! the disk before any saved byte is trusted.

use std::path::Path;
use std::sync::Arc;

use http::{HeaderMap, HeaderValue, StatusCode, header};
use rdm_model::num;
use tokio::sync::watch;
use tokio::time::timeout;
use tracing::{info, warn};
use url::Url;

use super::checksum::user_digest;
use super::engine::{EngineCtx, EngineEnd, FirstConn, engine};
use super::finish::finish;
use super::journal_io::{blocking, clamp_to_file, journal_commit};
use super::probe::{base_headers, open, status_error};
use super::worker::until_stopped;
use super::{DownloadError, DownloadRequest, DownloadView, Outcome, Phase, Policy, SAMPLE_BYTES};
use crate::alloc::SegmentTable;
use crate::journal::{Journal, JournalRecord, RecordState, SourceRecord};
use crate::proto::{DigestOrigin, Identity, IdentityDiff, parse_content_range};
use crate::storage::{self, PartFile};
use crate::transport::HttpTransport;

/// Second sample for a new address: up to 64 KiB at the end of the
/// durable span that reaches furthest into the file, when the file is over 64 MiB
/// and that span is clear of the first sample at `first`.
fn tail_sample(rec: &JournalRecord, first: u64) -> Option<(u64, u64)> {
    if rec.identity.total? <= 64 << 20 {
        return None;
    }
    let s = rec
        .segments
        .iter()
        .filter(|s| s.mark > s.start)
        .max_by_key(|s| s.mark)?;
    let k = SAMPLE_BYTES.min(s.mark - s.start);
    let a = s.mark - k;
    (a >= first + SAMPLE_BYTES).then_some((a, k))
}

/// Fetch bytes `[a, a+k)` from `url` (a 206 answer is required).
async fn fetch_sample(
    transport: &HttpTransport,
    url: &Url,
    headers: &HeaderMap,
    a: u64,
    k: u64,
    policy: &Policy,
) -> Result<Vec<u8>, DownloadError> {
    let mut h = headers.clone();
    h.insert(
        header::RANGE,
        HeaderValue::from_str(&format!("bytes={a}-{}", a + k - 1))
            .map_err(|e| DownloadError::Protocol(e.to_string()))?,
    );
    let mut o = open(transport, url, &h, policy.max_redirects).await?;
    if o.head.status != StatusCode::PARTIAL_CONTENT {
        o.conn.abandon();
        return Err(status_error(o.head.status));
    }
    let mut out = Vec::with_capacity(num::u64_to_usize(k));
    while (out.len() as u64) < k {
        let c = timeout(policy.stall_timeout, o.conn.chunk())
            .await
            .map_err(|_| DownloadError::Stalled("sample read timed out".into()))??;
        let Some(c) = c else { break };
        out.extend_from_slice(&c);
    }
    out.truncate(num::u64_to_usize(k));
    o.conn.abandon();
    Ok(out)
}

#[expect(clippy::too_many_lines, reason = "split in pass 2 (engine)")]
pub(super) async fn resume(
    req: &DownloadRequest,
    policy: &Policy,
    journal: &Arc<dyn Journal>,
    transport: &HttpTransport,
    progress: &watch::Sender<DownloadView>,
    mut stop: watch::Receiver<bool>,
    mut rec: JournalRecord,
) -> Result<Outcome, DownloadError> {
    // The user may have added, changed or removed a checksum since the start.
    if let Some(d) = user_digest(req) {
        rec.expected_digest = Some(d);
    } else if rec
        .expected_digest
        .as_ref()
        .is_some_and(|d| d.origin == DigestOrigin::User)
    {
        rec.expected_digest = None;
    }
    progress.send_modify(|v| {
        v.phase = Phase::Probing;
        v.file_name = rec
            .dest_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        v.total = rec.identity.total;
        v.resumable = rec.resumable;
    });
    // Every byte is on disk (killed before the rename): nothing is needed from the
    // server, whether or not it can resume.
    if rec.state == RecordState::Finalizing || is_fully_durable(&rec) {
        return finish(rec, journal, progress, policy, true, None).await;
    }
    if !rec.resumable {
        return Err(DownloadError::NotResumable(
            "the server did not support resuming when this download started".into(),
        ));
    }
    let total = rec
        .identity
        .total
        .ok_or_else(|| DownloadError::NotResumable("unknown size".into()))?;
    // The part file is created at full size, so a shorter one was cut by something
    // else (a sync or backup tool, a copy, a disk problem). What the journal counts
    // past its end is gone: download it again instead of reading zeros later.
    let on_disk = {
        let p = rec.part_path.clone();
        blocking(move || std::fs::metadata(&p).map(|m| m.len())).await?
    };
    if on_disk < total {
        let lost = clamp_to_file(&mut rec.segments, on_disk);
        if lost > 0 {
            warn!(
                on_disk,
                lost, "the partial file is shorter than recorded; downloading that part again"
            );
            journal_commit(journal, &rec).await?;
        }
    }
    let table = SegmentTable::restore(total, &rec.segments, policy.alloc.clone())
        .map_err(|e| DownloadError::Protocol(format!("journal: {e}")))?;
    // The part file is sparse: the rest still needs real space.
    let dir = rec
        .part_path
        .parent()
        .map_or_else(|| req.dest_dir.clone(), Path::to_path_buf);
    if let Err(e) = storage::check_space(&dir, total.saturating_sub(rec.durable_bytes())) {
        return Err(DownloadError::DiskFull(e.to_string()));
    }
    let part = {
        let p = rec.part_path.clone();
        Arc::new(blocking(move || PartFile::open(&p, Some(total))).await?)
    };

    // Validating probe: re-resolve from the ORIGINAL URL (signed targets expire),
    // asking for a sample of bytes we already have durably.
    let (a, k) = rec
        .segments
        .iter()
        .find(|s| s.mark > s.start)
        .map_or((0, 0), |s| (s.start, SAMPLE_BYTES.min(s.mark - s.start)));
    let headers = base_headers(req, policy);
    let mut ph = headers.clone();
    let range = if k > 0 {
        format!("bytes={a}-{}", a + k - 1)
    } else {
        "bytes=0-0".to_string()
    };
    ph.insert(
        header::RANGE,
        HeaderValue::from_str(&range).map_err(|e| DownloadError::Protocol(e.to_string()))?,
    );
    let original = rec
        .sources
        .first()
        .map_or_else(|| req.url.to_string(), |s| s.original_url.clone());
    // A new address (the user replaced an expired or broken link):
    // it must serve the same file, checked by size and samples of the bytes we
    // already have; then it replaces the old source.
    let swapped = original != req.url.as_str();
    let original = if swapped {
        info!(from = %original, to = %req.url, "resuming from a new address");
        req.url.clone()
    } else {
        Url::parse(&original).map_err(|e| DownloadError::Protocol(e.to_string()))?
    };
    // Validation only reads: a stop here leaves the record and part file as they are.
    let paused = Outcome::Paused {
        durable: rec.durable_bytes(),
        total: rec.identity.total,
    };
    let mut opened = tokio::select! {
        r = open(transport, &original, &ph, policy.max_redirects) => r?,
        () = until_stopped(&mut stop) => return Ok(paused),
    };
    let head = opened.head.clone();
    match head.status {
        StatusCode::PARTIAL_CONTENT => {}
        StatusCode::OK => {
            opened.conn.abandon();
            return Err(DownloadError::NotResumable(
                "the server now ignores range requests".into(),
            ));
        }
        StatusCode::RANGE_NOT_SATISFIABLE => {
            return Err(DownloadError::FileChanged("the file is now shorter".into()));
        }
        s => return Err(status_error(s)),
    }
    let now = Identity::from_response(head.status, &head.headers);
    let cr = head
        .header(header::CONTENT_RANGE)
        .and_then(parse_content_range);
    if now.total != Some(total) {
        return Err(DownloadError::FileChanged(format!(
            "size was {total}, now {}",
            now.total.map_or("unknown".to_string(), |t| t.to_string())
        )));
    }
    let want_start = if k > 0 { a } else { 0 };
    if cr.and_then(|c| c.range).map(|r| r.0) != Some(want_start) {
        // A bad answer (the size check above passed), as everywhere else.
        opened.conn.abandon();
        return Err(DownloadError::WrongRange(format!(
            "asked for offset {want_start}, got another part"
        )));
    }
    // Read the sample (at most 64 KiB) and compare it with what we have on disk.
    let mut sample = Vec::new();
    loop {
        let c = tokio::select! {
            c = timeout(policy.stall_timeout, opened.conn.chunk()) => c,
            () = until_stopped(&mut stop) => return Ok(paused),
        };
        let Some(c) = c.map_err(|_| DownloadError::Stalled("sample read timed out".into()))??
        else {
            break;
        };
        sample.extend_from_slice(&c);
        if sample.len() as u64 > k.max(1) {
            break;
        }
    }
    let sample_match = if k > 0 {
        let p = part.clone();
        let local = blocking(move || {
            let mut local = vec![0u8; num::u64_to_usize(k)];
            p.read_at(a, &mut local).map(|()| local)
        })
        .await?;
        Some(sample == local)
    } else {
        None
    };
    let diff = rec.identity.compare(&now, policy.ignore_mtime);
    if swapped {
        // Another server may send other validators, so only the bytes decide: the
        // sample near the start (above) and, for big files, one near the end.
        let end_match = match tail_sample(&rec, a) {
            Some((a2, k2)) => {
                let sample = tokio::select! {
                    r = fetch_sample(transport, &original, &headers, a2, k2, policy) => r?,
                    () = until_stopped(&mut stop) => return Ok(paused),
                };
                let p = part.clone();
                let local = blocking(move || {
                    let mut local = vec![0u8; num::u64_to_usize(k2)];
                    p.read_at(a2, &mut local).map(|()| local)
                })
                .await?;
                Some(sample == local)
            }
            None => None,
        };
        if sample_match == Some(false) || end_match == Some(false) {
            opened.conn.abandon();
            return Err(DownloadError::FileChanged(
                "the new address has a different file (the downloaded bytes don't match)".into(),
            ));
        }
        rec.identity.etag = now.etag.clone();
        rec.identity.last_modified = now.last_modified.clone();
        rec.sources = vec![SourceRecord {
            original_url: req.url.to_string(),
            final_url: Some(opened.final_url.to_string()),
            headers: req.headers.clone(),
        }];
    }
    let accept = swapped
        || match (diff, sample_match) {
            (IdentityDiff::Same, Some(false)) => false,
            // With no sample (nothing durable to compare), the validators agree on size.
            (IdentityDiff::Same, _) | (IdentityDiff::NeedsSample, Some(true) | None) => true,
            (IdentityDiff::ValidatorChanged, Some(true)) => policy.trust_sample,
            _ => false,
        };
    if !accept {
        let detail = match (diff, sample_match) {
            (IdentityDiff::SizeChanged, _) => "size changed".to_string(),
            (_, Some(true)) => {
                "validators changed, but a sample of the downloaded data still matches".into()
            }
            (_, Some(false)) => "downloaded data no longer matches the server's".into(),
            _ => "validators changed".into(),
        };
        return Err(DownloadError::FileChanged(detail));
    }
    info!(
        durable = rec.durable_bytes(),
        total,
        ?diff,
        ?sample_match,
        "resume validated"
    );
    // Adopt current validators (they matched or were explicitly trusted).
    rec.identity.etag = now.etag.or(rec.identity.etag);
    rec.identity.last_modified = now.last_modified.or(rec.identity.last_modified);
    if let Some(s) = rec.sources.first_mut() {
        s.final_url = Some(opened.final_url.to_string());
    }
    rec.state = RecordState::Downloading;
    journal_commit(journal, &rec).await?;

    let first = if opened.conn.is_reusable() {
        FirstConn::Idle(opened.conn)
    } else {
        FirstConn::None
    };
    let ctx = EngineCtx {
        url: opened.final_url.clone(),
        addrs: opened.addrs.clone(),
        headers,
        identity: rec.identity.clone(),
        total,
        resumable: true,
        latency: opened.latency,
    };
    let end = engine(
        ctx, table, part, first, policy, journal, &mut rec, progress, stop,
    )
    .await?;
    match end {
        EngineEnd::Complete { hash } => finish(rec, journal, progress, policy, true, hash).await,
        EngineEnd::Stopped { durable } => Ok(Outcome::Paused {
            durable,
            total: Some(total),
        }),
    }
}

pub(super) fn is_fully_durable(rec: &JournalRecord) -> bool {
    rec.identity.total.is_some_and(|t| t == rec.durable_bytes())
}

// ---------------------------------------------------------------------------
// finalize
