//! Windows desktop integration through Win32: the tray icon and its
//! balloon notifications, the keep-awake request, the "is there a route"
//! check, reading the registry, and closing leftover windows. This module and its children are the
//! only place in `ldm-platform` allowed to use `unsafe`; each part offers a safe
//! function and every `unsafe` block says why it is sound.
#![allow(unsafe_code)]

pub mod net;
pub mod power;
pub mod process;
pub mod registry;
#[cfg(feature = "desktop")]
pub mod tray;
pub mod window;

/// UTF-16, NUL-terminated, for Win32 `W` functions.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Copy `s` into a fixed UTF-16 field, cut to fit, always NUL-terminated.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn fill(dst: &mut [u16], s: &str) {
    let Some(room) = dst.len().checked_sub(1) else {
        return;
    };
    let mut n = 0;
    for (d, c) in dst.iter_mut().zip(s.encode_utf16().take(room)) {
        *d = c;
        n += 1;
    }
    if let Some(z) = dst.get_mut(n) {
        *z = 0;
    }
}
