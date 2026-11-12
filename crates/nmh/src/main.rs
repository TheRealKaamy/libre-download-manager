//! `rdm-nmh`: browser native-messaging host. It reads length-prefixed JSON from stdin
//! (the browser) and relays it to the host over IPC.

fn main() -> anyhow::Result<()> {
    eprintln!(
        "rdm-nmh (ipc protocol v{}): not implemented yet",
        rdm_ipc::PROTOCOL_VERSION
    );
    Ok(())
}
