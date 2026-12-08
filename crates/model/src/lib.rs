//! The shared vocabulary of rdm: the types and helpers that more than one crate
//! needs, defined once. It depends only on serde, so every crate can use it,
//! the engine included. Queue schedules need jiff and sit behind the
//! `schedule` feature.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod actions;
pub mod ids;
pub mod kinds;
pub mod num;
#[cfg(feature = "schedule")]
pub mod schedule;

pub use actions::{CompletionAction, WhenDone};
pub use ids::{ItemId, QueueId};
pub use kinds::{
    ChecksumSource, ItemStatus, MAIN_QUEUE, QueueKind, SYNC_QUEUE, queue_display_name,
};
