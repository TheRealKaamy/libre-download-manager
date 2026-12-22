//! Setting up browsers from inside LDM (Options > Browsers).
//!
//! The extension isn't in the browsers' stores, so LDM installs it the way a
//! developer would, with the user clicking through a few steps:
//! 1. register `ldm-nmh` with the browser (native-messaging manifest),
//! 2. copy the extension into LDM's own folder (a path that stays the same across
//!    updates; the browser keeps loading it from there),
//! 3. open the browser's extensions page; the window shows what to click.
//!
//! At start-up [`refresh`] brings an existing setup up to date: the extension copy
//! gets this version's files and the manifests point at this `ldm-nmh`.

use std::io;
use std::path::{Path, PathBuf};

use ldm_ipc::api::{BrowserSetup, BrowserView, ErrorCode};
use ldm_platform::browsers::{self, Browser, Family};
use tracing::{info, warn};

use crate::ctx::{ApiResult, err};

/// Where the browser pieces live.
#[derive(Debug, Clone)]
pub struct BrowserPaths {
    /// LDM's own folder for them (`<data dir>/browser`).
    pub own: PathBuf,
    /// The extension as shipped (`chromium/` and `firefox/` inside), if found.
    pub bundle: Option<PathBuf>,
    /// The `ldm-nmh` program.
    pub nmh: PathBuf,
}

impl BrowserPaths {
    /// The usual places, next to the running `libre-download-manager`.
    pub fn find(own: PathBuf) -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        let bin = exe.parent()?.to_path_buf();
        let nmh = bin.join(if cfg!(windows) {
            "ldm-nmh.exe"
        } else {
            "ldm-nmh"
        });
        Some(Self {
            own,
            bundle: find_bundle(&bin),
            nmh,
        })
    }

    fn installed_extension(&self, f: Family) -> PathBuf {
        self.own.join(family_dir(f))
    }
}

fn family_dir(f: Family) -> &'static str {
    match f {
        Family::Chromium => "chromium",
        Family::Firefox => "firefox",
    }
}

/// The shipped extension: `LDM_EXTENSION_DIR`, then next to the program (Windows
/// zip, Linux tarball before install), then `share/libre-download-manager/extension` (installed),
/// then `target/extension` (a development build in `target/<profile>/`).
fn find_bundle(bin: &Path) -> Option<PathBuf> {
    let env = std::env::var_os("LDM_EXTENSION_DIR").map(PathBuf::from);
    let candidates = [
        env,
        Some(bin.join("extension")),
        bin.parent()
            .map(|p| p.join("share/libre-download-manager/extension")),
        bin.parent().map(|p| p.join("extension")),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|d| d.join("chromium/manifest.json").is_file())
}

/// Copy the files of `from` into `to` (overwriting; nothing is deleted).
pub fn copy_tree(from: &Path, to: &Path) -> io::Result<u64> {
    std::fs::create_dir_all(to)?;
    let mut n = 0;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let t = e.file_type()?;
        let dest = to.join(e.file_name());
        if t.is_dir() {
            n += copy_tree(&e.path(), &dest)?;
        } else if t.is_file() {
            std::fs::copy(e.path(), &dest)?;
            n += 1;
        }
    }
    Ok(n)
}

pub(crate) fn view(b: &Browser, own: Option<&Path>) -> BrowserView {
    BrowserView {
        id: b.id.into(),
        name: b.name.into(),
        firefox: b.family == Family::Firefox,
        installed: browsers::installed(b),
        registered: own.is_some_and(|o| browsers::registered(b, o)),
    }
}

/// Take back LDM's registration with every browser (the uninstaller).
pub fn unregister_all(own: &Path) {
    for b in &browsers::BROWSERS {
        if let Err(e) = browsers::unregister(b, own) {
            warn!(%e, browser = b.name, "couldn't remove the browser registration");
        }
    }
}

/// Bring an earlier setup up to date (blocking; call off the async threads).
pub fn refresh(p: &BrowserPaths) {
    for f in [Family::Chromium, Family::Firefox] {
        let dest = p.installed_extension(f);
        if let Some(src) = &p.bundle
            && dest.join("manifest.json").is_file()
            && let Err(e) = copy_tree(&src.join(family_dir(f)), &dest)
        {
            warn!(%e, "couldn't update the browser extension");
        }
    }
    if !p.nmh.is_file() {
        return;
    }
    for b in &browsers::BROWSERS {
        if browsers::registered(b, &p.own)
            && let Err(e) = browsers::register(b, &p.nmh, &p.own)
        {
            warn!(%e, browser = b.id, "couldn't update the browser registration");
        }
    }
}

pub(crate) fn setup(b: &Browser, p: &BrowserPaths) -> ApiResult<BrowserSetup> {
    if !p.nmh.is_file() {
        return Err(err(
            ErrorCode::Unsupported,
            format!(
                "{} is missing. Install LDM again to fix this.",
                p.nmh.display()
            ),
        ));
    }
    let src = p.bundle.as_ref().ok_or_else(|| {
        err(
            ErrorCode::Unsupported,
            "The browser extension isn't included in this copy of LDM.",
        )
    })?;
    let fam = family_dir(b.family);
    let dest = p.installed_extension(b.family);
    copy_tree(&src.join(fam), &dest).map_err(|e| {
        err(
            ErrorCode::Internal,
            format!("couldn't copy the extension: {e}"),
        )
    })?;
    let xpi = (b.family == Family::Firefox)
        .then(|| src.join("ldm-firefox.xpi"))
        .filter(|x| x.is_file())
        .and_then(|x| {
            let to = p.own.join("ldm-firefox.xpi");
            std::fs::copy(&x, &to).ok().map(|_| to)
        });
    browsers::register(b, &p.nmh, &p.own).map_err(|e| {
        err(
            ErrorCode::Internal,
            format!("couldn't register LDM with {}: {e}", b.name),
        )
    })?;
    // A signed Firefox package installs from its file; otherwise the page where an
    // unpacked extension is loaded.
    let page = b.extensions_page();
    let opened = match &xpi {
        Some(x) => browsers::open_in(b, &x.to_string_lossy()),
        None => browsers::open_in(b, page),
    };
    info!(browser = b.id, opened, "browser set up");
    Ok(BrowserSetup {
        browser: view(b, Some(&p.own)),
        extension_dir: dest.to_string_lossy().into_owned(),
        xpi: xpi.map(|x| x.to_string_lossy().into_owned()),
        page: page.into(),
        page_opened: opened,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_nested_files_and_finds_a_bundle() {
        let base = std::env::temp_dir().join(format!("ldm-brtest-{}", std::process::id()));
        let src = base.join("bin/extension/chromium");
        std::fs::create_dir_all(src.join("icons")).unwrap();
        std::fs::write(src.join("manifest.json"), "{}").unwrap();
        std::fs::write(src.join("icons/a.png"), "x").unwrap();
        let to = base.join("own/chromium");
        assert_eq!(copy_tree(&src, &to).unwrap(), 2);
        assert!(to.join("icons/a.png").is_file());
        // Again: overwrites, still two files.
        assert_eq!(copy_tree(&src, &to).unwrap(), 2);
        assert_eq!(
            find_bundle(&base.join("bin")),
            Some(base.join("bin/extension"))
        );
        ldm_core::storage::remove_tree_within(&base, &std::env::temp_dir(), "ldm-brtest-").unwrap();
    }
}
