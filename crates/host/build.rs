//! Windows builds: embed the app icon and version info in libre-download-manager.exe with MinGW's
//! `windres` (no extra crate). Skipped, with a warning, when it isn't installed or
//! the target isn't windows-gnu.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=../../packaging/icons/ldm.ico");
    println!("cargo:rerun-if-env-changed=WINDRES");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if os != "windows" {
        return;
    }
    if env != "gnu" {
        println!(
            "cargo:warning=libre-download-manager.exe gets no icon: only the windows-gnu target embeds it"
        );
        return;
    }
    let Ok(out) = std::env::var("OUT_DIR").map(PathBuf::from) else {
        return;
    };
    let Ok(dir) = std::env::var("CARGO_MANIFEST_DIR").map(PathBuf::from) else {
        return;
    };
    let ico = dir.join("../../packaging/icons/ldm.ico");
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let mut nums: Vec<u32> = version
        .split(['.', '-'])
        .take(3)
        .map(|p| p.parse().unwrap_or(0))
        .collect();
    nums.resize(4, 0);
    let commas = nums
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let rc = format!(
        r#"1 ICON "{ico}"
1 VERSIONINFO
FILEVERSION {commas}
PRODUCTVERSION {commas}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "FileDescription", "Libre Download Manager"
      VALUE "ProductName", "Libre Download Manager"
      VALUE "FileVersion", "{version}"
      VALUE "ProductVersion", "{version}"
      VALUE "OriginalFilename", "libre-download-manager.exe"
      VALUE "LegalCopyright", "MIT license"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        ico = ico.display().to_string().replace('\\', "/"),
    );
    let rc_path = out.join("ldm.rc");
    let obj = out.join("ldm-res.o");
    if std::fs::write(&rc_path, rc).is_err() {
        return;
    }
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| {
        if cfg!(windows) {
            "windres".into()
        } else {
            "x86_64-w64-mingw32-windres".into()
        }
    });
    let ok = Command::new(&windres)
        .arg("-O")
        .arg("coff")
        .arg(&rc_path)
        .arg(&obj)
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        println!("cargo:rustc-link-arg-bins={}", obj.display());
    } else {
        println!(
            "cargo:warning=libre-download-manager.exe gets no icon: `{windres}` failed or is missing"
        );
    }
}
