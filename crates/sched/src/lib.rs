//! Queues, scheduler, sync queues, download limits and completion actions.
//!
//! Most modules here are pure and deterministic (time is passed in), so they can
//! be tested fully without I/O. The host and `rdm-cli` drive them.
#![warn(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod actions;
pub mod manager;
pub mod queue;
pub mod quota;
pub mod service;
