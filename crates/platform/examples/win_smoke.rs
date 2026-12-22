//! Smoke check of the Windows integration, meant for Wine or a real
//! Windows: the network check, a keep-awake hold, starting at sign-in (the Run
//! entry, also after Task Manager switched it off), and the tray icon with a
//! balloon. Prints what happened; exits non-zero on a hard failure.
//! `cargo build --release --target x86_64-pc-windows-gnu -p ldm-platform
//! --features desktop --example win_smoke`

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    println!("route: {:?}", ldm_platform::net::has_default_route());
    let hold = ldm_platform::power::AwakeHold::acquire("smoke test");
    println!("keep-awake held: {}", hold.held());
    drop(hold);
    autostart();
    let on: ldm_platform::tray::OnCmd = std::sync::Arc::new(|c| println!("tray command: {c:?}"));
    match ldm_platform::tray::spawn(ldm_platform::tray::TrayState::default(), on).await {
        Ok(t) => {
            println!("tray: up");
            t.update(|s| s.downloading = 2).await;
            println!(
                "balloon: {:?}",
                ldm_platform::notify::show("LDM", "Smoke test").await
            );
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            t.shutdown().await;
            println!("tray: removed");
        }
        Err(e) => println!("tray: {e}"),
    }
}

fn autostart() {
    use ldm_platform::autostart;
    let exe = std::path::Path::new(r"C:\Program Files\LDM test\libre-download-manager.exe");
    let step = |what: &str, ok: bool| {
        println!("autostart {what}: {}", if ok { "ok" } else { "FAILED" });
        if !ok {
            std::process::exit(1);
        }
    };
    step("off at first", !autostart::enabled());
    step(
        "turn on",
        autostart::set(true, exe).is_ok() && autostart::enabled(),
    );
    // Task Manager switches it off without removing it.
    let approved = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    let marked = std::process::Command::new("reg.exe")
        .args([
            "add",
            approved,
            "/v",
            "libre-download-manager",
            "/t",
            "REG_BINARY",
            "/d",
            "030000000000000000000000",
            "/f",
        ])
        .status()
        .is_ok_and(|s| s.success());
    step("Task Manager mark set", marked);
    step(
        "switched off by Task Manager counts as off",
        !autostart::enabled(),
    );
    step(
        "turning on again clears it",
        autostart::set(true, exe).is_ok() && autostart::enabled(),
    );
    step(
        "turn off",
        autostart::set(false, exe).is_ok() && !autostart::enabled(),
    );
    step("turn off twice", autostart::set(false, exe).is_ok());
}
