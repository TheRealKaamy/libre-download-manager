//! One connection: ask the engine for work, check the response, and stream
//! the bytes into the part file.

use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use rdm_model::num;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;
use url::Url;

use super::DownloadError;
use super::engine::Ev;
use super::probe::status_error;
use crate::alloc::{Assignment, SegId, SegmentTable, WorkerId};
use crate::limit::Limiter;
use crate::proto::{Identity, IdentityDiff, parse_content_range};
use crate::storage::{self, PartFile};
use crate::transport::{HttpConn, HttpTransport, ResponseHead, TransportError};

#[derive(Debug, Clone, Copy)]
pub(super) struct Active {
    pub(super) seg: SegId,
    pub(super) pos: u64,
    /// Exclusive end of the bytes this response will deliver.
    pub(super) req_end: u64,
}

pub(super) struct Shared {
    pub(super) table: Mutex<SegmentTable>,
    pub(super) part: Arc<PartFile>,
    pub(super) url: Url,
    pub(super) headers: HeaderMap,
    pub(super) if_range: Option<HeaderValue>,
    pub(super) identity: Identity,
    /// The server answered the probe with ranges: a replacement connection can
    /// continue mid-file.
    pub(super) resumable: bool,
    /// `Policy::ignore_mtime`: a changed Last-Modified alone isn't a new file.
    pub(super) ignore_mtime: bool,
    pub(super) total: u64,
    pub(super) transport: HttpTransport,
    pub(super) stall: Duration,
    pub(super) drain_max: u64,
    pub(super) buffer_size: usize,
    pub(super) stop: watch::Receiver<bool>,
    pub(super) limiter: Limiter,
    pub(super) primary: SocketAddr,
    /// A write landed on disk: the hash frontier can move on.
    pub(super) written: tokio::sync::Notify,
}

impl Shared {
    pub(super) fn table(&self) -> MutexGuard<'_, SegmentTable> {
        self.table
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn range_headers(&self, from: u64, to: u64) -> HeaderMap {
        let mut h = self.headers.clone();
        if let Ok(v) = HeaderValue::from_str(&format!("bytes={from}-{}", to - 1)) {
            h.insert(header::RANGE, v);
        }
        if let Some(ir) = &self.if_range {
            h.insert(header::IF_RANGE, ir.clone());
        }
        h
    }

    /// Check a range response before any byte is claimed.
    fn validate(&self, head: &ResponseHead, from: u64, peer: SocketAddr) -> Result<u64, WorkerEnd> {
        let primary = peer == self.primary;
        let changed = |why: String| {
            if primary {
                WorkerEnd::Fatal(DownloadError::FileChanged(why))
            } else {
                WorkerEnd::Fault(Fault::EndpointBad(why))
            }
        };
        match head.status {
            StatusCode::PARTIAL_CONTENT => {}
            // This server never honored ranges: a 200 is that again, not a new file.
            StatusCode::OK if !self.resumable => return Err(WorkerEnd::Fault(Fault::NoRange)),
            StatusCode::OK if self.if_range.is_some() => {
                return Err(changed("If-Range did not match".into()));
            }
            StatusCode::OK => return Err(WorkerEnd::Fault(Fault::NoRange)),
            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => {
                let retry_after = head
                    .header(header::RETRY_AFTER)
                    .and_then(|v| v.trim().parse::<u64>().ok());
                return Err(WorkerEnd::Fault(Fault::Throttled(
                    head.status.as_u16(),
                    retry_after,
                )));
            }
            s if s.is_client_error() => return Err(WorkerEnd::Fatal(status_error(s))),
            s => return Err(WorkerEnd::Fault(Fault::Transient(format!("HTTP {s}")))),
        }
        let cr = head
            .header(header::CONTENT_RANGE)
            .and_then(parse_content_range)
            .ok_or_else(|| changed("missing Content-Range".into()))?;
        let Some((start, end)) = cr.range else {
            return Err(changed("unsatisfied range".into()));
        };
        if start != from {
            // A bad answer, not a new file (the size and ETag checks below catch
            // that), and nothing is read from it. A mirror that does this is
            // quarantined like any bad endpoint; from the main server the range is
            // asked for again, like after any bad answer.
            let why = format!("asked for offset {from}, got {start}");
            return Err(WorkerEnd::Fault(if primary {
                Fault::WrongRange(why)
            } else {
                Fault::EndpointBad(why)
            }));
        }
        if cr.total != Some(self.total) {
            return Err(changed(format!("total {:?} != {}", cr.total, self.total)));
        }
        if head
            .header(header::CONTENT_ENCODING)
            .is_some_and(|e| !e.trim().eq_ignore_ascii_case("identity"))
        {
            return Err(changed("encoded range".into()));
        }
        // The same comparison as on resume: any ETag, strong or weak, and
        // Last-Modified (unless the user ignores it). Checking only a strong ETag
        // let a file changed mid-download mix old and new bytes when the server
        // sends a weak ETag or only Last-Modified (found by the fuzz test).
        let now = Identity::from_response(head.status, &head.headers);
        if matches!(
            self.identity.compare(&now, self.ignore_mtime),
            IdentityDiff::ValidatorChanged | IdentityDiff::SizeChanged
        ) {
            return Err(changed("its ETag or Last-Modified changed".into()));
        }
        Ok(end + 1)
    }
}

#[derive(Debug)]
pub(super) enum Fault {
    Connect(TransportError),
    Throttled(u16, Option<u64>),
    Transient(String),
    Stall,
    NoRange,
    WrongRange(String),
    EndpointBad(String),
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fault::Connect(e) => write!(f, "{e}"),
            Fault::Throttled(s, _) => write!(f, "server throttled (HTTP {s})"),
            Fault::Transient(m) => write!(f, "{m}"),
            Fault::WrongRange(m) => write!(f, "wrong part of the file: {m}"),
            Fault::Stall => write!(f, "connection stalled"),
            Fault::NoRange => write!(f, "server ignored the range request"),
            Fault::EndpointBad(m) => write!(f, "inconsistent server endpoint: {m}"),
        }
    }
}

pub(super) enum WorkerEnd {
    Fault(Fault),
    Fatal(DownloadError),
}

pub(super) async fn until_stopped(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow_and_update() {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// A worker's write buffer: one contiguous run of claimed bytes.
struct Buffer {
    pub(super) off: u64,
    pub(super) data: Vec<u8>,
    pub(super) since: Option<Instant>,
    pub(super) cap: usize,
}

const FLUSH_AGE: Duration = Duration::from_secs(2);

impl Buffer {
    pub(super) fn new(cap: usize) -> Self {
        Self {
            off: 0,
            data: Vec::with_capacity(cap),
            since: None,
            cap,
        }
    }

    pub(super) fn end(&self) -> u64 {
        self.off + self.data.len() as u64
    }
}

async fn flush(sh: &Shared, buf: &mut Buffer) -> Result<(), WorkerEnd> {
    if buf.data.is_empty() {
        return Ok(());
    }
    let off = buf.off;
    let data = std::mem::take(&mut buf.data);
    let len = data.len() as u64;
    let part = sh.part.clone();
    let _permit = storage::io_gate::write().await;
    let r = tokio::task::spawn_blocking(move || part.write_at(off, &data).map(|()| data)).await;
    match r {
        Ok(Ok(mut data)) => {
            sh.table().write_done(off, len);
            sh.written.notify_one();
            data.clear();
            buf.data = data;
            buf.since = None;
            Ok(())
        }
        Ok(Err(e)) if e.kind() == io::ErrorKind::StorageFull => {
            Err(WorkerEnd::Fatal(DownloadError::DiskFull(e.to_string())))
        }
        Ok(Err(e)) => Err(WorkerEnd::Fatal(DownloadError::Io(e))),
        Err(e) => Err(WorkerEnd::Fatal(DownloadError::Io(io::Error::other(
            e.to_string(),
        )))),
    }
}

#[expect(clippy::too_many_lines, reason = "split in pass 2 (engine)")]
pub(super) async fn worker(
    w: WorkerId,
    addr: SocketAddr,
    mut conn: Option<HttpConn>,
    mut current: Option<Active>,
    sh: &Shared,
    ev: &mpsc::Sender<Ev>,
    bytes: &AtomicU64,
) -> Result<(), WorkerEnd> {
    let mut stop = sh.stop.clone();
    let mut after: Option<u64> = None;
    // Buffer memory comes from one budget for the whole process.
    let (_buf_permit, buf_cap) = storage::io_gate::buffer(sh.buffer_size);
    let mut buf = Buffer::new(buf_cap);
    loop {
        if *stop.borrow() {
            return Ok(());
        }
        let active = if let Some(a) = current.take() {
            a
        } else {
            // Connect before asking for work: splits happen at connect time.
            let t0 = Instant::now();
            let mut fresh = false;
            if !conn.as_ref().is_some_and(HttpConn::is_reusable) {
                drop(conn.take());
                let c = tokio::select! {
                    r = sh.transport.connect(&sh.url, addr) => r.map_err(|e| WorkerEnd::Fault(Fault::Connect(e)))?,
                    () = until_stopped(&mut stop) => return Ok(()),
                };
                conn = Some(c);
                fresh = true;
            }
            let (tx, rx) = oneshot::channel();
            if ev
                .send(Ev::Ready {
                    w,
                    after: after.take(),
                    reply: tx,
                })
                .await
                .is_err()
            {
                return Ok(());
            }
            let Ok(a) = rx.await else { return Ok(()) };
            let (seg, from, to) = match a {
                Assignment::Retire => return Ok(()),
                Assignment::Continue { seg, from, to } | Assignment::Race { seg, from, to } => {
                    (seg, from, to)
                }
            };
            let headers = sh.range_headers(from, to);
            let mut attempt = 0;
            let head = loop {
                let Some(c) = conn.as_mut() else {
                    return Err(WorkerEnd::Fault(Fault::Transient("no connection".into())));
                };
                let r = tokio::select! {
                    r = c.get(&sh.url, &headers) => r,
                    () = until_stopped(&mut stop) => { sh.table().release(w); return Ok(()) }
                };
                match r {
                    Ok(h) => break h,
                    // A kept-alive connection may have been closed by the server: reconnect once.
                    Err(_) if !fresh && attempt == 0 => {
                        attempt += 1;
                        let c = tokio::select! {
                            r = sh.transport.connect(&sh.url, addr) => r,
                            () = until_stopped(&mut stop) => { sh.table().release(w); return Ok(()) }
                        };
                        let c = c.map_err(|e| {
                            sh.table().release(w);
                            WorkerEnd::Fault(Fault::Connect(e))
                        })?;
                        conn = Some(c);
                        fresh = true;
                    }
                    Err(e) => {
                        sh.table().release(w);
                        return Err(WorkerEnd::Fault(Fault::Transient(e.to_string())));
                    }
                }
            };
            if fresh {
                let _ = ev
                    .send(Ev::Connected {
                        w,
                        secs: t0.elapsed().as_secs_f64(),
                    })
                    .await;
            }
            let req_end = match sh.validate(&head, from, addr) {
                Ok(e) => e,
                Err(e) => {
                    if let Some(c) = conn.as_mut() {
                        c.abandon();
                    }
                    sh.table().release(w);
                    return Err(e);
                }
            };
            Active {
                seg,
                pos: from,
                req_end,
            }
        };

        let Some(c) = conn.as_mut() else {
            return Err(WorkerEnd::Fault(Fault::Transient("no connection".into())));
        };
        let res = stream(w, c, active, sh, &mut buf, bytes, &mut stop).await;
        // Faults flush too: every claimed byte came from a checked response.
        flush(sh, &mut buf).await?;
        match res {
            Ok(StreamEnd::RangeDone { pos }) => {
                let surplus = active.req_end.saturating_sub(pos);
                if surplus > sh.drain_max {
                    c.abandon();
                } else {
                    // Drain the rest of this response so the connection can be reused.
                    loop {
                        match timeout(sh.stall, c.chunk()).await {
                            Ok(Ok(Some(d))) => sh.limiter.consume(d.len() as u64),
                            Ok(Ok(None)) => break,
                            _ => {
                                c.abandon();
                                break;
                            }
                        }
                    }
                }
                let seg_end = sh.table().segment(active.seg).map(|s| s.end);
                after = seg_end;
            }
            Ok(StreamEnd::Stopped) => {
                c.abandon();
                return Ok(());
            }
            Err(e) => {
                c.abandon();
                sh.table().release(w);
                return Err(e);
            }
        }
    }
}

enum StreamEnd {
    RangeDone { pos: u64 },
    Stopped,
}

async fn stream(
    w: WorkerId,
    c: &mut HttpConn,
    active: Active,
    sh: &Shared,
    buf: &mut Buffer,
    bytes: &AtomicU64,
    stop: &mut watch::Receiver<bool>,
) -> Result<StreamEnd, WorkerEnd> {
    let mut pos = active.pos;
    loop {
        let r = tokio::select! {
            r = timeout(sh.stall, c.chunk()) => r,
            () = until_stopped(stop) => return Ok(StreamEnd::Stopped),
        };
        let data: Bytes = match r {
            Err(_) => return Err(WorkerEnd::Fault(Fault::Stall)),
            Ok(Err(e)) => return Err(WorkerEnd::Fault(Fault::Transient(e.to_string()))),
            Ok(Ok(None)) => {
                if pos < active.req_end {
                    return Err(WorkerEnd::Fault(Fault::Transient(
                        "connection closed early".into(),
                    )));
                }
                // Response ended (short 206): the rest of the segment becomes an orphan.
                return Ok(StreamEnd::RangeDone { pos });
            }
            Ok(Ok(Some(d))) => d,
        };
        let n = data.len() as u64;
        sh.limiter.consume(n);
        let claim = sh.table().claim(w, active.seg, pos, n);
        if let Some((off, len)) = claim.take {
            if !buf.data.is_empty() && off != buf.end() {
                flush(sh, buf).await?;
            }
            if buf.data.is_empty() {
                buf.off = off;
                buf.since = Some(Instant::now());
            }
            let s = num::u64_to_usize(off - pos);
            buf.data
                .extend_from_slice(&data[s..s + num::u64_to_usize(len)]);
            bytes.fetch_add(len, Ordering::Relaxed);
            if buf.data.len() >= buf.cap || buf.since.is_some_and(|t| t.elapsed() >= FLUSH_AGE) {
                flush(sh, buf).await?;
            }
        }
        pos += n;
        if claim.done {
            return Ok(StreamEnd::RangeDone { pos });
        }
        // Speed limit: wait out the debt before reading more (stall timer not running).
        if sh.limiter.rate().is_some() {
            tokio::select! {
                () = sh.limiter.wait() => {}
                () = until_stopped(stop) => return Ok(StreamEnd::Stopped),
            }
        }
    }
}
