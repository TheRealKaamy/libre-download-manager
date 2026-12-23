//! Offscreen renders of the GUI (kittest + wgpu), for looking at the UI without
//! opening a window on the desktop. Ignored by default (needs a GPU adapter):
//!
//! `just renders` writes PNGs to `target/gui-renders/` (or `$LDM_RENDER_DIR`).

mod common;

use std::path::PathBuf;

use common::{Fake, demo};
use egui::{Key, Modifiers, Theme};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use ldm_gui::LdmApp;
use ldm_ipc::api::{ItemId, Snapshot, UpdateStep, UpdateView};

fn out_dir() -> PathBuf {
    let d = std::env::var_os("LDM_RENDER_DIR").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/gui-renders"),
        PathBuf::from,
    );
    std::fs::create_dir_all(&d).unwrap();
    d
}

thread_local! {
    /// The fake host of the scene being rendered (scenes inject events through it).
    static FAKE: std::cell::RefCell<Option<Fake>> = const { std::cell::RefCell::new(None) };
}

fn program_field<'a>(h: &'a egui_kittest::Harness<'_, ldm_gui::LdmApp>) -> egui_kittest::Node<'a> {
    h.query_all_by_label("Program")
        .find(|n| {
            egui_kittest::kittest::NodeT::accesskit_node(n).role()
                == egui::accesskit::Role::TextInput
        })
        .unwrap()
}

/// Let the batch list settle and its size lookups come back (it asks for timed
/// repaints meanwhile, so `run` would not settle).
fn settle_batch(h: &mut egui_kittest::Harness<'_, ldm_gui::LdmApp>) {
    for _ in 0..3 {
        h.step();
    }
    std::thread::sleep(std::time::Duration::from_millis(900));
    for _ in 0..40 {
        h.step();
    }
}

fn push(e: ldm_ipc::api::Event) {
    FAKE.with(|f| f.borrow().as_ref().unwrap().push_event(e));
}

/// The update window, opened from the status bar's `note`, with the update
/// changed by `change`.
fn update(h: &mut Harness<'_, LdmApp>, change: impl FnOnce(&mut UpdateView), note: &str) {
    let mut u = common::update_view();
    change(&mut u);
    push(ldm_ipc::api::Event::UpdateChanged(u));
    h.run();
    h.get_by_label_contains(note).click();
    h.run();
}

/// Connection detail for the conference talk (item 4), as the host sends it: 16
/// connections that started at even splits and run at different speeds, with the
/// newest bytes still in write buffers, plus a few finished stolen tails.
fn push_detail(id: i64) {
    let mut p = common::progress(id, 181_000_000, 0.37, 16, 1.75e6);
    let seg = 181_000_000u64 / 16;
    p.spans = (0..16u64)
        .map(|i| {
            let start = i * seg;
            let end = if i == 15 { 181_000_000 } else { start + seg };
            let frac = [
                0.62, 0.35, 0.48, 0.21, 0.55, 0.3, 0.41, 0.27, 0.5, 0.38, 0.24, 0.45, 0.33, 0.29,
                0.52, 0.19,
            ][usize::try_from(i).unwrap()];
            let cursor = start + ldm_model::num::f64_to_u64((end - start) as f64 * frac);
            ldm_ipc::api::Span {
                start,
                end,
                cursor,
                durable: cursor.saturating_sub(1_400_000).max(start),
                live: 1,
            }
        })
        .collect();
    p.received = p.spans.iter().map(|s| s.cursor - s.start).sum();
    p.durable = p.spans.iter().map(|s| s.durable - s.start).sum();
    let connections = (0..16)
        .map(|i| ldm_ipc::api::ConnectionView {
            id: i + 1,
            peer: format!("203.0.113.{}:443", 10 + i % 3),
            bytes: 4_000_000 + u64::from(i) * 173_000,
            speed: 60e3 + f64::from((i * 7) % 11) * 15e3,
        })
        .collect();
    push(ldm_ipc::api::Event::Detail(ldm_ipc::api::DetailView {
        progress: p,
        connections,
        avg_speed: 1.62e6,
    }));
}

fn open_details(h: &mut Harness<'_, LdmApp>) {
    h.get_by_label("conference-talk-2026-keynote.mp4").click();
    h.run();
    h.key_press(Key::Enter);
    h.run();
    push_detail(4);
    h.run();
}

fn harness(snap: Snapshot, theme: Theme, size: egui::Vec2, ppp: f32) -> Harness<'static, LdmApp> {
    let fake = Fake::new(snap);
    FAKE.with(|f| *f.borrow_mut() = Some(fake.clone()));
    let app = LdmApp::new(Box::new(fake));
    let mut h = Harness::builder()
        .with_size(size)
        .with_pixels_per_point(ppp)
        .with_theme(theme)
        .wgpu()
        .build_ui_state(
            |ui, app: &mut LdmApp| {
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
fn park(h: &mut Harness<'_, LdmApp>) {
    h.event(egui::Event::PointerGone);
    h.run();
}

fn save(h: &mut Harness<'_, LdmApp>, name: &str) {
    let img = h.render().unwrap();
    let p = out_dir().join(format!("{name}.png"));
    img.save(&p).unwrap();
    eprintln!("wrote {}", p.display());
}

type Scene = fn(&mut Harness<'_, LdmApp>);

#[expect(clippy::too_many_lines, reason = "a table of render scenes")]
fn scenes() -> Vec<(&'static str, Scene)> {
    vec![
        ("main", |h| park(h)),
        ("main-update-downloading", |h| {
            let half = |u: &mut UpdateView| {
                (u.step, u.received) = (UpdateStep::Downloading, 5_300_000);
            };
            update(h, half, "Downloading LDM 0.15.0");
            h.get_by_label("Hide").click();
            h.run();
            park(h);
        }),
        ("main-titlebar-gnome", |h| {
            h.state_mut()
                .set_fake_titlebar(Some(ldm_gui::TitleStyle::Gnome));
            h.run();
            park(h);
        }),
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
        ("status-offline", |h| {
            push(ldm_ipc::api::Event::Network { online: false });
            h.run();
        }),
        ("context-queue-when-done", |h| {
            // A download holds "shut down"; the queue's menu offers to move it.
            h.state_mut().act(ldm_gui::Action::SetWhenDone(
                ldm_gui::store::Holder::Item(ItemId(3)),
                Some(ldm_ipc::api::WhenDone::Shutdown),
            ));
            h.run();
            h.get_by_label_contains("Main queue").click_secondary();
            h.run();
            h.get_by_label("When the queue finishes").hover();
            h.run();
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
        ("names-scripts", names_scripts),
        ("delete", |h| {
            h.get_by_label("expired-link.zip").click();
            h.run();
            park(h);
            h.key_press(Key::Delete);
            h.run();
        }),
    ]
}

/// Names in other scripts: Persian (right to left, with digits), mixed Latin
/// and Persian, Japanese, an emoji, and a decomposed accent (as macOS writes
/// file names). Fonts come from the system.
fn names_scripts(h: &mut Harness<'_, LdmApp>) {
    let base = demo().items[0].clone();
    let names = [
        "گزارش نهایی.pdf",
        "فیلم سفر شمال ۱۴۰۳.mp4",
        "Final report - گزارش پروژه v2.docx",
        "日本語ファイル.zip",
        "🎵 mix.mp3",
        "nai\u{308}ve.txt",
    ];
    for (id, n) in (900..).zip(names) {
        push(ldm_ipc::api::Event::ItemAdded(ldm_ipc::api::ItemView {
            id: ItemId(id),
            name: n.to_string(),
            ..base.clone()
        }));
    }
    // Fallback fonts load on a thread of their own.
    for _ in 0..20 {
        h.run();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    park(h);
}

fn type_url(h: &mut Harness<'_, LdmApp>, url: &str) {
    h.key_press_modifiers(Modifiers::COMMAND, Key::N);
    h.run();
    h.query_all_by_role(egui::accesskit::Role::TextInput)
        .find(egui_kittest::Node::is_focused)
        .unwrap()
        .type_text(url);
    h.run();
}

const TALK: &str = "https://media.example.com/files/conference-talk-2026-keynote.mp4";

/// The menu bar in motion.
fn menu_scenes() -> Vec<(&'static str, Scene)> {
    vec![("menu-switch", |h| {
        // File opened, then the pointer moved to Queues: its menu took over.
        h.get_by_label("File").click();
        h.run();
        h.get_by_label("Queues").hover();
        for _ in 0..20 {
            h.run();
        }
    })]
}

/// Dialog scenes: run with the main window, then shrink to the dialog's window size.
#[expect(clippy::too_many_lines, reason = "a table of render scenes")]
fn dialog_scenes() -> Vec<(&'static str, Scene)> {
    vec![
        ("dlg-add-url", |h| type_url(h, TALK)),
        ("dlg-add-url-history", |h| {
            for u in [
                "https://cdimage.example.com/26.04/ubuntu-26.04-desktop-amd64.iso",
                "https://data.example.org/weather/dataset-weather-2025.parquet.zip",
            ] {
                type_url(h, u);
                h.key_press(Key::Enter);
                h.run();
                h.get_by_label("Start download").click();
                h.run();
            }
            type_url(h, "");
            h.get_by_label("Recent addresses").click();
            h.run();
        }),
        ("dlg-add-url-error", |h| {
            type_url(h, "https://offline.example.net/archive.zip");
            h.key_press(Key::Enter);
            h.run();
        }),
        ("dlg-file-info", |h| {
            type_url(h, TALK);
            h.key_press(Key::Enter);
            h.run();
        }),
        ("tip-file-info-checksum", |h| {
            type_url(
                h,
                "https://mirror.example.org/withsum/distro-24.04-desktop-amd64.iso",
            );
            h.key_press(Key::Enter);
            h.run();
            h.get_by_label_contains("Info: The server sent this checksum")
                .hover();
            h.run_steps(30);
        }),
        ("dlg-duplicate", |h| {
            type_url(h, "https://example.org/dup.bin");
            h.key_press(Key::Enter);
            h.run();
            h.get_by_label("Start download").click();
            h.run();
        }),
        ("dlg-delete", |h| {
            h.get_by_label("expired-link.zip").click();
            h.run();
            h.key_press(Key::Delete);
            h.run();
        }),
        ("dlg-quit", |h| {
            h.state_mut().act(ldm_gui::Action::Quit);
            h.run();
        }),
        ("dlg-progress", open_details),
        ("dlg-progress-collapsed", |h| {
            open_details(h);
            h.get_by_label_contains("Hide details").click();
            h.run();
        }),
        ("dlg-progress-limit", |h| {
            open_details(h);
            h.get_by_label("Speed limit").click();
            h.run();
            h.get_by_label("500 KB/s").click();
            h.run();
        }),
        ("dlg-progress-titlebar", |h| {
            h.state_mut()
                .set_fake_titlebar(Some(ldm_gui::TitleStyle::Windows));
            open_details(h);
        }),
        ("dlg-progress-connections", |h| {
            open_details(h);
            h.get_by_label("Connections").click();
            h.run();
        }),
        ("dlg-progress-speed", |h| {
            open_details(h);
            let samples: Vec<(f32, f64)> = (0..240)
                .map(|i| {
                    let t = i as f32 * 0.5;
                    let v = 1.6e6
                        + 0.35e6 * f64::from((t / 7.0).sin())
                        + 0.12e6 * f64::from((t * 1.3).cos());
                    (t, v)
                })
                .collect();
            h.state_mut().inject_speed_history(ItemId(4), &samples);
            h.get_by_label("Speed").click();
            h.run();
        }),
        ("dlg-progress-when-done", |h| {
            open_details(h);
            h.get_by_label("When done").click();
            h.run();
        }),
        ("dlg-queues", |h| {
            h.get_by_label("Scheduler").click();
            h.run();
            h.get_by_label("nightly").click();
            h.run();
        }),
        ("dlg-queues-files", |h| {
            h.get_by_label("Scheduler").click();
            h.run();
            h.get_by_label("Files").click();
            h.run();
            h.get_by_label("lecture-notes-week-9.pdf").click();
            h.run();
        }),
        ("dlg-queues-settings", |h| {
            h.get_by_label("Scheduler").click();
            h.run();
            h.get_by_label("nightly").click();
            h.run();
            h.get_by_label("Settings").click();
            h.run();
        }),
        ("dlg-queues-sync", |h| {
            h.get_by_label("Scheduler").click();
            h.run();
            h.get_by_label("Synchronization").click();
            h.run();
            h.get_by_label("Check for changes every").click();
            h.run();
        }),
        ("dlg-options", |h| {
            h.get_by_label("Options").click();
            h.run();
        }),
        ("dlg-options-downloads", |h| {
            h.get_by_label("Options").click();
            h.run();
            h.get_by_label("Downloads").click();
            h.run();
        }),
        ("menu-options-copied-links", |h| {
            h.get_by_label("Options").click();
            h.run();
            h.get_by_label("Downloads").click();
            h.run();
            h.get_by_label("What to do with copied links").click();
            h.run();
        }),
        ("tip-options-copied-links", |h| {
            h.get_by_label("Options").click();
            h.run();
            h.get_by_label("Downloads").click();
            h.run();
            h.get_by_label_contains("Info: What LDM does").hover();
            h.run_steps(30);
        }),
        ("dlg-options-save-to", |h| {
            h.get_by_label("Options").click();
            h.run();
            h.get_by_label("Save to").click();
            h.run();
        }),
        ("dlg-options-limits", |h| {
            h.get_by_label("Options").click();
            h.run();
            h.get_by_label("Limits").click();
            h.run();
            h.get_by_label("Limit how much queues download").click();
            h.run();
        }),
        ("dlg-options-browsers", |h| {
            h.get_by_label("Options").click();
            h.run();
            h.get_by_label("Browsers").click();
            h.run();
            h.get_by_label("Set up").click();
            h.run();
            h.run();
        }),
        ("dlg-options-about", |h| {
            h.state_mut().set_graphics(Some(ldm_gui::GraphicsInfo {
                api: "Vulkan".into(),
                adapter: "NVIDIA GeForce GTX 1650".into(),
                kind: "Dedicated".into(),
                driver: "NVIDIA 620.73.04".into(),
            }));
            h.get_by_label("Options").click();
            h.run();
            h.get_by_label("About").click();
            h.run();
            h.run();
        }),
        ("dlg-options-about-end", |h| {
            h.state_mut().set_graphics(Some(ldm_gui::GraphicsInfo {
                api: "DirectX 12".into(),
                adapter: "Intel(R) UHD Graphics 620".into(),
                kind: "Integrated".into(),
                driver: "27.20.100.8190".into(),
            }));
            h.get_by_label("Options").click();
            h.run();
            h.get_by_label("About").click();
            h.run();
            h.run();
            // Fit the dialog first (as `render_dialogs` does after the scene),
            // then wheel over the page to its end.
            for _ in 0..2 {
                let size = h.state().inline_dialog_size().expect("a dialog is open");
                h.set_size(size);
                h.run();
            }
            h.get_by_label("Threads").hover();
            h.run();
            h.event(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -2000.0),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
            });
            h.run_steps(40);
            park(h);
        }),
        ("tip-options-about-memory", |h| {
            h.get_by_label("Options").click();
            h.run();
            h.get_by_label("About").click();
            h.run();
            h.get_by_label_contains("Info: In RAM is").hover();
            h.run_steps(30);
        }),
        ("tip-options-limits", |h| {
            h.get_by_label("Options").click();
            h.run();
            h.get_by_label("Limits").click();
            h.run();
            h.get_by_label_contains("Info: Queues stop").hover();
            h.run_steps(30);
        }),
        ("dlg-batch-browser", |h| {
            let links = (1..=20)
                .map(|i| ldm_ipc::api::BrowserLink {
                    url: format!("https://dl.example.org/season-2/episode-{i:02}.mkv"),
                    text: Some(format!("Episode {i}")),
                    cookies: Some("session=1".into()),
                })
                .collect();
            FAKE.with(|f| {
                f.borrow()
                    .as_ref()
                    .unwrap()
                    .s
                    .lock()
                    .unwrap()
                    .link_batches
                    .push(ldm_ipc::api::LinkBatch {
                        page: Some("https://www.example.org/shows/season-2".into()),
                        user_agent: None,
                        links,
                    });
            });
            push(ldm_ipc::api::Event::Captured);
            h.run_steps(4);
            h.get_by_label("https://dl.example.org/season-2/episode-03.mkv")
                .click();
            h.run_steps(2);
            h.query_all_by_label("Queue")
                .find(|n| n.accesskit_node().role() != egui::accesskit::Role::Label)
                .unwrap()
                .click();
            h.run_steps(2);
            h.get_by_label("New queue...").click();
            h.run_steps(2);
            settle_batch(h);
        }),
        ("dlg-batch", |h| {
            h.get_by_label("File").click();
            h.run();
            h.get_by_label("Add many downloads...").click();
            h.run();
            h.get_by_label("Address")
                .type_text("https://files.example.net/archive.part*.rar");
            settle_batch(h);
        }),
        ("dlg-batch-pasted", |h| {
            h.state_mut().act(ldm_gui::Action::Batch(Some(
                "https://mirror.example.org/set/photos-1.zip\nhttps://mirror.example.org/set/photos-2.zip\nhttps://mirror.example.org/set/photos-3.zip".into(),
            )));
            settle_batch(h);
        }),
        ("dlg-batch-run", |h| {
            h.state_mut().act(ldm_gui::Action::Batch(Some(
                "https://mirror.example.org/set/backup.part1.rar\nhttps://mirror.example.org/set/backup.part2.rar".into(),
            )));
            settle_batch(h);
            h.query_all_by_label("When done")
                .find(|n| {
                    egui_kittest::kittest::NodeT::accesskit_node(n).role()
                        != egui::accesskit::Role::Label
                })
                .unwrap()
                .click();
            settle_batch(h);
            h.get_by_label("Run a program").click();
            settle_batch(h);
            program_field(h).click();
            settle_batch(h);
            program_field(h).type_text("/usr/bin/7z");
            settle_batch(h);
        }),
        ("dlg-countdown", |h| {
            push(ldm_ipc::api::Event::Countdown(
                ldm_ipc::api::CountdownView {
                    action: ldm_ipc::api::WhenDone::Shutdown,
                    reason: "Main queue finished".into(),
                    deadline_unix: jiff::Timestamp::now().as_second() + 47,
                },
            ));
            h.run();
        }),
        ("dlg-complete", |h| {
            push(ldm_ipc::api::Event::Finished {
                id: ItemId(6),
                by_queue: false,
            });
            h.run();
        }),
        ("dlg-update-offered", |h| {
            update(h, |_| {}, "LDM 0.15.0 is out");
        }),
        ("dlg-update-portable", |h| {
            let portable = |u: &mut UpdateView| (u.can_install, u.size) = (false, None);
            update(h, portable, "LDM 0.15.0 is out");
        }),
        ("dlg-update-downloading", |h| {
            let half = |u: &mut UpdateView| {
                (u.step, u.received) = (UpdateStep::Downloading, 5_300_000);
            };
            update(h, half, "Downloading LDM 0.15.0");
        }),
        ("dlg-update-waiting", |h| {
            update(h, |u| u.step = UpdateStep::Waiting, "LDM 0.15.0 is ready");
        }),
        ("dlg-update-installing", |h| {
            update(
                h,
                |u| u.step = UpdateStep::Installing,
                "Installing LDM 0.15.0",
            );
        }),
        ("dlg-update-failed", |h| {
            let failed = |u: &mut UpdateView| {
                u.step = UpdateStep::Failed;
                u.error = Some("The installation was cancelled.".into());
            };
            update(h, failed, "LDM 0.15.0 wasn't installed");
        }),
        ("tip-update-how", |h| {
            update(h, |_| {}, "LDM 0.15.0 is out");
            h.get_by_label_contains("Info: LDM downloads the new version")
                .hover();
            h.run_steps(40);
        }),
        ("dlg-properties", |h| {
            h.get_by_label("lecture-notes-week-9.pdf").click_secondary();
            h.run();
            h.get_by_label("Properties...").click();
            h.run();
        }),
    ]
}

#[test]
#[ignore = "renders PNGs with wgpu; run with `just renders`"]
fn render_dialogs() {
    let only = std::env::var("LDM_RENDER_ONLY").ok();
    for (theme, t) in [(Theme::Dark, "dark"), (Theme::Light, "light")] {
        for (name, scene) in dialog_scenes() {
            if only.as_deref().is_some_and(|o| !name.contains(o)) {
                continue;
            }
            let mut h = harness(demo(), theme, egui::vec2(1280.0, 800.0), 1.0);
            h.state_mut().set_inline_dialogs(true);
            scene(&mut h);
            // `tip-` scenes show a tooltip: the pointer stays where it is.
            if !name.starts_with("tip-") {
                park(&mut h);
            }
            // Twice: the first pass measures the content, the second fits it.
            for _ in 0..2 {
                let size = h.state().inline_dialog_size().expect("a dialog is open");
                h.set_size(size);
                h.run();
            }
            save(&mut h, &format!("{t}-{name}"));
        }
    }
}

#[test]
#[ignore = "renders PNGs with wgpu; run with `just renders`"]
fn render_screens() {
    let only = std::env::var("LDM_RENDER_ONLY").ok();
    for (theme, t) in [(Theme::Dark, "dark"), (Theme::Light, "light")] {
        for (name, scene) in scenes().into_iter().chain(menu_scenes()) {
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
