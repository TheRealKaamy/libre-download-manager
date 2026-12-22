//! Checksums the user pastes (MD5, SHA-1, SHA-256, SHA-512). The engine checks the
//! file before it gets its final name; a checksum added or changed later is
//! checked here, on the finished file.

use std::path::PathBuf;
use std::sync::Arc;

use ldm_catalog::queues::ItemStatus as CatStatus;
use ldm_core::proto::{Hasher, parse_checksum, parse_stored_checksum, stored_checksum};
use ldm_ipc::api::{ErrorCode, ItemId, NoticeLevel};
use tracing::{info, warn};

use crate::ctx::{ApiResult, err};
use crate::host::Host;

/// The stored form of a pasted checksum; empty text is none.
pub(crate) fn checksum_arg(text: &str) -> ApiResult<Option<String>> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    parse_checksum(text)
        .map(|(a, v)| Some(stored_checksum(a, &v)))
        .ok_or_else(|| {
            err(
                ErrorCode::InvalidRequest,
                "this isn't a checksum: paste an MD5, SHA-1, SHA-256 or SHA-512 value",
            )
        })
}

impl Host {
    /// Set or clear a download's checksum; a finished file is checked at once.
    pub(crate) async fn set_checksum(self: &Arc<Self>, id: ItemId, text: &str) -> ApiResult<()> {
        let c = checksum_arg(text)?;
        let it = self.ctx.item(id).await?;
        if it.checksum == c {
            return Ok(());
        }
        let stored = c.clone();
        self.ctx
            .call(move |cat| cat.set_item_checksum(id, stored.as_deref()))
            .await?;
        if c.is_some() && it.status == CatStatus::Completed {
            self.verify_finished(id);
        }
        Ok(())
    }

    /// The download finished but its checksum wasn't checked (it changed during
    /// the download): check it now.
    pub(crate) async fn check_after_finish(self: &Arc<Self>, id: ItemId) {
        if let Ok(it) = self.ctx.item(id).await
            && it.checksum.is_some()
            && it.verified.is_none()
        {
            self.verify_finished(id);
        }
    }

    /// Hash the finished file in the background and record whether it matches.
    pub(crate) fn verify_finished(self: &Arc<Self>, id: ItemId) {
        let me = self.clone();
        tokio::spawn(async move { me.verify(id).await });
    }

    async fn verify(&self, id: ItemId) {
        let Some(view) = self.item_view(id).await.ok().flatten() else {
            return;
        };
        let (Some(path), Some((algo, want))) = (
            view.path.as_ref().map(PathBuf::from),
            view.checksum.as_deref().and_then(parse_stored_checksum),
        ) else {
            return;
        };
        let permit = ldm_core::storage::io_gate::read().await;
        let got = tokio::task::spawn_blocking(move || {
            let mut h = Hasher::new(algo);
            ldm_core::storage::hash_file(&path, &mut h).map(|()| h.finalize())
        })
        .await;
        drop(permit);
        let got = match got {
            Ok(Ok(g)) => g,
            Ok(Err(e)) => {
                warn!(item = %id, %e, "could not read the file to check it");
                self.ctx.notice(
                    NoticeLevel::Error,
                    format!("Couldn't check {}: {e}", view.name),
                    Some(id),
                );
                return;
            }
            Err(_) => return,
        };
        let ok = got == want;
        // The checksum may have changed while we were reading.
        let expected = view.checksum.clone();
        let recorded = self
            .ctx
            .call(move |c| {
                if c.item(id)?.and_then(|it| it.checksum) != expected {
                    return Ok(false);
                }
                c.set_item_verified(id, Some(ok))?;
                Ok(true)
            })
            .await;
        match recorded {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => warn!(item = %id, %e, "could not record the checksum result"),
        }
        info!(item = %id, ok, algo = algo.name(), "checked the finished file");
        self.emit_item(id).await;
        let text = if ok {
            format!("{} matches the checksum.", view.name)
        } else {
            format!("{} doesn't match the checksum.", view.name)
        };
        let level = if ok {
            NoticeLevel::Info
        } else {
            NoticeLevel::Error
        };
        self.ctx.notice(level, text, Some(id));
    }
}
