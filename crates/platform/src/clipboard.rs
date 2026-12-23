//! The clipboard's text, read when asked or checked for changes once a second.
//! Uses `arboard` (Windows, macOS, Linux X11, and Linux Wayland through the
//! data-control protocol, so no window focus is needed). Reading runs on its own
//! thread: another program that holds the clipboard but hangs can block it.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

/// How often the clipboard is checked while watching.
const TICK: Duration = Duration::from_secs(1);

/// A look that takes longer than this is dropped: the user has moved on.
const LATE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy)]
enum Cmd {
    Watch(bool),
    /// Asked for at this time.
    Look(Instant),
}

/// Reads the clipboard on a thread of its own until this is dropped.
#[derive(Debug)]
pub struct Clipboard(Sender<Cmd>);

impl Clipboard {
    /// `on_text` gets each new text once. Nothing is read before the first
    /// [`Self::watch`] or [`Self::look`]. If the clipboard can't be opened, that is
    /// logged and nothing is ever reported.
    pub fn start(on_text: impl FnMut(String) + Send + 'static) -> Self {
        let system = || {
            // Opened at the first read: many runs never need it.
            let mut clipboard = None;
            move || {
                clipboard
                    .get_or_insert_with(|| {
                        arboard::Clipboard::new()
                            .inspect_err(|e| tracing::info!(%e, "clipboard not available"))
                            .ok()
                    })
                    .as_mut()?
                    .get_text()
                    .ok()
            }
        };
        Self::spawn(system, on_text)
    }

    /// Like [`Self::start`], but the text comes from `read` (for tests).
    pub fn with_reader(
        read: impl FnMut() -> Option<String> + Send + 'static,
        on_text: impl FnMut(String) + Send + 'static,
    ) -> Self {
        Self::spawn(move || read, on_text)
    }

    /// `reader` makes the function that reads the text, on the new thread.
    fn spawn<R: FnMut() -> Option<String>>(
        reader: impl FnOnce() -> R + Send + 'static,
        on_text: impl FnMut(String) + Send + 'static,
    ) -> Self {
        let (tx, rx) = channel();
        let spawned = std::thread::Builder::new()
            .name("ldm-clipboard".into())
            .spawn(move || run(&rx, TICK, reader(), on_text));
        if let Err(e) = spawned {
            tracing::warn!(%e, "could not start the clipboard reader");
        }
        Self(tx)
    }

    /// Check for a new text once a second, or stop doing that. The text that is
    /// there now doesn't count as new; [`Self::look`] still reports it.
    pub fn watch(&self, on: bool) {
        let _ = self.0.send(Cmd::Watch(on));
    }

    /// Read the clipboard once, now.
    pub fn look(&self) {
        let _ = self.0.send(Cmd::Look(Instant::now()));
    }
}

fn run(
    rx: &Receiver<Cmd>,
    tick: Duration,
    mut read: impl FnMut() -> Option<String>,
    mut on_text: impl FnMut(String),
) {
    // Hashes, so a copied password doesn't stay in LDM's memory.
    let hash = |t: &String| {
        let mut h = DefaultHasher::new();
        t.hash(&mut h);
        h.finish()
    };
    let mut watching = false;
    let mut seen = None;
    let mut reported = None;
    loop {
        let cmd = if watching {
            rx.recv_timeout(tick)
        } else {
            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        let asked_at = match cmd {
            Ok(Cmd::Watch(on)) => {
                if on && !watching {
                    seen = read().as_ref().map(hash);
                }
                watching = on;
                continue;
            }
            Ok(Cmd::Look(at)) => Some(at),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let Some(text) = read() else {
            continue;
        };
        if asked_at.is_some_and(|at| at.elapsed() > LATE) {
            continue;
        }
        let now = Some(hash(&text));
        let new = (asked_at.is_some() || now != seen) && now != reported;
        seen = now;
        if new {
            reported = now;
            on_text(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::sync::{Arc, Mutex};

    use super::*;

    /// The reader over a fake clipboard: (its text, what it reported, commands).
    type Fake = (Arc<Mutex<Option<String>>>, Receiver<String>, Sender<Cmd>);

    fn start() -> Fake {
        let text: Arc<Mutex<Option<String>>> = Arc::default();
        let (cmds, rx) = channel();
        let (out, got) = channel();
        let t = text.clone();
        std::thread::spawn(move || {
            run(
                &rx,
                Duration::from_millis(5),
                || t.lock().unwrap().clone(),
                |s| out.send(s).unwrap(),
            );
        });
        (text, got, cmds)
    }

    fn copy(text: &Mutex<Option<String>>, s: &str) {
        *text.lock().unwrap() = Some(s.into());
    }

    fn look(cmds: &Sender<Cmd>) {
        cmds.send(Cmd::Look(Instant::now())).unwrap();
    }

    const SOON: Duration = Duration::from_secs(10);
    const SHORT: Duration = Duration::from_millis(100);

    #[test]
    fn asked_it_reports_a_text_once() {
        let (text, got, cmds) = start();
        copy(&text, "one");
        assert!(got.recv_timeout(SHORT).is_err(), "nobody asked yet");
        look(&cmds);
        assert_eq!(got.recv_timeout(SOON).unwrap(), "one");
        look(&cmds);
        assert!(got.recv_timeout(SHORT).is_err(), "still the same text");
        copy(&text, "two");
        look(&cmds);
        assert_eq!(got.recv_timeout(SOON).unwrap(), "two");
    }

    #[test]
    fn watching_reports_changes_and_not_what_was_there() {
        let (text, got, cmds) = start();
        copy(&text, "old");
        cmds.send(Cmd::Watch(true)).unwrap();
        assert!(got.recv_timeout(SHORT).is_err(), "it was there before");
        copy(&text, "new");
        assert_eq!(got.recv_timeout(SOON).unwrap(), "new");
        look(&cmds);
        assert!(got.recv_timeout(SHORT).is_err(), "reported already");
        cmds.send(Cmd::Watch(false)).unwrap();
        copy(&text, "later");
        assert!(got.recv_timeout(SHORT).is_err(), "not watching any more");
        look(&cmds);
        assert_eq!(got.recv_timeout(SOON).unwrap(), "later");
    }

    #[test]
    fn a_look_reports_the_text_from_before_watching_began() {
        let (text, got, cmds) = start();
        copy(&text, "copied before LDM started");
        cmds.send(Cmd::Watch(true)).unwrap();
        look(&cmds);
        assert_eq!(got.recv_timeout(SOON).unwrap(), "copied before LDM started");
    }

    #[test]
    fn an_answer_that_comes_too_late_is_dropped() {
        let (text, got, cmds) = start();
        copy(&text, "slow");
        let long_ago = Instant::now().checked_sub(2 * LATE).unwrap();
        cmds.send(Cmd::Look(long_ago)).unwrap();
        assert!(got.recv_timeout(SHORT).is_err());
        look(&cmds);
        assert_eq!(got.recv_timeout(SOON).unwrap(), "slow", "the next look");
    }
}
