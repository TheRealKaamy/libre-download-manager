//! The tray icon on Windows: `Shell_NotifyIconW` on a hidden
//! window that lives on its own thread with a Win32 message loop, so the icon and
//! its menu work whether or not LDM's main window is open. Notifications are the
//! icon's balloons (Windows 10 and 11 show them as toasts).
//!
//! Other threads talk to the tray thread only by posting window messages; the
//! tray thread keeps everything else (icons, the callback) in a thread-local.

use std::cell::RefCell;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::sync::watch;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, GetSystemMetrics,
    HICON, ICONINFO, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SM_CXSMICON, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP, WM_CONTEXTMENU, WM_DESTROY,
    WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
};

use super::{fill, wide};
use crate::tray::{OnCmd, TrayCmd, TrayState};

/// The icon's callback message (clicks).
const WM_TRAY: u32 = WM_APP + 1;
/// The state changed: redraw the icon and tooltip.
const WM_UPDATE: u32 = WM_APP + 2;
/// Show the pending balloon.
const WM_BALLOON: u32 = WM_APP + 3;
/// Remove the icon and end the thread.
const WM_CLOSE_TRAY: u32 = WM_APP + 4;

/// The longest wait for the tray thread to remove its icon.
const REMOVE_WAIT: Duration = Duration::from_secs(2);

/// Menu entries: (id, label, command); id 0 is a separator.
const MENU: [(usize, &str, Option<TrayCmd>); 7] = [
    (1, "Open LDM", Some(TrayCmd::Open)),
    (2, "Add URL\u{2026}", Some(TrayCmd::AddUrl)),
    (3, "Add many downloads\u{2026}", Some(TrayCmd::AddMany)),
    (0, "", None),
    (4, "Stop all downloads", Some(TrayCmd::PauseAll)),
    (0, "", None),
    (5, "Quit", Some(TrayCmd::Quit)),
];

/// Shared between the tray thread and the rest of LDM.
#[derive(Default)]
struct Shared {
    state: Mutex<TrayState>,
    balloon: Mutex<Option<(String, String)>>,
}

/// Lives on the tray thread only.
struct Ctx {
    on: OnCmd,
    shared: Arc<Shared>,
    /// Idle and active icons.
    icons: [HICON; 2],
    taskbar_created: u32,
}

thread_local! {
    static CTX: RefCell<Option<Ctx>> = const { RefCell::new(None) };
}

/// The tray window (as an integer) and its shared state.
type Current = Option<(isize, Arc<Shared>)>;

/// The tray of this process, for balloons ([`notify`]).
static CURRENT: OnceLock<Mutex<Current>> = OnceLock::new();

fn current() -> &'static Mutex<Current> {
    CURRENT.get_or_init(|| Mutex::new(None))
}

/// A running tray icon.
pub struct WinTray {
    /// The hidden window, as an integer so the handle is `Send`.
    hwnd: isize,
    shared: Arc<Shared>,
    /// Closed once the tray thread has ended (its icon is gone then).
    thread: watch::Receiver<()>,
}

fn post(hwnd: isize, msg: u32) {
    // SAFETY: posting to a window handle is sound even if the window is gone
    // (the call then fails); no pointers are passed.
    unsafe {
        PostMessageW(hwnd as HWND, msg, 0, 0);
    }
}

impl WinTray {
    /// Start the tray thread and add the icon. `rt` runs the callback's async work.
    pub async fn spawn(
        state: TrayState,
        on: OnCmd,
        rt: tokio::runtime::Handle,
    ) -> Result<Self, String> {
        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            balloon: Mutex::new(None),
        });
        let (tx, rx) = tokio::sync::oneshot::channel();
        let (running, thread) = watch::channel(());
        let sh = shared.clone();
        std::thread::Builder::new()
            .name("ldm-tray".into())
            .spawn(move || {
                // The menu callback may spawn tokio tasks.
                let _rt = rt.enter();
                run(sh, on, tx);
                drop(running);
            })
            .map_err(|e| e.to_string())?;
        let hwnd = rx
            .await
            .map_err(|_| "the tray thread ended early".to_string())??;
        if let Ok(mut c) = current().lock() {
            *c = Some((hwnd, shared.clone()));
        }
        Ok(Self {
            hwnd,
            shared,
            thread,
        })
    }

    pub fn update(&self, f: impl FnOnce(&mut TrayState)) {
        if let Ok(mut s) = self.shared.state.lock() {
            f(&mut s);
        }
        post(self.hwnd, WM_UPDATE);
    }

    /// Remove the icon, and wait until it is gone: if the process ended first,
    /// Windows would keep showing the icon until the pointer moves over it.
    pub async fn shutdown(&self) {
        if let Ok(mut c) = current().lock() {
            *c = None;
        }
        let mut thread = self.thread.clone();
        if thread.has_changed().is_err() {
            return; // removed before
        }
        post(self.hwnd, WM_CLOSE_TRAY);
        // Nothing is ever sent: this ends when the thread does.
        if tokio::time::timeout(REMOVE_WAIT, thread.changed())
            .await
            .is_err()
        {
            tracing::warn!("the tray icon wasn't removed in time");
        }
    }
}

/// Show a balloon from the tray icon. `Err` when there is no tray.
pub fn notify(summary: &str, body: &str) -> Result<(), String> {
    let cur = current().lock().map_err(|e| e.to_string())?;
    let Some((hwnd, shared)) = cur.as_ref() else {
        return Err("no tray icon to show it from".into());
    };
    if let Ok(mut b) = shared.balloon.lock() {
        *b = Some((summary.to_string(), body.to_string()));
    }
    post(*hwnd, WM_BALLOON);
    Ok(())
}

/// The icon at the small-icon size, from the same drawing as everywhere else.
fn make_icon(active: bool) -> HICON {
    // SAFETY: no pointers; a system metric.
    let metric = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64);
    let size = u32::try_from(metric).unwrap_or(16);
    let rgba = crate::icon::rgba(size, crate::icon::Icon::Tray { active });
    // Windows wants BGRA.
    let bgra: Vec<u8> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|[r, g, b, a]| [*b, *g, *r, *a])
        .collect();
    // 1 bpp mask, rows padded to 16 bits; all zero: the alpha channel decides.
    let mask = vec![0u8; size.div_ceil(16) as usize * 2 * size as usize];
    let n = metric;
    // SAFETY: both buffers hold exactly `size` rows of the stated depth and outlive
    // the calls; CreateIconIndirect copies the bitmaps, which are deleted right
    // after.
    unsafe {
        let color = CreateBitmap(n, n, 1, 32, bgra.as_ptr().cast());
        let mask_bm = CreateBitmap(n, n, 1, 1, mask.as_ptr().cast());
        let info = ICONINFO {
            fIcon: 1,
            hbmMask: mask_bm,
            hbmColor: color,
            ..ICONINFO::default()
        };
        let icon = CreateIconIndirect(&raw const info);
        DeleteObject(color);
        DeleteObject(mask_bm);
        icon
    }
}

fn tooltip(s: &TrayState) -> String {
    match s.downloading {
        0 => "LDM: nothing is downloading".into(),
        1 => "LDM: 1 download running".into(),
        n => format!("LDM: {n} downloads running"),
    }
}

/// The icon's data for `hwnd` with the current state.
fn icon_data(hwnd: HWND, ctx: &Ctx) -> NOTIFYICONDATAW {
    let state = ctx
        .shared
        .state
        .lock()
        .map(|s| s.clone())
        .unwrap_or_default();
    let mut d = NOTIFYICONDATAW {
        cbSize: u32::try_from(std::mem::size_of::<NOTIFYICONDATAW>()).unwrap_or(u32::MAX),
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: ctx.icons[usize::from(state.downloading > 0)],
        ..NOTIFYICONDATAW::default()
    };
    fill(&mut d.szTip, &tooltip(&state));
    d
}

fn with_ctx<R>(f: impl FnOnce(&Ctx) -> R) -> Option<R> {
    CTX.with(|c| c.borrow().as_ref().map(f))
}

/// The tray thread: window, icon, message loop.
fn run(shared: Arc<Shared>, on: OnCmd, ready: tokio::sync::oneshot::Sender<Result<isize, String>>) {
    let class = wide("ldm-tray-window");
    let title = wide("Libre Download Manager");
    let taskbar = wide("TaskbarCreated");
    // SAFETY: every pointer passed points into a live local buffer (`class`,
    // `title`, `taskbar`, `wc`, `msg`) that outlives the call using it; the window
    // procedure has the required signature; handles are only used on this thread.
    unsafe {
        let hinst = GetModuleHandleW(null());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: class.as_ptr(),
            ..WNDCLASSW::default()
        };
        if RegisterClassW(&raw const wc) == 0 {
            let _ = ready.send(Err("couldn't register the tray window".into()));
            return;
        }
        // A plain top-level window that is never shown: unlike a message-only
        // window it can take the foreground, which the popup menu needs to close
        // when the user clicks elsewhere.
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            let _ = ready.send(Err("couldn't create the tray window".into()));
            return;
        }
        let ctx = Ctx {
            on,
            shared,
            icons: [make_icon(false), make_icon(true)],
            taskbar_created: RegisterWindowMessageW(taskbar.as_ptr()),
        };
        let data = icon_data(hwnd, &ctx);
        CTX.with(|c| *c.borrow_mut() = Some(ctx));
        if Shell_NotifyIconW(NIM_ADD, &raw const data) == 0 {
            DestroyWindow(hwnd);
            let _ = ready.send(Err("the taskbar refused the icon".into()));
            return;
        }
        let _ = ready.send(Ok(hwnd as isize));
        let mut msg = MSG::default();
        while GetMessageW(&raw mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&raw const msg);
            DispatchMessageW(&raw const msg);
        }
        if let Some(ctx) = CTX.with(|c| c.borrow_mut().take()) {
            for i in ctx.icons {
                DestroyIcon(i);
            }
        }
    }
}

fn command(cmd: TrayCmd) {
    // Clone the callback out first: it may run for a while.
    if let Some(on) = with_ctx(|c| c.on.clone()) {
        on(cmd);
    }
}

/// Right click: the menu at the pointer; the chosen entry comes back directly.
///
/// # Safety
/// `hwnd` must be the tray window, on its own thread.
unsafe fn show_menu(hwnd: HWND) {
    // SAFETY: (for the whole body) the labels live until the menu is destroyed at
    // the end; `pt` is a valid out pointer; `hwnd` is our window (caller).
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let labels: Vec<Vec<u16>> = MENU.iter().map(|(_, l, _)| wide(l)).collect();
        for ((id, _, cmd), label) in MENU.iter().zip(&labels) {
            if cmd.is_some() {
                AppendMenuW(menu, MF_STRING, *id, label.as_ptr());
            } else {
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
            }
        }
        let mut pt = POINT::default();
        GetCursorPos(&raw mut pt);
        // Documented: foreground first so the menu closes on an outside click, and
        // a null message after it.
        SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            null(),
        );
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        if let Some(cmd) = MENU
            .iter()
            .find(|(id, _, _)| *id != 0 && i32::try_from(*id).is_ok_and(|v| v == chosen))
            .and_then(|(_, _, c)| *c)
        {
            command(cmd);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            // Without NOTIFYICON_VERSION_4 the low word of lParam is the mouse message.
            match u32::try_from(lp & 0xffff).unwrap_or(0) {
                WM_LBUTTONUP => command(TrayCmd::Open),
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    // SAFETY: we are on the tray thread and `hwnd` is its window.
                    unsafe { show_menu(hwnd) }
                }
                _ => {}
            }
            0
        }
        WM_UPDATE => {
            if let Some(d) = with_ctx(|c| icon_data(hwnd, c)) {
                // SAFETY: `d` is a complete NOTIFYICONDATAW for our icon.
                unsafe { Shell_NotifyIconW(NIM_MODIFY, &raw const d) };
            }
            0
        }
        WM_BALLOON => {
            let note = with_ctx(|c| c.shared.balloon.lock().ok().and_then(|mut b| b.take()));
            if let Some(Some((title, body))) = note
                && let Some(mut d) = with_ctx(|c| icon_data(hwnd, c))
            {
                d.uFlags |= NIF_INFO;
                d.dwInfoFlags = NIIF_INFO;
                fill(&mut d.szInfoTitle, &title);
                fill(&mut d.szInfo, &body);
                // SAFETY: as above.
                unsafe { Shell_NotifyIconW(NIM_MODIFY, &raw const d) };
            }
            0
        }
        WM_CLOSE_TRAY => {
            if let Some(d) = with_ctx(|c| icon_data(hwnd, c)) {
                // SAFETY: removes our icon; then our window, on its own thread.
                unsafe {
                    Shell_NotifyIconW(NIM_DELETE, &raw const d);
                    DestroyWindow(hwnd);
                }
            }
            0
        }
        WM_DESTROY => {
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            0
        }
        m if with_ctx(|c| c.taskbar_created) == Some(m) && m != 0 => {
            // Explorer restarted: the icon is gone; add it again.
            if let Some(d) = with_ctx(|c| icon_data(hwnd, c)) {
                // SAFETY: as above.
                unsafe { Shell_NotifyIconW(NIM_ADD, &raw const d) };
            }
            0
        }
        // SAFETY: the default handling for everything else, same arguments.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
