//! Keep the computer awake while downloads run: a power request
//! (`PowerCreateRequest` + `PowerSetRequest(PowerRequestSystemRequired)`). Unlike
//! `SetThreadExecutionState` it belongs to a handle, not a thread, so it can be
//! taken and dropped anywhere. Idle sleep waits; the screen may still turn off,
//! and closing a laptop lid or choosing Sleep still suspends.

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Power::{
    PowerClearRequest, PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest,
};
use windows_sys::Win32::System::SystemServices::POWER_REQUEST_CONTEXT_VERSION;
use windows_sys::Win32::System::Threading::{
    POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
};

use super::wide;

/// A held power request; dropping it lets the computer sleep again.
#[derive(Debug)]
pub struct PowerRequest {
    /// The request handle, kept as an integer so the hold is `Send`.
    handle: isize,
}

impl PowerRequest {
    /// Take the hold; `None` if Windows refuses (the download still runs).
    pub fn new(why: &str) -> Option<Self> {
        let mut reason = wide(why);
        let ctx = REASON_CONTEXT {
            Version: POWER_REQUEST_CONTEXT_VERSION,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: reason.as_mut_ptr(),
            },
        };
        // SAFETY: `ctx` and the string it points to live for the whole call;
        // Windows copies the reason string.
        let h: HANDLE = unsafe { PowerCreateRequest(&raw const ctx) };
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            return None;
        }
        // SAFETY: `h` is the valid request handle created just above.
        if unsafe { PowerSetRequest(h, PowerRequestSystemRequired) } == 0 {
            // SAFETY: `h` is valid and closed exactly once, here.
            unsafe { CloseHandle(h) };
            return None;
        }
        Some(Self { handle: h as isize })
    }
}

impl Drop for PowerRequest {
    fn drop(&mut self) {
        let h = self.handle as HANDLE;
        // SAFETY: `h` came from `PowerCreateRequest`, was set in `new` and is
        // cleared and closed exactly once, here.
        unsafe {
            PowerClearRequest(h, PowerRequestSystemRequired);
            CloseHandle(h);
        }
    }
}
