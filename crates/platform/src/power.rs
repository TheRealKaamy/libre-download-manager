//! Power actions (shut down, sleep, hibernate) and the sleep hold while
//! downloads run.
//!
//! Everything here starts OS tools with an argument list, never through a shell.
//! Callers (the host) only run a power action after a cancelable countdown.

use std::io;
use std::process::{Child, Command, Stdio};

/// What to do with the computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerAction {
    /// `force`: go ahead even if programs try to delay it.
    Shutdown {
        force: bool,
    },
    Sleep,
    Hibernate,
}

/// The commands that carry out `a` on this OS, tried in order until one succeeds.
pub fn commands(a: PowerAction) -> Vec<Vec<&'static str>> {
    #[cfg(target_os = "linux")]
    {
        // logind through systemctl; loginctl as a fallback (same D-Bus calls).
        // `-i` ignores other programs' inhibitors; if policy refuses that, the
        // plain command still runs.
        match a {
            PowerAction::Shutdown { force: true } => vec![
                vec!["systemctl", "poweroff", "-i"],
                vec!["systemctl", "poweroff"],
                vec!["loginctl", "poweroff"],
            ],
            PowerAction::Shutdown { force: false } => {
                vec![vec!["systemctl", "poweroff"], vec!["loginctl", "poweroff"]]
            }
            PowerAction::Sleep => vec![vec!["systemctl", "suspend"], vec!["loginctl", "suspend"]],
            PowerAction::Hibernate => {
                vec![
                    vec!["systemctl", "hibernate"],
                    vec!["loginctl", "hibernate"],
                ]
            }
        }
    }
    #[cfg(windows)]
    {
        match a {
            PowerAction::Shutdown { force: true } => vec![vec!["shutdown", "/s", "/f", "/t", "0"]],
            PowerAction::Shutdown { force: false } => vec![vec!["shutdown", "/s", "/t", "0"]],
            // SetSuspendState through .NET: sleeps even where hibernation is enabled
            // (rundll32's SetSuspendState hibernates then).
            PowerAction::Sleep => vec![vec![
                "powershell",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Add-Type -AssemblyName System.Windows.Forms; \
                 [void][System.Windows.Forms.Application]::SetSuspendState('Suspend', $false, $false)",
            ]],
            PowerAction::Hibernate => vec![vec!["shutdown", "/h"]],
        }
    }
    #[cfg(target_os = "macos")]
    {
        match a {
            PowerAction::Shutdown { .. } => vec![vec![
                "osascript",
                "-e",
                "tell application \"System Events\" to shut down",
            ]],
            PowerAction::Sleep => vec![vec!["pmset", "sleepnow"]],
            PowerAction::Hibernate => vec![],
        }
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        let _ = a;
        vec![]
    }
}

/// Carry out `a`. Returns the last error when no command worked.
pub fn run(a: PowerAction) -> io::Result<()> {
    let mut last = io::Error::new(
        io::ErrorKind::Unsupported,
        "this isn't supported on this system",
    );
    for argv in commands(a) {
        let Some((prog, args)) = argv.split_first() else {
            continue;
        };
        match Command::new(prog)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
        {
            Ok(o) if o.status.success() => return Ok(()),
            Ok(o) => {
                let msg = String::from_utf8_lossy(&o.stderr).trim().to_string();
                last = io::Error::other(if msg.is_empty() {
                    format!("{prog} failed ({})", o.status)
                } else {
                    msg
                });
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Keeps the computer from going to sleep while held: automatic (idle) sleep
/// waits; the screen can still turn off and closing a laptop lid still suspends
/// (logind ignores inhibitors for the lid by default). Dropping it releases the
/// hold; release it before running a sleep action of our own.
#[derive(Debug)]
pub struct AwakeHold {
    child: Option<Child>,
    /// Windows: a power request.
    #[cfg(windows)]
    request: Option<crate::win::power::PowerRequest>,
}

impl AwakeHold {
    /// Take the hold. Best effort: where the OS offers nothing usable, the hold
    /// does nothing.
    pub fn acquire(why: &str) -> Self {
        #[cfg(target_os = "linux")]
        {
            // `systemd-inhibit` holds a "sleep" block for as long as its command
            // runs ("idle" would also keep the screen on under some idle daemons). The command is `cat` reading our pipe: if LDM dies, the pipe
            // closes, `cat` ends and the hold goes with it.
            let child = Command::new("systemd-inhibit")
                .args([
                    "--what=sleep",
                    "--who=Libre Download Manager",
                    &format!("--why={why}"),
                    "--mode=block",
                    "cat",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok();
            Self { child }
        }
        #[cfg(windows)]
        {
            Self {
                child: None,
                request: crate::win::power::PowerRequest::new(why),
            }
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = why;
            Self { child: None }
        }
    }

    /// True when the OS hold is in place.
    pub fn held(&self) -> bool {
        #[cfg(windows)]
        if self.request.is_some() {
            return true;
        }
        self.child.is_some()
    }
}

impl Drop for AwakeHold {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            // Closing stdin ends `cat`; kill in case it doesn't.
            drop(c.stdin.take());
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_has_a_command_on_desktop_systems() {
        for a in [
            PowerAction::Shutdown { force: false },
            PowerAction::Shutdown { force: true },
            PowerAction::Sleep,
        ] {
            if cfg!(any(target_os = "linux", windows, target_os = "macos")) {
                assert!(!commands(a).is_empty(), "{a:?}");
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn force_tries_ignoring_inhibitors_first_then_plain() {
        let c = commands(PowerAction::Shutdown { force: true });
        assert_eq!(c[0], ["systemctl", "poweroff", "-i"]);
        assert_eq!(c[1], ["systemctl", "poweroff"]);
    }
}
