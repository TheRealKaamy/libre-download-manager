//! The settings service: stored settings, and the system settings Options
//! shows next to them (starting at sign-in, free space).

use std::path::PathBuf;

use rdm_ipc::api::{ErrorCode, Event, GLOBAL_LIMIT_KEY, GlobalLimit, Reply, SettingsReq};
use tracing::info;

use crate::ctx::{ApiResult, MAX_CONNECTIONS_KEY, err, internal};
use crate::host::Host;

/// Settings key: how many downloads may run at once (default 4).
pub const MAX_TOTAL_KEY: &str = "downloads.max_total";
pub const DEFAULT_MAX_TOTAL: u32 = 4;

impl Host {
    pub(crate) async fn handle_settings(&self, r: SettingsReq) -> ApiResult<Reply> {
        match r {
            SettingsReq::Get { key } => {
                let v = self
                    .ctx
                    .call(move |c| c.setting::<serde_json::Value>(&key))
                    .await?;
                Ok(Reply::Setting(v.unwrap_or(serde_json::Value::Null)))
            }
            SettingsReq::Set { key, value } => {
                self.set_setting(key, value).await.map(|()| Reply::Ok)
            }
            SettingsReq::Autostart => {
                let on = tokio::task::spawn_blocking(rdm_platform::autostart::enabled)
                    .await
                    .map_err(internal)?;
                Ok(Reply::Autostart {
                    supported: rdm_platform::autostart::supported(),
                    on,
                })
            }
            SettingsReq::SetAutostart { on } => {
                let exe = std::env::current_exe().map_err(internal)?;
                tokio::task::spawn_blocking(move || rdm_platform::autostart::set(on, &exe))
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
                let free = tokio::task::spawn_blocking(move || rdm_core::storage::free_space(&dir))
                    .await
                    .ok()
                    .flatten();
                Ok(Reply::FreeSpace(free))
            }
        }
    }

    async fn set_setting(&self, key: String, value: serde_json::Value) -> ApiResult<()> {
        if key == MAX_CONNECTIONS_KEY && !value.as_u64().is_some_and(|n| (1..=32).contains(&n)) {
            return Err(err(ErrorCode::InvalidRequest, "expected 1 to 32"));
        }
        if key == GLOBAL_LIMIT_KEY {
            let g: GlobalLimit = serde_json::from_value(value.clone())
                .map_err(|e| err(ErrorCode::InvalidRequest, e.to_string()))?;
            if g.on && g.rate < rdm_core::limit::MIN_RATE {
                return Err(err(ErrorCode::InvalidRequest, "the limit is too low"));
            }
        }
        if key == MAX_TOTAL_KEY {
            let n = value
                .as_u64()
                .filter(|n| (1..=64).contains(n))
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| err(ErrorCode::InvalidRequest, "expected 1 to 64"))?;
            self.ctx.manager.set_max_total(n);
        }
        let (k, v) = (key.clone(), value.clone());
        self.ctx.call(move |c| c.set_setting(&k, &v)).await?;
        let global = key == GLOBAL_LIMIT_KEY;
        self.ctx.emit(Event::SettingChanged { key, value });
        if global {
            self.apply_global_limit().await;
        }
        Ok(())
    }

    /// Set the global speed limit from the setting and the clock.
    pub async fn apply_global_limit(&self) {
        let g: GlobalLimit = self.ctx.setting(GLOBAL_LIMIT_KEY).await.unwrap_or_default();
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

    /// A stored setting (`None` when unset). For the program around the host.
    pub async fn setting<T>(&self, key: &'static str) -> Option<T>
    where
        T: serde::de::DeserializeOwned + Send + 'static,
    {
        self.ctx.setting(key).await
    }
}
