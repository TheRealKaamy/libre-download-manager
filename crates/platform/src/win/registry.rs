//! Reading text from the user's part of the registry. `reg.exe` answers in the
//! console's code page, which can't hold every letter of a folder name.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};

/// The text in the value `name` of `HKEY_CURRENT_USER\<key>`.
pub fn user_text(key: &str, name: &str) -> Option<OsString> {
    let (key, name) = (super::wide(key), super::wide(name));
    let mut bytes = 0u32;
    // SAFETY: both names end with a NUL and outlive the call. Without a buffer
    // it only writes the size to `bytes`, a valid out pointer.
    let asked = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &raw mut bytes,
        )
    };
    if asked != ERROR_SUCCESS {
        return None;
    }
    let mut text = vec![0u16; usize::try_from(bytes).ok()?.div_ceil(2)];
    // SAFETY: as above, and `text` holds at least `bytes` bytes. A value that
    // grew in between is refused, not cut or written past the end.
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            text.as_mut_ptr().cast(),
            &raw mut bytes,
        )
    };
    let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
    (read == ERROR_SUCCESS).then(|| OsString::from_wide(&text[..end]))
}
