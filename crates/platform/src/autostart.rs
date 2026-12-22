//! Start LDM when the user signs in (OPT "start with the system"), minimized to
//! the tray.
//!
//! - Windows: the per-user `Run` key, value `libre-download-manager` = `"<exe>" --minimized`, set with
//!   `reg.exe` (argv only). Task Manager's "Startup apps" can switch an entry off
//!   without removing it (a `StartupApproved\Run` value whose first byte is odd);
//!   such an entry counts as off, and turning the option on clears that mark.
//! - Linux and other XDG desktops: `$XDG_CONFIG_HOME/autostart/libre-download-manager.desktop` (the
//!   file `install.sh --autostart` writes). Off = `Hidden=true` in it, as the
//!   freedesktop autostart spec defines, so nothing is deleted.
//! - macOS: not yet.

use std::io;
use std::path::{Path, PathBuf};

/// The name of the entry (registry value, desktop file name).
const NAME: &str = "libre-download-manager";
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED_KEY: &str =
    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

/// Whether this system can start LDM at sign-in.
pub fn supported() -> bool {
    !cfg!(target_os = "macos")
}

/// The option is on (and the system would act on it).
pub fn enabled() -> bool {
    if cfg!(windows) {
        let on = reg_query(RUN_KEY).is_some();
        let switched_off = reg_query_binary(APPROVED_KEY).is_some_and(|b| approved_off(&b));
        on && !switched_off
    } else if cfg!(target_os = "macos") {
        false
    } else {
        std::fs::read_to_string(desktop_file(&autostart_dir())).is_ok_and(|t| desktop_enabled(&t))
    }
}

/// Turn starting at sign-in on (for the program `exe`) or off.
pub fn set(on: bool, exe: &Path) -> io::Result<()> {
    if cfg!(windows) {
        if on {
            reg(&[
                "add",
                RUN_KEY,
                "/v",
                NAME,
                "/t",
                "REG_SZ",
                "/d",
                &run_command(exe),
                "/f",
            ])?;
            // Switched off in Task Manager before: the user wants it now.
            let _ = reg(&["delete", APPROVED_KEY, "/v", NAME, "/f"]);
        } else {
            if reg_query(RUN_KEY).is_some() {
                reg(&["delete", RUN_KEY, "/v", NAME, "/f"])?;
            }
            // Task Manager's on/off mark for the entry that is gone.
            if reg_query_binary(APPROVED_KEY).is_some() {
                let _ = reg(&["delete", APPROVED_KEY, "/v", NAME, "/f"]);
            }
        }
        Ok(())
    } else if cfg!(target_os = "macos") {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "starting at sign-in isn't available on macOS yet",
        ))
    } else {
        set_desktop(&autostart_dir(), on, exe)
    }
}

/// Keep an existing entry pointing at this program (LDM was moved or updated).
pub fn refresh(exe: &Path) -> io::Result<()> {
    if !enabled() {
        return Ok(());
    }
    if cfg!(windows) {
        if reg_query(RUN_KEY).as_deref() != Some(run_command(exe).as_str()) {
            return set(true, exe);
        }
        Ok(())
    } else {
        let file = desktop_file(&autostart_dir());
        match std::fs::read_to_string(&file) {
            Ok(t) if t != desktop_entry(exe, true) => set(true, exe),
            _ => Ok(()),
        }
    }
}

// -- Windows ----------------------------------------------------------------------

/// `"C:\path\to\libre-download-manager.exe" --minimized` (quoted: the path may hold spaces).
fn run_command(exe: &Path) -> String {
    format!("\"{}\" --minimized", exe.display())
}

/// A `StartupApproved` value marks the entry off when its first byte is odd
/// (Task Manager writes 02 = on, 03 = off).
fn approved_off(bytes: &[u8]) -> bool {
    bytes.first().is_some_and(|b| b & 1 == 1)
}

fn reg_command() -> std::process::Command {
    #[allow(unused_mut)]
    let mut c = std::process::Command::new("reg.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no console flashing up.
        c.creation_flags(0x0800_0000);
    }
    c
}

fn reg(args: &[&str]) -> io::Result<()> {
    let st = reg_command().args(args).status()?;
    if st.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("reg.exe failed ({st})")))
    }
}

/// The data of value `libre-download-manager` under `key`, as `reg query` prints it.
fn reg_query(key: &str) -> Option<String> {
    let out = reg_command()
        .args(["query", key, "/v", NAME])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| parse_reg_value(&String::from_utf8_lossy(&out.stdout), "REG_SZ"))
        .flatten()
}

fn reg_query_binary(key: &str) -> Option<Vec<u8>> {
    let out = reg_command()
        .args(["query", key, "/v", NAME])
        .output()
        .ok()?;
    let hex = out
        .status
        .success()
        .then(|| parse_reg_value(&String::from_utf8_lossy(&out.stdout), "REG_BINARY"))??;
    (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok())
        .collect()
}

/// From `    libre-download-manager    REG_SZ    "C:\x\libre-download-manager.exe" --minimized`, the data after the type.
fn parse_reg_value(out: &str, kind: &str) -> Option<String> {
    out.lines().find_map(|l| {
        let (name, rest) = l.trim().split_once(kind)?;
        (name.trim().eq_ignore_ascii_case(NAME)).then(|| rest.trim().to_string())
    })
}

// -- XDG --------------------------------------------------------------------------

fn autostart_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(".config")
        })
        .join("autostart")
}

fn desktop_file(dir: &Path) -> PathBuf {
    dir.join(format!("{NAME}.desktop"))
}

/// A path as one argument in a desktop entry's `Exec` (quoted and escaped, per
/// the Desktop Entry spec).
fn exec_arg(p: &Path) -> String {
    let mut s = String::from("\"");
    for c in p.to_string_lossy().chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            s.push('\\');
        }
        s.push(c);
    }
    s.push('"');
    s.replace('\\', "\\\\")
}

fn desktop_entry(exe: &Path, on: bool) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Libre Download Manager\nComment=Download manager\n\
         Exec={} --minimized\nIcon=libre-download-manager\nTerminal=false\nX-GNOME-Autostart-enabled={on}\n\
         Hidden={}\n",
        exec_arg(exe),
        !on
    )
}

fn desktop_enabled(text: &str) -> bool {
    let val = |k: &str| {
        text.lines()
            .find_map(|l| l.trim().strip_prefix(k)?.trim().strip_prefix('='))
            .map(|v| v.trim().to_ascii_lowercase())
    };
    val("Hidden").as_deref() != Some("true")
        && val("X-GNOME-Autostart-enabled").as_deref() != Some("false")
}

fn set_desktop(dir: &Path, on: bool, exe: &Path) -> io::Result<()> {
    let file = desktop_file(dir);
    if !on && !file.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    std::fs::write(file, desktop_entry(exe, on))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_entries_turn_on_and_off_without_deleting() {
        let dir = std::env::temp_dir().join(format!("ldm-autostart-{}", std::process::id()));
        let exe = Path::new("/home/u/My Apps/libre-download-manager");
        set_desktop(&dir, true, exe).unwrap();
        let t = std::fs::read_to_string(desktop_file(&dir)).unwrap();
        assert!(desktop_enabled(&t));
        assert!(
            t.contains(r#"Exec="/home/u/My Apps/libre-download-manager" --minimized"#),
            "{t}"
        );
        set_desktop(&dir, false, exe).unwrap();
        let t = std::fs::read_to_string(desktop_file(&dir)).unwrap();
        assert!(!desktop_enabled(&t));
        assert!(t.contains("Hidden=true"));
        // A file the user switched off in their desktop's settings counts as off.
        assert!(!desktop_enabled(
            "[Desktop Entry]\nX-GNOME-Autostart-enabled=false\n"
        ));
        // Off with no file: nothing is created.
        let other = dir.join("none");
        set_desktop(&other, false, exe).unwrap();
        assert!(!other.exists());
        ldm_core::storage::remove_tree_within(&dir, &std::env::temp_dir(), "ldm-autostart-")
            .unwrap();
    }

    #[test]
    fn special_characters_are_escaped_in_exec() {
        assert_eq!(exec_arg(Path::new("/a/$b\"c")), r#""/a/\\$b\\"c""#);
    }

    #[test]
    fn windows_registry_output_and_task_manager_marks() {
        let out = "\r\nHKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Run\r\n    libre-download-manager    REG_SZ    \"C:\\Users\\Sam Lee\\AppData\\Local\\Programs\\LDM\\libre-download-manager.exe\" --minimized\r\n\r\n";
        assert_eq!(
            parse_reg_value(out, "REG_SZ").as_deref(),
            Some(
                r#""C:\Users\Sam Lee\AppData\Local\Programs\LDM\libre-download-manager.exe" --minimized"#
            )
        );
        assert_eq!(
            run_command(Path::new(
                r"C:\Program Files\LDM\libre-download-manager.exe"
            )),
            r#""C:\Program Files\LDM\libre-download-manager.exe" --minimized"#
        );
        let approved = "    libre-download-manager    REG_BINARY    030000000000000000000000\r\n";
        assert_eq!(
            parse_reg_value(approved, "REG_BINARY").as_deref(),
            Some("030000000000000000000000")
        );
        assert!(approved_off(&[3, 0, 0]));
        assert!(!approved_off(&[2, 0, 0]));
    }
}
