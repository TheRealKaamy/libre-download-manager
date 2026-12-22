//! `cargo xtask update-info`: `dist/update.json`, which tells a running LDM
//! about this release (see `crates/host/src/updates.rs`). The release
//! workflow signs it with minisign.
//!
//! It holds the version, the release page, a few lines from this version's
//! section of `CHANGELOG.md`, and each package's address, size and SHA-256.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, bail};
use sha2::{Digest, Sha256};

/// The most lines of the summary.
const SUMMARY_LINES: usize = 6;

/// `update-info [--out <file>]`, after `just dist`.
pub fn run(args: &[String]) -> anyhow::Result<()> {
    let out = args
        .iter()
        .position(|a| a == "--out")
        .and_then(|i| args.get(i + 1))
        .map_or_else(|| "dist/update.json".to_string(), String::clone);
    let version = env!("CARGO_PKG_VERSION");
    let repo = env!("CARGO_PKG_REPOSITORY");
    let changelog = std::fs::read_to_string("CHANGELOG.md").context("reading CHANGELOG.md")?;
    let summary = summary(&changelog, version)?;
    let mut packages = serde_json::Map::new();
    for (kind, file) in [
        (
            "linux-x86_64",
            format!("libre-download-manager-{version}-linux-x86_64.tar.gz"),
        ),
        (
            "windows-msi",
            format!("libre-download-manager-{version}-windows-x86_64.msi"),
        ),
        (
            "windows-zip",
            format!("libre-download-manager-{version}-windows-x86_64.zip"),
        ),
    ] {
        let path = Path::new("dist").join(&file);
        let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        let mut sha = String::new();
        for b in Sha256::digest(&bytes) {
            let _ = write!(sha, "{b:02x}");
        }
        packages.insert(
            kind.into(),
            serde_json::json!({
                "url": format!("{repo}/releases/download/v{version}/{file}"),
                "size": bytes.len(),
                "sha256": sha,
            }),
        );
    }
    let info = serde_json::json!({
        "version": version,
        "notes": format!("{repo}/releases/tag/v{version}"),
        "summary": summary,
        "packages": packages,
    });
    let text = serde_json::to_string_pretty(&info)? + "\n";
    std::fs::write(&out, text).with_context(|| format!("writing {out}"))?;
    println!("{out}: LDM {version}, {} packages", packages_len(&info));
    Ok(())
}

fn packages_len(info: &serde_json::Value) -> usize {
    info["packages"].as_object().map_or(0, serde_json::Map::len)
}

/// The first items of this version's CHANGELOG section, one line each,
/// without Markdown backticks.
fn summary(changelog: &str, version: &str) -> anyhow::Result<Vec<String>> {
    let heading = format!("## {version}");
    let section: Vec<&str> = changelog
        .lines()
        .skip_while(|l| l.trim() != heading)
        .skip(1)
        .take_while(|l| !l.starts_with("## "))
        .collect();
    if section.is_empty() {
        bail!("CHANGELOG.md has no section {heading}");
    }
    let mut items: Vec<String> = Vec::new();
    for line in section {
        if let Some(item) = line.strip_prefix("- ") {
            items.push(item.trim().to_string());
        } else if let Some(last) = items.last_mut()
            && line.starts_with("  ")
        {
            last.push(' ');
            last.push_str(line.trim());
        }
    }
    Ok(items
        .into_iter()
        .take(SUMMARY_LINES)
        .map(|i| i.replace('`', ""))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_is_the_versions_items_on_one_line_each() {
        let log = "# Changes\n\n## 0.2.0\n\n- One `thing`,\n  over two lines.\n- Two.\n\n## 0.1.0\n\n- Old.\n";
        let s = summary(log, "0.2.0").unwrap();
        assert_eq!(s, ["One thing, over two lines.", "Two."]);
        assert!(summary(log, "0.3.0").is_err());
    }
}
