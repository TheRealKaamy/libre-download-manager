//! Checksums: the one the user gave, one the server sends or keeps in a
//! checksum file next to the download, and hashing the file while it downloads.

use std::sync::Arc;
use std::time::Duration;

use http::{HeaderMap, StatusCode, header};
use tokio::time::timeout;
use tracing::info;
use url::Url;

use super::probe::{base_headers, open};
use super::worker::Shared;
use super::{DownloadRequest, Opened, Policy};
use crate::journal::JournalRecord;
use crate::proto::{self, DigestAlgo, DigestOrigin, ExpectedDigest, Hasher};
use crate::storage::{self};
use crate::transport::HttpTransport;

pub(super) fn user_digest(req: &DownloadRequest) -> Option<ExpectedDigest> {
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
pub(super) async fn expected_digest(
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

/// Running SHA-256 over the contiguous prefix `[0, n)`.
pub(super) type HashState = (Hasher, u64);

/// The algorithm to hash with: the expected digest's, else SHA-256 (for
/// `Policy::compute_sha256`).
pub(super) fn hash_algo(rec: &JournalRecord) -> DigestAlgo {
    rec.expected_digest
        .as_ref()
        .map_or(DigestAlgo::Sha256, |d| d.algo)
}

/// The hash-frontier task; aborted when dropped, so no engine exit (stall, commit
/// error, pause) leaves it polling with the part file open.
pub(super) struct Frontier(pub(super) Option<tokio::task::JoinHandle<Option<HashState>>>);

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
pub(super) async fn hash_frontier(sh: Arc<Shared>, algo: DigestAlgo) -> Option<HashState> {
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
