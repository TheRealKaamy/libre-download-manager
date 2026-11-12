//! egui/eframe user interface, hosted by the `rdm` binary.

use rdm_ipc::api::Client;

/// Run a GUI session until its last window closes (not built yet).
pub fn run(_client: Box<dyn Client>) -> Result<(), String> {
    Err("the GUI isn't built yet; run `rdm --headless`".into())
}
