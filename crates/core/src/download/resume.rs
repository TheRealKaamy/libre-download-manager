//! Continuing a download: the saved state is checked against the server and
//! the disk before any saved byte is trusted.

use std::path::Path;
use std::sync::Arc;

use http::{HeaderMap, HeaderValue, StatusCode, header};
use ldm_model::num;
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
use super::{
    DownloadError, DownloadRequest, DownloadView, Opened, Outcome, Phase, Policy, SAMPLE_BYTES,
};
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

pub(super) async fn resume(
    req: &DownloadRequest,
    policy: &Policy,
    journal: &Arc<dyn Journal>,
    transport: &HttpTransport,
    progress: &watch::Sender<DownloadView>,
    mut stop: watch::Receiver<bool>,
    mut rec: JournalRecord,
) -> Result<Outcome, DownloadError> {
    refresh_user_digest(req, &mut rec);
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
    let (table, part) = reopen(req, policy, journal, &mut rec, total).await?;
    // Validation only reads: a stop here leaves the record and part file as they are.
    let paused = Outcome::Paused {
        durable: rec.durable_bytes(),
        total: rec.identity.total,
    };
    let headers = base_headers(req, policy);
    let opened = tokio::select! {
        r = validate(req, policy, transport, &headers, &part, total, &mut rec) => r?,
        () = until_stopped(&mut stop) => return Ok(paused),
    };
    rec.state = RecordState::Downloading;
    journal_commit(journal, &rec).await?;

    let first = if opened.conn.is_reusable() {
        FirstConn::Idle(opened.conn)
    } else {
        FirstConn::None
    };
    let ctx = EngineCtx {
        url: opened.final_url,
        addrs: opened.addrs,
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

/// The user may have added, changed or removed a checksum since the start.
fn refresh_user_digest(req: &DownloadRequest, rec: &mut JournalRecord) {
    if let Some(d) = user_digest(req) {
        rec.expected_digest = Some(d);
    } else if rec
        .expected_digest
        .as_ref()
        .is_some_and(|d| d.origin == DigestOrigin::User)
    {
        rec.expected_digest = None;
    }
}

/// Check the part file against the record, then open it.
async fn reopen(
    req: &DownloadRequest,
    policy: &Policy,
    journal: &Arc<dyn Journal>,
    rec: &mut JournalRecord,
    total: u64,
) -> Result<(SegmentTable, Arc<PartFile>), DownloadError> {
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
            journal_commit(journal, rec).await?;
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
    let p = rec.part_path.clone();
    let part = Arc::new(blocking(move || PartFile::open(&p, Some(total))).await?);
    Ok((table, part))
}

/// Check that the server still has the same file before any saved byte is
/// trusted. The request goes to the original address again (signed targets
/// expire) and asks for a sample of bytes we already have. On success the
/// record holds the server's current validators and address, and the open
/// connection is handed back for reuse.
async fn validate(
    req: &DownloadRequest,
    policy: &Policy,
    transport: &HttpTransport,
    headers: &HeaderMap,
    part: &Arc<PartFile>,
    total: u64,
    rec: &mut JournalRecord,
) -> Result<Opened, DownloadError> {
    let (a, k) = first_sample(rec);
    let (url, swapped) = source_url(req, rec)?;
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
    let mut opened = open(transport, &url, &ph, policy.max_redirects).await?;
    let now = check_answer(&mut opened, total, if k > 0 { a } else { 0 })?;
    let sample = read_sample(&mut opened, k, policy).await?;
    let sample_match = if k > 0 {
        Some(sample == read_local(part, a, k).await?)
    } else {
        None
    };
    let diff = rec.identity.compare(&now, policy.ignore_mtime);
    if swapped {
        // Another server may send other validators, so only the bytes decide: the
        // sample near the start (above) and, for big files, one near the end.
        let end_match = match tail_sample(rec, a) {
            Some((a2, k2)) => {
                let sample = fetch_sample(transport, &url, headers, a2, k2, policy).await?;
                Some(sample == read_local(part, a2, k2).await?)
            }
            None => None,
        };
        if sample_match == Some(false) || end_match == Some(false) {
            opened.conn.abandon();
            return Err(DownloadError::FileChanged(
                "the new address has a different file (the downloaded bytes don't match)".into(),
            ));
        }
        rec.identity.etag.clone_from(&now.etag);
        rec.identity.last_modified.clone_from(&now.last_modified);
        rec.sources = vec![SourceRecord {
            original_url: req.url.to_string(),
            final_url: Some(opened.final_url.to_string()),
            headers: req.headers.clone(),
        }];
    } else {
        accept(diff, sample_match, policy.trust_sample)?;
    }
    info!(
        durable = rec.durable_bytes(),
        total,
        ?diff,
        ?sample_match,
        "resume validated"
    );
    // Adopt current validators (they matched or were explicitly trusted).
    rec.identity.etag = now.etag.or(rec.identity.etag.take());
    rec.identity.last_modified = now.last_modified.or(rec.identity.last_modified.take());
    if let Some(s) = rec.sources.first_mut() {
        s.final_url = Some(opened.final_url.to_string());
    }
    Ok(opened)
}

/// Up to 64 KiB at the start of the first span with durable bytes; `(0, 0)` when
/// nothing is durable yet.
fn first_sample(rec: &JournalRecord) -> (u64, u64) {
    rec.segments
        .iter()
        .find(|s| s.mark > s.start)
        .map_or((0, 0), |s| (s.start, SAMPLE_BYTES.min(s.mark - s.start)))
}

/// The address to check: the saved original one, or a new one the user gave
/// in place of an expired or broken link (then true). A new address must serve
/// the same file, checked by size and samples of the bytes we already have;
/// then it replaces the old source.
fn source_url(req: &DownloadRequest, rec: &JournalRecord) -> Result<(Url, bool), DownloadError> {
    let original = rec
        .sources
        .first()
        .map_or_else(|| req.url.to_string(), |s| s.original_url.clone());
    if original == req.url.as_str() {
        let url = Url::parse(&original).map_err(|e| DownloadError::Protocol(e.to_string()))?;
        Ok((url, false))
    } else {
        info!(from = %original, to = %req.url, "resuming from a new address");
        Ok((req.url.clone(), true))
    }
}

/// The answer must be a 206 for the asked offset, for a file of the same size.
/// Returns what the server says about the file now.
fn check_answer(
    opened: &mut Opened,
    total: u64,
    want_start: u64,
) -> Result<Identity, DownloadError> {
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
    if now.total != Some(total) {
        return Err(DownloadError::FileChanged(format!(
            "size was {total}, now {}",
            now.total.map_or("unknown".to_string(), |t| t.to_string())
        )));
    }
    let cr = head
        .header(header::CONTENT_RANGE)
        .and_then(parse_content_range);
    if cr.and_then(|c| c.range).map(|r| r.0) != Some(want_start) {
        // A bad answer (the size check above passed), as everywhere else.
        opened.conn.abandon();
        return Err(DownloadError::WrongRange(format!(
            "asked for offset {want_start}, got another part"
        )));
    }
    Ok(now)
}

/// Read the sample the server sends: until it ends or is longer than `k`.
async fn read_sample(
    opened: &mut Opened,
    k: u64,
    policy: &Policy,
) -> Result<Vec<u8>, DownloadError> {
    let mut sample = Vec::new();
    while let Some(c) = timeout(policy.stall_timeout, opened.conn.chunk())
        .await
        .map_err(|_| DownloadError::Stalled("sample read timed out".into()))??
    {
        sample.extend_from_slice(&c);
        if sample.len() as u64 > k.max(1) {
            break;
        }
    }
    Ok(sample)
}

/// Bytes `[a, a+k)` of the part file.
async fn read_local(part: &Arc<PartFile>, a: u64, k: u64) -> Result<Vec<u8>, DownloadError> {
    let p = part.clone();
    blocking(move || {
        let mut local = vec![0u8; num::u64_to_usize(k)];
        p.read_at(a, &mut local).map(|()| local)
    })
    .await
}

/// Whether the saved bytes can be trusted, from how the server's validators
/// compare and whether the sample matched.
fn accept(
    diff: IdentityDiff,
    sample_match: Option<bool>,
    trust_sample: bool,
) -> Result<(), DownloadError> {
    let ok = match (diff, sample_match) {
        (IdentityDiff::Same, Some(false)) => false,
        // With no sample (nothing durable to compare), the validators agree on size.
        (IdentityDiff::Same, _) | (IdentityDiff::NeedsSample, Some(true) | None) => true,
        (IdentityDiff::ValidatorChanged, Some(true)) => trust_sample,
        _ => false,
    };
    if ok {
        return Ok(());
    }
    let detail = match (diff, sample_match) {
        (IdentityDiff::SizeChanged, _) => "size changed".to_string(),
        (_, Some(true)) => {
            "validators changed, but a sample of the downloaded data still matches".into()
        }
        (_, Some(false)) => "downloaded data no longer matches the server's".into(),
        _ => "validators changed".into(),
    };
    Err(DownloadError::FileChanged(detail))
}

pub(super) fn is_fully_durable(rec: &JournalRecord) -> bool {
    rec.identity.total.is_some_and(|t| t == rec.durable_bytes())
}
