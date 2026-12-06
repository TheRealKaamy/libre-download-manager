//! Smoke check of the Windows integration, meant for Wine or a real
//! Windows: the network check, a keep-awake hold, and the tray icon with a
//! balloon. Prints what happened; exits non-zero on a hard failure.
//! `cargo build --release --target x86_64-pc-windows-gnu -p rdm-platform
//! --features desktop --example win_smoke`

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    println!("route: {:?}", rdm_platform::net::has_default_route());
    let hold = rdm_platform::power::AwakeHold::acquire("smoke test");
    println!("keep-awake held: {}", hold.held());
    drop(hold);
    let on: rdm_platform::tray::OnCmd = std::sync::Arc::new(|c| println!("tray command: {c:?}"));
    match rdm_platform::tray::spawn(rdm_platform::tray::TrayState::default(), on).await {
        Ok(t) => {
            println!("tray: up");
            t.update(|s| s.downloading = 2).await;
            println!(
                "balloon: {:?}",
                rdm_platform::notify::show("rdm", "Smoke test").await
            );
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            t.shutdown().await;
            println!("tray: removed");
        }
        Err(e) => println!("tray: {e}"),
    }
}
