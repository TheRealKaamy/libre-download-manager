//! Closing the windows a finished GUI session left behind.

use std::ptr::null_mut;

use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, RegisterWindowMessageW,
};

use super::wide;

/// The message winit posts to a window to destroy it. The name is private to
/// winit: check it (`DESTROY_MSG_ID`) when winit gets a new version.
const DESTROY: &str = "Winit::DestroyMsg";

/// Handle the destroy messages still waiting for this thread's windows. Other
/// messages stay in the queue for the next session.
pub fn finish_closing() {
    let name = wide(DESTROY);
    // SAFETY: `name` and `msg` are live local buffers that outlive the calls using
    // them. The messages go to window procedures of this thread's own windows,
    // which is where winit wants them handled.
    unsafe {
        let destroy = RegisterWindowMessageW(name.as_ptr());
        if destroy == 0 {
            return;
        }
        let mut msg = MSG::default();
        while PeekMessageW(&raw mut msg, null_mut(), destroy, destroy, PM_REMOVE) != 0 {
            DispatchMessageW(&raw const msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ptr::null;

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, IsWindow, PostMessageW, RegisterClassW,
        WM_APP, WNDCLASSW, WS_OVERLAPPED,
    };

    use super::*;

    /// Destroys its window on winit's message, like winit's own windows.
    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: the name is NUL-terminated and outlives the call; `hwnd` is the
        // window this procedure was called for.
        unsafe {
            if msg == RegisterWindowMessageW(wide(DESTROY).as_ptr()) {
                DestroyWindow(hwnd);
                return 0;
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
    }

    #[test]
    fn every_waiting_window_is_destroyed_and_other_messages_stay() {
        let class = wide("ldm-test-window");
        // SAFETY: the buffers outlive the calls using them and the windows (never
        // shown) are only used on this thread.
        unsafe {
            let hinst = GetModuleHandleW(null());
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinst,
                lpszClassName: class.as_ptr(),
                ..WNDCLASSW::default()
            };
            assert_ne!(RegisterClassW(&raw const wc), 0);
            let open = || {
                CreateWindowExW(
                    0,
                    class.as_ptr(),
                    class.as_ptr(),
                    WS_OVERLAPPED,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    hinst,
                    null(),
                )
            };
            let (main, dialog, kept) = (open(), open(), open());
            assert!([main, dialog, kept].iter().all(|w| IsWindow(*w) != 0));
            let destroy = RegisterWindowMessageW(wide(DESTROY).as_ptr());
            PostMessageW(main, destroy, 0, 0);
            PostMessageW(kept, WM_APP, 0, 0);
            PostMessageW(dialog, destroy, 0, 0);

            finish_closing();

            assert_eq!((IsWindow(main), IsWindow(dialog)), (0, 0));
            assert_ne!(IsWindow(kept), 0, "nobody asked to destroy this one");
            let mut msg = MSG::default();
            assert_ne!(
                PeekMessageW(&raw mut msg, kept, WM_APP, WM_APP, PM_REMOVE),
                0
            );
            DestroyWindow(kept);
        }
    }
}
