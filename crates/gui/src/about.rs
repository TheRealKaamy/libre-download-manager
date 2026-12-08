//! The About page in Options: what this copy of rdm is, what it uses (memory, graphics) and
//! where it keeps its files, plus "Copy details" for bug reports.

use std::fmt::Write as _;

use egui::{RichText, Ui};
use egui_phosphor::regular as icon;
use rdm_ipc::api::AppReq;
use rdm_ipc::api::{DiagnosticsView, NoticeLevel};

use crate::app::{Pending, RdmApp};
use crate::fmt;
use crate::theme;
use crate::widgets::controls::{self, Kind};
use crate::widgets::form;

/// The GPU the window draws with (from wgpu when the window opened).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphicsInfo {
    /// "Vulkan", "DirectX 12", "OpenGL", "Metal".
    pub api: String,
    pub adapter: String,
    /// "Integrated", "Dedicated", "Software" and so on.
    pub kind: String,
    /// Driver name and version, as the driver reports them.
    pub driver: String,
}

impl GraphicsInfo {
    pub fn from_wgpu(i: &eframe::egui_wgpu::wgpu::AdapterInfo) -> Self {
        use eframe::egui_wgpu::wgpu::{Backend, DeviceType};
        let api = match i.backend {
            Backend::Vulkan => "Vulkan",
            Backend::Dx12 => "DirectX 12",
            Backend::Gl => "OpenGL",
            Backend::Metal => "Metal",
            Backend::BrowserWebGpu => "WebGPU",
            Backend::Noop => "None",
        };
        let kind = match i.device_type {
            DeviceType::IntegratedGpu => "Integrated",
            DeviceType::DiscreteGpu => "Dedicated",
            DeviceType::VirtualGpu => "Virtual",
            DeviceType::Cpu => "Software (no GPU)",
            DeviceType::Other => "Other",
        };
        let driver = [i.driver.trim(), i.driver_info.trim()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        Self {
            api: api.into(),
            adapter: i.name.clone(),
            kind: kind.into(),
            driver,
        }
    }
}

const MEMORY_INFO: &str = "In RAM is all the memory rdm uses right now. Part of \
    it is program code that other programs share.\n\n\
    rdm's own is memory that only rdm uses: running downloads, the list, and the \
    graphics driver while the window is open.\n\n\
    When you close the window to the tray, rdm gives most of the graphics memory back.";

const BUFFERS_INFO: &str = "Downloaded data waits here before rdm writes it to \
    disk. Each connection uses up to 1 MB, and all downloads together stay under the \
    limit shown. When nothing is downloading, this is zero.";

const GRAPHICS_INFO: &str = "rdm uses your graphics card to draw its window. If \
    the window does not open, or rdm closes by itself, try updating your graphics \
    driver.\n\n\
    You can also make rdm draw in another way: start it with WGPU_BACKEND set to \
    dx12, vulkan or gl.";

const LOG_INFO: &str = "rdm writes notes about what it does to this file. If \
    something goes wrong, send this file with your report.";

impl RdmApp {
    /// The page opened: ask the host for fresh numbers.
    pub(crate) fn refresh_diagnostics(&mut self) {
        self.request(AppReq::Diagnostics, Pending::Diagnostics);
    }

    #[expect(clippy::too_many_lines, reason = "split in pass 4 (GUI components)")]
    pub(crate) fn about_page(&mut self, ui: &mut Ui) {
        let pal = theme::palette(ui.ctx());
        let Some(o) = self.options_win.as_ref() else {
            return;
        };
        let d = o.diagnostics.clone();
        let gfx = self.graphics.clone();
        let version = d
            .as_ref()
            .map_or_else(|| env!("CARGO_PKG_VERSION").into(), |d| d.version.clone());

        ui.label(
            RichText::new(format!("rdm {version}"))
                .font(theme::font_bold(theme::TITLE))
                .color(pal.text),
        );
        controls::muted(ui, "Download accelerator, MIT license");
        ui.add_space(theme::SP3);
        // Facts sit close together, like File Info's details.
        ui.spacing_mut().item_spacing.y = 0.0;

        let mut refresh = false;
        let mut copy = false;
        let mut open: Option<String> = None;

        heading_info(ui, "This copy", None);
        match &d {
            Some(d) => {
                row(
                    ui,
                    "System",
                    &format!("{} {}", os_name(&d.os), d.arch),
                    None,
                    None,
                );
                row(
                    ui,
                    "Running for",
                    &fmt::eta_words(d.uptime_secs),
                    None,
                    None,
                );
                if let Some(dir) = &d.state_dir {
                    open = open.or(row(ui, "Data folder", dir, None, Some(dir)));
                }
                match &d.log_file {
                    Some(f) => open = open.or(row(ui, "Log file", f, Some(LOG_INFO), Some(f))),
                    None => {
                        row(ui, "Log file", "Shown in the terminal", None, None);
                    }
                }
            }
            None => controls::muted(ui, "Loading"),
        }

        ui.add_space(theme::SP2);
        heading_info(ui, "Memory", Some(MEMORY_INFO));
        if let Some(d) = &d {
            let opt = |b: Option<u64>| b.map_or_else(|| "Unknown".into(), fmt::size);
            row(ui, "In RAM", &opt(d.resident_bytes), None, None);
            row(ui, "rdm's own", &opt(d.private_bytes), None, None);
            let buffers = format!(
                "{} of {}",
                fmt::size(d.buffer_bytes),
                fmt::size(d.buffer_budget_bytes)
            );
            row(ui, "Write buffers", &buffers, Some(BUFFERS_INFO), None);
            row(ui, "Downloading", &d.running.to_string(), None, None);
            if let Some(t) = d.threads {
                row(ui, "Threads", &t.to_string(), None, None);
            }
        }

        ui.add_space(theme::SP2);
        heading_info(ui, "Graphics", Some(GRAPHICS_INFO));
        match &gfx {
            Some(g) => {
                row(ui, "Drawing with", &g.api, None, None);
                row(ui, "Graphics card", &g.adapter, None, None);
                row(ui, "Type", &g.kind, None, None);
                if !g.driver.is_empty() {
                    row(ui, "Driver", &g.driver, None, None);
                }
            }
            None => {
                row(ui, "Drawing with", "Unknown", None, None);
            }
        }

        ui.add_space(theme::SP3);
        ui.horizontal(|ui| {
            if controls::button(ui, "Copy details", Kind::Secondary, true)
                .on_hover_text("Copy this page as text, to paste into a bug report")
                .clicked()
            {
                copy = true;
            }
            if controls::button(ui, "Refresh", Kind::Secondary, true).clicked() {
                refresh = true;
            }
        });

        if copy {
            ui.ctx()
                .copy_text(report(d.as_ref(), gfx.as_ref(), &version));
            self.notify(NoticeLevel::Info, "Copied");
        }
        if let Some(p) = open
            && let Err(e) = open::that_detached(&p)
        {
            self.notify(NoticeLevel::Error, format!("Couldn't open {p}: {e}"));
        }
        if refresh {
            self.refresh_diagnostics();
        }
    }
}

/// A bold group heading, with an "i" after it when there's more to say.
fn heading_info(ui: &mut Ui, title: &str, info: Option<&str>) {
    let pal = theme::palette(ui.ctx());
    ui.add_space(theme::SP1);
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(title)
                .font(theme::font_bold(theme::BODY))
                .color(pal.text),
        );
        if let Some(i) = info {
            form::info(ui, i);
        }
    });
    ui.add_space(theme::SP1);
}

/// "Label   value (i) [open folder]": the label in the fact column, the value cut
/// short when long (the full text shows on hover). Returns the folder to open
/// when its button was clicked.
fn row(
    ui: &mut Ui,
    label: &str,
    value: &str,
    info: Option<&str>,
    folder_of: Option<&str>,
) -> Option<String> {
    let pal = theme::palette(ui.ctx());
    let mut open = None;
    ui.horizontal(|ui| {
        let (r, resp) = ui.allocate_exact_size(
            egui::vec2(controls::FACT_LABEL_W, 24.0),
            egui::Sense::hover(),
        );
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, label));
        ui.painter().text(
            r.left_center(),
            egui::Align2::LEFT_CENTER,
            label,
            theme::font(theme::BODY),
            pal.text2,
        );
        let trailing = [info.is_some(), folder_of.is_some()]
            .iter()
            .filter(|b| **b)
            .count() as f32;
        ui.scope(|ui| {
            ui.set_max_width((ui.available_width() - trailing * 28.0).max(40.0));
            ui.add(egui::Label::new(RichText::new(value).color(pal.text)).truncate())
                .on_hover_text(value);
        });
        if let Some(i) = info {
            form::info(ui, i);
        }
        if let Some(p) = folder_of
            && controls::flat_button(ui, icon::FOLDER_OPEN, "")
                .on_hover_text("Open the folder")
                .clicked()
        {
            let p = std::path::Path::new(p);
            let dir = if p.is_dir() {
                p
            } else {
                p.parent().unwrap_or(p)
            };
            open = Some(dir.display().to_string());
        }
    });
    open
}

fn os_name(os: &str) -> &str {
    match os {
        "linux" => "Linux",
        "windows" => "Windows",
        "macos" => "macOS",
        other => other,
    }
}

/// Plain text for "Copy details".
pub(crate) fn report(
    d: Option<&DiagnosticsView>,
    g: Option<&GraphicsInfo>,
    version: &str,
) -> String {
    let mut out = format!("rdm {version}\n");
    if let Some(d) = d {
        let _ = writeln!(out, "System: {} {}", os_name(&d.os), d.arch);
        let _ = writeln!(out, "Running for: {}", fmt::eta_words(d.uptime_secs));
        let opt = |b: Option<u64>| b.map_or_else(|| "unknown".into(), fmt::size);
        let _ = write!(
            out,
            "Memory: {} in RAM, {} rdm's own, write buffers {} of {}, {} downloading",
            opt(d.resident_bytes),
            opt(d.private_bytes),
            fmt::size(d.buffer_bytes),
            fmt::size(d.buffer_budget_bytes),
            d.running,
        );
        if let Some(t) = d.threads {
            let _ = write!(out, ", {t} threads");
        }
        out += "\n";
    }
    match g {
        Some(g) => {
            let _ = write!(out, "Graphics: {} on {} ({})", g.api, g.adapter, g.kind);
            if !g.driver.is_empty() {
                let _ = write!(out, ", driver {}", g.driver);
            }
            out += "\n";
        }
        None => out += "Graphics: unknown\n",
    }
    if let Some(d) = d {
        if let Some(p) = &d.state_dir {
            let _ = writeln!(out, "Data folder: {p}");
        }
        if let Some(p) = &d.log_file {
            let _ = writeln!(out, "Log file: {p}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_has_everything_for_a_bug_report() {
        let d = DiagnosticsView {
            version: "0.6.0".into(),
            os: "windows".into(),
            arch: "x86_64".into(),
            uptime_secs: 3720,
            resident_bytes: Some(124_000_000),
            private_bytes: Some(45_000_000),
            threads: None,
            buffer_bytes: 0,
            buffer_budget_bytes: 256 << 20,
            running: 2,
            state_dir: Some(r"C:\Users\a\AppData\Local\rdm".into()),
            log_file: Some(r"C:\Users\a\AppData\Local\rdm\rdm.log".into()),
        };
        let g = GraphicsInfo {
            api: "DirectX 12".into(),
            adapter: "Intel(R) UHD Graphics 620".into(),
            kind: "Integrated".into(),
            driver: "27.20.100.8190".into(),
        };
        let r = report(Some(&d), Some(&g), "0.6.0");
        for want in [
            "rdm 0.6.0",
            "System: Windows x86_64",
            "Running for: 1 h 02 min",
            "124 MB in RAM, 45.0 MB rdm's own",
            "2 downloading",
            "Graphics: DirectX 12 on Intel(R) UHD Graphics 620 (Integrated), driver 27.20.100.8190",
            r"Log file: C:\Users\a\AppData\Local\rdm\rdm.log",
        ] {
            assert!(r.contains(want), "{want:?} missing from:\n{r}");
        }
        assert!(!r.contains("threads"));
        // Before the host answers, there's still something to paste.
        assert_eq!(
            report(None, None, "0.6.0"),
            "rdm 0.6.0\nGraphics: unknown\n"
        );
    }
}
