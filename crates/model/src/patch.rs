//! Patch fields on the wire. A patch field is `None` for "leave it alone",
//! and for an optional value `Some(None)` means "clear it". Plain serde reads
//! a `null` as `None`, so a clear sent as JSON would arrive as "leave it
//! alone". Patch fields therefore skip `None` when written and read a present
//! field, `null` included, as `Some`:
//!
//! ```ignore
//! #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "rdm_model::patch::present")]
//! pub schedule: Option<Option<Schedule>>,
//! ```

use serde::{Deserialize, Deserializer};

/// A field that is there is a change, even when it is `null`.
pub fn present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}
