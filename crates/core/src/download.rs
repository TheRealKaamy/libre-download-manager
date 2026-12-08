//! The download coordinator.
//!
//! [`run`] drives one download to completion or a graceful pause. It owns the state
//! machine, the probe, resume validation, worker placement, the adaptive connection
//! target, journal commits, and finalization. Workers own one connection each and
//! stream claimed bytes into the `.part` file.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use rdm_model::num;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use tracing::{debug, info, warn};
use url::Url;

use crate::alloc::{AllocConfig, Assignment, Estimates, SegId, SegSnap, SegmentTable, WorkerId};
use crate::journal::{Journal, JournalError, JournalRecord, RecordState, SourceRecord};
use crate::limit::Limiter;
use crate::proto::{
    self, DigestAlgo, DigestOrigin, ExpectedDigest, Hasher, Identity, IdentityDiff,
    parse_content_range,
};
use crate::storage::{self, PartFile};
use crate::transport::{HttpConfig, HttpConn, HttpTransport, ResponseHead, TransportError};

/// Commit early after this many newly written bytes (bounded fsync bursts).
const COMMIT_DIRTY: u64 = 512 << 20;

/// Size of the sample of saved bytes that a resume asks for again, to check
/// the file is still the same.
pub const SAMPLE_BYTES: u64 = 64 << 10;

/// What to download.
#[derive(Debug, Clone)]
pub struct DownloadRequest {
    /// Stable journal key (the host uses its download id; the CLI derives one).
    pub key: String,
    pub url: Url,
    pub dest_dir: PathBuf,
    /// Overrides the server-suggested name.
    pub file_name: Option<String>,
    /// Extra headers sent with every request (Referer, Cookie and so on).
    pub headers: Vec<(String, String)>,
    /// A checksum supplied by the user (any [`DigestAlgo`]); checked before the
    /// file gets its final name.
    pub expected_digest: Option<(DigestAlgo, Vec<u8>)>,
}

/// Settings for one download.
#[derive(Debug, Clone)]
pub struct Policy {
    /// Cap on connections (the user setting).
    pub max_connections: u32,
    /// Adjust the connection count as the download goes (default), or keep it
    /// fixed at the cap.
    pub adaptive: bool,
    pub alloc: AllocConfig,
    pub drain_max: u64,
    pub commit_interval: Duration,
    pub stall_timeout: Duration,
    pub ignore_mtime: bool,
    pub max_redirects: u32,
    /// Download-level attempts before giving up on transient failures.
    pub max_attempts: u32,
    /// Explicit consent to restart from zero when the file changed on the server
    /// (the partial data might still be wanted, for example to refresh the address).
    /// Without it, a changed file stops with `FileChanged`. A download whose server
    /// can't resume at all starts over without asking: its partial data can never
    /// be used.
    pub restart_if_changed: bool,
    /// Resume when validators changed but the overlap sample matches.
    pub trust_sample: bool,
    /// Replace an existing destination instead of numbering.
    pub overwrite: bool,
    pub user_agent: String,
    pub buffer_size: usize,
    /// Compute SHA-256 even without an expected digest (costs a full read on huge
    /// files unless the hash frontier keeps up during the download).
    pub compute_sha256: bool,
    /// When the server's headers carry no checksum, look for a checksum file next
    /// to the download (`name.sha256`, `name.sha512`, `name.md5`, `SHA256SUMS`,
    /// `SHA512SUMS`): a few small extra requests, so off by default.
    pub checksum_files: bool,
    pub http: HttpConfig,
    /// Speed limit shared by this download's connections. It can change while
    /// the download runs. Default: unlimited.
    pub limiter: Limiter,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            max_connections: 16,
            adaptive: true,
            alloc: AllocConfig::default(),
            drain_max: 256 << 10,
            commit_interval: Duration::from_secs(3),
            stall_timeout: Duration::from_secs(20),
            ignore_mtime: false,
            max_redirects: 10,
            max_attempts: 5,
            restart_if_changed: false,
            trust_sample: false,
            overwrite: false,
            user_agent: concat!("rdm/", env!("CARGO_PKG_VERSION")).to_string(),
            buffer_size: 1 << 20,
            checksum_files: false,
            limiter: Limiter::default(),
            compute_sha256: false,
            http: HttpConfig::default(),
        }
    }
}

/// How a run ended without error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Completed(Completed),
    /// Stopped on request; resumable from the journal.
    Paused {
        durable: u64,
        total: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completed {
    pub path: PathBuf,
    pub bytes: u64,
    /// Computed only when a digest was expected or `Policy::compute_sha256` is set.
    pub sha256: Option<[u8; 32]>,
    /// An expected digest existed and matched.
    pub verified: bool,
    /// This run resumed earlier progress.
    pub resumed: bool,
    /// The checksum the file was checked against (and matched), with its origin.
    pub digest: Option<ExpectedDigest>,
}

/// Why a download stopped. `Display` is user-facing.
#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error(
        "the file on the server has changed ({0}); restart the download or refresh its address"
    )]
    FileChanged(String),
    #[error("the server can't resume this download ({0}); restart it explicitly")]
    NotResumable(String),
    #[error("the link is gone or has expired (HTTP {0}); refresh the download address")]
    Gone(u16),
    #[error("the server requires authentication (HTTP {0})")]
    Auth(u16),
    #[error("the server answered HTTP {0}")]
    Http(u16),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("too many redirects")]
    Redirects,
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error("disk error: {0}")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Journal(#[from] JournalError),
    #[error("the file doesn't match the checksum ({algo} expected {expected}, got {actual})")]
    Integrity {
        algo: &'static str,
        expected: String,
        actual: String,
    },
    #[error("no progress: {0}")]
    Stalled(String),
    /// The connection broke and the server can't continue a download from the
    /// middle: `run` downloads it again from the start.
    #[error("the connection broke, and this server can't continue a download from the middle")]
    ConnectionLost,
    /// The server sent a different part of the file than asked for (a broken proxy
    /// or cache). Nothing from it is written; `run` tries again.
    #[error("the server sent the wrong part of the file ({0})")]
    WrongRange(String),
    #[error("giving up after {attempts} attempts: {last}")]
    RetriesExhausted { attempts: u32, last: String },
    /// The disk filled up mid-download; `run` waits for space and resumes.
    #[error("the disk is full: {0}")]
    DiskFull(String),
    /// Not enough free space to start (or the volume would be left nearly full).
    #[error("{0}")]
    NotEnoughSpace(String),
    #[error(
        "the destination filesystem can't hold a file this large (FAT32, for example, is limited to 4 GiB): {0}"
    )]
    FileTooLarge(String),
    /// The folder is read-only or the user may not write there.
    #[error(
        "can't save in {dir}: the folder is read-only or you don't have permission to write there; choose another folder"
    )]
    NotWritable { dir: String },
}

impl DownloadError {
    /// Worth retrying the whole download.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Transport(_) | Self::Stalled(_) | Self::ConnectionLost | Self::WrongRange(_) => {
                true
            }
            Self::Http(code) => *code == 429 || *code >= 500,
            _ => false,
        }
    }
}

/// Lifecycle phase shown to the UI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Probing,
    Downloading,
    Finalizing,
    Completed,
    Paused,
    Retrying,
    /// Disk full: waiting for free space, then resuming automatically.
    WaitingForSpace,
}

/// Progress for the UI. Sent at most 5 times a second, and only while running.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DownloadView {
    pub phase: Phase,
    pub file_name: Option<String>,
    pub total: Option<u64>,
    pub received: u64,
    pub durable: u64,
    pub speed: f64,
    pub eta: Option<Duration>,
    pub resumable: bool,
    pub live: u32,
    pub target: u32,
    pub cap: u32,
    pub attempt: u32,
    pub segments: Vec<SegmentView>,
    pub connections: Vec<ConnView>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentView {
    pub start: u64,
    pub end: u64,
    pub cursor: u64,
    pub durable: u64,
    pub claimers: Vec<WorkerId>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConnView {
    pub id: WorkerId,
    pub peer: SocketAddr,
    pub bytes: u64,
    pub speed: f64,
}

/// Run a download until it completes, pauses (`stop` set to `true`), or fails.
pub async fn run(
    req: DownloadRequest,
    policy: Policy,
    journal: Arc<dyn Journal>,
    progress: watch::Sender<DownloadView>,
    stop: watch::Receiver<bool>,
) -> Result<Outcome, DownloadError> {
    let transport = HttpTransport::new(policy.http.clone())?.with_limiter(policy.limiter.clone());
    let mut attempt = 0u32;
    let mut rng = Jitter::new();
    // Re-resolving is allowed again whenever the previous attempt made durable progress.
    let mut resolved_at_durable: Option<u64> = None;
    let mut re_resolves = 0u32;
    loop {
        attempt += 1;
        progress.send_modify(|v| v.attempt = attempt);
        let r = attempt_once(&req, &policy, &journal, &transport, &progress, stop.clone()).await;
        match r {
            // A signed redirect target may expire mid-download: resume re-resolves the
            // ORIGINAL URL, so try that once before reporting the link as gone.
            Err(DownloadError::Gone(code)) if !*stop.borrow() && re_resolves < 20 => {
                let durable = journal_load(&journal, &req.key)
                    .await?
                    .map_or(0, |r| r.durable_bytes());
                if resolved_at_durable.is_some_and(|d| durable <= d) {
                    return Err(DownloadError::Gone(code));
                }
                resolved_at_durable = Some(durable);
                re_resolves += 1;
                attempt = attempt.saturating_sub(1);
                info!(
                    code,
                    durable, "link refused mid-download; re-resolving from the original URL"
                );
            }
            Err(e) if e.is_transient() && attempt < policy.max_attempts && !*stop.borrow() => {
                let cap = Duration::from_secs(600)
                    .min(Duration::from_secs(5) * 2u32.pow(attempt.min(10)));
                let delay = rng.upto(cap);
                warn!(%e, attempt, ?delay, "download attempt failed; retrying");
                progress.send_modify(|v| v.phase = Phase::Retrying);
                let mut s = stop.clone();
                tokio::select! {
                    () = sleep(delay) => {}
                    () = until_stopped(&mut s) => {}
                }
                if *stop.borrow() {
                    let rec = journal_load(&journal, &req.key).await?;
                    return Ok(Outcome::Paused {
                        durable: rec.as_ref().map_or(0, JournalRecord::durable_bytes),
                        total: rec.and_then(|r| r.identity.total),
                    });
                }
            }
            // The file changed on the server mid-download and the user agreed to
            // start over: the next attempt's resume check sees the change and
            // restarts from zero (as it does for a change found on resume).
            Err(DownloadError::FileChanged(why))
                if policy.restart_if_changed
                    && attempt < policy.max_attempts
                    && !*stop.borrow() =>
            {
                info!(why, "the file changed while downloading; starting over");
            }
            Err(DownloadError::DiskFull(why)) if !*stop.borrow() => {
                // A full disk pauses, then resumes when space returns.
                attempt = attempt.saturating_sub(1);
                warn!(why, "disk full; waiting for free space");
                progress.send_modify(|v| v.phase = Phase::WaitingForSpace);
                if !wait_for_space(&journal, &req, stop.clone()).await? {
                    let rec = journal_load(&journal, &req.key).await?;
                    return Ok(Outcome::Paused {
                        durable: rec.as_ref().map_or(0, JournalRecord::durable_bytes),
                        total: rec.and_then(|r| r.identity.total),
                    });
                }
            }
            // The user asked to stop while the attempt was failing (a connect that
            // timed out, a full disk): that's a pause, not a failed download.
            Err(e)
                if *stop.borrow()
                    && (e.is_transient() || matches!(e, DownloadError::DiskFull(_))) =>
            {
                debug!(%e, "attempt failed while stopping; pausing");
                let rec = journal_load(&journal, &req.key).await?;
                return Ok(Outcome::Paused {
                    durable: rec.as_ref().map_or(0, JournalRecord::durable_bytes),
                    total: rec.and_then(|r| r.identity.total),
                });
            }
            Err(e) if e.is_transient() => {
                return Err(DownloadError::RetriesExhausted {
                    attempts: attempt,
                    last: e.to_string(),
                });
            }
            other => return other,
        }
    }
}

/// Poll free space until the rest of the download fits (true) or a stop is requested
/// (false). Polling is a single statvfs every 15 s, only while waiting.
async fn wait_for_space(
    journal: &Arc<dyn Journal>,
    req: &DownloadRequest,
    mut stop: watch::Receiver<bool>,
) -> Result<bool, DownloadError> {
    loop {
        let rec = journal_load(journal, &req.key).await?;
        let (dir, need) = match &rec {
            Some(r) => (
                r.part_path
                    .parent()
                    .map_or_else(|| req.dest_dir.clone(), Path::to_path_buf),
                r.identity
                    .total
                    .map_or(0, |t| t.saturating_sub(r.durable_bytes())),
            ),
            None => (req.dest_dir.clone(), 0),
        };
        // Wait first: a write can fail with "no space" while statvfs still reports
        // room (quotas, btrfs metadata), and an immediate retry would spin.
        tokio::select! {
            () = sleep(Duration::from_secs(15)) => {}
            () = until_stopped(&mut stop) => return Ok(false),
        }
        if storage::check_space(&dir, need).is_ok() {
            return Ok(true);
        }
    }
}

fn map_create_error(e: io::Error, dir: &Path) -> DownloadError {
    match e.kind() {
        io::ErrorKind::StorageFull => DownloadError::NotEnoughSpace(e.to_string()),
        io::ErrorKind::FileTooLarge => DownloadError::FileTooLarge(e.to_string()),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {
            DownloadError::NotWritable {
                dir: dir.display().to_string(),
            }
        }
        _ => DownloadError::Io(e),
    }
}

async fn attempt_once(
    req: &DownloadRequest,
    policy: &Policy,
    journal: &Arc<dyn Journal>,
    transport: &HttpTransport,
    progress: &watch::Sender<DownloadView>,
    stop: watch::Receiver<bool>,
) -> Result<Outcome, DownloadError> {
    if let Some(rec) = journal_load(journal, &req.key).await? {
        match rec.state {
            RecordState::Completed if rec.dest_path.exists() => {
                let sha = rec
                    .actual_sha256
                    .as_deref()
                    .and_then(|s| <[u8; 32]>::try_from(s).ok());
                return Ok(Outcome::Completed(Completed {
                    path: rec.dest_path.clone(),
                    bytes: rec.identity.total.unwrap_or(0),
                    sha256: sha,
                    verified: rec.expected_digest.is_some(),
                    resumed: true,
                    digest: rec.expected_digest.clone(),
                }));
            }
            RecordState::Finalizing if !rec.part_path.exists() && rec.dest_path.exists() => {
                let mut rec = rec;
                rec.state = RecordState::Completed;
                journal_commit(journal, &rec).await?;
                return Box::pin(attempt_once(
                    req, policy, journal, transport, progress, stop,
                ))
                .await;
            }
            RecordState::Completed => {
                // The finished file was removed: start over.
                journal_remove(journal, &req.key).await?;
            }
            _ if rec.part_path.exists()
                && rec.state != RecordState::Finalizing
                && !rec.resumable
                && !is_fully_durable(&rec) =>
            {
                // The server can't continue this download from the middle (or nothing
                // was kept yet): the partial data can't be used, so start over instead
                // of failing.
                info!(
                    durable = rec.durable_bytes(),
                    "this server can't resume; downloading the file again from the start"
                );
                storage::remove_owned_file(&rec.part_path).map_err(DownloadError::Io)?;
                journal_remove(journal, &req.key).await?;
            }
            _ if rec.part_path.exists() => {
                match resume(req, policy, journal, transport, progress, stop.clone(), rec).await {
                    Err(e @ (DownloadError::FileChanged(_) | DownloadError::NotResumable(_)))
                        if policy.restart_if_changed =>
                    {
                        info!(%e, "restarting from zero with the user's consent");
                        if let Some(rec) = journal_load(journal, &req.key).await? {
                            storage::remove_owned_file(&rec.part_path)
                                .map_err(DownloadError::Io)?;
                        }
                        journal_remove(journal, &req.key).await?;
                    }
                    other => return other,
                }
            }
            _ => {
                // Journal without a part file: nothing to resume.
                journal_remove(journal, &req.key).await?;
            }
        }
    }
    fresh(req, policy, journal, transport, progress, stop).await
}

// ---------------------------------------------------------------------------
// probe

struct Opened {
    conn: HttpConn,
    head: ResponseHead,
    final_url: Url,
    addrs: Vec<SocketAddr>,
    latency: f64,
}

fn base_headers(req: &DownloadRequest, policy: &Policy) -> HeaderMap {
    let mut h = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&policy.user_agent) {
        h.insert(header::USER_AGENT, v);
    }
    h.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
    // Ranges of a compressed response don't line up with the file's bytes, so
    // always ask for the file as it is.
    h.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    for (k, v) in &req.headers {
        if let (Ok(k), Ok(v)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            if k == header::ACCEPT_ENCODING || k == header::RANGE || k == header::HOST {
                continue;
            }
            h.insert(k, v);
        }
    }
    if let Some(auth) = basic_auth_from_url(&req.url) {
        h.insert(header::AUTHORIZATION, auth);
    }
    h
}

fn basic_auth_from_url(url: &Url) -> Option<HeaderValue> {
    if url.username().is_empty() {
        return None;
    }
    let user = String::from_utf8(proto::percent_decode_bytes(url.username())).ok()?;
    let pass = String::from_utf8(proto::percent_decode_bytes(url.password().unwrap_or(""))).ok()?;
    let token = base64_encode(format!("{user}:{pass}").as_bytes());
    HeaderValue::from_str(&format!("Basic {token}")).ok()
}

fn base64_encode(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in input.chunks(3) {
        let b = [
            c[0],
            c.get(1).copied().unwrap_or(0),
            c.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// GET with redirects. Credentials are dropped when a redirect goes to another site.
async fn open(
    transport: &HttpTransport,
    url: &Url,
    headers: &HeaderMap,
    max_redirects: u32,
) -> Result<Opened, DownloadError> {
    let mut url = url.clone();
    let mut headers = headers.clone();
    let origin = url.origin();
    for _ in 0..=max_redirects {
        let addrs = transport.resolve(&url).await?;
        let t0 = Instant::now();
        let mut conn = None;
        let mut last = None;
        for a in &addrs {
            match transport.connect(&url, *a).await {
                Ok(c) => {
                    conn = Some(c);
                    break;
                }
                Err(e) => last = Some(e),
            }
        }
        let Some(mut conn) = conn else {
            return Err(last.map_or(
                DownloadError::Protocol("no address".into()),
                DownloadError::from,
            ));
        };
        let head = conn.get(&url, &headers).await?;
        let latency = t0.elapsed().as_secs_f64();
        if head.status.is_redirection()
            && let Some(loc) = head.header(header::LOCATION)
        {
            let next = url
                .join(loc)
                .map_err(|e| DownloadError::Protocol(format!("bad Location: {e}")))?;
            debug!(from = %url, to = %next, status = %head.status, "redirect");
            conn.abandon();
            if next.origin() != origin {
                headers.remove(header::AUTHORIZATION);
                headers.remove(header::COOKIE);
            }
            url = next;
            continue;
        }
        return Ok(Opened {
            conn,
            head,
            final_url: url,
            addrs,
            latency,
        });
    }
    Err(DownloadError::Redirects)
}

/// Total size and resumability from the probe response.
fn classify_probe(
    head: &ResponseHead,
    identity: &Identity,
) -> Result<(Option<u64>, bool), DownloadError> {
    Ok(match head.status {
        StatusCode::PARTIAL_CONTENT => {
            let cr = head
                .header(header::CONTENT_RANGE)
                .and_then(parse_content_range)
                .ok_or_else(|| {
                    DownloadError::Protocol("206 without a valid Content-Range".into())
                })?;
            if cr.range.map(|r| r.0) != Some(0) {
                return Err(DownloadError::WrongRange(
                    "asked for the start of the file, got another part".into(),
                ));
            }
            (
                cr.total,
                cr.total.is_some() && identity.content_encoding.is_none(),
            )
        }
        StatusCode::OK => (identity.total, false),
        StatusCode::RANGE_NOT_SATISFIABLE
            if head
                .header(header::CONTENT_RANGE)
                .and_then(parse_content_range)
                .and_then(|c| c.total)
                == Some(0) =>
        {
            (Some(0), false)
        }
        s => return Err(status_error(s)),
    })
}

/// The server-suggested file name: Content-Disposition, then the URL path, then
/// "download". Always made safe to use as a file name.
fn suggested_name(identity: &Identity, final_url: &Url) -> String {
    identity
        .cd_filename
        .clone()
        .or_else(|| proto::filename_from_url(final_url))
        .map_or_else(|| "download".into(), |n| proto::sanitize_filename(&n))
}

/// What a probe learned about a URL, without downloading (the File Info dialog).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeInfo {
    /// After redirects.
    pub final_url: Url,
    /// Suggested, sanitized file name.
    pub file_name: String,
    pub total: Option<u64>,
    pub resumable: bool,
    pub content_type: Option<String>,
    /// The checksum the server offers for the file (headers, or a checksum file
    /// when `Policy::checksum_files`).
    pub digest: Option<ExpectedDigest>,
}

/// Send the same probe a download starts with, read the headers and
/// drop the connection. No file is created and the journal isn't touched.
pub async fn probe(
    url: &Url,
    headers: &[(String, String)],
    policy: &Policy,
) -> Result<ProbeInfo, DownloadError> {
    let transport = HttpTransport::new(policy.http.clone())?.with_limiter(policy.limiter.clone());
    let req = DownloadRequest {
        key: String::new(),
        url: url.clone(),
        dest_dir: PathBuf::new(),
        file_name: None,
        headers: headers.to_vec(),
        expected_digest: None,
    };
    let mut h = base_headers(&req, policy);
    h.insert(header::RANGE, HeaderValue::from_static("bytes=0-"));
    proto::want_digest_headers(&mut h);
    let mut opened = open(&transport, url, &h, policy.max_redirects).await?;
    opened.conn.abandon();
    let identity = Identity::from_response(opened.head.status, &opened.head.headers);
    let (total, resumable) = classify_probe(&opened.head, &identity)?;
    let file_name = suggested_name(&identity, &opened.final_url);
    let server_name = proto::filename_from_url(&opened.final_url);
    let names: Vec<&str> = server_name
        .iter()
        .map(String::as_str)
        .chain([file_name.as_str()])
        .collect();
    let digest = expected_digest(&req, &opened, &names, &transport, policy).await;
    Ok(ProbeInfo {
        digest,
        file_name,
        final_url: opened.final_url,
        total,
        resumable,
        content_type: identity
            .content_type
            .as_deref()
            .and_then(|c| c.split(';').next())
            .map(|c| c.trim().to_ascii_lowercase())
            .filter(|c| !c.is_empty()),
    })
}

fn status_error(status: StatusCode) -> DownloadError {
    match status.as_u16() {
        401 | 407 => DownloadError::Auth(status.as_u16()),
        403 | 404 | 410 => DownloadError::Gone(status.as_u16()),
        s => DownloadError::Http(s),
    }
}

fn user_digest(req: &DownloadRequest) -> Option<ExpectedDigest> {
    req.expected_digest
        .as_ref()
        .map(|(algo, v)| ExpectedDigest {
            algo: *algo,
            value: v.clone(),
            origin: DigestOrigin::User,
        })
}

/// The checksum to check the file against: the user's, else the server's (any
/// header form; `proto::server_digest`), else, when `Policy::checksum_files`, one
/// from a checksum file next to the download.
async fn expected_digest(
    req: &DownloadRequest,
    opened: &Opened,
    names: &[&str],
    transport: &HttpTransport,
    policy: &Policy,
) -> Option<ExpectedDigest> {
    if let Some(d) = user_digest(req) {
        return Some(d);
    }
    let head = &opened.head;
    if let Some(d) = proto::server_digest(&head.headers, head.status == StatusCode::OK) {
        return Some(d);
    }
    if policy.checksum_files {
        return sidecar_digest(
            transport,
            &opened.final_url,
            names,
            &base_headers(req, policy),
        )
        .await;
    }
    None
}

/// Largest checksum file read (distro `SHA256SUMS` files are a few KiB).
const SIDECAR_MAX: usize = 1 << 20;

/// Look for a checksum file next to `url` that lists one of `names`: the
/// download's own (`name.sha256`, `name.sha512`, `name.md5`), then the folder's
/// (`SHA256SUMS`, `SHA512SUMS`). The query string is kept (signed addresses often
/// need it). Each try is short and failures are ignored: it is only a bonus.
async fn sidecar_digest(
    transport: &HttpTransport,
    url: &Url,
    names: &[&str],
    headers: &HeaderMap,
) -> Option<ExpectedDigest> {
    let own: Vec<(Url, bool)> = ["sha256", "sha512", "md5"]
        .iter()
        .map(|ext| {
            let mut u = url.clone();
            u.set_path(&format!("{}.{ext}", url.path()));
            (u, true)
        })
        .chain(["SHA256SUMS", "SHA512SUMS"].iter().filter_map(|f| {
            let u = url.join(f).ok()?;
            let mut u = u;
            u.set_query(url.query());
            Some((u, false))
        }))
        .collect();
    for (u, single) in own {
        let fetched = timeout(Duration::from_secs(5), fetch_text(transport, &u, headers)).await;
        let Ok(Some(text)) = fetched else { continue };
        for name in names {
            if let Some((algo, value)) = proto::find_in_checksum_file(&text, name, single) {
                info!(url = %u, algo = algo.name(), "checksum file found");
                return Some(ExpectedDigest {
                    algo,
                    value,
                    origin: DigestOrigin::Sidecar,
                });
            }
        }
    }
    None
}

/// GET a small text file: 200 only, at most [`SIDECAR_MAX`] bytes, not HTML.
async fn fetch_text(transport: &HttpTransport, url: &Url, headers: &HeaderMap) -> Option<String> {
    let mut opened = open(transport, url, headers, 3).await.ok()?;
    let head = &opened.head;
    let html = head
        .header(header::CONTENT_TYPE)
        .is_some_and(|t| t.to_ascii_lowercase().contains("html"));
    let too_big = head
        .header(header::CONTENT_LENGTH)
        .and_then(|v| v.trim().parse::<usize>().ok())
        .is_some_and(|n| n > SIDECAR_MAX);
    if head.status != StatusCode::OK || html || too_big {
        opened.conn.abandon();
        return None;
    }
    let mut body = Vec::new();
    while let Ok(Some(c)) = opened.conn.chunk().await {
        body.extend_from_slice(&c);
        if body.len() > SIDECAR_MAX {
            opened.conn.abandon();
            return None;
        }
    }
    Some(String::from_utf8_lossy(&body).into_owned())
}

// ---------------------------------------------------------------------------
// fresh start

#[expect(clippy::too_many_lines, reason = "split in pass 2 (engine)")]
async fn fresh(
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
async fn resume(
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

fn is_fully_durable(rec: &JournalRecord) -> bool {
    rec.identity.total.is_some_and(|t| t == rec.durable_bytes())
}

// ---------------------------------------------------------------------------
// finalize

async fn finish(
    mut rec: JournalRecord,
    journal: &Arc<dyn Journal>,
    progress: &watch::Sender<DownloadView>,
    policy: &Policy,
    resumed: bool,
    hash: Option<HashState>,
) -> Result<Outcome, DownloadError> {
    progress.send_modify(|v| v.phase = Phase::Finalizing);
    let total = rec.identity.total.unwrap_or(0);
    let part = {
        let p = rec.part_path.clone();
        blocking(move || PartFile::open(&p, None)).await?
    };
    let len = part.len()?;
    if len != total {
        return Err(DownloadError::Protocol(format!(
            "part file has {len} bytes, expected {total}"
        )));
    }
    // Hash only when someone asked (expected digest or policy); continue from the
    // frontier so only the not-yet-hashed tail is read now.
    let algo = hash_algo(&rec);
    let actual = if rec.expected_digest.is_some() || policy.compute_sha256 {
        // A frontier state of another algorithm (the checksum changed) is dropped.
        let (mut h, from) = hash
            .filter(|(h, _)| h.algo() == algo)
            .unwrap_or_else(|| (Hasher::new(algo), 0));
        let permit = storage::io_gate::read().await;
        let h = blocking(move || part.hash_range(&mut h, from, total).map(|()| h)).await?;
        drop(permit);
        let d = h.finalize();
        if algo == DigestAlgo::Sha256 {
            rec.actual_sha256 = Some(d.clone());
        }
        Some(d)
    } else {
        None
    };
    let sha = rec
        .actual_sha256
        .as_deref()
        .and_then(|s| <[u8; 32]>::try_from(s).ok());
    let verified = match (&rec.expected_digest, actual) {
        (Some(d), Some(a)) if d.value != a => {
            rec.state = RecordState::Failed;
            journal_commit(journal, &rec).await?;
            return Err(DownloadError::Integrity {
                algo: d.algo.name(),
                expected: proto::hex_encode(&d.value),
                actual: proto::hex_encode(&a),
            });
        }
        (Some(_), Some(_)) => true,
        _ => false,
    };
    rec.state = RecordState::Finalizing;
    journal_commit(journal, &rec).await?;
    let (pp, dp, ow) = (
        rec.part_path.clone(),
        rec.dest_path.clone(),
        policy.overwrite,
    );
    let final_path = blocking(move || storage::finalize(&pp, &dp, ow)).await?;
    rec.dest_path = final_path.clone();
    rec.state = RecordState::Completed;
    rec.segments = vec![SegSnap {
        start: 0,
        end: total,
        mark: total,
    }];
    journal_commit(journal, &rec).await?;
    progress.send_modify(|v| {
        v.phase = Phase::Completed;
        v.durable = total;
        v.received = total;
    });
    info!(path = %final_path.display(), bytes = total, verified, "download complete");
    Ok(Outcome::Completed(Completed {
        path: final_path,
        bytes: total,
        sha256: sha,
        verified,
        resumed,
        digest: rec.expected_digest.clone().filter(|_| verified),
    }))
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

// ---------------------------------------------------------------------------
// engine: coordinator + workers

const PROBE_WORKER: WorkerId = 1;

struct EngineCtx {
    url: Url,
    addrs: Vec<SocketAddr>,
    headers: HeaderMap,
    identity: Identity,
    total: u64,
    resumable: bool,
    latency: f64,
}

enum FirstConn {
    Streaming { conn: HttpConn, active: Active },
    Idle(HttpConn),
    None,
}

/// Running SHA-256 over the contiguous prefix `[0, n)`.
type HashState = (Hasher, u64);

/// The algorithm to hash with: the expected digest's, else SHA-256 (for
/// `Policy::compute_sha256`).
fn hash_algo(rec: &JournalRecord) -> DigestAlgo {
    rec.expected_digest
        .as_ref()
        .map_or(DigestAlgo::Sha256, |d| d.algo)
}

enum EngineEnd {
    Complete { hash: Option<HashState> },
    Stopped { durable: u64 },
}

#[derive(Debug, Clone, Copy)]
struct Active {
    seg: SegId,
    pos: u64,
    /// Exclusive end of the bytes this response will deliver.
    req_end: u64,
}

struct Shared {
    table: Mutex<SegmentTable>,
    part: Arc<PartFile>,
    url: Url,
    headers: HeaderMap,
    if_range: Option<HeaderValue>,
    identity: Identity,
    /// The server answered the probe with ranges: a replacement connection can
    /// continue mid-file.
    resumable: bool,
    /// `Policy::ignore_mtime`: a changed Last-Modified alone isn't a new file.
    ignore_mtime: bool,
    total: u64,
    transport: HttpTransport,
    stall: Duration,
    drain_max: u64,
    buffer_size: usize,
    stop: watch::Receiver<bool>,
    limiter: Limiter,
    primary: SocketAddr,
    /// A write landed on disk: the hash frontier can move on.
    written: tokio::sync::Notify,
}

impl Shared {
    fn table(&self) -> MutexGuard<'_, SegmentTable> {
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
enum Fault {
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

enum WorkerEnd {
    Fault(Fault),
    Fatal(DownloadError),
}

enum Ev {
    Ready {
        w: WorkerId,
        after: Option<u64>,
        reply: oneshot::Sender<Assignment>,
    },
    /// A fresh connection delivered response headers after `secs` (connect + TTFB).
    Connected {
        w: WorkerId,
        secs: f64,
    },
    Fault {
        w: WorkerId,
        fault: Fault,
    },
    Fatal {
        err: DownloadError,
    },
    Exited {
        w: WorkerId,
    },
}

struct WorkerInfo {
    ep: usize,
    bytes: Arc<AtomicU64>,
    last_bytes: u64,
    rate: f64,
    first_byte_at: Option<Instant>,
    bytes_at_first: u64,
}

struct Endpoint {
    addr: SocketAddr,
    live: u32,
    /// Successful connections so far.
    ok: u32,
    fails: u32,
    quarantined_until: Option<Instant>,
}

/// How many connections to use: start at the cap (or the cap learned for this
/// host), back off fast when the server pushes back, and try more again while
/// below the cap.
struct Ramp {
    /// Upper bound for this download: the policy cap, lowered by throttling.
    cap: u32,
    /// The policy cap; probing never exceeds it.
    policy_cap: u32,
    target: u32,
    adaptive: bool,
    probing: Option<(u32, f64)>, // (previous target, previous throughput) while probing
    window_start: Instant,
    window_bytes: u64,
    last_change: Instant,
    throttled: bool,
}

/// Measurement window, seconds.
const RAMP_WINDOW: f64 = 1.5;
/// Probe upward after this long without throttling.
const RAMP_PROBE_AFTER: Duration = Duration::from_secs(60);
/// A probe is kept if throughput improves by at least this much.
const G_HOLD: f64 = 0.05;

impl Ramp {
    fn new(
        policy_cap: u32,
        learned: Option<u32>,
        adaptive: bool,
        now: Instant,
        claimed: u64,
    ) -> Self {
        let policy_cap = policy_cap.clamp(1, 32);
        let start = if adaptive {
            learned.unwrap_or(policy_cap).clamp(1, policy_cap)
        } else {
            policy_cap
        };
        Self {
            cap: policy_cap,
            policy_cap,
            target: start,
            adaptive,
            probing: None,
            window_start: now,
            // Resumed downloads start with bytes already claimed; they aren't throughput.
            window_bytes: claimed,
            last_change: now,
            throttled: false,
        }
    }

    fn tick(&mut self, now: Instant, claimed: u64, live: u32, latency: f64) {
        if !self.adaptive {
            return;
        }
        let w = Duration::from_secs_f64((4.0 * latency).max(RAMP_WINDOW));
        let el = now.duration_since(self.window_start);
        if el < w {
            return;
        }
        let thr = claimed.saturating_sub(self.window_bytes) as f64 / el.as_secs_f64();
        self.window_start = now;
        self.window_bytes = claimed;
        let before = self.target;
        match self.probing.take() {
            Some((prev_target, prev_thr)) => {
                if live >= self.target && thr < prev_thr * (1.0 + G_HOLD) {
                    self.target = prev_target;
                }
                self.last_change = now;
            }
            None if self.target < self.cap
                && live >= self.target
                && now.duration_since(self.last_change) >= RAMP_PROBE_AFTER =>
            {
                self.probing = Some((self.target, thr));
                self.target = (self.target + (self.target / 4).max(1)).min(self.cap);
                self.last_change = now;
            }
            None => {}
        }
        if before != self.target {
            debug!(
                from = before,
                to = self.target,
                thr_mib_s = thr / 1_048_576.0,
                "connection target changed"
            );
        }
    }

    /// 429 / 503 / refused connections: drop below the current level and stay there
    /// for this download (and remember it for the host).
    fn throttle(&mut self, live: u32, now: Instant) {
        self.target = live.saturating_sub(1).max(1).min(self.target);
        self.cap = self.target;
        self.probing = None;
        self.last_change = now;
        self.throttled = true;
        debug!(to = self.target, "throttled; lowering connection target");
    }

    /// What to remember for the host after this download.
    fn learned(&self, completed: bool, previous: Option<u32>) -> CapUpdate {
        if self.throttled {
            CapUpdate::Set(self.cap)
        } else if completed {
            // A clean download from a host with a learned limit earns one more slot.
            match previous {
                Some(p) if p + 1 >= self.policy_cap => CapUpdate::Clear,
                Some(p) => CapUpdate::Set(p + 1),
                None => CapUpdate::Keep,
            }
        } else {
            CapUpdate::Keep
        }
    }
}

/// What a download learned about a host's connection limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CapUpdate {
    /// Nothing new: leave the stored limit as it is.
    Keep,
    /// Remember this limit.
    Set(u32),
    /// The host takes the full number again: forget the limit.
    Clear,
}

/// Full-jitter random delays (no external RNG needed).
struct Jitter(u64);

impl Jitter {
    fn new() -> Self {
        let seed = SystemTime::now().duration_since(UNIX_EPOCH).map_or(7, |d| {
            d.as_secs().rotate_left(32) ^ u64::from(d.subsec_nanos())
        });
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn upto(&mut self, max: Duration) -> Duration {
        let ms = u64::try_from(max.as_millis().max(1)).unwrap_or(u64::MAX);
        Duration::from_millis(self.next() % ms)
    }
}

async fn until_stopped(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow_and_update() {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[expect(clippy::too_many_lines, reason = "split in pass 2 (engine)")]
async fn engine(
    ctx: EngineCtx,
    table: SegmentTable,
    part: Arc<PartFile>,
    first: FirstConn,
    policy: &Policy,
    journal: &Arc<dyn Journal>,
    rec: &mut JournalRecord,
    progress: &watch::Sender<DownloadView>,
    mut ext_stop: watch::Receiver<bool>,
) -> Result<EngineEnd, DownloadError> {
    let transport = HttpTransport::new(policy.http.clone())?.with_limiter(policy.limiter.clone());
    let (stop_tx, stop_rx) = watch::channel(false);
    let primary = match &first {
        FirstConn::Streaming { conn, .. } | FirstConn::Idle(conn) => conn.peer(),
        FirstConn::None => ctx
            .addrs
            .first()
            .copied()
            .unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 0))),
    };
    let sh = Arc::new(Shared {
        table: Mutex::new(table),
        part,
        url: ctx.url.clone(),
        headers: ctx.headers.clone(),
        if_range: ctx
            .identity
            .if_range()
            .and_then(|v| HeaderValue::from_str(&v).ok()),
        identity: ctx.identity.clone(),
        resumable: ctx.resumable,
        ignore_mtime: policy.ignore_mtime,
        total: ctx.total,
        transport,
        stall: policy.stall_timeout,
        drain_max: policy.drain_max,
        buffer_size: policy.buffer_size.max(64 << 10),
        stop: stop_rx,
        limiter: policy.limiter.clone(),
        primary,
        written: tokio::sync::Notify::new(),
    });
    let mut endpoints: Vec<Endpoint> = ctx
        .addrs
        .iter()
        .map(|a| Endpoint {
            addr: *a,
            live: 0,
            ok: u32::from(*a == primary),
            fails: 0,
            quarantined_until: None,
        })
        .collect();
    if !endpoints.iter().any(|e| e.addr == primary) {
        endpoints.insert(
            0,
            Endpoint {
                addr: primary,
                live: 0,
                ok: 1,
                fails: 0,
                quarantined_until: None,
            },
        );
    }
    let (ev_tx, mut ev_rx) = mpsc::channel::<Ev>(256);
    let mut workers: HashMap<WorkerId, WorkerInfo> = HashMap::new();
    let mut next_w: WorkerId = PROBE_WORKER + 1;
    let now = Instant::now();
    let host = host_key(&ctx.url);
    let learned = if ctx.resumable {
        journal_host_cap(journal, &host).await
    } else {
        None
    };
    let mut ramp = Ramp::new(
        if ctx.resumable {
            policy.max_connections
        } else {
            1
        },
        learned,
        policy.adaptive && ctx.resumable,
        now,
        sh.table().claimed_bytes(),
    );
    if let Some(l) = learned {
        debug!(
            host,
            learned = l,
            "starting at the connection count learned for this host"
        );
    }
    let mut latency = ctx.latency.max(0.001);
    let mut backoffs: Vec<Instant> = Vec::new();
    let mut fault_streak = 0u32;
    let mut faults_no_progress = 0u32;
    let mut no_range = 0u32;
    let mut last_fault = String::new();
    let mut fatal: Option<DownloadError> = None;
    let mut stopping = false;
    let mut jitter = Jitter::new();
    let mut last_claimed = sh.table().claimed_bytes();
    let mut speed = Ewma::new(1.0);
    let mut speed_slow = Ewma::new(5.0);
    let mut last_tick = Instant::now();
    let mut last_commit = Instant::now();
    let mut inflight: Option<tokio::task::JoinHandle<Result<Vec<SegSnap>, DownloadError>>> = None;
    let mut written_at_commit = sh.table().written_bytes();
    // Hash frontier: hash the contiguous prefix while downloading.
    // Aborted on every exit path (the task holds the part file open and polls).
    let mut frontier = Frontier(
        (rec.expected_digest.is_some() || policy.compute_sha256)
            .then(|| tokio::spawn(hash_frontier(sh.clone(), hash_algo(rec)))),
    );

    // Spawn the first worker from the probe/validation connection.
    let primary_ep = endpoints
        .iter()
        .position(|e| e.addr == primary)
        .unwrap_or(0);
    match first {
        FirstConn::Streaming { conn, active } => {
            spawn_worker(
                PROBE_WORKER,
                primary_ep,
                &mut endpoints,
                Some(conn),
                Some(active),
                &sh,
                &ev_tx,
                &mut workers,
            );
            if let Some(i) = workers.get_mut(&PROBE_WORKER) {
                i.first_byte_at = Some(Instant::now());
            }
        }
        FirstConn::Idle(conn) => {
            spawn_worker(
                PROBE_WORKER,
                primary_ep,
                &mut endpoints,
                Some(conn),
                None,
                &sh,
                &ev_tx,
                &mut workers,
            );
        }
        FirstConn::None => {}
    }
    progress.send_modify(|v| {
        v.phase = Phase::Downloading;
        v.cap = ramp.cap;
    });

    let mut tick = interval(PROGRESS_TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        // Fill free slots.
        let now = Instant::now();
        backoffs.retain(|t| *t > now);
        if !stopping && fatal.is_none() && faults_no_progress < 8 {
            let est = estimates(&workers, latency);
            loop {
                let used = num::usize_to_u32(workers.len() + backoffs.len());
                if used >= limited_target(ramp.target, &sh.limiter) {
                    break;
                }
                let has_work = {
                    let t = sh.table();
                    !t.fully_claimed() && t.has_work_for_new(&est)
                };
                if !has_work {
                    break;
                }
                let ep = choose_endpoint(&mut endpoints, now, primary_ep);
                let w = next_w;
                next_w += 1;
                spawn_worker(w, ep, &mut endpoints, None, None, &sh, &ev_tx, &mut workers);
            }
        }
        if workers.is_empty() {
            if let Some(h) = inflight.take()
                && let Ok(Ok(snap)) = h.await
            {
                let mut t = sh.table();
                t.mark_durable(&snap);
                t.compact();
            }
            if let Some(e) = fatal.take() {
                commit(&sh, journal, rec, RecordState::Paused).await?;
                remember_host(journal, &host, ramp.learned(false, learned)).await;
                return Err(e);
            }
            if stopping {
                commit(&sh, journal, rec, RecordState::Paused).await?;
                remember_host(journal, &host, ramp.learned(false, learned)).await;
                return Ok(EngineEnd::Stopped {
                    durable: sh.table().durable_bytes(),
                });
            }
            if sh.table().fully_written() {
                commit(&sh, journal, rec, RecordState::Downloading).await?;
                remember_host(journal, &host, ramp.learned(true, learned)).await;
                let hash = match frontier.0.take() {
                    Some(h) => h.await.ok().flatten(),
                    None => None,
                };
                return Ok(EngineEnd::Complete { hash });
            }
            if backoffs.is_empty() && faults_no_progress >= 8 {
                commit(&sh, journal, rec, RecordState::Paused).await?;
                return Err(DownloadError::Stalled(last_fault));
            }
        }

        tokio::select! {
            ev = ev_rx.recv() => {
                let Some(ev) = ev else { continue };
                match ev {
                    Ev::Ready { w, after, reply } => {
                        let a = if stopping || fatal.is_some() || (num::usize_to_u32(workers.len()) > limited_target(ramp.target, &sh.limiter) && after.is_some()) {
                            sh.table().release(w);
                            Assignment::Retire
                        } else {
                            let est = estimates(&workers, latency);
                            sh.table().assign(w, &est, after)
                        };
                        if after.is_some() {
                            fault_streak = 0;
                        }
                        if let Assignment::Race { from, to, .. } = a {
                            debug!(w, from, to, "endgame race");
                        }
                        let _ = reply.send(a);
                    }
                    Ev::Connected { w, secs } => {
                        latency = 0.7 * latency + 0.3 * secs;
                        if let Some(i) = workers.get(&w) {
                            endpoints[i.ep].ok += 1;
                            endpoints[i.ep].fails = 0;
                        }
                    }
                    Ev::Fault { w, fault } => {
                        sh.table().release(w);
                        let ep = workers.get(&w).map(|i| i.ep);
                        debug!(w, %fault, "worker fault");
                        last_fault = fault.to_string();
                        if !sh.resumable {
                            // The one connection of a download this server can't
                            // continue is gone. No other connection can pick up
                            // mid-file, so the attempt ends and `run` downloads the
                            // file again from the start.
                            warn!(%fault, "connection lost; this server can't resume, starting over");
                            if fatal.is_none() {
                                fatal = Some(DownloadError::ConnectionLost);
                            }
                            let _ = stop_tx.send(true);
                            continue;
                        }
                        fault_streak += 1;
                        faults_no_progress += 1;
                        // First fault after good progress: reconnect at once (a dropped
                        // connection is usually a one-off). Repeated faults back off.
                        let mut delay = if fault_streak <= 1 {
                            Duration::ZERO
                        } else {
                            jitter.upto(Duration::from_secs(60).min(Duration::from_millis(500) * 2u32.pow(fault_streak.min(7))))
                        };
                        match &fault {
                            Fault::Throttled(_, ra) => {
                                ramp.throttle(num::usize_to_u32(workers.len()), Instant::now());
                                if let Some(s) = ra {
                                    delay = delay.max(Duration::from_secs((*s).min(600)));
                                }
                            }
                            Fault::Connect(e) => {
                                if let Some(ep) = ep {
                                    let epx = &mut endpoints[ep];
                                    epx.fails += 1;
                                    if epx.ok == 0 {
                                        // Never worked (like an IPv6 address the server doesn't
                                        // listen on): a dead endpoint, not a throttling host.
                                        epx.quarantined_until = Some(Instant::now() + Duration::from_secs(300));
                                        delay = Duration::ZERO;
                                    } else {
                                        if epx.fails >= 3 {
                                            epx.quarantined_until = Some(Instant::now() + Duration::from_secs(300));
                                        }
                                        if e.is_refusal() {
                                            ramp.throttle(num::usize_to_u32(workers.len()), Instant::now());
                                        }
                                    }
                                }
                            }
                            Fault::EndpointBad(why) => {
                                if let Some(ep) = ep {
                                    warn!(addr = %endpoints[ep].addr, why, "quarantining endpoint");
                                    endpoints[ep].quarantined_until = Some(Instant::now() + Duration::from_hours(24));
                                }
                                delay = Duration::ZERO;
                            }
                            Fault::NoRange => {
                                no_range += 1;
                                if no_range >= 2 {
                                    fatal = Some(DownloadError::NotResumable("the server stopped honoring range requests".into()));
                                    let _ = stop_tx.send(true);
                                }
                            }
                            // Like any bad answer: retried with backoff, and 8 in a row
                            // without progress end the attempt (`Stalled`).
                            Fault::Stall | Fault::Transient(_) | Fault::WrongRange(_) => {}
                        }
                        backoffs.push(Instant::now() + delay);
                    }
                    Ev::Fatal { err } => {
                        warn!(%err, "fatal download error");
                        if fatal.is_none() {
                            fatal = Some(err);
                        }
                        let _ = stop_tx.send(true);
                    }
                    Ev::Exited { w } => {
                        if let Some(i) = workers.remove(&w) {
                            endpoints[i.ep].live = endpoints[i.ep].live.saturating_sub(1);
                        }
                    }
                }
            }
            _ = tick.tick() => {
                let now = Instant::now();
                let dt = now.duration_since(last_tick).as_secs_f64().max(1e-3);
                last_tick = now;
                for i in workers.values_mut() {
                    let b = i.bytes.load(Ordering::Relaxed);
                    let d = b.saturating_sub(i.last_bytes);
                    if d > 0 && i.first_byte_at.is_none() {
                        // Bytes of this first tick arrived during the previous interval.
                        i.first_byte_at = now.checked_sub(Duration::from_secs_f64(dt)).or(Some(now));
                        i.bytes_at_first = i.last_bytes;
                    }
                    i.last_bytes = b;
                    // Plain average for the first 3 s, then a moving average over about
                    // 3 s. A moving average that starts at 0 makes new connections look
                    // slow, which skews splits and starts needless endgame races.
                    match i.first_byte_at.map(|t| now.duration_since(t).as_secs_f64()) {
                        Some(el) if el < 3.0 => i.rate = b.saturating_sub(i.bytes_at_first) as f64 / el.max(dt),
                        Some(_) => {
                            let alpha = 1.0 - (-dt / 3.0f64).exp();
                            i.rate += alpha * (d as f64 / dt - i.rate);
                        }
                        None => {}
                    }
                }
                let (claimed, durable, views, total) = {
                    let t = sh.table();
                    let views = t.segments().iter().map(|s| SegmentView {
                        start: s.start, end: s.end, cursor: s.cursor, durable: s.durable, claimers: s.claimers.clone(),
                    }).collect::<Vec<_>>();
                    (t.claimed_bytes(), t.durable_bytes(), views, t.total())
                };
                if claimed > last_claimed {
                    faults_no_progress = 0;
                }
                let inst = claimed.saturating_sub(last_claimed) as f64 / dt;
                last_claimed = claimed;
                speed.update(inst, dt);
                speed_slow.update(inst, dt);
                ramp.tick(now, claimed, num::usize_to_u32(workers.len()), latency);
                let conns = workers.iter().map(|(id, i)| ConnView {
                    id: *id,
                    peer: endpoints[i.ep].addr,
                    bytes: i.bytes.load(Ordering::Relaxed),
                    speed: i.rate,
                }).collect();
                let eta = (speed_slow.value > 1.0).then(|| Duration::from_secs_f64(total.saturating_sub(claimed) as f64 / speed_slow.value));
                progress.send_modify(|v| {
                    v.received = claimed;
                    v.durable = durable;
                    v.speed = speed.value;
                    v.eta = eta;
                    v.live = num::usize_to_u32(workers.len());
                    v.target = ramp.target;
                    v.cap = ramp.cap;
                    v.segments = views;
                    v.connections = conns;
                });
                // Commit on time, or early after COMMIT_DIRTY bytes so each fsync flushes
                // a bounded amount (fast links would otherwise build multi-GB bursts).
                let written_now = sh.table().written_bytes();
                if inflight.is_none()
                    && (now.duration_since(last_commit) >= policy.commit_interval
                        || written_now.saturating_sub(written_at_commit) >= COMMIT_DIRTY)
                {
                    written_at_commit = written_now;
                    // Periodic commits run in the background: a slow fsync (busy disk,
                    // lots of dirty pages) must not stall work assignment.
                    let snap = sh.table().snapshot();
                    let mut r = rec.clone();
                    r.state = RecordState::Downloading;
                    r.segments = SegmentTable::coalesce(&snap);
                    let (part, j) = (sh.part.clone(), journal.clone());
                    inflight = Some(tokio::spawn(async move {
                        let permit = storage::io_gate::sync().await;
                        blocking(move || part.sync_data()).await?;
                        drop(permit);
                        journal_commit(&j, &r).await?;
                        Ok::<_, DownloadError>(snap)
                    }));
                }
            }
            done = async { match inflight.as_mut() { Some(h) => h.await, None => std::future::pending().await } }, if inflight.is_some() => {
                inflight = None;
                last_commit = Instant::now();
                match done {
                    Ok(Ok(snap)) => {
                        let mut t = sh.table();
                        t.mark_durable(&snap);
                        t.compact();
                    }
                    Ok(Err(e)) => {
                        fatal.get_or_insert(e);
                        let _ = stop_tx.send(true);
                    }
                    Err(e) => {
                        fatal.get_or_insert(DownloadError::Io(io::Error::other(e.to_string())));
                        let _ = stop_tx.send(true);
                    }
                }
            }
            () = until_stopped(&mut ext_stop), if !stopping => {
                info!("stop requested; flushing and pausing");
                stopping = true;
                let _ = stop_tx.send(true);
            }
        }
    }
}

/// The hash-frontier task; aborted when dropped, so no engine exit (stall, commit
/// error, pause) leaves it polling with the part file open.
struct Frontier(Option<tokio::task::JoinHandle<Option<HashState>>>);

impl Drop for Frontier {
    fn drop(&mut self) {
        if let Some(h) = &self.0 {
            h.abort();
        }
    }
}

/// Background hashing of the contiguous written prefix. Reads at most 64 MiB per
/// step through the read gate with adaptive pacing; returns the state when the whole
/// file is hashed (or `None` on a read error, in which case `finish` starts over).
async fn hash_frontier(sh: Arc<Shared>, algo: DigestAlgo) -> Option<HashState> {
    let mut h = Hasher::new(algo);
    let mut upto = 0u64;
    loop {
        let target = sh.table().contiguous_written();
        if target > upto {
            let to = target.min(upto + (64 << 20));
            let part = sh.part.clone();
            let permit = storage::io_gate::read().await;
            let r =
                tokio::task::spawn_blocking(move || part.hash_range(&mut h, upto, to).map(|()| h))
                    .await;
            drop(permit);
            h = r.ok()?.ok()?;
            upto = to;
            continue;
        }
        if upto >= sh.total {
            return Some((h, upto));
        }
        // Wake on the next write. It used to poll every 500 ms, which kept the
        // hash behind the download and made `finish` wait up to half a second for
        // the last step. The timeout is only a fallback.
        let _ = timeout(Duration::from_millis(500), sh.written.notified()).await;
    }
}

/// Coordinator tick: progress is published at this rate (5 times a second).
const PROGRESS_TICK: Duration = Duration::from_millis(200);

/// Bytes per second one connection is worth under a speed limit: more connections
/// than `limit / this` only add overhead.
const LIMITED_PER_CONN: u64 = 256 << 10;

/// The connection target, lowered while a speed limit is set.
fn limited_target(target: u32, limiter: &Limiter) -> u32 {
    match limiter.rate() {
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

fn estimates(workers: &HashMap<WorkerId, WorkerInfo>, latency: f64) -> Estimates {
    let now = Instant::now();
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

fn choose_endpoint(eps: &mut [Endpoint], now: Instant, primary: usize) -> usize {
    let healthy = |e: &Endpoint| e.quarantined_until.is_none_or(|t| t <= now);
    eps.iter()
        .enumerate()
        .filter(|(_, e)| healthy(e))
        .min_by_key(|(i, e)| (e.live, *i))
        .map_or(primary, |(i, _)| i)
}

#[allow(clippy::too_many_arguments)]
fn spawn_worker(
    w: WorkerId,
    ep: usize,
    endpoints: &mut [Endpoint],
    conn: Option<HttpConn>,
    active: Option<Active>,
    sh: &Arc<Shared>,
    ev: &mpsc::Sender<Ev>,
    workers: &mut HashMap<WorkerId, WorkerInfo>,
) {
    let bytes = Arc::new(AtomicU64::new(0));
    endpoints[ep].live += 1;
    workers.insert(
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
    let addr = endpoints[ep].addr;
    let sh = sh.clone();
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = worker(w, addr, conn, active, &sh, &ev, &bytes).await;
        match r {
            Ok(()) => {}
            Err(WorkerEnd::Fault(fault)) => {
                let _ = ev.send(Ev::Fault { w, fault }).await;
            }
            Err(WorkerEnd::Fatal(err)) => {
                let _ = ev.send(Ev::Fatal { err }).await;
            }
        }
        let _ = ev.send(Ev::Exited { w }).await;
    });
}

/// A worker's write buffer: one contiguous run of claimed bytes.
struct Buffer {
    off: u64,
    data: Vec<u8>,
    since: Option<Instant>,
    cap: usize,
}

const FLUSH_AGE: Duration = Duration::from_secs(2);

impl Buffer {
    fn new(cap: usize) -> Self {
        Self {
            off: 0,
            data: Vec::with_capacity(cap),
            since: None,
            cap,
        }
    }

    fn end(&self) -> u64 {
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
async fn worker(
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

/// Journal commit, always in this order: snapshot, `sync_data`, commit, mark
/// durable. The order is what makes a crash safe: the journal never counts bytes
/// that aren't on disk yet.
async fn commit(
    sh: &Shared,
    journal: &Arc<dyn Journal>,
    rec: &mut JournalRecord,
    state: RecordState,
) -> Result<(), DownloadError> {
    let snap = sh.table().snapshot();
    let part = sh.part.clone();
    let permit = storage::io_gate::sync().await;
    blocking(move || part.sync_data()).await?;
    drop(permit);
    rec.state = state;
    rec.segments = SegmentTable::coalesce(&snap);
    journal_commit(journal, rec).await?;
    let mut t = sh.table();
    t.mark_durable(&snap);
    t.compact();
    Ok(())
}

// ---------------------------------------------------------------------------
// blocking helpers

/// Lower each segment's durable mark to what a part file `len` bytes long can
/// hold; returns the bytes no longer counted as downloaded.
fn clamp_to_file(segs: &mut [crate::alloc::SegSnap], len: u64) -> u64 {
    let mut lost = 0;
    for s in segs {
        let keep = s.mark.min(len.max(s.start));
        lost += s.mark - keep;
        s.mark = keep;
    }
    lost
}

async fn blocking<T, F>(f: F) -> Result<T, DownloadError>
where
    F: FnOnce() -> io::Result<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| DownloadError::Io(io::Error::other(e.to_string())))?
        .map_err(DownloadError::Io)
}

async fn journal_load(
    j: &Arc<dyn Journal>,
    key: &str,
) -> Result<Option<JournalRecord>, DownloadError> {
    let (j, key) = (j.clone(), key.to_string());
    tokio::task::spawn_blocking(move || j.load(&key))
        .await
        .map_err(|e| DownloadError::Io(io::Error::other(e.to_string())))?
        .map_err(DownloadError::from)
}

async fn journal_commit(j: &Arc<dyn Journal>, rec: &JournalRecord) -> Result<(), DownloadError> {
    let (j, rec) = (j.clone(), rec.clone());
    tokio::task::spawn_blocking(move || j.commit(&rec))
        .await
        .map_err(|e| DownloadError::Io(io::Error::other(e.to_string())))?
        .map_err(DownloadError::from)
}

async fn journal_remove(j: &Arc<dyn Journal>, key: &str) -> Result<(), DownloadError> {
    let (j, key) = (j.clone(), key.to_string());
    tokio::task::spawn_blocking(move || j.remove(&key))
        .await
        .map_err(|e| DownloadError::Io(io::Error::other(e.to_string())))?
        .map_err(DownloadError::from)
}

fn host_key(url: &Url) -> String {
    format!(
        "{}:{}",
        url.host_str().unwrap_or(""),
        url.port_or_known_default().unwrap_or(0)
    )
}

async fn journal_host_cap(j: &Arc<dyn Journal>, host: &str) -> Option<u32> {
    let (j, host) = (j.clone(), host.to_string());
    tokio::task::spawn_blocking(move || j.host_cap(&host))
        .await
        .ok()?
        .ok()?
}

/// Best effort: losing a learned cap only costs one throttled start.
async fn remember_host(j: &Arc<dyn Journal>, host: &str, learned: CapUpdate) {
    let cap = match learned {
        CapUpdate::Keep => return,
        CapUpdate::Set(n) => Some(n),
        CapUpdate::Clear => None,
    };
    let (j, host) = (j.clone(), host.to_string());
    let r = tokio::task::spawn_blocking(move || j.set_host_cap(&host, cap)).await;
    if let Ok(Err(e)) = r {
        warn!(%e, "could not store the learned connection cap");
    }
}

/// Result of a synchronization check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteState {
    Unchanged,
    /// The resource differs from the recorded identity (reason for logs/UI).
    Changed(String),
}

/// Has the resource changed since `known` was recorded? One small conditional request
/// (`If-None-Match` / `If-Modified-Since`, `Range: bytes=0-0`): 304 means unchanged,
/// otherwise size and validators are compared (used by sync queues).
pub async fn check_remote(
    url: &Url,
    headers: &[(String, String)],
    known: &Identity,
    policy: &Policy,
) -> Result<RemoteState, DownloadError> {
    let transport = HttpTransport::new(policy.http.clone())?.with_limiter(policy.limiter.clone());
    let req = DownloadRequest {
        key: String::new(),
        url: url.clone(),
        dest_dir: PathBuf::new(),
        file_name: None,
        headers: headers.to_vec(),
        expected_digest: None,
    };
    let mut h = base_headers(&req, policy);
    h.insert(header::RANGE, HeaderValue::from_static("bytes=0-0"));
    if let Some(e) = known
        .etag
        .as_ref()
        .and_then(|e| HeaderValue::from_str(&e.header_value()).ok())
    {
        h.insert(header::IF_NONE_MATCH, e);
    }
    if let Some(lm) = known
        .last_modified
        .as_ref()
        .and_then(|v| HeaderValue::from_str(v).ok())
    {
        h.insert(header::IF_MODIFIED_SINCE, lm);
    }
    let mut opened = open(&transport, url, &h, policy.max_redirects).await?;
    opened.conn.abandon();
    let status = opened.head.status;
    if status == StatusCode::NOT_MODIFIED {
        return Ok(RemoteState::Unchanged);
    }
    if !status.is_success() {
        return Err(status_error(status));
    }
    let now = Identity::from_response(status, &opened.head.headers);
    Ok(match known.compare(&now, false) {
        IdentityDiff::SizeChanged => RemoteState::Changed("size changed".into()),
        IdentityDiff::ValidatorChanged => RemoteState::Changed("validators changed".into()),
        // Weak or missing validators and the same size: we can't tell cheaply. Treat as
        // changed only when the server gave us nothing to compare.
        IdentityDiff::NeedsSample if known.etag.is_none() && known.last_modified.is_none() => {
            RemoteState::Changed("no validators; size alone can't prove sameness".into())
        }
        IdentityDiff::Same | IdentityDiff::NeedsSample => RemoteState::Unchanged,
    })
}

/// A stable key for CLI downloads: destination directory + URL (+ explicit name).
pub fn cli_key(dest_dir: &Path, url: &Url, file_name: Option<&str>) -> String {
    let dir = std::fs::canonicalize(dest_dir).unwrap_or_else(|_| dest_dir.to_path_buf());
    format!("cli|{}|{}|{}", dir.display(), url, file_name.unwrap_or(""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_at_cap_or_learned_and_backs_off() {
        let t0 = Instant::now();
        assert_eq!(Ramp::new(16, None, true, t0, 0).target, 16);
        assert_eq!(Ramp::new(16, Some(4), true, t0, 0).target, 4);
        assert_eq!(Ramp::new(16, Some(40), true, t0, 0).target, 16);
        let mut r = Ramp::new(16, None, true, t0, 0);
        r.throttle(16, t0);
        assert_eq!((r.target, r.cap), (15, 15));
        r.throttle(4, t0);
        assert_eq!((r.target, r.cap), (3, 3));
        assert_eq!(r.learned(true, None), CapUpdate::Set(3));
    }

    #[test]
    fn probes_upward_from_a_learned_cap_and_keeps_gains() {
        let t0 = Instant::now();
        let mut r = Ramp::new(16, Some(4), true, t0, 0);
        let mut now = t0;
        let mut claimed = 0u64;
        // Throughput scales linearly with connections (per-connection throttle).
        for _ in 0..120 {
            now += Duration::from_secs(2);
            claimed += 2 * 1_000_000 * u64::from(r.target);
            r.tick(now, claimed, r.target, 0.05);
        }
        assert!(r.target > 4, "never probed up: {}", r.target);
        // A clean finish from a learned host earns one more slot next time.
        assert_eq!(r.learned(true, Some(4)), CapUpdate::Set(5));
        assert_eq!(r.learned(true, Some(15)), CapUpdate::Clear);
    }

    #[test]
    fn fixed_mode_never_moves() {
        let t0 = Instant::now();
        let mut r = Ramp::new(8, Some(2), false, t0, 0);
        assert_eq!(r.target, 8);
        r.tick(t0 + Duration::from_secs(100), 1, 8, 0.1);
        assert_eq!(r.target, 8);
    }

    #[test]
    fn jitter_bounds() {
        let mut j = Jitter::new();
        for _ in 0..1000 {
            assert!(j.upto(Duration::from_millis(100)) < Duration::from_millis(100));
        }
    }
}
