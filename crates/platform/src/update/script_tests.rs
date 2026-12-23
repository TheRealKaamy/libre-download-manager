//! `install.sh`, run on a small fake package in a temporary prefix.

use std::os::unix::fs::PermissionsExt;

use ldm_core::storage::remove_tree_within;

use super::*;

/// The repository's own scripts, as they go into the package.
const PACKAGING: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../packaging/linux");

struct Tmp(PathBuf);

impl Tmp {
    fn new(tag: &str) -> Self {
        let name = format!("ldm-update-{tag}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(&dir).unwrap();
        Self(fs::canonicalize(dir).unwrap())
    }

    /// A package whose programs print `version`, like a real one otherwise.
    fn package(&self, version: &str, program: &str) -> PathBuf {
        let name = format!("{PROGRAM}-{version}-linux-x86_64");
        let root = self.0.join("build").join(&name);
        let write = |path: &str, text: &str| {
            let file = root.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, text).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        };
        write(&format!("bin/{PROGRAM}"), program);
        write("bin/ldm-cli", "#!/bin/sh\n");
        write("bin/ldm-nmh", "#!/bin/sh\n");
        for b in ["chromium", "firefox"] {
            for f in ["manifest.json", "background.js"] {
                write(&format!("extension/{b}/{f}"), version);
            }
            for s in [16, 32, 48, 128] {
                write(&format!("extension/{b}/icons/{s}.png"), "");
            }
        }
        for s in [16, 24, 32, 48, 64, 128, 256, 512] {
            write(&format!("icons/ldm-{s}.png"), "");
        }
        write("icons/ldm.svg", "");
        write("icons/ldm-symbolic.svg", "");
        for f in [
            "install.sh",
            "uninstall.sh",
            "libre-download-manager.desktop",
        ] {
            let text = fs::read_to_string(Path::new(PACKAGING).join(f)).unwrap();
            write(f, &text);
        }
        let file = self.0.join(format!("{name}.tar.gz"));
        let build = self.0.join("build");
        run(Command::new("tar")
            .arg("-czf")
            .arg(&file)
            .arg("-C")
            .arg(&build)
            .arg(&name))
        .unwrap();
        file
    }

    /// Install `version` the way a user does, into `prefix`.
    fn install_by_hand(&self, version: &str, prefix: &Path) -> PathBuf {
        self.package(version, &says(version));
        let root = self
            .0
            .join("build")
            .join(format!("{PROGRAM}-{version}-linux-x86_64"));
        run(Command::new(root.join("install.sh")).env("PREFIX", prefix)).unwrap();
        prefix.join("bin").join(PROGRAM)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = remove_tree_within(&self.0, &std::env::temp_dir(), "ldm-update-");
    }
}

/// A program that prints its version.
fn says(version: &str) -> String {
    format!("#!/bin/sh\necho {version}\n")
}

fn output(program: &Path) -> String {
    let out = Command::new(program).output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn a_copy_from_install_sh_is_replaced_by_the_new_package() {
    let tmp = Tmp::new("replace");
    let prefix = tmp.0.join("my prefix");
    let exe = tmp.install_by_hand("0.1.0", &prefix);
    assert_eq!(output(&exe), "0.1.0");
    assert_eq!(find(&exe), Some(prefix.clone()));

    let package = tmp.package("0.2.0", &says("0.2.0"));
    assert_eq!(install(&prefix, &package).unwrap(), exe);
    assert_eq!(output(&exe), "0.2.0");
    assert_eq!(find(&exe), Some(prefix.clone()), "ready for the next one");

    // Uninstalling takes the note away too.
    let script = Path::new(PACKAGING).join("uninstall.sh");
    let home = tmp.0.join("home");
    fs::create_dir(&home).unwrap();
    run(Command::new(script)
        .env("PREFIX", &prefix)
        .env("HOME", &home)
        .env_remove("XDG_CONFIG_HOME"))
    .unwrap();
    assert!(!prefix.join("share/libre-download-manager").exists());
}

#[test]
fn other_copies_are_left_alone() {
    let tmp = Tmp::new("others");
    let prefix = tmp.0.join("prefix");
    let exe = tmp.install_by_hand("0.1.0", &prefix);
    // Unpacked but not installed: no note.
    let unpacked = tmp
        .0
        .join("build")
        .join(format!("{PROGRAM}-0.1.0-linux-x86_64"));
    assert_eq!(find(&unpacked.join("bin").join(PROGRAM)), None);
    // Moved, or copied by a package manager: the note names another folder.
    let moved = tmp.0.join("moved");
    fs::rename(&prefix, &moved).unwrap();
    assert_eq!(find(&moved.join("bin").join(PROGRAM)), None);
    fs::rename(&moved, &prefix).unwrap();
    assert!(find(&exe).is_some());
    // A folder this user can't write to.
    let bin = prefix.join("bin");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o555)).unwrap();
    assert_eq!(find(&exe), None);
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A new version that needs a newer system must not replace a working one.
#[test]
fn a_program_that_does_not_start_is_not_installed() {
    let tmp = Tmp::new("start");
    let prefix = tmp.0.join("prefix");
    let exe = tmp.install_by_hand("0.1.0", &prefix);
    let broken = "#!/bin/sh\necho \"libc.so.6: version GLIBC_9.9 not found\" >&2\nexit 1\n";
    let package = tmp.package("0.2.0", broken);
    let e = install(&prefix, &package).unwrap_err();
    assert_eq!(
        e.to_string(),
        "The new version doesn't start on this computer: libc.so.6: version GLIBC_9.9 not found"
    );
    assert_eq!(output(&exe), "0.1.0");
}

#[test]
fn a_damaged_package_is_not_installed() {
    let tmp = Tmp::new("damaged");
    let package = tmp.0.join("new.tar.gz");
    fs::write(&package, "not a package").unwrap();
    let e = install(&tmp.0.join("prefix"), &package).unwrap_err();
    assert!(matches!(e, InstallError::Unpack(_)), "{e:?}");
}
