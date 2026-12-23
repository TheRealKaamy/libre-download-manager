//! The shared vocabulary of LDM: the types and helpers that more than one crate
//! needs, defined once. It depends only on serde, so every crate can use it,
//! the engine included. Queue schedules need jiff and sit behind the
//! `schedule` feature; the user's settings need `serde_json` and sit behind the
//! `settings` feature.
#![warn(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod actions;
pub mod ids;
pub mod kinds;
pub mod num;
pub mod patch;
#[cfg(feature = "schedule")]
pub mod schedule;
#[cfg(feature = "settings")]
pub mod settings;

/// The lowest speed limit in bytes per second: 1 KB/s, the lowest the speed
/// limit forms offer (a 0 B/s limit would never finish). The engine raises
/// lower rates to it; settings refuse them.
pub const MIN_RATE: u64 = 1000;

pub use actions::{CompletionAction, WhenDone};
pub use ids::{ItemId, QueueId};
pub use kinds::{
    ChecksumSource, ItemStatus, MAIN_QUEUE, QueueKind, SYNC_QUEUE, queue_display_name,
};
