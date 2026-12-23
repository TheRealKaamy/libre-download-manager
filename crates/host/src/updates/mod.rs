//! Updates of LDM itself: looking for a newer version (here), reading what a
//! release says about itself (`release.rs`) and installing it (`install.rs`).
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

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jiff::civil::Date;
use ldm_ipc::api::{ApiError, ErrorCode, Event, SettingsPatch, UpdateStep, UpdateView};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};
use url::Url;

use crate::ctx::ApiResult;
use crate::host::Host;

mod install;
mod release;

pub(crate) use install::clean_up;
pub use install::{AfterUpdate, InstallFn, Installer};
use release::{Release, is_newer, newest};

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

/// The update on offer, and the one being installed.
#[derive(Debug, Default)]
pub(crate) struct Updates {
    state: Mutex<State>,
    /// Held while the update's folder is in use.
    folder: tokio::sync::Mutex<()>,
}

#[derive(Debug, Default)]
struct State {
    /// The newer version found last.
    offer: Option<UpdateView>,
    /// It is being downloaded and installed.
    job: Option<install::Job>,
    start_next: Option<PathBuf>,
}

impl Updates {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn is_installing(&self) -> bool {
        let step = self.offer.as_ref().map(|u| u.step);
        self.job.is_some() && step == Some(UpdateStep::Installing)
    }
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
        let release = newest(&self.ctx.cfg.policy, src).await.map_err(|e| {
            ApiError::new(
                ErrorCode::Network,
                format!("Couldn't check for updates: {e}"),
            )
        })?;
        let found = release.map(|r| self.offer_of(&r));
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
        Ok(self.set_update(offer))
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
        self.updates.state().offer.clone()
    }

    /// A release as this copy of LDM offers it.
    fn offer_of(&self, r: &Release) -> UpdateView {
        let installer = self.ctx.cfg.installer.as_ref();
        let package = installer.and_then(|i| r.package(&i.package));
        UpdateView {
            version: r.version.clone(),
            summary: r.summary.clone(),
            notes: r.notes.to_string(),
            can_install: package.is_some(),
            size: package.map(|p| p.size),
            ..UpdateView::default()
        }
    }

    /// Offer `update`, and return what is on offer now: an update that is on its
    /// way stays.
    fn set_update(&self, update: Option<UpdateView>) -> Option<UpdateView> {
        let mut st = self.updates.state();
        if st.job.is_some() || st.offer == update {
            return st.offer.clone();
        }
        st.offer.clone_from(&update);
        drop(st);
        if let Some(u) = &update {
            info!(version = %u.version, "a newer version of LDM is out");
            self.ctx.emit(Event::UpdateAvailable(u.clone()));
        }
        update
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
        let found = l.found.clone().map(|u| UpdateView {
            // It may have been found by a copy that was installed differently.
            can_install: host.ctx.cfg.installer.is_some() && u.size.is_some(),
            ..u
        });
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
