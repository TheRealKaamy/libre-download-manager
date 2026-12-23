//! Windows: LDM was installed by its `.msi`, which notes the folder in the
//! registry. The new `.msi` closes the running LDM (`--quit`), replaces the
//! files and starts the new version (see `packaging/windows/ldm.wxs`).

use std::ffi::OsString;
use std::path::Path;

use super::InstallError;

/// The folder of `exe`, if the `.msi` put it there (not a portable copy).
#[cfg(windows)]
pub(super) fn find(exe: &Path) -> Option<std::path::PathBuf> {
    let noted = crate::win::registry::user_text(r"Software\LDM\Installer", "InstallDir")?;
    let dir = exe.parent()?;
    let same = std::fs::canonicalize(&noted).ok()? == std::fs::canonicalize(dir).ok()?;
    same.then(|| dir.to_path_buf())
}

/// Run the Windows installer and wait for it.
#[cfg(windows)]
pub(super) fn install(dir: &Path, package: &Path, log: &Path) -> Result<(), InstallError> {
    use std::os::windows::process::CommandExt;
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let status = std::process::Command::new(Path::new(&windows).join(r"System32\msiexec.exe"))
        .raw_arg(arguments(dir, package, log))
        .status()
        .map_err(InstallError::NoInstaller)?;
    result(status.code().unwrap_or(-1), log)
}

/// The arguments for `msiexec`: only a progress bar, no restart of Windows by
/// itself, and the folder LDM is in now. `msiexec` reads its command line by its
/// own rules: the quotes go around a property's value, not around the whole
/// argument, so `Command::arg` can't write it.
fn arguments(dir: &Path, package: &Path, log: &Path) -> OsString {
    let mut line = OsString::from("/i \"");
    line.push(package);
    line.push("\" /passive /norestart /l*v \"");
    line.push(log);
    line.push("\" INSTALLDIR=\"");
    line.push(dir);
    line.push("\"");
    line
}

/// What an exit code of `msiexec` means.
fn result(code: i32, log: &Path) -> Result<(), InstallError> {
    Err(match code {
        0 => return Ok(()),
        1602 => InstallError::Cancelled,
        1618 => InstallError::Busy,
        1625 | 1643 | 1644 => InstallError::Forbidden,
        1641 | 3010 => InstallError::RestartWindows,
        code => InstallError::Msi {
            code,
            log: log.to_path_buf(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_with_spaces_are_quoted_the_way_msiexec_wants() {
        let line = arguments(
            Path::new(r"C:\Users\Sam Lee\AppData\Local\Programs\LDM"),
            Path::new(r"C:\Users\Sam Lee\AppData\Local\ldm\update\new.msi"),
            Path::new(r"C:\Users\Sam Lee\AppData\Local\ldm\update.log"),
        );
        assert_eq!(
            line.to_str().unwrap(),
            r#"/i "C:\Users\Sam Lee\AppData\Local\ldm\update\new.msi" /passive /norestart /l*v "C:\Users\Sam Lee\AppData\Local\ldm\update.log" INSTALLDIR="C:\Users\Sam Lee\AppData\Local\Programs\LDM""#
        );
    }

    #[test]
    fn exit_codes_become_words() {
        let say = |code| {
            result(code, Path::new("update.log")).map_or_else(|e| e.to_string(), |()| "ok".into())
        };
        assert_eq!(say(0), "ok");
        assert_eq!(say(1602), "The installation was cancelled.");
        assert!(say(1618).contains("another program"));
        assert_eq!(
            say(1603),
            "The Windows installer stopped (error 1603). Details are in update.log."
        );
    }
}
