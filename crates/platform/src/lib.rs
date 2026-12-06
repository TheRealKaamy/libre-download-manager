//! Per-OS integration: tray, notifications, autostart, power actions and the
//! sleep hold, network state, clipboard watching, app paths, process info, and
//! browser (native messaging) registration. Each concern keeps its per-OS code in
//! one module.

pub mod paths;
pub mod power;
