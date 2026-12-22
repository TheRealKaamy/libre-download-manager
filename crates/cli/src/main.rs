//! `ldm-cli`: the command line client of LDM.
//!
//! Every command talks to the running app over its local socket. When no app
//! runs for the state folder, it starts one without a window
//! (`libre-download-manager --exit-when-idle`), which quits by itself a few seconds after its
//! work is done. So only the app ever writes the catalog.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod connect;
mod get;
mod queue;
mod show;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// Exit code when a download or queue was paused (Ctrl-C) and can go on later.
const EXIT_PAUSED: u8 = 3;
/// Exit code after a second Ctrl-C, which quits without waiting.
const EXIT_INTERRUPTED: i32 = 130;

#[derive(Debug, Parser)]
#[command(
    name = "ldm-cli",
    version,
    about = "Command line client of Libre Download Manager"
)]
struct Cli {
    /// The app's state folder (default: the per-user data folder). An app runs
    /// per state folder.
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Download a URL and wait until it is done. Running the same command
    /// again resumes; Ctrl-C pauses.
    Get(get::GetArgs),
    /// Manage and run download queues.
    #[command(subcommand)]
    Queue(queue::QueueCmd),
    /// Download limits: at most MB per HOURS (sliding window).
    #[command(subcommand)]
    Quota(queue::QuotaCmd),
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("ldm-cli: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(run(cli)) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("ldm-cli: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let state_dir = cli.state_dir.unwrap_or_else(ldm_platform::paths::data_dir);
    let mut conn = connect::connect(&state_dir).await?;
    match cli.cmd {
        Cmd::Get(a) => get::run(&mut conn, a).await,
        Cmd::Queue(q) => queue::run(&mut conn, q).await,
        Cmd::Quota(q) => queue::quota(&mut conn, q).await,
    }
}

/// Resolves at the first Ctrl-C. A second one quits at once.
async fn ctrl_c() {
    if tokio::signal::ctrl_c().await.is_err() {
        return std::future::pending().await;
    }
    tokio::spawn(async {
        if tokio::signal::ctrl_c().await.is_ok() {
            std::process::exit(EXIT_INTERRUPTED);
        }
    });
}
