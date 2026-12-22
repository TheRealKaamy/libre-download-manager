//! LDM download engine.
//!
//! See `docs/ARCHITECTURE.md` for how a download works. This crate has no UI,
//! desktop or SQLite dependencies, so it can be built for Android.
#![warn(missing_docs)]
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
