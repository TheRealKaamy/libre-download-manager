//! The parts of the main window around the list: the menu bar with the filter
//! pill, the toolbar, the status strip, and a drawn title bar.

mod menus;
mod status;
mod titlebar;
mod toolbar;

pub use titlebar::TitleStyle;
pub(crate) use titlebar::fake_title_panel;

fn shortcut(ctx: &egui::Context, k: egui::Key) -> String {
    ctx.format_shortcut(&egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, k))
}

/// "Ctrl++" rather than egui's "Ctrl+Plus".
fn shortcut_sym(ctx: &egui::Context, sym: &str) -> String {
    let base = shortcut(ctx, egui::Key::Num0);
    format!("{}{sym}", base.strip_suffix('0').unwrap_or(&base))
}
