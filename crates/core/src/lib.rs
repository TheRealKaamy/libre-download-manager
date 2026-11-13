//! rdm download engine.
//!
//! This crate has no UI, desktop or SQLite dependencies, so it can be built for
//! Android.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod alloc;
pub mod download;
pub mod journal;
pub mod limit;
pub mod proto;
pub mod storage;
pub mod transport;
