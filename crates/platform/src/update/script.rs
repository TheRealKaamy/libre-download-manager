//! Linux: LDM was unpacked and put in place by `install.sh`, which leaves a note
//! with the prefix it used. A running program can be replaced here, so the new
//! `install.sh` runs while LDM still does.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::InstallError;

const PROGRAM: &str = "libre-download-manager";
/// Below the prefix; `packaging/linux/install.sh` writes it.
const NOTE: &str = "share/libre-download-manager/install-prefix";

/// The prefix `install.sh` used for `exe`, if this user may replace what is
/// there. A copy that was moved since, or belongs to root, doesn't count.
pub(super) fn find(exe: &Path) -> Option<PathBuf> {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return None;
    }
    let bin = exe.parent()?;
    let root = bin.parent()?;
    let note = root.join(NOTE);
    let prefix = PathBuf::from(fs::read_to_string(&note).ok()?.trim_end_matches('\n'));
    let here = fs::canonicalize(&prefix).ok()? == fs::canonicalize(root).ok()?;
    let named = exe.file_name()? == PROGRAM && bin.file_name()? == "bin";
    (here && named && is_mine(bin) && is_mine(note.parent()?)).then_some(prefix)
}

/// The folder belongs to this user (not root), who can write to it.
fn is_mine(dir: &Path) -> bool {
    let (Ok(dir), Ok(me)) = (fs::metadata(dir), fs::metadata("/proc/self")) else {
        return false;
    };
    me.uid() != 0 && dir.uid() == me.uid() && dir.mode() & 0o200 != 0
}

/// Unpack the package next to itself and run its `install.sh`. Returns the
/// installed program.
pub(super) fn install(prefix: &Path, package: &Path) -> Result<PathBuf, InstallError> {
    let folder = unpack(package)?;
    // A version this system can't run must not replace one that works.
    let program = folder.join("bin").join(PROGRAM);
    run(Command::new(&program).arg("--help")).map_err(InstallError::DoesNotStart)?;
    let mut script = Command::new("/bin/sh");
    script
        .arg(folder.join("install.sh"))
        .env("PREFIX", prefix)
        .current_dir(&folder);
    run(&mut script).map_err(InstallError::Script)?;
    Ok(prefix.join("bin").join(PROGRAM))
}

/// The package's folder, unpacked. (It holds one folder with everything in it.)
fn unpack(package: &Path) -> Result<PathBuf, InstallError> {
    let error = |e: std::io::Error| InstallError::Unpack(e.to_string());
    let dir = package.with_file_name("unpacked");
    fs::create_dir(&dir).map_err(error)?;
    run(Command::new("tar")
        .arg("-xzf")
        .arg(package)
        .arg("-C")
        .arg(&dir))
    .map_err(InstallError::Unpack)?;
    fs::read_dir(&dir)
        .map_err(error)?
        .filter_map(|e| Some(e.ok()?.path()))
        .find(|p| p.join("install.sh").is_file())
        .ok_or_else(|| InstallError::Unpack("there is no install.sh in it".into()))
}

/// Run a command to its end. If it fails, the last line it wrote to stderr says
/// why, or else how it ended.
fn run(command: &mut Command) -> Result<(), String> {
    let out = command
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stderr);
    let last = text.lines().map(str::trim).rfind(|l| !l.is_empty());
    Err(last.map_or_else(|| out.status.to_string(), str::to_string))
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
#[path = "script_tests.rs"]
mod tests;
