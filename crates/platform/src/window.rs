//! Cleaning up after a GUI session.

/// Finish closing the windows of a GUI session that just ended. Call it on the
/// thread that ran the session.
///
/// The GUI closes its other windows before the main one, but not when all of them
/// are minimized: no frame is drawn then. On Windows the main window could still
/// stay on screen and not respond. winit destroys a window only when its thread
/// handles a message for it, and eframe leaves its event loop after the first one.
/// Other systems have nothing to finish.
pub fn finish_closing() {
    #[cfg(windows)]
    crate::win::window::finish_closing();
}
