//! Running the engine on one download from a test.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ldm_core::alloc::AllocConfig;
use ldm_core::download::{
    self, Completed, DownloadError, DownloadRequest, DownloadView, Outcome, Policy,
};
use ldm_core::journal::{Journal, MemJournal};
use ldm_core::proto::DigestAlgo;
use tokio::sync::watch;
use url::Url;

/// A policy for loopback tests: a fixed 8 connections, small segments, and
/// short timers, so faults show up within a second or two.
pub fn policy() -> Policy {
    Policy {
        max_connections: 8,
        adaptive: false,
        alloc: AllocConfig {
            min_segment: 256 << 10,
            min_gain: 0.1,
            endgame_max_bytes: 4 << 20,
            endgame_min_t: 0.5,
            align: 4096,
        },
        commit_interval: Duration::from_millis(200),
        stall_timeout: Duration::from_secs(2),
        max_attempts: 3,
        buffer_size: 256 << 10,
        ..Policy::default()
    }
}

/// A request for `url` into `dir`, keyed by both (as the journal sees it).
pub fn request(url: &str, dir: &Path) -> DownloadRequest {
    let url = Url::parse(url).unwrap();
    DownloadRequest {
        key: format!("{}|{url}", dir.display()),
        url,
        dest_dir: dir.to_path_buf(),
        file_name: None,
        headers: vec![],
        expected_digest: None,
    }
}

/// What a run gave back.
#[derive(Debug)]
pub struct Run {
    pub out: Result<Outcome, DownloadError>,
    /// The last progress the engine published.
    pub view: DownloadView,
    /// Largest `received - durable` seen: bytes held in memory or not yet synced.
    pub peak_ahead: u64,
}

impl Run {
    /// The finished download; fails the test if it didn't finish.
    pub fn completed(&self) -> &Completed {
        match &self.out {
            Ok(Outcome::Completed(c)) => c,
            other => panic!("expected completion, got {other:?}"),
        }
    }
}

/// One download, set up with builder calls and started with [`Fetch::run`].
pub struct Fetch {
    req: DownloadRequest,
    policy: Policy,
    journal: Arc<dyn Journal>,
    stop_after: Option<Duration>,
    stop_once_saved: Option<u64>,
    timeout: Duration,
}

impl std::fmt::Debug for Fetch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fetch")
            .field("req", &self.req)
            .field("stop_after", &self.stop_after)
            .field("stop_once_saved", &self.stop_once_saved)
            .finish_non_exhaustive()
    }
}

impl Fetch {
    /// `url` into `dir` with [`policy`] and a fresh in-memory journal.
    pub fn new(url: &str, dir: &Path) -> Self {
        Self {
            req: request(url, dir),
            policy: policy(),
            journal: Arc::new(MemJournal::default()),
            stop_after: None,
            stop_once_saved: None,
            timeout: Duration::from_secs(60),
        }
    }

    #[must_use]
    pub fn policy(mut self, p: Policy) -> Self {
        self.policy = p;
        self
    }

    /// A journal key of its own, instead of one made from the folder and the
    /// address (so the address can change between runs).
    #[must_use]
    pub fn key(mut self, k: &str) -> Self {
        self.req.key = k.into();
        self
    }

    /// Save under this name instead of the one the server suggests.
    #[must_use]
    pub fn file_name(mut self, n: &str) -> Self {
        self.req.file_name = Some(n.into());
        self
    }

    /// Share a journal between runs, to test resume.
    #[must_use]
    pub fn journal(mut self, j: Arc<dyn Journal>) -> Self {
        self.journal = j;
        self
    }

    /// Press Stop after this long.
    #[must_use]
    pub fn stop_after(mut self, d: Duration) -> Self {
        self.stop_after = Some(d);
        self
    }

    /// Press Stop once more than this many bytes are safely on disk. Unlike a
    /// stop after a set time, this also works on a slow machine.
    #[must_use]
    pub fn stop_once_saved(mut self, bytes: u64) -> Self {
        self.stop_once_saved = Some(bytes);
        self
    }

    /// The checksum the file must have. The algorithm goes by the digest's
    /// length (MD5, SHA-1, SHA-256, SHA-512).
    #[must_use]
    pub fn digest(mut self, v: Vec<u8>) -> Self {
        self.req.expected_digest = Some((DigestAlgo::for_len(v.len()).unwrap(), v));
        self
    }

    /// Fail the test if the run takes longer (default 60 seconds).
    #[must_use]
    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = d;
        self
    }

    pub async fn run(self) -> Run {
        let (ptx, mut prx) = watch::channel(DownloadView::default());
        let (stx, srx) = watch::channel(false);
        let saved_stop = self.stop_once_saved.map(|n| (n, stx.clone()));
        if let Some(d) = self.stop_after {
            tokio::spawn(async move {
                tokio::time::sleep(d).await;
                let _ = stx.send(true);
            });
        } else {
            // Keep the sender alive: a closed channel would read as "stop".
            std::mem::forget(stx);
        }
        let watcher = tokio::spawn(async move {
            let mut peak = 0u64;
            while prx.changed().await.is_ok() {
                let v = prx.borrow_and_update();
                peak = peak.max(v.received.saturating_sub(v.durable));
                if let Some((n, stop)) = &saved_stop
                    && v.durable > *n
                {
                    let _ = stop.send(true);
                }
            }
            (peak, prx.borrow().clone())
        });
        let out = tokio::time::timeout(
            self.timeout,
            download::run(self.req, self.policy, self.journal, ptx, srx),
        )
        .await
        .expect("download hung");
        let (peak_ahead, view) = watcher.await.unwrap();
        Run {
            out,
            view,
            peak_ahead,
        }
    }
}
