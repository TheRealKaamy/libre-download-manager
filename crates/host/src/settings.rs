//! The settings service: the user's settings, and the system settings Options
//! shows next to them (starting at sign-in, free space).

use std::path::PathBuf;

use ldm_catalog::Catalog;
use ldm_ipc::api::{ErrorCode, Event, Reply, Settings, SettingsPatch, SettingsReq};
use tracing::info;

use crate::ctx::{ApiResult, err, internal};
use crate::host::Host;

impl Host {
    pub(crate) async fn handle_settings(&self, r: SettingsReq) -> ApiResult<Reply> {
        match r {
            SettingsReq::Get => {
                let s = self.ctx.call(Catalog::settings).await?;
                Ok(Reply::Settings(Box::new(s)))
            }
            SettingsReq::Update(p) => self.update_settings(*p).await.map(|()| Reply::Ok),
            SettingsReq::Autostart => {
                let on = tokio::task::spawn_blocking(ldm_platform::autostart::enabled)
                    .await
                    .map_err(internal)?;
                Ok(Reply::Autostart {
                    supported: ldm_platform::autostart::supported(),
                    on,
                })
            }
            SettingsReq::SetAutostart { on } => {
                let exe = std::env::current_exe().map_err(internal)?;
                tokio::task::spawn_blocking(move || ldm_platform::autostart::set(on, &exe))
                    .await
                    .map_err(internal)?
                    .map_err(|e| {
                        err(
                            ErrorCode::Internal,
                            format!("couldn't change starting at sign-in: {e}"),
                        )
                    })?;
                Ok(Reply::Ok)
            }
            SettingsReq::FreeSpace { dir } => {
                let dir = if dir.trim().is_empty() {
                    self.ctx.default_dir().await
                } else {
                    PathBuf::from(dir.trim())
                };
                let free = tokio::task::spawn_blocking(move || ldm_core::storage::free_space(&dir))
                    .await
                    .ok()
                    .flatten();
                Ok(Reply::FreeSpace(free))
            }
        }
    }

    /// Check the values the patch sets, store the patch, then act on what
    /// changed. Only the patch is checked: a value stored out of range
    /// earlier must not block changing other settings.
    pub(crate) async fn update_settings(&self, p: SettingsPatch) -> ApiResult<()> {
        if p.is_empty() {
            return Ok(());
        }
        Settings::check_patch(&p).map_err(|why| err(ErrorCode::InvalidRequest, why))?;
        let (old, new) = self
            .ctx
            .call(move |c| {
                let old = c.settings()?;
                let mut new = old.clone();
                new.apply(p.clone());
                c.update_settings(&p)?;
                Ok((old, new))
            })
            .await?;
        if new.max_total != old.max_total {
            self.ctx.manager.set_max_total(new.max_total);
        }
        let limit_changed = new.global_limit != old.global_limit;
        self.ctx.emit(Event::SettingsChanged(Box::new(new)));
        if limit_changed {
            self.apply_global_limit().await;
        }
        Ok(())
    }

    /// Set the global speed limit from the setting and the clock.
    pub async fn apply_global_limit(&self) {
        let g = self.ctx.settings().await.global_limit;
        let now = jiff::Zoned::now();
        let minute =
            u16::try_from(i32::from(now.hour()) * 60 + i32::from(now.minute())).unwrap_or(0);
        let rate = g.rate_at(minute);
        if rate != self.ctx.manager.global_limit() {
            info!(?rate, "global speed limit");
            self.ctx.manager.set_global_limit(rate);
            self.ctx.emit(Event::GlobalLimit(rate));
        }
    }

    /// The user's settings. For the program around the host.
    pub async fn settings(&self) -> Settings {
        self.ctx.settings().await
    }
}
