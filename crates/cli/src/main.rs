//! `rdm-cli`: the command line tool. For now `get` and the queue commands run the
//! engine in-process, without the app.

use std::io::{IsTerminal, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use rdm_core::download::{self, DownloadRequest, DownloadView, Outcome, Phase, Policy};
use rdm_core::journal::Journal;
use rdm_core::proto;
use rdm_core::transport::TlsRoots;
use rustls::pki_types::CertificateDer;
use tokio::sync::watch;
use url::Url;

/// Exit code when a download was paused (Ctrl-C) and can be resumed.
const EXIT_PAUSED: u8 = 3;

#[derive(Debug, Parser)]
#[command(name = "rdm-cli", version, about = "rdm download accelerator CLI")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Download a URL in-process (no host needed). Re-running the same command
    /// resumes; Ctrl-C pauses safely.
    Get(GetArgs),
}

#[derive(Debug, clap::Args)]
struct GetArgs {
    /// URL to download.
    url: String,
    /// Destination directory.
    #[arg(short = 'o', long = "dir", default_value = ".")]
    dir: PathBuf,
    /// File name (default: from the server).
    #[arg(short = 'O', long = "name")]
    name: Option<String>,
    /// Maximum connections (1-32).
    #[arg(short = 'c', long = "connections", default_value_t = 16)]
    connections: u32,
    /// Use exactly --connections instead of the adaptive ramp.
    #[arg(long)]
    fixed: bool,
    /// Expected SHA-256 (hex); the download fails if it doesn't match.
    #[arg(long)]
    sha256: Option<String>,
    /// Compute and print the SHA-256 even without an expected value.
    #[arg(long)]
    print_sha256: bool,
    /// Extra request header, e.g. -H 'Referer: https://example.com/'. Repeatable.
    #[arg(short = 'H', long = "header")]
    headers: Vec<String>,
    /// Resume even if only the Last-Modified time changed.
    #[arg(long)]
    ignore_mtime: bool,
    /// Resume when validators changed but a sample of the data still matches.
    #[arg(long)]
    trust_sample: bool,
    /// Allow restarting from zero when the file changed or can't be resumed.
    #[arg(long)]
    restart: bool,
    /// Replace an existing file instead of saving as "name (1).ext".
    #[arg(long)]
    overwrite: bool,
    /// Directory for the journal database (default: the per-user data dir).
    #[arg(long)]
    state_dir: Option<PathBuf>,
    /// Trust only this CA certificate (PEM or DER) instead of the system store.
    #[arg(long)]
    cacert: Option<PathBuf>,
    /// Resolve HOST:PORT to ADDR, e.g. example.com:443:127.0.0.1:8443. Repeatable.
    #[arg(long)]
    resolve: Vec<String>,
    /// No progress output.
    #[arg(short, long)]
    quiet: bool,
    /// Journal commit interval in ms (tuning/benchmarks).
    #[arg(long, hide = true, default_value_t = 3000)]
    commit_interval_ms: u64,
    /// Per-connection write buffer in KiB (tuning/benchmarks).
    #[arg(long, hide = true, default_value_t = 1024)]
    buffer_kib: usize,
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
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("rdm-cli: {e}");
            return ExitCode::FAILURE;
        }
    };
    let r = match cli.cmd {
        Cmd::Get(a) => rt.block_on(get(a)),
    };
    match r {
        Ok(code) => code,
        Err(e) => {
            eprintln!("rdm-cli: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn data_dir() -> PathBuf {
    let home = || {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    };
    if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(home)
            .join("rdm")
    } else if cfg!(target_os = "macos") {
        home().join("Library/Application Support/rdm")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(".local/share"))
            .join("rdm")
    }
}

fn load_cert(path: &Path) -> anyhow::Result<Vec<CertificateDer<'static>>> {
    let raw = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let text = String::from_utf8_lossy(&raw);
    if !text.contains("-----BEGIN CERTIFICATE-----") {
        return Ok(vec![CertificateDer::from(raw)]);
    }
    let mut out = Vec::new();
    for block in text.split("-----BEGIN CERTIFICATE-----").skip(1) {
        let b64: String = block
            .split("-----END CERTIFICATE-----")
            .next()
            .unwrap_or("")
            .split_whitespace()
            .collect();
        let der = proto::base64_decode(&b64).context("bad PEM")?;
        out.push(CertificateDer::from(der));
    }
    Ok(out)
}

fn parse_resolve(s: &str) -> anyhow::Result<((String, u16), SocketAddr)> {
    // HOST:PORT:ADDR where ADDR may be IPv6 ([::1]:8080) or IPv4 (1.2.3.4:8080)
    let (host, rest) = s.split_once(':').context("expected HOST:PORT:ADDR")?;
    let (port, addr) = rest.split_once(':').context("expected HOST:PORT:ADDR")?;
    Ok((
        (host.to_string(), port.parse()?),
        addr.parse().context("bad ADDR (use IP:PORT)")?,
    ))
}

async fn get(a: GetArgs) -> anyhow::Result<ExitCode> {
    let url = Url::parse(&a.url).with_context(|| format!("invalid URL {:?}", a.url))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!(
            "unsupported scheme {:?} (http and https only for now)",
            url.scheme()
        );
    }
    let mut headers = Vec::new();
    for h in &a.headers {
        let (k, v) = h
            .split_once(':')
            .with_context(|| format!("bad header {h:?}, expected 'Name: value'"))?;
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    let expected_sha256 = match &a.sha256 {
        Some(h) => Some(
            proto::hex_decode(h)
                .filter(|b| b.len() == 32)
                .context("--sha256 must be 64 hex digits")?,
        ),
        None => None,
    };
    let mut policy = Policy {
        max_connections: a.connections.clamp(1, 32),
        adaptive: !a.fixed,
        ignore_mtime: a.ignore_mtime,
        trust_sample: a.trust_sample,
        restart_if_changed: a.restart,
        overwrite: a.overwrite,
        compute_sha256: a.print_sha256,
        commit_interval: Duration::from_millis(a.commit_interval_ms.max(200)),
        buffer_size: a.buffer_kib.clamp(64, 16 * 1024) * 1024,
        ..Policy::default()
    };
    if let Some(p) = &a.cacert {
        policy.http.tls_roots = TlsRoots::Custom(load_cert(p)?);
    }
    for r in &a.resolve {
        let (k, addr) = parse_resolve(r)?;
        policy.http.resolve.entry(k).or_default().push(addr);
    }

    let state_dir = a.state_dir.clone().unwrap_or_else(data_dir);
    let db = state_dir.join("catalog.db");
    let journal: Arc<dyn Journal> = Arc::new(
        rdm_catalog::Catalog::open(&db).with_context(|| format!("opening {}", db.display()))?,
    );
    std::fs::create_dir_all(&a.dir).with_context(|| format!("creating {}", a.dir.display()))?;
    let req = DownloadRequest {
        key: download::cli_key(&a.dir, &url, a.name.as_deref()),
        url,
        dest_dir: a.dir.clone(),
        file_name: a.name.clone(),
        headers,
        expected_sha256,
    };

    let (ptx, prx) = watch::channel(DownloadView::default());
    let (stx, srx) = watch::channel(false);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("\nrdm-cli: pausing (press Ctrl-C again to abort immediately)…");
            let _ = stx.send(true);
            if tokio::signal::ctrl_c().await.is_ok() {
                std::process::exit(130);
            }
        }
    });
    let show = !a.quiet && std::io::stderr().is_terminal();
    let printer = show.then(|| tokio::spawn(print_progress(prx)));
    let out = download::run(req, policy, journal, ptx, srx).await;
    if let Some(p) = printer {
        p.abort();
        eprint!("\r\x1b[2K");
    }
    match out? {
        Outcome::Completed(c) => {
            if !a.quiet {
                eprintln!(
                    "done: {} ({}){}{}",
                    c.path.display(),
                    human(c.bytes),
                    if c.verified { ", SHA-256 verified" } else { "" },
                    if c.resumed { ", resumed" } else { "" },
                );
                if let Some(h) = c.sha256 {
                    eprintln!("sha256: {}", proto::hex_encode(&h));
                }
            }
            println!("{}", c.path.display());
            Ok(ExitCode::SUCCESS)
        }
        Outcome::Paused { durable, total } => {
            eprintln!(
                "paused at {} of {}; run the same command again to resume",
                human(durable),
                total.map_or("unknown".to_string(), human)
            );
            Ok(ExitCode::from(EXIT_PAUSED))
        }
    }
}

async fn print_progress(mut rx: watch::Receiver<DownloadView>) {
    let mut err = std::io::stderr();
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let v = rx.borrow_and_update().clone();
        let pct = v
            .total
            .filter(|t| *t > 0)
            .map(|t| v.received as f64 * 100.0 / t as f64);
        let line = match v.phase {
            Phase::Probing => "connecting…".to_string(),
            Phase::Finalizing => "verifying and moving into place…".to_string(),
            Phase::Retrying => format!("retrying (attempt {})…", v.attempt),
            _ => format!(
                "{} {}/{}  {}/s  ETA {}  conns {}/{}  {}",
                pct.map_or("   ?  ".to_string(), |p| format!("{p:5.1}%")),
                human(v.received),
                v.total.map_or("?".to_string(), human),
                human(v.speed as u64),
                v.eta.map_or("--".to_string(), fmt_eta),
                v.live,
                v.target,
                bar(&v, 30),
            ),
        };
        let _ = write!(err, "\r\x1b[2K{line}");
        let _ = err.flush();
    }
}

/// A tiny text segment map: '#' received, '-' remaining.
fn bar(v: &DownloadView, width: usize) -> String {
    let Some(total) = v.total.filter(|t| *t > 0) else {
        return String::new();
    };
    let mut cells = vec!['-'; width];
    for s in &v.segments {
        let a = (s.start as f64 / total as f64 * width as f64) as usize;
        let b = ((s.cursor as f64 / total as f64) * width as f64).round() as usize;
        for c in cells.iter_mut().take(b.min(width)).skip(a) {
            *c = '#';
        }
    }
    format!("[{}]", cells.into_iter().collect::<String>())
}

fn human(b: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

fn fmt_eta(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_sizes() {
        assert_eq!(human(10), "10 B");
        assert_eq!(human(1536), "1.5 KiB");
        assert_eq!(human(5 << 30), "5.0 GiB");
    }

    #[test]
    fn resolve_parsing() {
        let ((h, p), a) = parse_resolve("example.com:443:127.0.0.1:8443").unwrap();
        assert_eq!(
            (h.as_str(), p, a),
            ("example.com", 443, "127.0.0.1:8443".parse().unwrap())
        );
        let (_, a) = parse_resolve("h:80:[::1]:8080").unwrap();
        assert_eq!(a, "[::1]:8080".parse().unwrap());
    }
}
