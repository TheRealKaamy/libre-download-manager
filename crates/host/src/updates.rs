//! Looking for a newer version of LDM.
//!
//! Each release has `update.json` and its minisign signature
//! `update.json.minisig` (the release workflow makes both). The host reads
//! them from [`UpdateSource::url`] once a day: right after it starts, or, if
//! it keeps running, when the next day begins. The day of the last check is
//! stored, so more starts on the same day don't check again; they show what
//! that check found. This needs "Look for a new version" to be on and the
//! network to be up. "Check for updates" in the Help menu always looks.
//!
//! A file whose signature doesn't match the built-in public key is ignored,
//! so only the holder of the release key can offer an update.

use std::sync::{Arc, PoisonError};
use std::time::Duration;

use jiff::civil::Date;
use ldm_core::download::{Policy, fetch_small};
use ldm_ipc::api::{ApiError, ErrorCode, Event, SettingsPatch, UpdateView};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};
use url::Url;

use crate::ctx::ApiResult;
use crate::host::Host;

/// The most `update.json` may hold.
const MAX_INFO: usize = 64 << 10;
/// The most a signature file may hold.
const MAX_SIG: usize = 4 << 10;

/// Where and how often to look for updates.
#[derive(Debug, Clone)]
pub struct UpdateSource {
    /// Where `update.json` is; its signature is the same address plus
    /// `.minisig`.
    pub url: Url,
    /// The minisign public key: the text of its `.pub` file.
    pub public_key: String,
    /// The running version.
    pub current: String,
    /// How often to see whether a check is due. Also the wait before trying
    /// again after a check failed or the network was down.
    pub poll: Duration,
}

/// The stored key of [`LastCheck`].
const LAST_CHECK_KEY: &str = "updates.last_check";

/// The last check that got an answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct LastCheck {
    /// The local date.
    day: Date,
    /// The newer version it found, also when the user skipped it.
    found: Option<UpdateView>,
}

/// The newest release, as `update.json` describes it.
#[derive(Debug)]
struct UpdateInfo {
    version: String,
    notes: String,
    summary: Vec<String>,
}

impl Host {
    /// Look for a newer version now. `manual`: also when checking is off or
    /// the version was skipped (Help > Check for updates).
    pub(crate) async fn check_updates(&self, manual: bool) -> ApiResult<Option<UpdateView>> {
        let Some(src) = &self.ctx.cfg.updates else {
            return Err(ApiError::new(
                ErrorCode::Unsupported,
                "This copy of LDM doesn't look for updates (its package manager updates it).",
            ));
        };
        let found = newest(&self.ctx.cfg.policy, src).await.map_err(|e| {
            ApiError::new(
                ErrorCode::Network,
                format!("Couldn't check for updates: {e}"),
            )
        })?;
        let last = LastCheck {
            day: today(),
            found: found.clone(),
        };
        if let Err(e) = self
            .ctx
            .call(move |c| c.set_setting(LAST_CHECK_KEY, &last))
            .await
        {
            warn!(%e, "couldn't store the day of the update check");
        }
        let skip = self.ctx.settings().await.skip_version;
        let offer = found.filter(|u| manual || u.version != skip);
        self.set_update(offer.clone());
        Ok(offer)
    }

    /// Don't offer `version` again.
    pub(crate) async fn skip_update(&self, version: String) -> ApiResult<()> {
        let patch = SettingsPatch {
            skip_version: Some(version.clone()),
            ..SettingsPatch::default()
        };
        self.update_settings(patch).await?;
        if self.update().is_some_and(|u| u.version == version) {
            self.set_update(None);
        }
        Ok(())
    }

    /// The newer version found last, if any.
    pub(crate) fn update(&self) -> Option<UpdateView> {
        self.app
            .update
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_update(&self, update: Option<UpdateView>) {
        let mut current = self
            .app
            .update
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *current == update {
            return;
        }
        current.clone_from(&update);
        drop(current);
        if let Some(u) = update {
            info!(version = %u.version, "a newer version of LDM is out");
            self.ctx.emit(Event::UpdateAvailable(u));
        }
    }
}

fn today() -> Date {
    jiff::Zoned::now().date()
}

/// Look for updates once a day, the first time right away, while allowed.
pub(crate) async fn check_daily(host: Arc<Host>) {
    let Some(src) = host.ctx.cfg.updates.clone() else {
        return;
    };
    // Unreadable or missing: a check is due.
    let mut last = host
        .ctx
        .call(|c| c.setting::<LastCheck>(LAST_CHECK_KEY))
        .await
        .unwrap_or_default();
    // What an earlier start found today, unless this copy is that version now.
    let settings = host.ctx.settings().await;
    if let Some(l) = &last
        && l.day == today()
        && settings.check_updates
    {
        let found = l.found.clone();
        host.set_update(
            found.filter(|u| {
                is_newer(&u.version, &src.current) && u.version != settings.skip_version
            }),
        );
    }
    loop {
        if host.is_quitting() {
            return;
        }
        let due = last.as_ref().is_none_or(|l| l.day != today());
        if due && host.ctx.settings().await.check_updates && !host.is_offline() {
            match host.check_updates(false).await {
                Ok(found) => debug!(?found, "looked for updates"),
                Err(e) => info!(%e, "couldn't look for updates"),
            }
        }
        tokio::time::sleep(src.poll).await;
        // A check by hand counts for the day too.
        last = host
            .ctx
            .call(|c| c.setting::<LastCheck>(LAST_CHECK_KEY))
            .await
            .unwrap_or_default();
    }
}

/// The newest release, when it is newer than this one and its signature
/// is right.
async fn newest(policy: &Policy, src: &UpdateSource) -> Result<Option<UpdateView>, String> {
    let body = fetch_small(policy, &src.url, MAX_INFO)
        .await
        .map_err(|e| e.to_string())?;
    let mut sig_url = src.url.clone();
    sig_url.set_path(&format!("{}.minisig", src.url.path()));
    let sig = fetch_small(policy, &sig_url, MAX_SIG)
        .await
        .map_err(|e| format!("the signature: {e}"))?;
    let info = read_signed(&body, &sig, &src.public_key)?;
    if !is_newer(&info.version, &src.current) {
        return Ok(None);
    }
    let notes = src
        .url
        .join(&info.notes)
        .ok()
        .filter(|u| matches!(u.scheme(), "https" | "http"))
        .ok_or("the release notes address isn't a web address")?;
    Ok(Some(UpdateView {
        version: info.version,
        summary: info.summary,
        notes: notes.to_string(),
        can_install: false,
    }))
}

/// `update.json` read, once its signature matched `public_key`.
fn read_signed(body: &[u8], sig: &[u8], public_key: &str) -> Result<UpdateInfo, String> {
    let key = minisign_verify::PublicKey::decode(public_key.trim())
        .map_err(|e| format!("the built-in key: {e}"))?;
    let sig = std::str::from_utf8(sig).map_err(|_| "the signature isn't text")?;
    let sig = minisign_verify::Signature::decode(sig.trim())
        .map_err(|e| format!("the signature: {e}"))?;
    key.verify(body, &sig, false)
        .map_err(|_| "the signature doesn't match: ignored")?;
    let v: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| format!("reading update.json: {e}"))?;
    let text = |k: &str| v[k].as_str().map(str::to_string);
    Ok(UpdateInfo {
        version: text("version").ok_or("update.json has no version")?,
        notes: text("notes").ok_or("update.json has no release notes address")?,
        summary: v["summary"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l.as_str().map(str::to_string))
            .collect(),
    })
}

/// `candidate` is a later release than `current`. Only plain `x.y.z`
/// versions count: test builds (`0.15.0-rc1`) are never offered.
fn is_newer(candidate: &str, current: &str) -> bool {
    let parse = |v: &str| -> Option<(u64, u64, u64)> {
        let mut parts = v.trim().split('.').map(|p| p.parse::<u64>().ok());
        let version = (parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(version)
    };
    match (parse(candidate), parse(current)) {
        (Some(c), Some(r)) => c > r,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_later_plain_versions_count() {
        assert!(is_newer("0.15.0", "0.14.0"));
        assert!(is_newer("0.14.1", "0.14.0"));
        assert!(is_newer("1.0.0", "0.99.9"));
        assert!(is_newer("0.10.0", "0.9.0"), "compared as numbers");
        assert!(!is_newer("0.14.0", "0.14.0"));
        assert!(!is_newer("0.13.9", "0.14.0"));
        assert!(!is_newer("0.15.0-rc1", "0.14.0"));
        assert!(!is_newer("0.15", "0.14.0"));
        assert!(!is_newer("0.15.0.1", "0.14.0"));
    }
}
