//! The LDM host: the services that answer requests (see [`host`]), the
//! in-process client for the GUI, and the local socket server.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod app;
pub mod background;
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
mod running;
mod settings;
pub mod updates;
pub mod views;

pub use app::after::{GroupFn, PowerFn};
pub use host::{Host, HostConfig};
pub use local::LocalClient;
