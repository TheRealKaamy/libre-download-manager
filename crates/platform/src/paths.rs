//! Per-user directories, shared by the host and `rdm-cli` so both open the same
//! catalog.

use std::path::{Path, PathBuf};

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// Catalog and other state: L `$XDG_DATA_HOME/rdm`, W `%LOCALAPPDATA%\rdm`,
/// M `~/Library/Application Support/rdm`.
pub fn data_dir() -> PathBuf {
    if cfg!(windows) {
        env_dir("LOCALAPPDATA").unwrap_or_else(home).join("rdm")
    } else if cfg!(target_os = "macos") {
        home().join("Library/Application Support/rdm")
    } else {
        env_dir("XDG_DATA_HOME")
            .unwrap_or_else(|| home().join(".local/share"))
            .join("rdm")
    }
}

/// The user's download folder: L XDG user-dirs `XDG_DOWNLOAD_DIR`, else `~/Downloads`.
pub fn download_dir() -> PathBuf {
    if !cfg!(windows) && !cfg!(target_os = "macos") {
        let config = env_dir("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config"));
        if let Ok(text) = std::fs::read_to_string(config.join("user-dirs.dirs"))
            && let Some(p) = parse_user_dirs(&text, "XDG_DOWNLOAD_DIR", &home())
        {
            return p;
        }
    }
    home().join("Downloads")
}

/// Parse one entry of `user-dirs.dirs` (`KEY="$HOME/Downloads"` or an absolute path).
pub fn parse_user_dirs(text: &str, key: &str, home: &Path) -> Option<PathBuf> {
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line
            .strip_prefix(key)
            .and_then(|r| r.trim_start().strip_prefix('='))
        else {
            continue;
        };
        let v = rest.trim().trim_matches('"');
        let p = if let Some(r) = v.strip_prefix("$HOME") {
            home.join(r.trim_start_matches('/'))
        } else {
            PathBuf::from(v)
        };
        // `$HOME/` alone means "disabled" per the spec; fall back.
        if p.is_absolute() && p != home {
            return Some(p);
        }
    }
    None
}

/// Per-session runtime directory for the IPC socket: L `$XDG_RUNTIME_DIR/rdm`,
/// otherwise inside the data dir.
pub fn runtime_dir() -> PathBuf {
    if !cfg!(windows)
        && !cfg!(target_os = "macos")
        && let Some(d) = env_dir("XDG_RUNTIME_DIR")
    {
        return d.join("rdm");
    }
    data_dir().join("run")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_dirs_parsing() {
        let home = Path::new("/home/u");
        let t = "# comment\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/Dl\"\n";
        assert_eq!(
            parse_user_dirs(t, "XDG_DOWNLOAD_DIR", home),
            Some("/home/u/Dl".into())
        );
        let t = "XDG_DOWNLOAD_DIR=\"/data/dl\"";
        assert_eq!(
            parse_user_dirs(t, "XDG_DOWNLOAD_DIR", home),
            Some("/data/dl".into())
        );
        let t = "XDG_DOWNLOAD_DIR=\"$HOME/\"";
        assert_eq!(parse_user_dirs(t, "XDG_DOWNLOAD_DIR", home), None);
        assert_eq!(parse_user_dirs("", "XDG_DOWNLOAD_DIR", home), None);
    }
}
