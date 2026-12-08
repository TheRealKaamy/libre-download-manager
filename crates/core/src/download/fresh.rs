//! A download from nothing: the part file, the journal record, and the first
//! connection. Files of unknown length stream on one connection.

use std::io;
use std::sync::Arc;

use http::{HeaderValue, header};
use tokio::sync::watch;
use tokio::time::timeout;
use tracing::info;

use super::checksum::expected_digest;
use super::engine::{EngineCtx, EngineEnd, FirstConn, PROBE_WORKER, engine};
use super::finish::finish;
use super::journal_io::{blocking, journal_commit, journal_remove};
use super::probe::{base_headers, classify_probe, open, suggested_name};
use super::worker::{Active, until_stopped};
use super::{
    DownloadError, DownloadRequest, DownloadView, Opened, Outcome, Phase, Policy, map_create_error,
};
use crate::alloc::{Assignment, SegSnap, SegmentTable};
use crate::journal::{Journal, JournalRecord, RecordState, SourceRecord};
use crate::proto::{self, Identity};
use crate::storage::{self, PartFile};
use crate::transport::HttpTransport;

#[expect(clippy::too_many_lines, reason = "split in pass 2 (engine)")]
pub(super) async fn fresh(
    req: &DownloadRequest,
    policy: &Policy,
    journal: &Arc<dyn Journal>,
    transport: &HttpTransport,
    progress: &watch::Sender<DownloadView>,
    mut stop: watch::Receiver<bool>,
) -> Result<Outcome, DownloadError> {
    progress.send_modify(|v| v.phase = Phase::Probing);
    let headers = base_headers(req, policy);
    let mut probe_headers = headers.clone();
    probe_headers.insert(header::RANGE, HeaderValue::from_static("bytes=0-"));
    proto::want_digest_headers(&mut probe_headers);
    // Nothing exists yet, so a stop while connecting simply ends the attempt.
    let opened = tokio::select! {
        r = open(transport, &req.url, &probe_headers, policy.max_redirects) => r?,
        () = until_stopped(&mut stop) => {
            return Ok(Outcome::Paused { durable: 0, total: None });
        }
    };
    let head = &opened.head;
    let identity = Identity::from_response(head.status, &head.headers);

    let (total, resumable) = classify_probe(head, &identity)?;

    let name = req.file_name.as_deref().map_or_else(
        || suggested_name(&identity, &opened.final_url),
        proto::sanitize_filename,
    );
    std::fs::create_dir_all(&req.dest_dir).map_err(|e| map_create_error(e, &req.dest_dir))?;
    let dest = if policy.overwrite {
        req.dest_dir.join(&name)
    } else {
        storage::unique_path(&req.dest_dir, &name)
    };
    let part_path = storage::part_path_for(&dest);
    let server_name = proto::filename_from_url(&opened.final_url);
    let names: Vec<&str> = server_name
        .iter()
        .map(String::as_str)
        .chain([name.as_str()])
        .collect();
    let digest = expected_digest(req, &opened, &names, transport, policy).await;
    progress.send_modify(|v| {
        v.file_name = Some(name.clone());
        v.total = total;
        v.resumable = resumable;
    });
    info!(url = %opened.final_url, ?total, resumable, dest = %dest.display(), "probe accepted");

    let mut rec = JournalRecord {
        key: req.key.clone(),
        state: RecordState::Downloading,
        sources: vec![SourceRecord {
            original_url: req.url.to_string(),
            final_url: Some(opened.final_url.to_string()),
            headers: req.headers.clone(),
        }],
        part_path: part_path.clone(),
        dest_path: dest.clone(),
        resumable,
        identity: identity.clone(),
        expected_digest: digest,
        actual_sha256: None,
        segments: total
            .filter(|t| *t > 0)
            .map(|t| {
                vec![SegSnap {
                    start: 0,
                    end: t,
                    mark: 0,
                }]
            })
            .unwrap_or_default(),
    };
    // Journal first, then create the file: a crash in between leaves
    // a record whose part file is missing (dropped on the next run) instead of a
    // temp file nobody owns.
    journal_commit(journal, &rec).await?;
    let created = {
        let p = part_path.clone();
        tokio::task::spawn_blocking(move || PartFile::create(&p, total))
            .await
            .map_err(|e| DownloadError::Io(io::Error::other(e.to_string())))?
    };
    let part = match created {
        Ok(p) => p,
        Err(e) => {
            journal_remove(journal, &req.key).await?;
            return Err(map_create_error(e, &req.dest_dir));
        }
    };

    let Some(total) = total else {
        // Unknown length: one sequential stream, not resumable.
        return stream_unknown(opened, part, rec, journal, progress, stop, policy).await;
    };
    if total == 0 {
        drop(part);
        return finish(rec, journal, progress, policy, false, None).await;
    }

    let mut table = SegmentTable::new(total, policy.alloc.clone());
    let probe_assign = table.assign_probe(PROBE_WORKER);
    let mut pol = policy.clone();
    if !resumable {
        // Single connection; a replacement connection could not use ranges anyway.
        pol.max_connections = 1;
        pol.adaptive = false;
    }
    let first = match probe_assign {
        Some(Assignment::Continue { seg, from, to }) => FirstConn::Streaming {
            conn: opened.conn,
            active: Active {
                seg,
                pos: from,
                req_end: to,
            },
        },
        _ => FirstConn::Idle(opened.conn),
    };
    let ctx = EngineCtx {
        url: opened.final_url.clone(),
        addrs: opened.addrs.clone(),
        headers,
        identity,
        total,
        resumable,
        latency: opened.latency,
    };
    let end = engine(
        ctx,
        table,
        Arc::new(part),
        first,
        &pol,
        journal,
        &mut rec,
        progress,
        stop,
    )
    .await?;
    match end {
        EngineEnd::Complete { hash } => finish(rec, journal, progress, policy, false, hash).await,
        EngineEnd::Stopped { durable } => Ok(Outcome::Paused {
            durable,
            total: Some(total),
        }),
    }
}

// ---------------------------------------------------------------------------
// resume

/// Unknown length (chunked / close-delimited): stream sequentially.
async fn stream_unknown(
    mut opened: Opened,
    part: PartFile,
    mut rec: JournalRecord,
    journal: &Arc<dyn Journal>,
    progress: &watch::Sender<DownloadView>,
    mut stop: watch::Receiver<bool>,
    policy: &Policy,
) -> Result<Outcome, DownloadError> {
    progress.send_modify(|v| v.phase = Phase::Downloading);
    let part = Arc::new(part);
    let mut off = 0u64;
    loop {
        let c = tokio::select! {
            c = timeout(policy.stall_timeout, opened.conn.chunk()) => c,
            () = until_stopped(&mut stop) => {
                return Ok(Outcome::Paused { durable: 0, total: None });
            }
        };
        match c.map_err(|_| DownloadError::Stalled("no data".into()))?? {
            Some(data) => {
                let p = part.clone();
                let n = data.len() as u64;
                policy.limiter.consume(n);
                blocking(move || p.write_at(off, &data)).await?;
                off += n;
                progress.send_modify(|v| v.received = off);
                tokio::select! {
                    () = policy.limiter.wait() => {}
                    () = until_stopped(&mut stop) => {
                        return Ok(Outcome::Paused { durable: 0, total: None });
                    }
                }
            }
            None => break,
        }
    }
    let p = part.clone();
    let permit = storage::io_gate::sync().await;
    blocking(move || p.sync_data()).await?;
    drop(permit);
    drop(part);
    rec.identity.total = Some(off);
    finish(rec, journal, progress, policy, false, None).await
}

// ---------------------------------------------------------------------------
// engine: coordinator + workers
