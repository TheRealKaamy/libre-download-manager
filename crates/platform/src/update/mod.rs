//! Installing a newer LDM over this copy, where LDM knows how:
//!
//! - Windows, installed with the `.msi`: the new `.msi` does the work (`msi.rs`).
//! - Linux, installed with `install.sh` for this user: the `install.sh` of the
//!   new package does (`script.rs`).
//!
//! Every other copy is left alone. A portable folder belongs to the user, a
//! distribution's package to its package manager, and a copy for everyone on
//! the computer to its administrator.
//!
//! The package must be checked before it gets here: it is run as it is.

use std::io;
use std::path::{Path, PathBuf};

#[cfg(any(windows, test))]
mod msi;
#[cfg(unix)]
mod script;

/// Why the new version wasn't installed. `Display` is for the user.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    /// The package can't be unpacked (why).
    #[error("LDM couldn't unpack the new version: {0}")]
    Unpack(String),
    /// The new program can't run on this computer (why).
    #[error("The new version doesn't start on this computer: {0}")]
    DoesNotStart(String),
    /// `install.sh` failed (the last thing it said).
    #[error("The install script stopped: {0}")]
    Script(String),
    /// Windows' installer program didn't start.
    #[error("The Windows installer didn't start: {0}")]
    NoInstaller(io::Error),
    /// The user stopped it.
    #[error("The installation was cancelled.")]
    Cancelled,
    /// Only one installation can run at a time.
    #[error("Windows is installing another program. Try again when that is done.")]
    Busy,
    /// A rule of the computer's administrator.
    #[error("This computer doesn't allow it. Ask the person who manages it.")]
    Forbidden,
    /// Files were in use, so Windows replaces them when it starts.
    #[error("Restart Windows to finish the update.")]
    RestartWindows,
    /// Anything else that stopped the Windows installer.
    #[error("The Windows installer stopped (error {code}). Details are in {}.", log.display())]
    Msi {
        /// The exit code of `msiexec`.
        code: i32,
        /// Its log.
        log: PathBuf,
    },
}

/// A copy of LDM that can be replaced by a newer one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    /// Windows: the folder it is in. Linux: the prefix given to `install.sh`.
    place: PathBuf,
}

impl Installation {
    /// How the program `exe` was installed; `None` if LDM shouldn't replace it.
    pub fn find(exe: &Path) -> Option<Self> {
        #[cfg(windows)]
        let place = msi::find(exe);
        #[cfg(unix)]
        let place = script::find(exe);
        place.map(|place| Self { place })
    }

    /// The name of its package in a release's `update.json`.
    pub fn package(&self) -> &'static str {
        if cfg!(windows) {
            "windows-msi"
        } else {
            "linux-x86_64"
        }
    }

    /// Install `package` over this copy, which may be running. This takes a few
    /// seconds and blocks. On Windows the installer writes what it does to `log`.
    ///
    /// `Some(program)`: it is done, and LDM should now close and start `program`.
    /// `None`: the installer closes LDM and starts the new one by itself. It
    /// does so while this waits for it, so a return means LDM is still here.
    pub fn install(&self, package: &Path, log: &Path) -> Result<Option<PathBuf>, InstallError> {
        #[cfg(windows)]
        return msi::install(&self.place, package, log).map(|()| None);
        #[cfg(unix)]
        {
            let _ = log;
            script::install(&self.place, package).map(Some)
        }
    }
}
