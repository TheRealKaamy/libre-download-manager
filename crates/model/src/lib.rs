//! The shared vocabulary of rdm: the types and helpers that more than one crate
//! needs, defined once. It depends only on serde, so every crate can use it,
//! the engine included.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod ids;
pub mod kinds;
pub mod num;

pub use ids::{ItemId, QueueId};
pub use kinds::{ChecksumSource, ItemStatus, QueueKind};
