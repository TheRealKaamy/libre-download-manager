//! egui/eframe user interface, hosted by the `rdm` binary.
//! Talks to the host only through [`rdm_ipc::api::Client`].
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod app;
mod batch;
pub mod chrome;
mod dialogs;
pub mod fmt;
mod list;
mod options_win;
mod progress_win;
mod queues_win;
mod sidebar;
pub mod store;
pub mod theme;
pub mod widgets;

pub use app::{Action, Density, RdmApp};
pub use chrome::TitleStyle;
use rdm_ipc::api::Client;

struct Shell {
    app: RdmApp,
}

impl eframe::App for Shell {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.app.frame(ui);
    }
}

/// GUI options from the host's command line.
#[derive(Debug, Clone, Default)]
pub struct GuiOptions {
    /// Draw title bars inside the windows (debugging on Hyprland); overrides
    /// `RDM_TITLEBAR`.
    pub fake_titlebar: Option<TitleStyle>,
    /// Open Add URL at once with this text (empty: blank).
    pub add_url: Option<String>,
    /// Open the batch window at once.
    pub batch: bool,
    /// Ask "Quit rdm?" at once (the tray's Quit while downloads run).
    pub quit: bool,
    /// Closing the main window quits rdm (no tray): ask first while downloads run.
    pub quit_on_close: bool,
    /// The window icon (RGBA, square), from `rdm_platform::icon`.
    pub icon: Option<(Vec<u8>, u32)>,
}

/// A light GPU footprint: a download manager must never take the GPU from a game.
/// eframe asks for the high-performance GPU by default, which on a laptop with two
/// wakes the discrete one; we ask for the low-power (integrated) GPU instead
/// (`WGPU_POWER_PREF=high` still overrides). One queued frame keeps the swapchain
/// small. The renderer is dropped whenever the window closes to the tray.
///
/// On Windows we use DX12 only. wgpu otherwise tries Vulkan first, and old Intel
/// Vulkan drivers (`igvk64.dll`, e.g. 27.20.100.8190 from 2020) crash the process
/// with an access violation inside the driver, which we cannot catch. Just
/// enumerating Vulkan loads that driver, so Vulkan is left out entirely. DX12 is
/// what every Windows 10/11 GPU driver ships, and it falls back to WARP (software)
/// when no GPU is usable. `WGPU_BACKEND=vulkan` (or `gl`) still overrides.
fn wgpu_options() -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::{SurfaceConfig, WgpuConfiguration, WgpuSetup, wgpu};
    let mut o = WgpuConfiguration::default().with_surface_config(SurfaceConfig::LOW_LATENCY);
    if let WgpuSetup::CreateNew(c) = &mut o.wgpu_setup {
        c.power_preference =
            wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::LowPower);
        if cfg!(windows) {
            c.instance_descriptor.backends =
                wgpu::Backends::from_env().unwrap_or(wgpu::Backends::DX12);
        }
    }
    o
}

/// Run a GUI session until the main window closes.
pub fn run(client: Box<dyn Client>, gui: GuiOptions) -> Result<(), String> {
    let fake = gui.fake_titlebar.or_else(|| {
        std::env::var("RDM_TITLEBAR")
            .ok()
            .as_deref()
            .and_then(TitleStyle::from_key)
    });
    let opts = eframe::NativeOptions {
        run_and_return: true,
        viewport: egui::ViewportBuilder::default()
            .with_title("rdm")
            .with_app_id("rdm")
            .with_inner_size([1120.0, 700.0])
            .with_min_inner_size([640.0, 400.0])
            .with_decorations(fake.is_none()),
        wgpu_options: wgpu_options(),
        ..Default::default()
    };
    let opts = match gui.icon {
        Some((rgba, size)) => eframe::NativeOptions {
            viewport: opts.viewport.with_icon(egui::IconData {
                rgba,
                width: size,
                height: size,
            }),
            ..opts
        },
        None => opts,
    };
    eframe::run_native(
        "rdm",
        opts,
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx);
            let mut app = RdmApp::new(client);
            app.set_fake_titlebar(fake);
            app.set_quit_on_close(gui.quit_on_close);
            app.show_requested(gui.add_url, gui.batch, gui.quit);
            Ok(Box::new(Shell { app }))
        }),
    )
    .map_err(|e| e.to_string())
}
