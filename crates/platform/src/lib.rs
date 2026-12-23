//! Per-OS integration: tray, notifications, autostart, power actions and the
//! sleep hold, network state, clipboard watching, app paths, process info,
//! browser (native messaging) registration, and installing updates. Each concern keeps its per-OS code in
//! one module.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod autostart;
pub mod browsers;
#[cfg(feature = "desktop")]
pub mod clipboard;
pub mod icon;
pub mod memory;
pub mod net;
#[cfg(feature = "desktop")]
pub mod notify;
pub mod paths;
pub mod power;
pub mod process;
#[cfg(feature = "desktop")]
pub mod tray;
pub mod update;
#[cfg(windows)]
mod win;
pub mod window;
