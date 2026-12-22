//! One download, from the first request to the finished file.
//!
//! [`run`] drives a download until it is complete or cleanly paused, and tries
//! again when an attempt fails. Each step has its own module:
//!
//! - `probe`: the first request (name, size, identity)
//! - `fresh` and `resume`: start from nothing, or check the saved state first
//! - `engine`: the transfer over many connections; `worker`: one connection
//! - `checksum` and `finish`: check the finished file and give it its name
//! - `journal_io`: save progress in a crash safe order

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::sleep;
use tracing::{debug, info, warn};
use url::Url;

use crate::alloc::{AllocConfig, WorkerId};
use crate::journal::{Journal, JournalError, JournalRecord, RecordState};
use crate::limit::Limiter;
use crate::proto::{DigestAlgo, ExpectedDigest};
use crate::storage;
use crate::transport::{HttpConfig, HttpConn, HttpTransport, ResponseHead, TransportError};
use engine::Jitter;
use fresh::fresh;
use journal_io::{journal_commit, journal_load, journal_remove};
use resume::{is_fully_durable, resume};
use worker::until_stopped;

mod checksum;
mod engine;
mod finish;
mod fresh;
mod journal_io;
mod probe;
mod resume;
mod small;
mod worker;

pub use probe::{ProbeInfo, RemoteState, check_remote, probe};
pub use small::fetch_small;

/// Size of the sample of saved bytes that a resume asks for again, to check
/// the file is still the same.
pub const SAMPLE_BYTES: u64 = 64 << 10;

/// What to download.
#[derive(Debug, Clone)]
pub struct DownloadRequest {
    /// Stable journal key (the host uses its download id; the CLI derives one).
    pub key: String,
    /// Where to download from.
    pub url: Url,
    /// The folder to save into.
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
    /// How the file is split between connections.
    pub alloc: AllocConfig,
    /// After a range is done, read the rest of the response (to keep the
    /// connection) only if at most this many bytes are left.
    pub drain_max: u64,
    /// How often the progress is made durable and written to the journal.
    pub commit_interval: Duration,
    /// A connection that receives nothing for this long is dropped.
    pub stall_timeout: Duration,
    /// On resume, don't treat a changed Last-Modified alone as a changed file.
    pub ignore_mtime: bool,
    /// The most redirects to follow.
    pub max_redirects: u32,
    /// Attempts in a row that save no new bytes before giving up. An attempt
    /// that saved new bytes starts the count again. "New" means past the most
    /// this file ever had: a server that can't resume starts over after each
    /// break, and only getting further than before counts. When the saved
    /// bytes are dropped for another reason (the file changed, the part file
    /// is gone), the count of the old bytes is dropped with them.
    pub max_attempts: u32,
    /// The wait after the first failed attempt. It doubles after each further
    /// failure, up to 15 s (so 1, 2, 4, 8, 15, 15 s with the default).
    pub retry_delay: Duration,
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
    /// The User-Agent to send when the request headers have none.
    pub user_agent: String,
    /// Write buffer size per connection, bytes (at least 64 KiB).
    pub buffer_size: usize,
    /// Compute SHA-256 even without an expected digest (costs a full read on huge
    /// files unless the hash frontier keeps up during the download).
    pub compute_sha256: bool,
    /// When the server's headers carry no checksum, look for a checksum file next
    /// to the download (`name.sha256`, `name.sha512`, `name.md5`, `SHA256SUMS`,
    /// `SHA512SUMS`): a few small extra requests, so off by default.
    pub checksum_files: bool,
    /// Connection settings.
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
            max_attempts: 8,
            retry_delay: Duration::from_secs(1),
            restart_if_changed: false,
            trust_sample: false,
            overwrite: false,
            user_agent: concat!("LDM/", env!("CARGO_PKG_VERSION")).to_string(),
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
    /// The file is complete and in place.
    Completed(Completed),
    /// Stopped on request; resumable from the journal.
    Paused {
        /// Bytes safely on disk.
        durable: u64,
        /// The size, when known.
        total: Option<u64>,
    },
}

/// A finished download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completed {
    /// Where the file is now.
    pub path: PathBuf,
    /// Its size.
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
    /// The file changed on the server since the download started (the reason).
    #[error(
        "the file on the server has changed ({0}); restart the download or refresh its address"
    )]
    FileChanged(String),
    /// The server can't resume and starting over wasn't allowed (the reason).
    #[error("the server can't resume this download ({0}); restart it explicitly")]
    NotResumable(String),
    /// 403, 404 or 410: the link is gone or expired.
    #[error("the link is gone or has expired (HTTP {0}); refresh the download address")]
    Gone(u16),
    /// 401 or 407: the server wants a login.
    #[error("the server requires authentication (HTTP {0})")]
    Auth(u16),
    /// Any other HTTP error status.
    #[error("the server answered HTTP {0}")]
    Http(u16),
    /// The server broke the HTTP rules (what it did).
    #[error("protocol error: {0}")]
    Protocol(String),
    /// More redirects than `Policy::max_redirects`.
    #[error("too many redirects")]
    Redirects,
    /// Resolving, connecting or the connection failed.
    #[error(transparent)]
    Transport(#[from] TransportError),
    /// Reading or writing the file failed.
    #[error("disk error: {0}")]
    Io(#[from] io::Error),
    /// The journal failed.
    #[error(transparent)]
    Journal(#[from] JournalError),
    /// The finished file doesn't match the expected checksum.
    #[error("the file doesn't match the checksum ({algo} expected {expected}, got {actual})")]
    Integrity {
        /// The algorithm's name.
        algo: &'static str,
        /// The expected checksum, hex.
        expected: String,
        /// The file's checksum, hex.
        actual: String,
    },
    /// No connection made progress for too long (the details).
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
    /// Every try in a row failed without saving new bytes.
    #[error("giving up after {attempts} attempts: {last}")]
    RetriesExhausted {
        /// How many tries.
        attempts: u32,
        /// The last error.
        last: String,
    },
    /// The disk filled up mid-download; `run` waits for space and resumes.
    #[error("the disk is full: {0}")]
    DiskFull(String),
    /// Not enough free space to start (or the volume would be left nearly full).
    #[error("{0}")]
    NotEnoughSpace(String),
    /// The file system can't hold a file this big (the details).
    #[error(
        "the destination filesystem can't hold a file this large (FAT32, for example, is limited to 4 GiB): {0}"
    )]
    FileTooLarge(String),
    /// The folder is read-only or the user may not write there.
    #[error(
        "can't save in {dir}: the folder is read-only or you don't have permission to write there; choose another folder"
    )]
    NotWritable {
        /// The folder.
        dir: String,
    },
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
    /// Asking the server about the file.
    #[default]
    Probing,
    /// Receiving data.
    Downloading,
    /// Checking the file and moving it into place.
    Finalizing,
    /// Done.
    Completed,
    /// Stopped on request.
    Paused,
    /// Waiting before the next try.
    Retrying,
    /// Disk full: waiting for free space, then resuming automatically.
    WaitingForSpace,
}

/// Progress for the UI. Sent at most 5 times a second, and only while running.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DownloadView {
    /// What the download is doing.
    pub phase: Phase,
    /// The file name, once known.
    pub file_name: Option<String>,
    /// The size, once known.
    pub total: Option<u64>,
    /// Bytes received.
    pub received: u64,
    /// Bytes safely on disk.
    pub durable: u64,
    /// Bytes per second.
    pub speed: f64,
    /// Time left at the current speed.
    pub eta: Option<Duration>,
    /// The server allows resuming.
    pub resumable: bool,
    /// Connections transferring now.
    pub live: u32,
    /// Connections the download aims for now.
    pub target: u32,
    /// The most connections allowed (1 when the server can't resume).
    pub cap: u32,
    /// The try this run is on.
    pub attempt: u32,
    /// The parts of the file.
    pub segments: Vec<SegmentView>,
    /// The open connections.
    pub connections: Vec<ConnView>,
}

/// One part of the file, `[start, end)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentView {
    /// First byte.
    pub start: u64,
    /// One past the last byte.
    pub end: u64,
    /// Received up to here.
    pub cursor: u64,
    /// Safely on disk up to here.
    pub durable: u64,
    /// The connections writing it (two near the end, when they race).
    pub claimers: Vec<WorkerId>,
}

impl From<&crate::alloc::Segment> for SegmentView {
    fn from(s: &crate::alloc::Segment) -> Self {
        Self {
            start: s.start,
            end: s.end,
            cursor: s.cursor,
            durable: s.durable,
            claimers: s.claimers.clone(),
        }
    }
}

/// One open connection.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnView {
    /// Its number within the download.
    pub id: WorkerId,
    /// The server's address.
    pub peer: SocketAddr,
    /// Bytes it received.
    pub bytes: u64,
    /// Bytes per second.
    pub speed: f64,
}

/// Starting over because the file changed, at most this many times in one
/// run: a file that changes on every try can't be downloaded.
const MAX_CHANGE_RESTARTS: u32 = 3;

/// How the attempts of one run started over, kept across them.
#[derive(Debug, Default)]
struct StartOver {
    /// Restarts from zero because the file changed (with the user's consent).
    changed: u32,
    /// The last attempt dropped the bytes saved before it for a new start,
    /// other than a server that can't resume (that is the same file again):
    /// progress counts from zero.
    dropped: bool,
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
    // The most bytes ever saved of this file: a failed attempt that went past
    // it made progress.
    let mut best = durable_bytes(&journal, &req.key).await?;
    let mut over = StartOver::default();
    loop {
        attempt += 1;
        progress.send_modify(|v| v.attempt = attempt);
        let r = attempt_once(
            &req,
            &policy,
            &journal,
            &transport,
            &progress,
            stop.clone(),
            &mut over,
        )
        .await;
        if std::mem::take(&mut over.dropped) {
            best = 0;
        }
        // A journal that can't be read here doesn't replace the attempt's own
        // error: the failure just counts as one without progress.
        if matches!(&r, Err(e) if e.is_transient())
            && let Ok(durable) = durable_bytes(&journal, &req.key).await
            && durable > best
        {
            // Not stuck: this failure doesn't count toward giving up, and
            // the next wait is short again.
            best = durable;
            attempt = 0;
        }
        match r {
            // A signed redirect target may expire mid-download: resume re-resolves the
            // ORIGINAL URL, so try that once before reporting the link as gone.
            Err(DownloadError::Gone(code)) if !*stop.borrow() && re_resolves < 20 => {
                let durable = durable_bytes(&journal, &req.key).await?;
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
                let delay = rng.backoff(attempt.saturating_sub(1), policy.retry_delay);
                warn!(%e, attempt, ?delay, "download attempt failed; retrying");
                progress.send_modify(|v| v.phase = Phase::Retrying);
                let mut s = stop.clone();
                tokio::select! {
                    () = sleep(delay) => {}
                    () = until_stopped(&mut s) => {}
                }
                if *stop.borrow() {
                    return paused(&journal, &req.key).await;
                }
            }
            // The file changed on the server mid-download and the user agreed to
            // start over: the next attempt's resume check sees the change and
            // restarts from zero (as it does for a change found on resume).
            Err(DownloadError::FileChanged(why))
                if policy.restart_if_changed
                    && attempt < policy.max_attempts
                    && over.changed < MAX_CHANGE_RESTARTS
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
                    return paused(&journal, &req.key).await;
                }
            }
            // The user asked to stop while the attempt was failing (a connect that
            // timed out, a full disk): that's a pause, not a failed download.
            Err(e)
                if *stop.borrow()
                    && (e.is_transient() || matches!(e, DownloadError::DiskFull(_))) =>
            {
                debug!(%e, "attempt failed while stopping; pausing");
                return paused(&journal, &req.key).await;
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

/// The outcome of a run that stopped on request: what the journal holds.
async fn paused(journal: &Arc<dyn Journal>, key: &str) -> Result<Outcome, DownloadError> {
    let rec = journal_load(journal, key).await?;
    Ok(Outcome::Paused {
        durable: rec.as_ref().map_or(0, JournalRecord::durable_bytes),
        total: rec.and_then(|r| r.identity.total),
    })
}

/// Bytes the journal holds as saved for `key` (0 without a record).
async fn durable_bytes(journal: &Arc<dyn Journal>, key: &str) -> Result<u64, DownloadError> {
    Ok(journal_load(journal, key)
        .await?
        .map_or(0, |r| r.durable_bytes()))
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

/// One try: resume what the journal has, or start over. `over` notes a start
/// from zero that drops saved bytes.
async fn attempt_once(
    req: &DownloadRequest,
    policy: &Policy,
    journal: &Arc<dyn Journal>,
    transport: &HttpTransport,
    progress: &watch::Sender<DownloadView>,
    stop: watch::Receiver<bool>,
    over: &mut StartOver,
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
                    req, policy, journal, transport, progress, stop, over,
                ))
                .await;
            }
            RecordState::Completed => {
                // The finished file was removed: start over.
                journal_remove(journal, &req.key).await?;
                over.dropped = true;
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
                        if policy.restart_if_changed && over.changed < MAX_CHANGE_RESTARTS =>
                    {
                        info!(%e, "restarting from zero with the user's consent");
                        if let Some(rec) = journal_load(journal, &req.key).await? {
                            storage::remove_owned_file(&rec.part_path)
                                .map_err(DownloadError::Io)?;
                        }
                        journal_remove(journal, &req.key).await?;
                        over.changed += 1;
                        over.dropped = true;
                    }
                    other => return other,
                }
            }
            _ => {
                // Journal without a part file: nothing to resume.
                journal_remove(journal, &req.key).await?;
                over.dropped = true;
            }
        }
    }
    fresh(req, policy, journal, transport, progress, stop).await
}

struct Opened {
    conn: HttpConn,
    head: ResponseHead,
    final_url: Url,
    addrs: Vec<SocketAddr>,
    latency: f64,
}
