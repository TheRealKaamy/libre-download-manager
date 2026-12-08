//! A download from nothing: the part file, the journal record, and the first
//! connection. Files of unknown length stream on one connection.

use std::io;
use std::sync::Arc;

use std::path::PathBuf;

use http::{HeaderMap, HeaderValue, header};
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
use crate::proto::{self, ExpectedDigest, Identity};
use crate::storage::{self, PartFile};
use crate::transport::HttpTransport;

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
    let (name, dest) = destination(req, policy, &identity, &opened)?;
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

    let mut rec = new_record(req, &opened, dest, identity, digest, total, resumable);
    let part = create_part(req, journal, &rec, total).await?;
    let Some(total) = total else {
        // Unknown length: one sequential stream, not resumable.
        return stream_unknown(opened, part, rec, journal, progress, stop, policy).await;
    };
    if total == 0 {
        drop(part);
        return finish(rec, journal, progress, policy, false, None).await;
    }
    let end = transfer(
        opened, headers, part, total, &mut rec, policy, journal, progress, stop,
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

/// The file name and the path to save to: the user's name or the server's,
/// made unique unless the user chose to overwrite.
fn destination(
    req: &DownloadRequest,
    policy: &Policy,
    identity: &Identity,
    opened: &Opened,
) -> Result<(String, PathBuf), DownloadError> {
    let name = req.file_name.as_deref().map_or_else(
        || suggested_name(identity, &opened.final_url),
        proto::sanitize_filename,
    );
    std::fs::create_dir_all(&req.dest_dir).map_err(|e| map_create_error(e, &req.dest_dir))?;
    let dest = if policy.overwrite {
        req.dest_dir.join(&name)
    } else {
        storage::unique_path(&req.dest_dir, &name)
    };
    Ok((name, dest))
}

fn new_record(
    req: &DownloadRequest,
    opened: &Opened,
    dest: PathBuf,
    identity: Identity,
    digest: Option<ExpectedDigest>,
    total: Option<u64>,
    resumable: bool,
) -> JournalRecord {
    JournalRecord {
        key: req.key.clone(),
        state: RecordState::Downloading,
        sources: vec![SourceRecord {
            original_url: req.url.to_string(),
            final_url: Some(opened.final_url.to_string()),
            headers: req.headers.clone(),
        }],
        part_path: storage::part_path_for(&dest),
        dest_path: dest,
        resumable,
        identity,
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
    }
}

/// Journal first, then create the file: a crash in between leaves a record
/// whose part file is missing (dropped on the next run) instead of a temp file
/// nobody owns.
async fn create_part(
    req: &DownloadRequest,
    journal: &Arc<dyn Journal>,
    rec: &JournalRecord,
    total: Option<u64>,
) -> Result<PartFile, DownloadError> {
    journal_commit(journal, rec).await?;
    let p = rec.part_path.clone();
    let created = tokio::task::spawn_blocking(move || PartFile::create(&p, total))
        .await
        .map_err(|e| DownloadError::Io(io::Error::other(e.to_string())))?;
    match created {
        Ok(p) => Ok(p),
        Err(e) => {
            journal_remove(journal, &req.key).await?;
            Err(map_create_error(e, &req.dest_dir))
        }
    }
}

/// The transfer of a file of known length. The first request's connection
/// keeps streaming as the first worker.
#[allow(clippy::too_many_arguments)]
async fn transfer(
    opened: Opened,
    headers: HeaderMap,
    part: PartFile,
    total: u64,
    rec: &mut JournalRecord,
    policy: &Policy,
    journal: &Arc<dyn Journal>,
    progress: &watch::Sender<DownloadView>,
    stop: watch::Receiver<bool>,
) -> Result<EngineEnd, DownloadError> {
    let mut table = SegmentTable::new(total, policy.alloc.clone());
    let first = match table.assign_probe(PROBE_WORKER) {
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
    let mut pol = policy.clone();
    if !rec.resumable {
        // Single connection; a replacement connection could not use ranges anyway.
        pol.max_connections = 1;
        pol.adaptive = false;
    }
    let ctx = EngineCtx {
        url: opened.final_url,
        addrs: opened.addrs,
        headers,
        identity: rec.identity.clone(),
        total,
        resumable: rec.resumable,
        latency: opened.latency,
    };
    engine(
        ctx,
        table,
        Arc::new(part),
        first,
        &pol,
        journal,
        rec,
        progress,
        stop,
    )
    .await
}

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
