//! The rdm host: the services that answer requests (see [`host`]), the
//! in-process client for the GUI, and the local socket server.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod app;
mod browser;
pub mod browsers;
pub mod capture;
pub mod clip;
mod ctx;
pub mod desktop;
pub mod host;
pub mod instance;
mod items;
pub mod local;
pub mod net;
mod publish;
pub mod queues;
mod settings;
pub mod views;

pub use app::after::{GroupFn, PowerFn};
pub use ctx::{DEFAULT_DIR_KEY, MAX_CONNECTIONS_KEY};
pub use host::{Host, HostConfig};
pub use local::LocalClient;
pub use settings::{DEFAULT_MAX_TOTAL, MAX_TOTAL_KEY};
