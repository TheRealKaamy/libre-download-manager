//! `rdm-cli`: command-line client. `get` runs the engine in-process; the other
//! commands talk to the host over IPC.

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "rdm-cli", version, about = "rdm download accelerator CLI")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Download a URL in-process (no host needed).
    Get {
        /// URL to download.
        url: String,
    },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Get { url } => anyhow::bail!("get {url}: engine not implemented yet"),
    }
}
