//! Offscreen renders of the GUI (kittest + wgpu), for looking at the UI without
//! opening a window on the desktop. Ignored by default (needs a GPU adapter):
//!
//! `just renders` writes PNGs to `target/gui-renders/` (or `$RDM_RENDER_DIR`).

mod common;

use std::path::PathBuf;

use common::{Fake, demo};
use egui::{Key, Modifiers, Theme};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use rdm_gui::RdmApp;
use rdm_ipc::api::Snapshot;

fn out_dir() -> PathBuf {
    let d = std::env::var_os("RDM_RENDER_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/gui-renders")
        });
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn harness(snap: Snapshot, theme: Theme, size: egui::Vec2, ppp: f32) -> Harness<'static, RdmApp> {
    let app = RdmApp::new(Box::new(Fake::new(snap)));
    let mut h = Harness::builder()
        .with_size(size)
        .with_pixels_per_point(ppp)
        .with_theme(theme)
        .wgpu()
        .build_ui_state(
            |ui, app: &mut RdmApp| {
                // A root Ui over the whole viewport, as eframe gives the app (kittest's
                // own wraps the app in an 8 px margin).
                let ctx = ui.ctx().clone();
                let mut root = egui::Ui::new(
                    ctx.clone(),
                    egui::Id::new("render-root"),
                    egui::UiBuilder::new()
                        .layer_id(egui::LayerId::background())
                        .max_rect(ctx.viewport_rect()),
                );
                app.frame(&mut root);
            },
            app,
        );
    h.run();
    h
}

/// Take the pointer out of the window: no hover card, no painted cursor.
fn park(h: &mut Harness<'_, RdmApp>) {
    h.event(egui::Event::PointerGone);
    h.run();
}

fn save(h: &mut Harness<'_, RdmApp>, name: &str) {
    let img = h.render().unwrap();
    let p = out_dir().join(format!("{name}.png"));
    img.save(&p).unwrap();
    eprintln!("wrote {}", p.display());
}

type Scene = fn(&mut Harness<'_, RdmApp>);

fn scenes() -> Vec<(&'static str, Scene)> {
    vec![
        ("main", |h| park(h)),
        ("select", |h| {
            h.get_by_label("conference-talk-2026-keynote.mp4").click();
            h.run();
            h.hover_at(egui::pos2(700.0, 330.0));
            h.run();
        }),
        ("menu-file", |h| {
            h.get_by_label("File").click();
            h.run();
        }),
        ("menu-downloads", |h| {
            h.get_by_label("lecture-notes-week-9.pdf").click();
            h.run();
            h.get_by_label("Downloads").click();
            h.run();
        }),
        ("menu-view", |h| {
            h.get_by_label("View").click();
            h.run();
        }),
        ("context-row", |h| {
            h.get_by_label("ubuntu-26.04-desktop-amd64.iso").click();
            h.run();
            h.get_by_label("ubuntu-26.04-desktop-amd64.iso")
                .click_secondary();
            h.run();
        }),
        ("context-submenu", |h| {
            h.get_by_label("lecture-notes-week-9.pdf").click();
            h.run();
            h.get_by_label("lecture-notes-week-9.pdf").click_secondary();
            h.run();
            h.get_by_label("Move to queue").hover();
            h.run();
        }),
        ("columns", |h| {
            h.get_by_label("Sort by Size").click_secondary();
            h.run();
        }),
        ("compact", |h| {
            h.get_by_label("View").click();
            h.run();
            h.get_by_label("Compact").click();
            h.run();
            park(h);
        }),
        ("filter", |h| {
            h.key_press_modifiers(Modifiers::COMMAND, Key::F);
            h.run();
            h.get_by_role(egui::accesskit::Role::TextInput)
                .type_text("zip");
            h.run();
            park(h);
        }),
        ("empty-view", |h| {
            h.get_by_label_contains("Synchronization").click();
            h.run();
            park(h);
        }),
        ("add-url", |h| {
            park(h);
            h.key_press_modifiers(Modifiers::COMMAND, Key::N);
            h.run();
        }),
        ("delete", |h| {
            h.get_by_label("expired-link.zip").click();
            h.run();
            park(h);
            h.key_press(Key::Delete);
            h.run();
        }),
    ]
}

#[test]
#[ignore = "renders PNGs with wgpu; run with `just renders`"]
fn render_screens() {
    let only = std::env::var("RDM_RENDER_ONLY").ok();
    for (theme, t) in [(Theme::Dark, "dark"), (Theme::Light, "light")] {
        for (name, scene) in scenes() {
            if only.as_deref().is_some_and(|o| !name.contains(o)) {
                continue;
            }
            let mut h = harness(demo(), theme, egui::vec2(1280.0, 800.0), 1.0);
            scene(&mut h);
            save(&mut h, &format!("{t}-{name}"));
        }
        // Narrow (half-screen tiling) and 150 % scale.
        let mut h = harness(demo(), theme, egui::vec2(760.0, 720.0), 1.0);
        park(&mut h);
        save(&mut h, &format!("{t}-narrow"));
        let mut h = harness(demo(), theme, egui::vec2(1280.0, 800.0), 1.5);
        park(&mut h);
        save(&mut h, &format!("{t}-scale150"));
    }
}
