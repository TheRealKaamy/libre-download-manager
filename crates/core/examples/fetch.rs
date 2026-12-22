//! The engine alone, for `cargo xtask bench`: one download in this process,
//! with a journal in memory. It measures the engine without the app around
//! it. Users download with `ldm-cli get`, which goes through the app.
//!
//! `fetch URL -o DIR [-O NAME] [-c N] [--fixed] [--commit-interval-ms MS] [--buffer-kib KIB]`

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use ldm_core::download::{self, DownloadRequest, DownloadView, Outcome, Policy};
use ldm_core::journal::MemJournal;
use tokio::sync::watch;
use url::Url;

struct Args {
    url: String,
    dir: PathBuf,
    name: Option<String>,
    connections: u32,
    fixed: bool,
    commit_ms: u64,
    buffer_kib: usize,
}

fn args() -> Result<Args, String> {
    let mut a = Args {
        url: String::new(),
        dir: PathBuf::from("."),
        name: None,
        connections: 16,
        fixed: false,
        commit_ms: 3000,
        buffer_kib: 1024,
    };
    let mut it = std::env::args().skip(1);
    let num = |v: Option<String>, what: &str| {
        v.and_then(|v| v.parse::<u64>().ok())
            .ok_or_else(|| format!("{what} needs a number"))
    };
    while let Some(x) = it.next() {
        match x.as_str() {
            "-o" => a.dir = it.next().ok_or("-o needs a folder")?.into(),
            "-O" => a.name = Some(it.next().ok_or("-O needs a name")?),
            "-c" => {
                a.connections = u32::try_from(num(it.next(), "-c")?).map_err(|e| e.to_string())?;
            }
            "--fixed" => a.fixed = true,
            "--commit-interval-ms" => a.commit_ms = num(it.next(), "--commit-interval-ms")?,
            "--buffer-kib" => {
                a.buffer_kib =
                    usize::try_from(num(it.next(), "--buffer-kib")?).map_err(|e| e.to_string())?;
            }
            u if !u.starts_with('-') && a.url.is_empty() => a.url = u.to_string(),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    if a.url.is_empty() {
        return Err("usage: fetch URL -o DIR [-O NAME] [-c N] [--fixed]".into());
    }
    Ok(a)
}

async fn run(a: Args) -> Result<(), String> {
    let url = Url::parse(&a.url).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&a.dir).map_err(|e| e.to_string())?;
    let policy = Policy {
        max_connections: a.connections.clamp(1, 32),
        adaptive: !a.fixed,
        overwrite: true,
        commit_interval: Duration::from_millis(a.commit_ms.max(200)),
        buffer_size: a.buffer_kib.clamp(64, 16 * 1024) * 1024,
        ..Policy::default()
    };
    let req = DownloadRequest {
        key: format!("fetch|{url}"),
        url,
        dest_dir: a.dir,
        file_name: a.name,
        headers: Vec::new(),
        expected_digest: None,
    };
    let (ptx, _prx) = watch::channel(DownloadView::default());
    let (_stx, srx) = watch::channel(false);
    let journal = Arc::new(MemJournal::default());
    match download::run(req, policy, journal, ptx, srx).await {
        Ok(Outcome::Completed(c)) => {
            println!("{}", c.path.display());
            Ok(())
        }
        Ok(Outcome::Paused { .. }) => Err("paused".into()),
        Err(e) => Err(e.to_string()),
    }
}

fn main() -> ExitCode {
    let r = args().and_then(|a| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?
            .block_on(run(a))
    });
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("fetch: {e}");
            ExitCode::FAILURE
        }
    }
}
