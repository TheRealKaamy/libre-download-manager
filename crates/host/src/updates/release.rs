//! `update.json`: what a release says about itself. It counts only with a
//! signature by the release key.

use std::collections::HashMap;

use ldm_core::download::{Policy, fetch_small};
use ldm_core::proto::hex_decode;
use serde::Deserialize;
use url::Url;

use super::UpdateSource;

/// The most `update.json` may hold.
const MAX_INFO: usize = 64 << 10;
/// The most a signature file may hold.
const MAX_SIG: usize = 4 << 10;

/// A release newer than the running version.
#[derive(Debug, Clone)]
pub(super) struct Release {
    pub version: String,
    /// What changed, a few lines.
    pub summary: Vec<String>,
    /// The page with the release notes and the packages.
    pub notes: Url,
    /// The packages as they are in the file, by name.
    packages: HashMap<String, serde_json::Value>,
    /// Where the file is: its addresses can be relative to it.
    base: Url,
}

/// One package of a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Package {
    pub url: Url,
    pub size: u64,
    pub sha256: Vec<u8>,
}

impl Release {
    /// The package called `name`; `None` if the release has none, or none this
    /// version understands.
    pub(super) fn package(&self, name: &str) -> Option<Package> {
        #[derive(Deserialize)]
        struct Entry {
            url: String,
            size: u64,
            sha256: String,
        }
        let e: Entry = serde_json::from_value(self.packages.get(name)?.clone()).ok()?;
        Some(Package {
            url: web_address(&self.base, &e.url)?,
            size: e.size,
            sha256: hex_decode(&e.sha256).filter(|d| d.len() == 32)?,
        })
    }
}

/// The newest release, when it is newer than this version and its signature
/// is right.
pub(super) async fn newest(policy: &Policy, src: &UpdateSource) -> Result<Option<Release>, String> {
    let body = fetch_small(policy, &src.url, MAX_INFO)
        .await
        .map_err(|e| e.to_string())?;
    let mut sig_url = src.url.clone();
    sig_url.set_path(&format!("{}.minisig", src.url.path()));
    let sig = fetch_small(policy, &sig_url, MAX_SIG)
        .await
        .map_err(|e| format!("the signature: {e}"))?;
    check_signature(&body, &sig, &src.public_key)?;
    let release = read(&body, &src.url)?;
    Ok(is_newer(&release.version, &src.current).then_some(release))
}

fn check_signature(body: &[u8], sig: &[u8], public_key: &str) -> Result<(), String> {
    let key = minisign_verify::PublicKey::decode(public_key.trim())
        .map_err(|e| format!("the built-in key: {e}"))?;
    let sig = std::str::from_utf8(sig).map_err(|_| "the signature isn't text")?;
    let sig = minisign_verify::Signature::decode(sig.trim())
        .map_err(|e| format!("the signature: {e}"))?;
    key.verify(body, &sig, false)
        .map_err(|_| "the signature doesn't match: ignored".into())
}

fn read(body: &[u8], base: &Url) -> Result<Release, String> {
    #[derive(Deserialize)]
    struct File {
        version: String,
        notes: String,
        #[serde(default)]
        summary: Vec<String>,
        #[serde(default)]
        packages: HashMap<String, serde_json::Value>,
    }
    let f: File = serde_json::from_slice(body).map_err(|e| format!("reading update.json: {e}"))?;
    Ok(Release {
        version: f.version,
        summary: f.summary,
        notes: web_address(base, &f.notes)
            .ok_or("the release notes address isn't a web address")?,
        packages: f.packages,
        base: base.clone(),
    })
}

fn web_address(base: &Url, text: &str) -> Option<Url> {
    let url = base.join(text).ok()?;
    matches!(url.scheme(), "https" | "http").then_some(url)
}

/// `candidate` is a later release than `current`. Only plain `x.y.z`
/// versions count: test builds (`0.15.0-rc1`) are never offered.
pub(super) fn is_newer(candidate: &str, current: &str) -> bool {
    let parse = |v: &str| -> Option<(u64, u64, u64)> {
        let mut parts = v.trim().split('.').map(|p| p.parse::<u64>().ok());
        let version = (parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(version)
    };
    match (parse(candidate), parse(current)) {
        (Some(c), Some(r)) => c > r,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_later_plain_versions_count() {
        assert!(is_newer("0.15.0", "0.14.0"));
        assert!(is_newer("0.14.1", "0.14.0"));
        assert!(is_newer("1.0.0", "0.99.9"));
        assert!(is_newer("0.10.0", "0.9.0"), "compared as numbers");
        assert!(!is_newer("0.14.0", "0.14.0"));
        assert!(!is_newer("0.13.9", "0.14.0"));
        assert!(!is_newer("0.15.0-rc1", "0.14.0"));
        assert!(!is_newer("0.15", "0.14.0"));
        assert!(!is_newer("0.15.0.1", "0.14.0"));
    }

    #[test]
    fn a_package_needs_a_web_address_and_a_sha256() {
        let sum = "ab".repeat(32);
        let body = serde_json::json!({
            "version": "0.2.0",
            "notes": "notes.html",
            "packages": {
                "good": {"url": "a.msi", "size": 5, "sha256": sum},
                "file": {"url": "file:///etc/passwd", "size": 5, "sha256": sum},
                "short": {"url": "a.msi", "size": 5, "sha256": "abab"},
                "newer format": {"parts": []},
            },
        });
        let base = Url::parse("https://example.org/latest/update.json").unwrap();
        let r = read(body.to_string().as_bytes(), &base).unwrap();
        let good = r.package("good").unwrap();
        assert_eq!(good.url.as_str(), "https://example.org/latest/a.msi");
        assert_eq!((good.size, good.sha256), (5, vec![0xab; 32]));
        for name in ["file", "short", "newer format", "missing"] {
            assert_eq!(r.package(name), None, "{name}");
        }
    }
}
