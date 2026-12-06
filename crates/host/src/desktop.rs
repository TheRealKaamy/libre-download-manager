//! The desktop session around the host: when to open a
//! GUI session again after the window closed to the tray, the tray icon, and
//! notifications while no window is open.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use rdm_ipc::api::{Event, NoticeLevel, Request, WhenDone};
use rdm_platform::tray::{Tray, TrayCmd, TrayState};
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

use crate::after;
use crate::host::Host;

/// What the main thread (which runs GUI sessions) should do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiMsg {
    /// Open a GUI session (the main window), optionally with Add URL (empty text:
    /// blank) or the batch window.
    Show {
        add_url: Option<String>,
        batch: bool,
    },
    /// The host is quitting.
    Quit,
}

/// "When all downloads finish" choices in tray order (index 0: nothing).
pub const CHOICES: [(Option<WhenDone>, &str); 6] = [
    (None, "Do nothing"),
    (Some(WhenDone::Exit), "Quit rdm"),
    (Some(WhenDone::Sleep), "Sleep"),
    (Some(WhenDone::Hibernate), "Hibernate"),
    (Some(WhenDone::Shutdown), "Shut down"),
    (
        Some(WhenDone::ForceShutdown),
        "Shut down, even if programs object",
    ),
];

fn choice_index(a: Option<WhenDone>) -> usize {
    CHOICES.iter().position(|(c, _)| *c == a).unwrap_or(0)
}

async fn notify(summary: &str, body: &str) {
    if let Err(e) = rdm_platform::notify::show(summary, body).await {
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
            Event::ShowUi { add_url, batch } if !open => {
                let _ = tx.send(UiMsg::Show { add_url, batch });
            }
            Event::Countdown(c) => {
                if !open {
                    // The countdown window must be seen: it is how to cancel.
                    let _ = tx.send(UiMsg::Show {
                        add_url: None,
                        batch: false,
                    });
                }
                let secs = (c.deadline_unix - jiff::Timestamp::now().as_second()).max(0);
                notify(
                    &format!("rdm will {} in {secs} s", after::describe(c.action)),
                    &format!("{}. Open rdm to cancel.", c.reason),
                )
                .await;
            }
            Event::Finished { id, .. } if !open => {
                let name = host.item_name(id).unwrap_or_else(|| "A download".into());
                notify("Download complete", &name).await;
            }
            Event::Notice { level, text, .. } if !open => match level {
                NoticeLevel::Error => notify("rdm: something went wrong", &text).await,
                NoticeLevel::Warning | NoticeLevel::Info => notify("rdm", &text).await,
            },
            _ => {}
        }
    }
}

fn on_tray(host: &Arc<Host>, cmd: TrayCmd) {
    let req = match cmd {
        TrayCmd::Open => Request::ShowUi {
            add_url: None,
            batch: false,
        },
        TrayCmd::AddUrl => Request::ShowUi {
            add_url: Some(String::new()),
            batch: false,
        },
        TrayCmd::AddMany => Request::ShowUi {
            add_url: None,
            batch: true,
        },
        TrayCmd::PauseAll => Request::PauseAll,
        TrayCmd::WhenAllDone(i) => Request::SetWhenDone {
            id: None,
            action: CHOICES.get(i).and_then(|(a, _)| *a),
        },
        TrayCmd::Quit => Request::Quit,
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
        choices: CHOICES.iter().map(|(_, l)| (*l).to_string()).collect(),
        when_all_done: choice_index(host.snapshot().ok().and_then(|s| s.when_all_done)),
    };
    let h = host.clone();
    let tray = match rdm_platform::tray::spawn(state, Arc::new(move |c| on_tray(&h, c))).await {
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
                Event::WhenAllDone(a) => {
                    t2.update(move |s| s.when_all_done = choice_index(a)).await;
                }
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
