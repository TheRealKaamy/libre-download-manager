//! Tray icon. One interface for
//! every OS; Linux uses `StatusNotifierItem` over D-Bus (`ksni`, no GTK), Windows
//! `Shell_NotifyIconW` on its own thread (`crate::win::tray`). macOS is not
//! implemented yet: [`spawn`] reports [`TrayError::Unsupported`] there, and the
//! host then quits when its window closes.
//!
//! The menu is data ([`TrayState`]); clicks come back as [`TrayCmd`]s through a
//! callback, so the host decides what they do.

use std::sync::Arc;

/// What the user picked in the tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCmd {
    /// Left click or "Open LDM".
    Open,
    AddUrl,
    AddMany,
    PauseAll,
    Quit,
}

/// What the tray shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrayState {
    /// Downloads transferring now (icon and tooltip).
    pub downloading: usize,
}

pub type OnCmd = Arc<dyn Fn(TrayCmd) + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum TrayError {
    #[error("no tray on this desktop: {0}")]
    NoHost(String),
    #[error("a tray isn't available on this system yet")]
    Unsupported,
}

/// A running tray icon. Dropping it leaves the icon up until the process ends;
/// call [`Tray::shutdown`] to remove it.
pub struct Tray {
    #[cfg(target_os = "linux")]
    handle: ksni::Handle<linux::Sni>,
    #[cfg(windows)]
    win: crate::win::tray::WinTray,
}

impl std::fmt::Debug for Tray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tray").finish_non_exhaustive()
    }
}

/// Show the tray icon (needs a tokio runtime).
pub async fn spawn(state: TrayState, on: OnCmd) -> Result<Tray, TrayError> {
    #[cfg(target_os = "linux")]
    {
        use ksni::TrayMethods;
        let handle = linux::Sni { state, on }
            .spawn()
            .await
            .map_err(|e| TrayError::NoHost(e.to_string()))?;
        Ok(Tray { handle })
    }
    #[cfg(windows)]
    {
        let rt = tokio::runtime::Handle::current();
        let win = crate::win::tray::WinTray::spawn(state, on, rt)
            .await
            .map_err(TrayError::NoHost)?;
        Ok(Tray { win })
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (state, on);
        Err(TrayError::Unsupported)
    }
}

impl Tray {
    /// Change what the tray shows.
    #[cfg_attr(
        not(target_os = "linux"),
        allow(clippy::unused_async, reason = "only the Linux side waits (D-Bus)")
    )]
    pub async fn update(&self, f: impl FnOnce(&mut TrayState) + Send) {
        #[cfg(target_os = "linux")]
        {
            self.handle.update(|t| f(&mut t.state)).await;
        }
        #[cfg(windows)]
        self.win.update(f);
        #[cfg(not(any(target_os = "linux", windows)))]
        let _ = f;
    }

    /// Remove the icon and wait until it is gone. Calling it again is fine.
    #[cfg_attr(
        not(any(target_os = "linux", windows)),
        allow(clippy::unused_async, reason = "no tray to wait for")
    )]
    pub async fn shutdown(&self) {
        #[cfg(target_os = "linux")]
        self.handle.shutdown().await;
        #[cfg(windows)]
        self.win.shutdown().await;
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use ksni::menu::StandardItem;
    use ksni::{Icon, MenuItem, ToolTip};

    use super::{OnCmd, TrayCmd, TrayState};
    use crate::icon::{Icon as AppIcon, argb as icon_argb};

    pub struct Sni {
        pub state: TrayState,
        pub on: OnCmd,
    }

    fn item(label: &str, cmd: TrayCmd) -> MenuItem<Sni> {
        StandardItem {
            label: label.into(),
            activate: Box::new(move |t: &mut Sni| (t.on)(cmd)),
            ..Default::default()
        }
        .into()
    }

    impl ksni::Tray for Sni {
        fn id(&self) -> String {
            "libre-download-manager".into()
        }

        fn title(&self) -> String {
            "Libre Download Manager".into()
        }

        fn icon_pixmap(&self) -> Vec<Icon> {
            let active = self.state.downloading > 0;
            [22, 32, 48, 64]
                .into_iter()
                .map(|s: u16| Icon {
                    width: i32::from(s),
                    height: i32::from(s),
                    data: icon_argb(u32::from(s), AppIcon::Tray { active }),
                })
                .collect()
        }

        fn tool_tip(&self) -> ToolTip {
            let description = match self.state.downloading {
                0 => "Nothing is downloading".to_string(),
                1 => "1 download running".to_string(),
                n => format!("{n} downloads running"),
            };
            ToolTip {
                title: "Libre Download Manager".into(),
                description,
                ..Default::default()
            }
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            (self.on)(TrayCmd::Open);
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            vec![
                item("Open LDM", TrayCmd::Open),
                item("Add URL...", TrayCmd::AddUrl),
                item("Add many downloads...", TrayCmd::AddMany),
                MenuItem::Separator,
                item("Stop all downloads", TrayCmd::PauseAll),
                MenuItem::Separator,
                item("Quit", TrayCmd::Quit),
            ]
        }
    }
}
