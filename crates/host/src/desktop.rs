//! The desktop session around the host: when to open a
//! GUI session again after the window closed to the tray, the tray icon, and
//! notifications while no window is open.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use ldm_ipc::api::{AppReq, Event, ItemReq, NoticeLevel, Request};
use ldm_model::settings::CopiedLinks;
use ldm_platform::tray::{Tray, TrayCmd, TrayState};
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

use crate::host::Host;

/// What the main thread (which runs GUI sessions) should do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiMsg {
    /// Open a GUI session (the main window), optionally with Add URL (empty text:
    /// blank) or the batch window.
    Show {
        add_url: Option<String>,
        batch: bool,
        /// Ask "Quit LDM?" (the tray's Quit while downloads run).
        quit: bool,
        /// Offer to add these links, which the user copied.
        copied: Vec<String>,
    },
    /// The host is quitting.
    Quit,
}

impl UiMsg {
    /// Open the main window and nothing else.
    fn show() -> Self {
        Self::Show {
            add_url: None,
            batch: false,
            quit: false,
            copied: Vec::new(),
        }
    }
}

async fn notify(summary: &str, body: &str) {
    if let Err(e) = ldm_platform::notify::show(summary, body).await {
        debug!(%e, "notification not shown");
    }
}

/// Turn host events into [`UiMsg`]s and notifications. `gui_open` is true while a
/// GUI session runs (it shows these things itself then).
pub async fn relay(host: Arc<Host>, gui_open: Arc<AtomicBool>, tx: mpsc::Sender<UiMsg>) {
    let mut rx = host.subscribe();
    loop {
        let ev = match rx.recv().await {
            Ok(m) => m.event,
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => return,
        };
        let open = gui_open.load(Ordering::SeqCst);
        match ev {
            Event::Quitting => {
                let _ = tx.send(UiMsg::Quit);
            }
            Event::ShowUi {
                add_url,
                batch,
                quit,
            } if !open => {
                let _ = tx.send(UiMsg::Show {
                    add_url,
                    batch,
                    quit,
                    copied: Vec::new(),
                });
            }
            // Copied links open the window only if the user chose that. (The
            // window may have closed since it asked for them.)
            Event::LinksCopied(copied) if !open => {
                if host.settings().await.copied_links() == CopiedLinks::Anywhere {
                    let _ = tx.send(UiMsg::Show {
                        add_url: None,
                        batch: false,
                        quit: false,
                        copied,
                    });
                }
            }
            // A download taken from the browser opens the window (File Info).
            Event::Captured if !open => {
                let _ = tx.send(UiMsg::show());
            }
            Event::Countdown(c) => {
                if !open {
                    // The countdown window must be seen: it is how to cancel.
                    let _ = tx.send(UiMsg::show());
                }
                let secs = (c.deadline_unix - jiff::Timestamp::now().as_second()).max(0);
                notify(
                    &format!(
                        "LDM will {} in {secs} s",
                        crate::app::after::describe(c.action)
                    ),
                    &format!("{}. Open LDM to cancel.", c.reason),
                )
                .await;
            }
            Event::Finished { id, .. } if !open => {
                let name = host
                    .item_name(id)
                    .await
                    .unwrap_or_else(|| "A download".into());
                notify("Download complete", &name).await;
            }
            Event::Notice { level, text, .. } if !open => match level {
                NoticeLevel::Error => notify("LDM: something went wrong", &text).await,
                NoticeLevel::Warning | NoticeLevel::Info => notify("LDM", &text).await,
            },
            _ => {}
        }
    }
}

fn on_tray(host: &Arc<Host>, cmd: TrayCmd) {
    let show = |add_url: Option<String>, batch: bool, quit: bool| -> Request {
        AppReq::ShowUi {
            add_url,
            batch,
            quit,
        }
        .into()
    };
    let req = match cmd {
        TrayCmd::Open => show(None, false, false),
        TrayCmd::AddUrl => show(Some(String::new()), false, false),
        TrayCmd::AddMany => show(None, true, false),
        TrayCmd::PauseAll => ItemReq::PauseAll.into(),
        // Downloads running: the window asks first ("Quit LDM?").
        TrayCmd::Quit if !host.manager().handles().is_empty() => show(None, false, true),
        TrayCmd::Quit => AppReq::Quit.into(),
    };
    let h = host.clone();
    tokio::spawn(async move {
        if let Err(e) = h.handle(req).await {
            warn!(%e, "tray command failed");
        }
    });
}

/// Show the tray icon and keep it current. `None` when this desktop has no tray
/// (then closing the window quits).
pub async fn start_tray(host: Arc<Host>) -> Option<Arc<Tray>> {
    let state = TrayState {
        downloading: host.manager().handles().len(),
    };
    let h = host.clone();
    let tray = match ldm_platform::tray::spawn(state, Arc::new(move |c| on_tray(&h, c))).await {
        Ok(t) => Arc::new(t),
        Err(e) => {
            info!(%e, "no tray icon; closing the window will quit");
            return None;
        }
    };
    let t2 = tray.clone();
    tokio::spawn(async move {
        let mut rx = host.subscribe();
        let mut shown = usize::MAX;
        loop {
            let ev = match rx.recv().await {
                Ok(m) => m.event,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return,
            };
            match ev {
                Event::Progress(_) | Event::Idle(_) | Event::ItemChanged(_) => {
                    let n = host.manager().handles().len();
                    if n != shown {
                        shown = n;
                        t2.update(move |s| s.downloading = n).await;
                    }
                }
                Event::Quitting => {
                    t2.shutdown().await;
                    return;
                }
                _ => {}
            }
        }
    });
    Some(tray)
}
