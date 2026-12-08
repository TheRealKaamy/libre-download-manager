//! Saving progress: commits in a crash safe order, journal calls off the
//! async threads, and the connection limit learned for each host.

use std::io;
use std::sync::Arc;

use tracing::warn;
use url::Url;

use super::DownloadError;
use super::engine::ramp::CapUpdate;
use super::worker::Shared;
use crate::alloc::SegmentTable;
use crate::journal::{Journal, JournalRecord, RecordState};
use crate::storage::{self};

/// Journal commit, always in this order: snapshot, `sync_data`, commit, mark
/// durable. The order is what makes a crash safe: the journal never counts bytes
/// that aren't on disk yet.
pub(super) async fn commit(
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
pub(super) fn clamp_to_file(segs: &mut [crate::alloc::SegSnap], len: u64) -> u64 {
    let mut lost = 0;
    for s in segs {
        let keep = s.mark.min(len.max(s.start));
        lost += s.mark - keep;
        s.mark = keep;
    }
    lost
}

pub(super) async fn blocking<T, F>(f: F) -> Result<T, DownloadError>
where
    F: FnOnce() -> io::Result<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| DownloadError::Io(io::Error::other(e.to_string())))?
        .map_err(DownloadError::Io)
}

pub(super) async fn journal_load(
    j: &Arc<dyn Journal>,
    key: &str,
) -> Result<Option<JournalRecord>, DownloadError> {
    let (j, key) = (j.clone(), key.to_string());
    tokio::task::spawn_blocking(move || j.load(&key))
        .await
        .map_err(|e| DownloadError::Io(io::Error::other(e.to_string())))?
        .map_err(DownloadError::from)
}

pub(super) async fn journal_commit(
    j: &Arc<dyn Journal>,
    rec: &JournalRecord,
) -> Result<(), DownloadError> {
    let (j, rec) = (j.clone(), rec.clone());
    tokio::task::spawn_blocking(move || j.commit(&rec))
        .await
        .map_err(|e| DownloadError::Io(io::Error::other(e.to_string())))?
        .map_err(DownloadError::from)
}

pub(super) async fn journal_remove(j: &Arc<dyn Journal>, key: &str) -> Result<(), DownloadError> {
    let (j, key) = (j.clone(), key.to_string());
    tokio::task::spawn_blocking(move || j.remove(&key))
        .await
        .map_err(|e| DownloadError::Io(io::Error::other(e.to_string())))?
        .map_err(DownloadError::from)
}

pub(super) fn host_key(url: &Url) -> String {
    format!(
        "{}:{}",
        url.host_str().unwrap_or(""),
        url.port_or_known_default().unwrap_or(0)
    )
}

pub(super) async fn journal_host_cap(j: &Arc<dyn Journal>, host: &str) -> Option<u32> {
    let (j, host) = (j.clone(), host.to_string());
    tokio::task::spawn_blocking(move || j.host_cap(&host))
        .await
        .ok()?
        .ok()?
}

/// Best effort: losing a learned cap only costs one throttled start.
pub(super) async fn remember_host(j: &Arc<dyn Journal>, host: &str, learned: CapUpdate) {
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
