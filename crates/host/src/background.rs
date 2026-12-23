//! What runs beside the services for as long as LDM does: keeping the computer
//! awake while something downloads, following the network and the hours of the
//! speed limit, giving memory back, and the socket for other programs.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ldm_ipc::api::WhenDone;
use ldm_platform::power::{AwakeHold, PowerAction};
use tracing::warn;

use crate::browsers::BrowserPaths;
use crate::host::Host;
use crate::instance::{self, Clients};

/// Start all of it on `rt`.
pub fn spawn(
    rt: &tokio::runtime::Handle,
    host: &Arc<Host>,
    state_dir: &Path,
    awake: Arc<Awake>,
    clients: &Clients,
) {
    // Starting at sign-in keeps pointing at this program if LDM moved or updated.
    if let Ok(exe) = std::env::current_exe() {
        rt.spawn_blocking(move || {
            if let Err(e) = ldm_platform::autostart::refresh(&exe) {
                warn!(%e, "couldn't update starting at sign-in");
            }
        });
    }
    // An earlier browser setup gets this version's extension and ldm-nmh path.
    if let Some(p) = BrowserPaths::find(state_dir.join("browser")) {
        rt.spawn_blocking(move || crate::browsers::refresh(&p));
    }
    rt.spawn(keep_awake(host.clone(), awake));
    rt.spawn(give_back_when_idle(host.clone()));
    // Pause when the network goes away, resume when it is back.
    rt.spawn(crate::net::watch(host.clone()));
    // Waking from sleep: restart what ran on fresh connections.
    rt.spawn(crate::net::watch_sleep(host.clone()));
    rt.spawn(follow_limit_hours(host.clone()));
    let (h, dir, c) = (host.clone(), state_dir.to_path_buf(), clients.clone());
    rt.spawn(async move {
        if let Err(e) = instance::serve(h, dir, c).await {
            warn!(%e, "local socket unavailable: a second launch can't reach this one");
        }
    });
}

/// The sleep hold, taken while downloads run.
#[derive(Default)]
pub struct Awake {
    hold: Mutex<Option<AwakeHold>>,
    want: AtomicBool,
}

impl std::fmt::Debug for Awake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Awake")
            .field("want", &self.want)
            .finish_non_exhaustive()
    }
}

impl Awake {
    fn set(&self, want: bool) {
        self.want.store(want, Ordering::SeqCst);
        if let Ok(mut h) = self.hold.lock() {
            match (want, h.is_some()) {
                (true, false) => *h = Some(AwakeHold::acquire("Downloading")),
                (false, true) => *h = None,
                _ => {}
            }
        }
    }

    /// Carry out a power action with the OS tools, without our own hold in the
    /// way.
    pub fn power(&self, action: WhenDone) -> std::io::Result<()> {
        if let Ok(mut h) = self.hold.lock() {
            *h = None;
        }
        let r = power(action);
        self.set(self.want.load(Ordering::SeqCst));
        r
    }
}

fn power(action: WhenDone) -> std::io::Result<()> {
    use ldm_platform::power::run;
    match action {
        WhenDone::Exit => Ok(()),
        WhenDone::Sleep => run(PowerAction::Sleep),
        WhenDone::Hibernate => run(PowerAction::Hibernate),
        WhenDone::Shutdown => run(PowerAction::Shutdown { force: false }),
        WhenDone::ForceShutdown => run(PowerAction::Shutdown { force: true }),
    }
}

/// Hold the sleep inhibitor while anything downloads.
async fn keep_awake(host: Arc<Host>, awake: Arc<Awake>) {
    let mut act = host.activity();
    loop {
        let busy = *act.borrow_and_update();
        let on = host.settings().await.keep_awake;
        let aw = awake.clone();
        let _ = tokio::task::spawn_blocking(move || aw.set(busy && on)).await;
        if act.changed().await.is_err() {
            return;
        }
    }
}

/// When the last download stops, give the memory its write buffers used back to
/// the system. Wait a few seconds first: in a queue the next download
/// often starts right away.
async fn give_back_when_idle(host: Arc<Host>) {
    let mut act = host.activity();
    loop {
        if act.changed().await.is_err() {
            return;
        }
        if *act.borrow_and_update() {
            continue;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
        if !*act.borrow() {
            let _ = tokio::task::spawn_blocking(ldm_platform::memory::give_back).await;
        }
    }
}

/// The global speed limit follows its hours: check at every minute.
async fn follow_limit_hours(host: Arc<Host>) {
    loop {
        host.apply_global_limit().await;
        let second = u64::try_from(jiff::Zoned::now().second()).unwrap_or(0);
        tokio::time::sleep(Duration::from_secs(60 - second.min(59))).await;
    }
}
