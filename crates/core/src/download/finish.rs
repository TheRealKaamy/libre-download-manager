//! The end of a download: check the checksum and give the part file its
//! final name.

use std::sync::Arc;

use tokio::sync::watch;
use tracing::info;

use super::checksum::{HashState, hash_algo};
use super::journal_io::{blocking, journal_commit};
use super::{Completed, DownloadError, DownloadView, Outcome, Phase, Policy};
use crate::alloc::SegSnap;
use crate::journal::{Journal, JournalRecord, RecordState};
use crate::proto::{self, DigestAlgo, Hasher};
use crate::storage::{self, PartFile};

pub(super) async fn finish(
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
