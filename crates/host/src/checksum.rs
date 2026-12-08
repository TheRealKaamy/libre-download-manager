//! Checksums the user pastes (MD5, SHA-1, SHA-256, SHA-512). The engine checks the
//! file before it gets its final name; a checksum added or changed later is
//! checked here, on the finished file.

use std::path::PathBuf;
use std::sync::Arc;

use rdm_catalog::queues::ItemStatus as CatStatus;
use rdm_core::proto::{Hasher, parse_checksum, parse_stored_checksum, stored_checksum};
use rdm_ipc::api::{ErrorCode, Event, ItemId, NoticeLevel};
use tracing::{info, warn};

use crate::host::{ApiResult, Host, err};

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
    pub(crate) fn set_checksum(self: &Arc<Self>, id: ItemId, text: &str) -> ApiResult<()> {
        let c = checksum_arg(text)?;
        let it = self.item(id)?;
        if it.checksum == c {
            return Ok(());
        }
        self.catalog()
            .set_item_checksum(id, c.as_deref())
            .map_err(crate::host::internal)?;
        if c.is_some() && it.status == CatStatus::Completed {
            self.verify_finished(id);
        }
        Ok(())
    }

    /// The download finished but its checksum wasn't checked (it changed during
    /// the download): check it now.
    pub(crate) fn check_after_finish(self: &Arc<Self>, id: ItemId) {
        if let Ok(Some(it)) = self.catalog().item(id)
            && it.checksum.is_some()
            && it.verified.is_none()
        {
            self.verify_finished(id);
        }
    }

    /// Hash the finished file and record whether it matches.
    pub(crate) fn verify_finished(self: &Arc<Self>, id: ItemId) {
        let me = self.clone();
        tokio::spawn(async move {
            let Some(view) = me.item_view(id).ok().flatten() else {
                return;
            };
            let (Some(path), Some((algo, want))) = (
                view.path.map(PathBuf::from),
                view.checksum.as_deref().and_then(parse_stored_checksum),
            ) else {
                return;
            };
            let permit = rdm_core::storage::io_gate::read().await;
            let p = path.clone();
            let got = tokio::task::spawn_blocking(move || {
                let mut h = Hasher::new(algo);
                rdm_core::storage::hash_file(&p, &mut h).map(|()| h.finalize())
            })
            .await;
            drop(permit);
            let got = match got {
                Ok(Ok(g)) => g,
                Ok(Err(e)) => {
                    warn!(item = %id, %e, "could not read the file to check it");
                    me.emit(Event::Notice {
                        level: NoticeLevel::Error,
                        text: format!("Couldn't check {}: {e}", view.name),
                        item: Some(id),
                    });
                    return;
                }
                Err(_) => return,
            };
            // The checksum may have changed while we were reading.
            let still = me
                .catalog()
                .item(id)
                .ok()
                .flatten()
                .and_then(|it| it.checksum)
                == view.checksum;
            if !still {
                return;
            }
            let ok = got == want;
            info!(
                item = %id,
                ok,
                algo = algo.name(),
                "checked the finished file"
            );
            if let Err(e) = me.catalog().set_item_verified(id, Some(ok)) {
                warn!(item = %id, %e, "could not record the checksum result");
            }
            me.emit_item(id);
            me.emit(Event::Notice {
                level: if ok {
                    NoticeLevel::Info
                } else {
                    NoticeLevel::Error
                },
                text: if ok {
                    format!("{} matches the checksum.", view.name)
                } else {
                    format!("{} doesn't match the checksum.", view.name)
                },
                item: Some(id),
            });
        });
    }
}
