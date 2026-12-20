//! `cargo xtask licenses`: the license texts of every crate built into the
//! release programs, as one text file for the packages.
//!
//! The crates are the normal dependencies of the programs for one target (not
//! build or test ones). Each crate's own license files are copied as they are.
//! A crate that ships none gets the standard text of its declared license,
//! with its authors as the copyright holders. Identical texts are written
//! once, with the list of crates that use them.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, bail};
use serde_json::Value;

/// The packages whose programs ship.
const PROGRAMS: [&str; 3] = ["rdm-host", "rdm-cli", "rdm-nmh"];

/// License files a crate keeps below its top folder.
const EXTRA_FILES: &[(&str, &[&str])] = &[(
    "epaint_default_fonts",
    &[
        "fonts/OFL.txt",
        "fonts/UFL.txt",
        "fonts/Hack-Regular.txt",
        "fonts/emoji-icon-font-mit-license.txt",
    ],
)];

/// Standard texts: MIT and Apache-2.0 from the Rust toolchain's
/// `share/doc/rust/licenses`, BSL-1.0 from the `error-code` crate.
const MIT: &str = include_str!("../licenses/MIT.txt");
const APACHE: &str = include_str!("../licenses/Apache-2.0.txt");
const BOOST: &str = include_str!("../licenses/BSL-1.0.txt");

/// Lines between the texts.
const RULE: &str = "========================================================================";

/// One crate built into the programs.
struct Crate {
    name: String,
    version: String,
    license: String,
    authors: Vec<String>,
    dir: PathBuf,
    license_file: Option<String>,
}

impl Crate {
    fn label(&self) -> String {
        format!("{} {}", self.name, self.version)
    }
}

/// `licenses --target <triple> --out <file>`
pub fn run(args: &[String]) -> anyhow::Result<()> {
    let value = |name: &str| -> anyhow::Result<&String> {
        let i = args.iter().position(|a| a == name);
        i.and_then(|i| args.get(i + 1)).with_context(|| {
            format!("usage: cargo xtask licenses --target <triple> --out <file> ({name} missing)")
        })
    };
    let (target, out) = (value("--target")?, PathBuf::from(value("--out")?));
    let meta = metadata(target)?;
    let (version, crates) = shipped(&meta)?;
    let mut texts: Vec<(String, Vec<String>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for c in &crates {
        for text in texts_of(c)? {
            let i = *index.entry(text.clone()).or_insert_with(|| {
                texts.push((text, Vec::new()));
                texts.len() - 1
            });
            if let Some((_, users)) = texts.get_mut(i) {
                users.push(c.label());
            }
        }
    }
    let doc = render(&version, target, &crates, &texts);
    std::fs::write(&out, doc).with_context(|| format!("writing {}", out.display()))?;
    println!(
        "{} crates, {} license texts: {}",
        crates.len(),
        texts.len(),
        out.display()
    );
    Ok(())
}

fn metadata(target: &str) -> anyhow::Result<Value> {
    let out = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--locked",
            "--filter-platform",
            target,
        ])
        .output()
        .context("running cargo metadata")?;
    if !out.status.success() {
        bail!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    serde_json::from_slice(&out.stdout).context("reading cargo metadata")
}

/// The programs' version and the crates built into them, by name.
fn shipped(meta: &Value) -> anyhow::Result<(String, Vec<Crate>)> {
    let str_of = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let packages: HashMap<String, &Value> = meta["packages"]
        .as_array()
        .context("no packages")?
        .iter()
        .map(|p| (str_of(&p["id"]), p))
        .collect();
    let members: BTreeSet<String> = meta["workspace_members"]
        .as_array()
        .context("no workspace members")?
        .iter()
        .map(str_of)
        .collect();
    let deps: HashMap<String, Vec<String>> = meta["resolve"]["nodes"]
        .as_array()
        .context("no dependency graph")?
        .iter()
        .map(|n| (str_of(&n["id"]), normal_deps(n)))
        .collect();
    let roots: Vec<String> = members
        .iter()
        .filter(|id| {
            packages
                .get(*id)
                .is_some_and(|p| PROGRAMS.contains(&p["name"].as_str().unwrap_or("")))
        })
        .cloned()
        .collect();
    let version = roots
        .first()
        .and_then(|id| packages.get(id))
        .map(|p| str_of(&p["version"]))
        .context("the programs aren't in the workspace")?;
    let mut seen = BTreeSet::new();
    let mut todo = roots;
    while let Some(id) = todo.pop() {
        if seen.insert(id.clone()) {
            todo.extend(deps.get(&id).into_iter().flatten().cloned());
        }
    }
    let mut crates: Vec<Crate> = seen
        .iter()
        .filter(|id| !members.contains(*id))
        .filter_map(|id| packages.get(id))
        .map(|p| crate_of(p))
        .collect::<anyhow::Result<_>>()?;
    crates.sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));
    Ok((version, crates))
}

/// The dependencies of one graph node that are built into it (not build or
/// test dependencies).
fn normal_deps(node: &Value) -> Vec<String> {
    node["deps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| {
            d["dep_kinds"]
                .as_array()
                .is_some_and(|k| k.iter().any(|k| k["kind"].is_null()))
        })
        .filter_map(|d| d["pkg"].as_str().map(str::to_string))
        .collect()
}

fn crate_of(p: &Value) -> anyhow::Result<Crate> {
    let s = |k: &str| p[k].as_str().unwrap_or_default().to_string();
    let manifest = PathBuf::from(s("manifest_path"));
    Ok(Crate {
        name: s("name"),
        version: s("version"),
        license: p["license"].as_str().unwrap_or("(none given)").to_string(),
        authors: p["authors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a.as_str().map(str::to_string))
            .collect(),
        dir: manifest
            .parent()
            .with_context(|| format!("{} has no folder", manifest.display()))?
            .to_path_buf(),
        license_file: p["license_file"].as_str().map(str::to_string),
    })
}

/// The license texts of one crate: its own files, or the standard text.
fn texts_of(c: &Crate) -> anyhow::Result<Vec<String>> {
    let mut files = license_files(&c.dir)?;
    if let Some(f) = &c.license_file {
        files.insert(c.dir.join(f));
    }
    for (name, extra) in EXTRA_FILES {
        if *name == c.name {
            files.extend(extra.iter().map(|f| c.dir.join(f)));
        }
    }
    if files.is_empty() {
        return Ok(vec![standard_text(c)?]);
    }
    files
        .iter()
        .map(|f| {
            let bytes = std::fs::read(f).with_context(|| format!("reading {}", f.display()))?;
            Ok(clean(&String::from_utf8_lossy(&bytes)))
        })
        .collect()
}

/// Files in `dir` (not below it) named like a license.
fn license_files(dir: &Path) -> anyhow::Result<BTreeSet<PathBuf>> {
    const NAMES: [&str; 6] = [
        "LICENSE",
        "LICENCE",
        "COPYING",
        "COPYRIGHT",
        "NOTICE",
        "UNLICENSE",
    ];
    let mut found = BTreeSet::new();
    for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let e = e?;
        let name = e.file_name().to_string_lossy().to_uppercase();
        if e.file_type()?.is_file() && NAMES.iter().any(|n| name.starts_with(n)) {
            found.insert(e.path());
        }
    }
    Ok(found)
}

/// The standard text of the crate's declared license. Where it may choose,
/// MIT is used.
fn standard_text(c: &Crate) -> anyhow::Result<String> {
    let words: BTreeSet<&str> = c
        .license
        .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-' || ch == '.'))
        .collect();
    if words.contains("MIT") {
        let holders = if c.authors.is_empty() {
            format!("the {} authors", c.name)
        } else {
            c.authors.join(", ")
        };
        let copyright = format!("Copyright (c) {holders}");
        Ok(clean(&MIT.replace("{copyright}", &copyright)))
    } else if words.contains("Apache-2.0") {
        Ok(clean(APACHE))
    } else if words.contains("BSL-1.0") {
        Ok(clean(BOOST))
    } else {
        bail!(
            "{} ships no license file, and there is no standard text here for {}",
            c.label(),
            c.license
        )
    }
}

/// The same text however its file ends lines.
fn clean(text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    lines.join("\n").trim().to_string()
}

fn render(
    version: &str,
    target: &str,
    crates: &[Crate],
    texts: &[(String, Vec<String>)],
) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "Third-party licenses in rdm {version} ({target})\n");
    s.push_str(
        "rdm is under the MIT license (LICENSE-rdm.txt). Its programs also contain\n\
         code from the Rust crates listed here; their license texts follow the\n\
         list. Where a crate offers a choice of licenses, every text it ships is\n\
         included. The Rust standard library's notices are in\n\
         rust-std-COPYRIGHT.html, and the fonts' in the OFL files.\n\n",
    );
    let width = crates.iter().map(|c| c.label().len()).max().unwrap_or(0);
    for c in crates {
        let _ = writeln!(s, "  {:width$}  {}", c.label(), c.license);
    }
    for (i, (text, users)) in texts.iter().enumerate() {
        let _ = writeln!(s, "\n{RULE}\nText {} of {}. Used by:", i + 1, texts.len());
        s.push_str(&wrap(users, 72));
        let _ = writeln!(s, "{RULE}\n\n{text}");
    }
    s
}

/// `items` joined by commas, in lines of at most `width` characters (an
/// item is never split).
fn wrap(items: &[String], width: usize) -> String {
    let mut out = String::new();
    let mut line = String::new();
    for (i, item) in items.iter().enumerate() {
        let item = if i + 1 < items.len() {
            format!("{item},")
        } else {
            item.clone()
        };
        if !line.is_empty() && line.len() + 1 + item.len() > width {
            out.push_str(&line);
            out.push('\n');
            line.clear();
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&item);
    }
    out.push_str(&line);
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_ends_and_trailing_spaces_dont_make_a_new_text() {
        assert_eq!(clean("a  \r\nb\r\n\r\n"), clean("a\nb\n"));
    }

    #[test]
    fn long_lists_are_wrapped_between_items() {
        let items = ["a 1.0", "b 2.0", "c 3.0"].map(String::from);
        assert_eq!(wrap(&items, 13), "a 1.0, b 2.0,\nc 3.0\n");
    }

    #[test]
    fn a_crate_without_files_gets_mit_with_its_authors() {
        let c = Crate {
            name: "x".into(),
            version: "1.0.0".into(),
            license: "MIT OR Apache-2.0".into(),
            authors: vec!["A B <a@b>".into()],
            dir: PathBuf::new(),
            license_file: None,
        };
        let t = standard_text(&c).unwrap();
        assert!(
            t.starts_with("MIT License\n\nCopyright (c) A B <a@b>\n"),
            "{t}"
        );
        let c = Crate {
            license: "Apache-2.0".into(),
            ..c
        };
        assert!(standard_text(&c).unwrap().starts_with("Apache License"));
        let c = Crate {
            license: "GPL-3.0".into(),
            ..c
        };
        assert!(standard_text(&c).is_err());
    }
}
