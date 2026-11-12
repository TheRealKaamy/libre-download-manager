//! `cargo xtask <command>`: project automation.

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("bench") => {
            eprintln!("xtask bench: not implemented yet");
            Ok(())
        }
        Some(other) => anyhow::bail!("unknown xtask command: {other}"),
        None => {
            eprintln!("usage: cargo xtask <bench>");
            Ok(())
        }
    }
}
