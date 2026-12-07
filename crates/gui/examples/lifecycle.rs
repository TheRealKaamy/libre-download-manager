//! Window lifecycle test on the current desktop (hide, reopen, child windows).
//!
//! `cargo run -p rdm-gui --example lifecycle -- <mode>`
//! - `hide`:    open, hide the root after 1 s (`ViewportCommand::Visible(false)`), show it
//!   again after 2 s, close at 3 s.
//! - `reopen`:  `run_and_return`: open and close twice in one process.
//! - `dialog`:  root + a fixed-size deferred child viewport; close after 2 s.
//!
//! Prints timestamps to compare with what the compositor shows (like `hyprctl clients`).

use std::time::{Duration, Instant};

use eframe::egui;

fn main() -> eframe::Result<()> {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "reopen".into());
    let opts = || eframe::NativeOptions {
        run_and_return: true,
        viewport: egui::ViewportBuilder::default()
            .with_title("rdm spike")
            .with_app_id("rdm-spike")
            .with_inner_size([480.0, 320.0]),
        ..Default::default()
    };
    match mode.as_str() {
        "hide" => run(opts(), Mode::Hide)?,
        "dialog" => run(opts(), Mode::Dialog)?,
        _ => {
            run(opts(), Mode::Plain)?;
            eprintln!("[spike] first session returned; starting a second one");
            run(opts(), Mode::Plain)?;
            eprintln!("[spike] second session returned");
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Plain,
    Hide,
    Dialog,
}

fn run(opts: eframe::NativeOptions, mode: Mode) -> eframe::Result<()> {
    eframe::run_native(
        "rdm-spike",
        opts,
        Box::new(move |_cc| {
            Ok(Box::new(Spike {
                mode,
                t0: Instant::now(),
                hidden: false,
                shown_again: false,
            }))
        }),
    )
}

struct Spike {
    mode: Mode,
    t0: Instant,
    hidden: bool,
    shown_again: bool,
}

impl eframe::App for Spike {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let t = self.t0.elapsed();
        if self.mode == Mode::Hide {
            if !self.hidden && t > Duration::from_secs(1) {
                eprintln!("[spike] {:.2}s hide", t.as_secs_f32());
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.hidden = true;
            }
            if self.hidden && !self.shown_again && t > Duration::from_secs(2) {
                eprintln!("[spike] {:.2}s show", t.as_secs_f32());
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                self.shown_again = true;
            }
        }
        let end = if self.mode == Mode::Plain { 1 } else { 3 };
        if t > Duration::from_secs(end) {
            eprintln!("[spike] {:.2}s close", t.as_secs_f32());
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let t = self.t0.elapsed();
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("rdm lifecycle spike");
            ui.label(format!("elapsed {:.1}s", t.as_secs_f32()));
        });
        if self.mode == Mode::Dialog {
            ui.ctx().show_viewport_immediate(
                egui::ViewportId::from_hash_of("dialog"),
                egui::ViewportBuilder::default()
                    .with_title("rdm spike dialog")
                    .with_app_id("rdm-spike")
                    .with_inner_size([320.0, 160.0])
                    .with_resizable(false),
                |ui, _class| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        ui.label("fixed-size child viewport");
                    });
                },
            );
        }
    }
}
