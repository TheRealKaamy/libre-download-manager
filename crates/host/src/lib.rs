//! The rdm host: `HostCore` (catalog, download manager and queue sessions), the
//! in-process client for the GUI, and the local socket server.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod after;
pub mod browsers;
pub mod capture;
pub mod checksum;
pub mod clip;
pub mod desktop;
pub mod host;
pub mod instance;
pub mod local;
pub mod net;
pub mod scheduler;
pub mod views;

pub use after::{GroupFn, PowerFn};
pub use host::{Host, HostConfig};
pub use local::LocalClient;
