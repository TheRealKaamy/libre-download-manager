//! `rdm`: the single-instance host process (engine + IPC server + tray + GUI).
//! The GUI, tray and IPC server come later.

fn main() -> anyhow::Result<()> {
    let headless = std::env::args().any(|a| a == "--headless");
    eprintln!(
        "rdm host (ipc protocol v{}): not implemented yet; headless={headless}",
        rdm_ipc::PROTOCOL_VERSION
    );
    Ok(())
}
