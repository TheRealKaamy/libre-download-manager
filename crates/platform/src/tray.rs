//! Tray icon. One interface for every OS;
//! Linux uses StatusNotifierItem over D-Bus (`ksni`, no GTK). Windows and macOS
//! (`tray-icon`) are not implemented yet: [`spawn`] reports [`TrayError::Unsupported`]
//! there, and the host then quits when its window closes.
//!
//! The menu is data ([`TrayState`]); clicks come back as [`TrayCmd`]s through a
//! callback, so the host decides what they do.

use std::sync::Arc;

/// What the user picked in the tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCmd {
    /// Left click or "Open rdm".
    Open,
    AddUrl,
    AddMany,
    PauseAll,
    /// Index into [`TrayState::choices`].
    WhenAllDone(usize),
    Quit,
}

/// What the tray shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrayState {
    /// Downloads transferring now (icon and tooltip).
    pub downloading: usize,
    /// Labels of the "when all downloads finish" choices; index 0 = do nothing.
    pub choices: Vec<String>,
    pub when_all_done: usize,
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
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (state, on);
        Err(TrayError::Unsupported)
    }
}

impl Tray {
    /// Change what the tray shows.
    pub async fn update(&self, f: impl FnOnce(&mut TrayState) + Send) {
        #[cfg(target_os = "linux")]
        {
            self.handle.update(|t| f(&mut t.state)).await;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = f;
    }

    /// Remove the icon.
    pub async fn shutdown(&self) {
        #[cfg(target_os = "linux")]
        self.handle.shutdown().await;
    }
}

/// The tray glyph, drawn here (no image files): a disc with a down arrow over a
/// base line, accent-colored while downloading, grey when idle. ARGB32, big-endian
/// (the StatusNotifierItem pixmap format), `size` by `size` pixels.
pub fn icon_argb(size: u32, active: bool) -> Vec<u8> {
    let (r, g, b) = if active {
        (0x3a, 0x6e, 0xf0)
    } else {
        (0x6b, 0x72, 0x80)
    };
    let s = size as f32;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    // 4x4 supersampling for smooth edges.
    const N: u32 = 4;
    for y in 0..size {
        for x in 0..size {
            let (mut disc, mut glyph) = (0u32, 0u32);
            for sy in 0..N {
                for sx in 0..N {
                    let px = (x as f32 + (sx as f32 + 0.5) / N as f32) / s;
                    let py = (y as f32 + (sy as f32 + 0.5) / N as f32) / s;
                    let (dx, dy) = (px - 0.5, py - 0.5);
                    if dx * dx + dy * dy <= 0.47 * 0.47 {
                        disc += 1;
                        if in_arrow(px, py) {
                            glyph += 1;
                        }
                    }
                }
            }
            let total = (N * N) as f32;
            let a = disc as f32 / total;
            let w = glyph as f32 / total;
            // White glyph over the colored disc.
            let mix = |c: u8| {
                if a == 0.0 {
                    0
                } else {
                    let wa = w / a;
                    (c as f32 * (1.0 - wa) + 255.0 * wa).round() as u8
                }
            };
            out.extend_from_slice(&[(a * 255.0).round() as u8, mix(r), mix(g), mix(b)]);
        }
    }
    out
}

/// The arrow and base line, in unit coordinates.
fn in_arrow(x: f32, y: f32) -> bool {
    let shaft = (x - 0.5).abs() <= 0.06 && (0.22..=0.52).contains(&y);
    // Head: a triangle from y 0.42 (half width 0.2) to its tip at y 0.66.
    let head = (0.42..=0.66).contains(&y) && (x - 0.5).abs() <= 0.2 * (0.66 - y) / 0.24;
    let base = (0.74..=0.80).contains(&y) && (x - 0.5).abs() <= 0.2;
    shaft || head || base
}

#[cfg(target_os = "linux")]
mod linux {
    use ksni::menu::{RadioGroup, RadioItem, StandardItem, SubMenu};
    use ksni::{Icon, MenuItem, ToolTip};

    use super::{OnCmd, TrayCmd, TrayState, icon_argb};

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
            "rdm".into()
        }

        fn title(&self) -> String {
            "rdm".into()
        }

        fn icon_pixmap(&self) -> Vec<Icon> {
            let active = self.state.downloading > 0;
            [22, 32, 48, 64]
                .into_iter()
                .map(|s| Icon {
                    width: s as i32,
                    height: s as i32,
                    data: icon_argb(s, active),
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
                title: "rdm".into(),
                description,
                ..Default::default()
            }
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            (self.on)(TrayCmd::Open);
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            let choices = self
                .state
                .choices
                .iter()
                .map(|c| RadioItem {
                    label: c.clone(),
                    ..Default::default()
                })
                .collect();
            vec![
                item("Open rdm", TrayCmd::Open),
                item("Add URL…", TrayCmd::AddUrl),
                item("Add many downloads…", TrayCmd::AddMany),
                MenuItem::Separator,
                item("Stop all downloads", TrayCmd::PauseAll),
                SubMenu {
                    label: "When all downloads finish".into(),
                    submenu: vec![
                        RadioGroup {
                            selected: self.state.when_all_done,
                            select: Box::new(|t: &mut Sni, i| (t.on)(TrayCmd::WhenAllDone(i))),
                            options: choices,
                        }
                        .into(),
                    ],
                    ..Default::default()
                }
                .into(),
                MenuItem::Separator,
                item("Quit", TrayCmd::Quit),
            ]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_is_argb_with_a_transparent_corner_and_an_opaque_white_arrow() {
        let px = icon_argb(32, true);
        assert_eq!(px.len(), 32 * 32 * 4);
        assert_eq!(px[0], 0, "corner is transparent");
        // A pixel on the shaft is opaque and near white.
        let i = ((10 * 32 + 16) * 4) as usize;
        assert!(px[i] > 250 && px[i + 1] > 200 && px[i + 2] > 200 && px[i + 3] > 200);
        assert_ne!(icon_argb(32, false), px, "idle and active differ");
    }
}
