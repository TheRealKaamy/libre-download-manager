//! egui/eframe user interface, hosted by the `libre-download-manager` binary.
//! Talks to the host only through [`ldm_ipc::api::Client`].
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod app;
mod bidi;
pub mod chrome;
mod fallback;
pub mod fmt;
mod list;
mod sidebar;
pub mod store;
pub mod theme;
pub mod widgets;
mod win;

pub use app::{Action, Density, LdmApp};
pub use chrome::TitleStyle;
use ldm_ipc::api::{Client, NoticeLevel};
pub use win::GraphicsInfo;

struct Shell {
    app: LdmApp,
}

impl eframe::App for Shell {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.app.logic(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.app.frame(ui);
    }
}

/// GUI options from the host's command line.
#[derive(Debug, Clone, Default)]
pub struct GuiOptions {
    /// Draw title bars inside the windows (debugging on Hyprland); overrides
    /// `LDM_TITLEBAR`.
    pub fake_titlebar: Option<TitleStyle>,
    /// Open Add URL at once with this text (empty: blank).
    pub add_url: Option<String>,
    /// Open the batch window at once.
    pub batch: bool,
    /// Ask "Quit LDM?" at once (the tray's Quit while downloads run).
    pub quit: bool,
    /// Offer to add these links at once, which the user copied.
    pub copied: Vec<String>,
    /// Tell the user this at once (how an update went).
    pub notice: Option<(NoticeLevel, String)>,
    /// Closing the main window quits LDM (no tray): ask first while downloads run.
    pub quit_on_close: bool,
    /// The window icon (RGBA, square), from `ldm_platform::icon`.
    pub icon: Option<(Vec<u8>, u32)>,
}

/// A light GPU footprint: a download manager must never take the GPU from a game.
/// eframe asks for the high-performance GPU by default, which on a laptop with two
/// wakes the discrete one; we ask for the low-power (integrated) GPU instead
/// (`WGPU_POWER_PREF=high` still overrides). One queued frame keeps the swapchain
/// small. The renderer is dropped whenever the window closes to the tray.
fn wgpu_options(backends: Backends) -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::{SurfaceConfig, WgpuConfiguration, WgpuSetup, wgpu};
    let mut o = WgpuConfiguration::default().with_surface_config(SurfaceConfig {
        present_mode: present_mode(on_wayland()),
        ..SurfaceConfig::LOW_LATENCY
    });
    if let WgpuSetup::CreateNew(c) = &mut o.wgpu_setup {
        c.power_preference =
            wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::LowPower);
        c.instance_descriptor.backends = backends;
    }
    o
}

/// How a drawn frame gets to the screen.
///
/// On Wayland we don't wait for the screen. The desktop never shows a window that
/// others cover completely, so that wait would not end, and as all our windows
/// share one thread, LDM would freeze. We don't draw more often without the wait:
/// winit already keeps to the speed of the screen on Wayland.
fn present_mode(wayland: bool) -> PresentMode {
    if wayland {
        PresentMode::AutoNoVsync
    } else {
        PresentMode::AutoVsync
    }
}

/// Whether winit will use Wayland (by its own rule).
fn on_wayland() -> bool {
    cfg!(target_os = "linux")
        && ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()))
}

use eframe::egui_wgpu::wgpu::{Backends, PresentMode};

/// The graphics APIs to try, in this order. If `WGPU_BACKEND` is set (for example
/// `vulkan`, `gl` or `dx12`), only that one is tried.
///
/// We give wgpu one API at a time. It loads the driver of every API it is given,
/// and a driver stays in memory until LDM quits, even after the window closes to
/// the tray. On Linux with NVIDIA, Vulkan and GL together left about 110 MiB in
/// the tray; Vulkan alone left about 40 MiB.
/// - Windows: DX12 only. Otherwise wgpu tries Vulkan first, and old Intel Vulkan
///   drivers (`igvk64.dll`, for example 27.20.100.8190 from 2020) crash LDM inside
///   the driver, where we can't catch it. Every Windows 10 and 11 driver has DX12,
///   and without a usable GPU it falls back to WARP, which draws in software.
/// - Linux: Vulkan, then GL for computers without a Vulkan driver.
/// - macOS: Metal.
fn backend_order() -> Vec<Backends> {
    if let Some(b) = Backends::from_env() {
        return vec![b];
    }
    if cfg!(windows) {
        vec![Backends::DX12]
    } else if cfg!(target_os = "macos") {
        vec![Backends::METAL]
    } else {
        vec![Backends::VULKAN, Backends::GL]
    }
}

/// Run a GUI session until the main window closes.
pub fn run(client: Box<dyn Client>, gui: &GuiOptions) -> Result<(), String> {
    let fake = gui.fake_titlebar.or_else(|| {
        std::env::var("LDM_TITLEBAR")
            .ok()
            .as_deref()
            .and_then(TitleStyle::from_key)
    });
    // eframe picks the GPU before it builds the app. If that fails, we still have
    // the client, so we try the next graphics API.
    let slot = std::rc::Rc::new(std::cell::RefCell::new(Some(client)));
    let mut last = String::from("no graphics API to try");
    for backends in backend_order() {
        if slot.borrow().is_none() {
            break;
        }
        match session(slot.clone(), gui, fake, backends) {
            Ok(()) => return Ok(()),
            Err(eframe::Error::Wgpu(e)) if slot.borrow().is_some() => {
                tracing::warn!(?backends, %e, "graphics API unavailable; trying the next one");
                last = e.to_string();
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(last)
}

fn session(
    slot: std::rc::Rc<std::cell::RefCell<Option<Box<dyn Client>>>>,
    gui: &GuiOptions,
    fake: Option<TitleStyle>,
    backends: Backends,
) -> Result<(), eframe::Error> {
    let opts = eframe::NativeOptions {
        run_and_return: true,
        viewport: egui::ViewportBuilder::default()
            .with_title("Libre Download Manager")
            .with_app_id("libre-download-manager")
            .with_inner_size([1120.0, 700.0])
            .with_min_inner_size([640.0, 400.0])
            .with_decorations(fake.is_none()),
        wgpu_options: wgpu_options(backends),
        ..Default::default()
    };
    let opts = match &gui.icon {
        Some((rgba, size)) => eframe::NativeOptions {
            viewport: opts.viewport.with_icon(egui::IconData {
                rgba: rgba.clone(),
                width: *size,
                height: *size,
            }),
            ..opts
        },
        None => opts,
    };
    let (add_url, batch, quit, quit_on_close) =
        (gui.add_url.clone(), gui.batch, gui.quit, gui.quit_on_close);
    let (copied, notice) = (gui.copied.clone(), gui.notice.clone());
    eframe::run_native(
        "Libre Download Manager",
        opts,
        Box::new(move |cc| {
            let client = slot
                .borrow_mut()
                .take()
                .ok_or("the GUI client was already taken")?;
            theme::install(&cc.egui_ctx);
            let mut app = LdmApp::new(client);
            app.set_graphics(
                cc.wgpu_render_state
                    .as_ref()
                    .map(|rs| GraphicsInfo::from_wgpu(&rs.adapter.get_info())),
            );
            app.set_fake_titlebar(fake);
            app.set_quit_on_close(quit_on_close);
            app.show_requested(add_url, batch, quit);
            app.offer_copied(&copied);
            if let Some((level, text)) = notice {
                app.notify(level, text);
            }
            Ok(Box::new(Shell { app }))
        }),
    )
}
