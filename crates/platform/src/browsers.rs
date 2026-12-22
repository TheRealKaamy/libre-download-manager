//! Browser integration setup: which browsers are on this computer, where
//! each looks for native-messaging hosts, and opening its extensions page.
//!
//! A native-messaging host is registered with a small JSON manifest that names the
//! program (`ldm-nmh`) and the extension allowed to start it. Chromium-family
//! browsers and Firefox read it from a per-user folder on Linux and macOS, and from
//! a per-user registry key on Windows (set here with `reg.exe`, argv only).
//! Browsers installed as Flatpak or Snap packages can't start programs outside
//! their sandbox and are not offered.

use std::io;
use std::path::{Path, PathBuf};

/// Name of the native-messaging host (manifest `name`; lower case, dots and
/// underscores only).
pub const HOST_NAME: &str = "ldm_bridge";
/// The extension's ID in Chromium browsers. Fixed by the public key in its manifest
/// (`extension/manifest.chromium.json`), so every unpacked copy gets this ID.
pub const CHROMIUM_EXTENSION_ID: &str = "eghnfphineofeifdcoieniijimiddfdl";
/// The extension's ID in Firefox (`browser_specific_settings.gecko.id`).
pub const FIREFOX_EXTENSION_ID: &str = "browser-integration@libre-download-manager";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Chromium,
    Firefox,
}

/// One browser LDM knows how to set up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Browser {
    /// Stable key (`chrome`, `edge`, `firefox` and so on).
    pub id: &'static str,
    pub name: &'static str,
    pub family: Family,
    /// Linux: config folder under `~/.config` (Chromium) or home (Firefox).
    linux_dir: &'static str,
    /// Linux: program names to try, in order.
    linux_bins: &'static [&'static str],
    /// macOS: folder under `~/Library/Application Support`.
    mac_dir: &'static str,
    /// Windows: registry path under `HKCU\Software` (without `NativeMessagingHosts`).
    win_key: &'static str,
    /// Windows: profile folder under `%LOCALAPPDATA%` (Chromium) or `%APPDATA%`
    /// (Firefox) that shows the browser is used.
    win_profile: &'static str,
    /// Windows: the program, relative to Program Files or `%LOCALAPPDATA%`.
    win_exe: &'static str,
}

impl Browser {
    /// Its page for extensions.
    pub fn extensions_page(&self) -> &'static str {
        match self.id {
            "firefox" | "librewolf" => "about:debugging#/runtime/this-firefox",
            "edge" => "edge://extensions/",
            "brave" => "brave://extensions/",
            "vivaldi" => "vivaldi://extensions/",
            _ => "chrome://extensions/",
        }
    }
}

/// Every browser LDM can set up.
pub const BROWSERS: [Browser; 7] = [
    Browser {
        id: "chrome",
        name: "Google Chrome",
        family: Family::Chromium,
        linux_dir: "google-chrome",
        linux_bins: &["google-chrome-stable", "google-chrome"],
        mac_dir: "Google/Chrome",
        win_key: r"Google\Chrome",
        win_profile: r"Google\Chrome\User Data",
        win_exe: r"Google\Chrome\Application\chrome.exe",
    },
    Browser {
        id: "edge",
        name: "Microsoft Edge",
        family: Family::Chromium,
        linux_dir: "microsoft-edge",
        linux_bins: &["microsoft-edge-stable", "microsoft-edge"],
        mac_dir: "Microsoft Edge",
        win_key: r"Microsoft\Edge",
        win_profile: r"Microsoft\Edge\User Data",
        win_exe: r"Microsoft\Edge\Application\msedge.exe",
    },
    Browser {
        id: "brave",
        name: "Brave",
        family: Family::Chromium,
        linux_dir: "BraveSoftware/Brave-Browser",
        linux_bins: &["brave-browser", "brave"],
        mac_dir: "BraveSoftware/Brave-Browser",
        win_key: r"BraveSoftware\Brave-Browser",
        win_profile: r"BraveSoftware\Brave-Browser\User Data",
        win_exe: r"BraveSoftware\Brave-Browser\Application\brave.exe",
    },
    Browser {
        id: "vivaldi",
        name: "Vivaldi",
        family: Family::Chromium,
        linux_dir: "vivaldi",
        linux_bins: &["vivaldi-stable", "vivaldi"],
        mac_dir: "Vivaldi",
        win_key: r"Vivaldi",
        win_profile: r"Vivaldi\User Data",
        win_exe: r"Vivaldi\Application\vivaldi.exe",
    },
    Browser {
        id: "chromium",
        name: "Chromium",
        family: Family::Chromium,
        linux_dir: "chromium",
        linux_bins: &["chromium", "chromium-browser"],
        mac_dir: "Chromium",
        win_key: r"Chromium",
        win_profile: r"Chromium\User Data",
        win_exe: r"Chromium\Application\chrome.exe",
    },
    Browser {
        id: "firefox",
        name: "Firefox",
        family: Family::Firefox,
        linux_dir: ".mozilla",
        linux_bins: &["firefox"],
        mac_dir: "Mozilla",
        win_key: r"Mozilla",
        win_profile: r"Mozilla\Firefox",
        win_exe: r"Mozilla Firefox\firefox.exe",
    },
    Browser {
        id: "librewolf",
        name: "LibreWolf",
        family: Family::Firefox,
        linux_dir: ".librewolf",
        linux_bins: &["librewolf"],
        mac_dir: "LibreWolf",
        win_key: r"LibreWolf",
        win_profile: r"LibreWolf",
        win_exe: r"LibreWolf\librewolf.exe",
    },
];

pub fn by_id(id: &str) -> Option<Browser> {
    BROWSERS.iter().copied().find(|b| b.id == id)
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map_or_else(|| PathBuf::from("."), PathBuf::from)
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// Linux: the folder holding the browser's settings (it exists once the browser
/// has run).
fn linux_profile(b: &Browser) -> PathBuf {
    match b.family {
        Family::Firefox => home().join(b.linux_dir),
        Family::Chromium => env_path("XDG_CONFIG_HOME")
            .unwrap_or_else(|| home().join(".config"))
            .join(b.linux_dir),
    }
}

/// Where the browser looks for host manifests (Linux, macOS). On Windows the
/// manifest goes in LDM's own folder and a registry value points at it.
pub fn manifest_dir(b: &Browser) -> PathBuf {
    if cfg!(target_os = "macos") {
        return home()
            .join("Library/Application Support")
            .join(b.mac_dir)
            .join("NativeMessagingHosts");
    }
    match b.family {
        Family::Firefox => linux_profile(b).join("native-messaging-hosts"),
        Family::Chromium => linux_profile(b).join("NativeMessagingHosts"),
    }
}

/// The browser seems to be used on this computer.
pub fn installed(b: &Browser) -> bool {
    if cfg!(windows) {
        let base = match b.family {
            Family::Chromium => env_path("LOCALAPPDATA"),
            Family::Firefox => env_path("APPDATA"),
        };
        return base.is_some_and(|d| d.join(b.win_profile).is_dir()) || windows_exe(b).is_some();
    }
    if cfg!(target_os = "macos") {
        return home()
            .join("Library/Application Support")
            .join(b.mac_dir)
            .is_dir();
    }
    linux_profile(b).is_dir() || linux_bin(b).is_some()
}

fn linux_bin(b: &Browser) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    b.linux_bins.iter().find_map(|name| {
        std::env::split_paths(&path)
            .map(|d| d.join(name))
            .find(|p| p.is_file())
    })
}

fn windows_exe(b: &Browser) -> Option<PathBuf> {
    ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .iter()
        .filter_map(|v| env_path(v))
        .map(|d| d.join(b.win_exe))
        .find(|p| p.is_file())
}

/// The manifest's JSON for `b`, starting `nmh`.
pub fn manifest_json(b: &Browser, nmh: &Path) -> String {
    let allowed = match b.family {
        Family::Chromium => {
            format!("\"allowed_origins\": [\"chrome-extension://{CHROMIUM_EXTENSION_ID}/\"]")
        }
        Family::Firefox => format!("\"allowed_extensions\": [\"{FIREFOX_EXTENSION_ID}\"]"),
    };
    // serde_json isn't a dependency here; the path is the only free text.
    let path: String = nmh
        .to_string_lossy()
        .chars()
        .flat_map(|c| match c {
            '\\' => vec!['\\', '\\'],
            '"' => vec!['\\', '"'],
            c if (c as u32) < 0x20 => vec![],
            c => vec![c],
        })
        .collect();
    format!(
        "{{\n  \"name\": \"{HOST_NAME}\",\n  \"description\": \"Libre Download Manager\",\n  \
         \"path\": \"{path}\",\n  \"type\": \"stdio\",\n  {allowed}\n}}\n"
    )
}

/// The manifest file for `b`. `own_dir` is LDM's data folder (used on Windows).
pub fn manifest_path(b: &Browser, own_dir: &Path) -> PathBuf {
    if cfg!(windows) {
        let fam = match b.family {
            Family::Chromium => "chromium",
            Family::Firefox => "firefox",
        };
        own_dir
            .join("browser")
            .join(format!("{HOST_NAME}.{fam}.json"))
    } else {
        manifest_dir(b).join(format!("{HOST_NAME}.json"))
    }
}

/// LDM is registered with `b` (its manifest is in place).
pub fn registered(b: &Browser, own_dir: &Path) -> bool {
    let file = manifest_path(b, own_dir);
    if !file.is_file() {
        return false;
    }
    if cfg!(windows) {
        return registry_value(b).is_some_and(|v| Path::new(&v) == file);
    }
    true
}

/// Register `nmh` with `b`: write the manifest and, on Windows, the registry value.
pub fn register(b: &Browser, nmh: &Path, own_dir: &Path) -> io::Result<PathBuf> {
    let file = manifest_path(b, own_dir);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&file, manifest_json(b, nmh))?;
    if cfg!(windows) {
        set_registry_value(b, &file)?;
    }
    Ok(file)
}

/// Windows: remove the registry value that points `b` at LDM's manifest, when
/// it points at the one in `own_dir` (another copy of LDM may own it). The
/// manifest file itself stays with LDM's data. Elsewhere there is no registry
/// entry, so this does nothing.
pub fn unregister(b: &Browser, own_dir: &Path) -> io::Result<()> {
    if !cfg!(windows) {
        return Ok(());
    }
    let ours = registry_value(b).is_some_and(|v| Path::new(&v) == manifest_path(b, own_dir));
    if !ours {
        return Ok(());
    }
    let st = reg_command()
        .args(["delete", &registry_key(b), "/f"])
        .status()?;
    if st.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("reg.exe failed ({st})")))
    }
}

fn registry_key(b: &Browser) -> String {
    format!(
        r"HKCU\Software\{}\NativeMessagingHosts\{HOST_NAME}",
        b.win_key
    )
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

fn registry_value(b: &Browser) -> Option<String> {
    let out = reg_command()
        .args(["query", &registry_key(b), "/ve"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    // "    (Default)    REG_SZ    C:\...\x.json"
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.split_once("REG_SZ").map(|(_, v)| v.trim().to_string()))
}

fn set_registry_value(b: &Browser, file: &Path) -> io::Result<()> {
    let st = reg_command()
        .args(["add", &registry_key(b), "/ve", "/t", "REG_SZ", "/d"])
        .arg(file)
        .arg("/f")
        .status()?;
    if st.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("reg.exe failed ({st})")))
    }
}

/// Open `url` in browser `b` (a new tab if it is running). False if the program
/// wasn't found.
pub fn open_in(b: &Browser, url: &str) -> bool {
    let exe = if cfg!(windows) {
        windows_exe(b)
    } else if cfg!(target_os = "macos") {
        None
    } else {
        linux_bin(b)
    };
    let Some(exe) = exe else {
        return false;
    };
    let mut c = std::process::Command::new(exe);
    c.arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group: it outlives LDM.
        c.process_group(0);
    }
    match c.spawn() {
        Ok(child) => {
            // Reap it when it exits (it usually hands the URL to a running browser).
            std::thread::spawn(move || {
                let mut child = child;
                let _ = child.wait();
            });
            true
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifests_name_the_host_program_and_our_extension_only() {
        let chrome = by_id("chrome").unwrap();
        let ff = by_id("firefox").unwrap();
        let p = Path::new(r#"C:\Users\a "b"\LDM\ldm-nmh.exe"#);
        let c = manifest_json(&chrome, p);
        assert!(
            c.contains(r#""path": "C:\\Users\\a \"b\"\\LDM\\ldm-nmh.exe""#),
            "{c}"
        );
        assert!(c.contains(&format!("chrome-extension://{CHROMIUM_EXTENSION_ID}/")));
        assert!(!c.contains("allowed_extensions"));
        let f = manifest_json(&ff, Path::new("/home/u/.local/bin/ldm-nmh"));
        assert!(f.contains(FIREFOX_EXTENSION_ID));
        assert!(f.contains(&format!("\"name\": \"{HOST_NAME}\"")));
        assert!(!f.contains("allowed_origins"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_manifest_folders() {
        let p = manifest_path(&by_id("brave").unwrap(), Path::new("/x"));
        assert!(
            p.ends_with(".config/BraveSoftware/Brave-Browser/NativeMessagingHosts/ldm_bridge.json")
                || p.ends_with("BraveSoftware/Brave-Browser/NativeMessagingHosts/ldm_bridge.json"),
            "{p:?}"
        );
        let f = manifest_path(&by_id("firefox").unwrap(), Path::new("/x"));
        assert!(
            f.ends_with(".mozilla/native-messaging-hosts/ldm_bridge.json"),
            "{f:?}"
        );
    }
}
