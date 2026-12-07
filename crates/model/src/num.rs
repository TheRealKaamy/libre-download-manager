//! Number conversions that say what happens at the edges.
//!
//! Use these instead of `as` when a value might not fit. Whole numbers saturate:
//! a value too big for the target gives its maximum, and a negative value going
//! into an unsigned type gives 0. Floats go toward zero, and NaN gives 0. That is
//! also what `as` does for floats, so for them these are names for the rule, kept
//! in one place.
//!
//! The float functions are for amounts that are never negative (sizes, speeds,
//! pixels, color channels).

/// A float to a whole number of bytes, bytes per second or milliseconds.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the saturating float cast is the rule this module names"
)]
pub fn f64_to_u64(x: f64) -> u64 {
    x as u64
}

/// A float to a count or an index.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the saturating float cast is the rule this module names"
)]
pub fn f64_to_usize(x: f64) -> usize {
    x as usize
}

/// A pixel amount to a count or an index.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the saturating float cast is the rule this module names"
)]
pub fn f32_to_usize(x: f32) -> usize {
    x as usize
}

/// A color channel or alpha value from 0.0 to 255.0. Round first if needed.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the saturating float cast is the rule this module names"
)]
pub fn f32_to_u8(x: f32) -> u8 {
    x as u8
}

/// A 64-bit float to a 32-bit one, for drawing. Values that are too precise
/// round to the nearest `f32`.
#[expect(
    clippy::cast_possible_truncation,
    reason = "drawing needs no more than f32 precision"
)]
pub fn f64_to_f32(x: f64) -> f32 {
    x as f32
}

/// A count to `u32`, saturating.
pub fn usize_to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// A count to `i64`, saturating.
pub fn usize_to_i64(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// A size or offset to `usize`, saturating (only matters on 32-bit systems).
pub fn u64_to_usize(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

/// A size or count to `i64` (SQLite's integer type), saturating.
pub fn u64_to_i64(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// A stored `i64` to `u64`. Negative values give 0.
pub fn i64_to_u64(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

/// A stored `i64` to `u32`. Negative values give 0, values too big give `u32::MAX`.
pub fn i64_to_u32(n: i64) -> u32 {
    u32::try_from(n.max(0)).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_saturate_and_nan_is_zero() {
        assert_eq!(f64_to_u64(-3.0), 0);
        assert_eq!(f64_to_u64(f64::NAN), 0);
        assert_eq!(f64_to_u64(1e30), u64::MAX);
        assert_eq!(f64_to_u64(2.9), 2);
        assert_eq!(f32_to_u8(254.6), 254);
        assert_eq!(f32_to_u8(300.0), 255);
        assert_eq!(f32_to_usize(-1.0), 0);
    }

    #[test]
    fn whole_numbers_saturate() {
        assert_eq!(i64_to_u64(-5), 0);
        assert_eq!(i64_to_u32(-5), 0);
        assert_eq!(i64_to_u32(i64::MAX), u32::MAX);
        assert_eq!(u64_to_i64(u64::MAX), i64::MAX);
        assert_eq!(usize_to_u32(7), 7);
    }
}
