//! `rdm-cli`: the command line tool. For now `get` and the queue commands run the
//! engine in-process, without the app.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

use rdm_model::settings::SettingsPatch;
use std::io::{IsTerminal, Write};

/// `println!` that ends the process quietly when stdout is closed (`rdm-cli ... | head`)
/// instead of panicking.
macro_rules! out {
    ($($t:tt)*) => {{
        if let Err(e) = writeln!(std::io::stdout().lock(), $($t)*)
            && e.kind() == std::io::ErrorKind::BrokenPipe
        {
            std::process::exit(0);
        }
    }};
}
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
use rdm_model::{ItemId, QueueKind, num};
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
    /// Manage and run download queues.
    #[command(subcommand)]
    Queue(QueueCmd),
    /// Download limits: at most MB per HOURS (sliding window).
    #[command(subcommand)]
    Quota(QuotaCmd),
}

#[derive(Debug, clap::Args)]
struct StateArgs {
    /// Directory for the catalog database (default: the per-user data dir).
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum QueueCmd {
    /// Add URLs to a queue.
    Add {
        urls: Vec<String>,
        #[arg(short, long, default_value = "main")]
        queue: String,
        #[arg(short = 'o', long = "dir", default_value = ".")]
        dir: PathBuf,
        #[arg(short = 'O', long = "name")]
        name: Option<String>,
        #[arg(short = 'H', long = "header")]
        headers: Vec<String>,
        #[command(flatten)]
        state: StateArgs,
    },
    /// List queues and their items.
    List {
        #[arg(short, long)]
        queue: Option<String>,
        #[command(flatten)]
        state: StateArgs,
    },
    /// Run a queue until it finishes (Ctrl-C pauses).
    Run {
        #[arg(short, long, default_value = "main")]
        queue: String,
        /// Override the queue's simultaneous downloads.
        #[arg(long)]
        parallel: Option<u32>,
        /// Wait for the queue's scheduled start time, and honor its stop time.
        #[arg(long)]
        scheduled: bool,
        /// Execute `RunProgram` completion actions (power actions are never run by the CLI).
        #[arg(long)]
        run_actions: bool,
        #[command(flatten)]
        state: StateArgs,
    },
    /// Create a queue.
    Create {
        name: String,
        /// Synchronization queue (re-checks files and re-downloads changed ones).
        #[arg(long)]
        sync: bool,
        #[command(flatten)]
        state: StateArgs,
    },
    /// Change a queue's settings.
    Set {
        name: String,
        #[arg(long)]
        parallel: Option<u32>,
        /// Failed attempts allowed per file (0 = unlimited).
        #[arg(long)]
        retries: Option<u32>,
        /// Start time HH:MM.
        #[arg(long)]
        start: Option<String>,
        /// Days for --start: "daily" or a list like "mon,wed,fri".
        #[arg(long)]
        days: Option<String>,
        /// Stop time HH:MM.
        #[arg(long)]
        stop: Option<String>,
        /// Sync queues: re-check every N minutes.
        #[arg(long)]
        sync_every: Option<i64>,
        /// Remove the schedule.
        #[arg(long)]
        clear_schedule: bool,
        #[command(flatten)]
        state: StateArgs,
    },
    /// Remove an item from the list (downloaded files are not touched).
    Remove {
        id: i64,
        #[command(flatten)]
        state: StateArgs,
    },
    /// Move an item to a position in its queue (0 = first).
    Move {
        id: i64,
        position: usize,
        #[arg(short, long, default_value = "main")]
        queue: String,
        #[command(flatten)]
        state: StateArgs,
    },
}

#[derive(Debug, Subcommand)]
enum QuotaCmd {
    /// Allow at most MB megabytes per HOURS hours.
    Set {
        mb: u64,
        hours: u32,
        #[command(flatten)]
        state: StateArgs,
    },
    /// Remove the download limit.
    Off {
        #[command(flatten)]
        state: StateArgs,
    },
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
    /// Extra request header, like `-H 'Referer: https://example.com/'`. Repeatable.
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
    /// Resolve HOST:PORT to ADDR, like example.com:443:127.0.0.1:8443. Repeatable.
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
        Cmd::Queue(q) => rt.block_on(queue_cmd(q)),
        Cmd::Quota(q) => quota_cmd(q),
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
    rdm_platform::paths::data_dir()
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

#[expect(
    clippy::too_many_lines,
    reason = "goes away in pass 5 (CLI as a client)"
)]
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
    let expected_digest = match &a.sha256 {
        Some(h) => Some((
            proto::DigestAlgo::Sha256,
            proto::hex_decode(h)
                .filter(|b| b.len() == 32)
                .context("--sha256 must be 64 hex digits")?,
        )),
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
        expected_digest,
    };

    let (ptx, prx) = watch::channel(DownloadView::default());
    let (stx, srx) = watch::channel(false);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("\nrdm-cli: pausing (press Ctrl-C again to quit at once)...");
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
            out!("{}", c.path.display());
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
            Phase::Probing => "connecting...".to_string(),
            Phase::Finalizing => "checking and moving into place...".to_string(),
            Phase::Retrying => format!("retrying (attempt {})...", v.attempt),
            _ => format!(
                "{} {}/{}  {}/s  ETA {}  conns {}/{}  {}",
                pct.map_or("   ?  ".to_string(), |p| format!("{p:5.1}%")),
                human(v.received),
                v.total.map_or("?".to_string(), human),
                human(num::f64_to_u64(v.speed)),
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
        let a = num::f64_to_usize(s.start as f64 / total as f64 * width as f64);
        let b = num::f64_to_usize((s.cursor as f64 / total as f64 * width as f64).round());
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

// ---------------------------------------------------------------------------
// queues

fn open_catalog(state: &StateArgs) -> anyhow::Result<Arc<rdm_catalog::Catalog>> {
    let dir = state.state_dir.clone().unwrap_or_else(data_dir);
    let db = dir.join("catalog.db");
    Ok(Arc::new(
        rdm_catalog::Catalog::open(&db).with_context(|| format!("opening {}", db.display()))?,
    ))
}

fn parse_hm(s: &str) -> anyhow::Result<jiff::civil::Time> {
    let (h, m) = s.split_once(':').context("time must be HH:MM")?;
    Ok(jiff::civil::Time::new(h.parse()?, m.parse()?, 0, 0)?)
}

fn parse_days(s: &str) -> anyhow::Result<rdm_model::schedule::Days> {
    use jiff::civil::Weekday::{Friday, Monday, Saturday, Sunday, Thursday, Tuesday, Wednesday};
    if s.eq_ignore_ascii_case("daily") {
        return Ok(rdm_model::schedule::Days::Daily);
    }
    let mut days = Vec::new();
    for d in s.split(',') {
        days.push(match d.trim().to_ascii_lowercase().get(..3).unwrap_or("") {
            "mon" => Monday,
            "tue" => Tuesday,
            "wed" => Wednesday,
            "thu" => Thursday,
            "fri" => Friday,
            "sat" => Saturday,
            "sun" => Sunday,
            other => bail!("unknown day {other:?}"),
        });
    }
    Ok(rdm_model::schedule::Days::weekdays(&days))
}

fn queue_row(
    c: &rdm_catalog::Catalog,
    name: &str,
) -> anyhow::Result<rdm_catalog::queues::QueueRow> {
    c.queue_by_name(name)?
        .with_context(|| format!("no queue named {name:?} (see `rdm-cli queue list`)"))
}

#[expect(
    clippy::too_many_lines,
    reason = "goes away in pass 5 (CLI as a client)"
)]
async fn queue_cmd(q: QueueCmd) -> anyhow::Result<ExitCode> {
    use rdm_catalog::queues::NewItem;
    match q {
        QueueCmd::Add {
            urls,
            queue,
            dir,
            name,
            headers,
            state,
        } => {
            let c = open_catalog(&state)?;
            let row = queue_row(&c, &queue)?;
            let mut hs = Vec::new();
            for h in &headers {
                let (k, v) = h
                    .split_once(':')
                    .with_context(|| format!("bad header {h:?}"))?;
                hs.push((k.trim().to_string(), v.trim().to_string()));
            }
            std::fs::create_dir_all(&dir)?;
            let dir = std::fs::canonicalize(&dir)?;
            for u in urls {
                let url = Url::parse(&u).with_context(|| format!("invalid URL {u:?}"))?;
                let stamp = jiff::Timestamp::now().as_nanosecond();
                let key = format!("item|{stamp}|{url}");
                let id = c.add_item(
                    &NewItem {
                        url: url.to_string(),
                        dest_dir: dir.clone(),
                        file_name: name.clone(),
                        headers: hs.clone(),
                        description: None,
                        category: None,
                        overwrite: false,
                    },
                    &key,
                )?;
                c.enqueue(row.id, id)?;
                out!("{id}\t{url}");
            }
            Ok(ExitCode::SUCCESS)
        }
        QueueCmd::List { queue, state } => {
            let c = open_catalog(&state)?;
            for row in c.queues()? {
                if queue.as_ref().is_some_and(|q| *q != row.name) {
                    continue;
                }
                out!(
                    "[{}] {} queue, {} at once{}",
                    row.name,
                    row.kind.as_str(),
                    row.max_parallel,
                    row.schedule_json
                        .as_ref()
                        .map_or(String::new(), |s| format!(", schedule {s}"))
                );
                for id in c.queue_items(row.id)? {
                    if let Some(it) = c.item(id)? {
                        out!(
                            "  {:>5}  {:<11} {}{}",
                            it.id,
                            it.status.as_str(),
                            it.url,
                            it.last_error.map_or(String::new(), |e| format!("  ({e})"))
                        );
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        QueueCmd::Create { name, sync, state } => {
            let c = open_catalog(&state)?;
            let kind = if sync {
                QueueKind::Sync
            } else {
                QueueKind::Download
            };
            c.create_queue(&name, kind)?;
            Ok(ExitCode::SUCCESS)
        }
        QueueCmd::Set {
            name,
            parallel,
            retries,
            start,
            days,
            stop,
            sync_every,
            clear_schedule,
            state,
        } => {
            let c = open_catalog(&state)?;
            let mut row = queue_row(&c, &name)?;
            if let Some(p) = parallel {
                row.max_parallel = p.clamp(1, 64);
            }
            if let Some(r) = retries {
                row.retry_cap = (r > 0).then_some(r);
            }
            let mut sch: rdm_model::schedule::Schedule = match (&row.schedule_json, clear_schedule)
            {
                (Some(j), false) => serde_json::from_str(j)?,
                _ => rdm_model::schedule::Schedule::default(),
            };
            if let Some(t) = start {
                let d = days
                    .as_deref()
                    .map(parse_days)
                    .transpose()?
                    .unwrap_or(rdm_model::schedule::Days::Daily);
                sch.start = Some((parse_hm(&t)?, d));
            }
            if let Some(t) = stop {
                sch.stop = Some(parse_hm(&t)?);
            }
            if let Some(m) = sync_every {
                sch.sync_every = (m > 0).then(|| jiff::SignedDuration::from_mins(m));
            }
            row.schedule_json = sch
                .is_set()
                .then(|| serde_json::to_string(&sch))
                .transpose()?;
            c.update_queue(&row)?;
            Ok(ExitCode::SUCCESS)
        }
        QueueCmd::Remove { id, state } => {
            let c = open_catalog(&state)?;
            c.remove_item(ItemId(id))?;
            Ok(ExitCode::SUCCESS)
        }
        QueueCmd::Move {
            id,
            position,
            queue,
            state,
        } => {
            let c = open_catalog(&state)?;
            let row = queue_row(&c, &queue)?;
            let mut order = c.queue_items(row.id)?;
            let Some(i) = order.iter().position(|x| *x == ItemId(id)) else {
                bail!("item {id} is not in queue {queue}")
            };
            let v = order.remove(i);
            order.insert(position.min(order.len()), v);
            c.set_queue_order(row.id, &order)?;
            Ok(ExitCode::SUCCESS)
        }
        QueueCmd::Run {
            queue,
            parallel,
            scheduled,
            run_actions,
            state,
        } => {
            let c = open_catalog(&state)?;
            let row = queue_row(&c, &queue)?;
            let sch: rdm_model::schedule::Schedule = row
                .schedule_json
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?
                .unwrap_or_default();
            let (stx, srx) = watch::channel(false);
            tokio::spawn(async move {
                if tokio::signal::ctrl_c().await.is_ok() {
                    eprintln!("\nrdm-cli: pausing the queue...");
                    let _ = stx.send(true);
                }
            });
            let mut stop_at = None;
            if scheduled {
                let now = jiff::Zoned::now();
                if let Some(start) = sch.next_start(&now) {
                    eprintln!("waiting for the scheduled start at {start}");
                    let wait = now.duration_until(&start).unsigned_abs();
                    let mut s = srx.clone();
                    tokio::select! {
                        () = tokio::time::sleep(wait) => {}
                        _ = s.changed() => return Ok(ExitCode::from(EXIT_PAUSED)),
                    }
                }
                let started = jiff::Zoned::now();
                if let Some(stop) = sch.stop_after(&started) {
                    eprintln!("will stop at {stop}");
                    stop_at = Some(
                        std::time::Instant::now() + started.duration_until(&stop).unsigned_abs(),
                    );
                }
            }
            let opts = rdm_sched::service::RunOptions {
                stop_at,
                max_parallel: parallel,
                ..rdm_sched::service::RunOptions::default()
            };
            let db = rdm_catalog::Db::start(c)?;
            let s = rdm_sched::service::run_queue(db, &queue, opts, srx).await?;
            eprintln!(
                "completed {}, unchanged {}, failed {}{}",
                s.completed.len(),
                s.unchanged.len(),
                s.failed.len(),
                s.stopped
                    .as_ref()
                    .map_or(String::new(), |r| format!("; stopped: {r}"))
            );
            for (id, e) in &s.failed {
                eprintln!("  failed {id}: {e}");
            }
            for a in &s.actions.immediate {
                match a {
                    rdm_sched::actions::CompletionAction::RunProgram { program, args }
                        if run_actions =>
                    {
                        eprintln!("running completion program {}", program.display());
                        let _ = rdm_sched::actions::run_program(program, args, None)?.wait();
                    }
                    other => eprintln!(
                        "completion action (not run by the CLI without --run-actions): {other:?}"
                    ),
                }
            }
            if let Some((a, _)) = &s.actions.power {
                eprintln!(
                    "power action {a:?} skipped: the CLI never shuts down or suspends the machine"
                );
            }
            Ok(if s.finished_naturally && s.failed.is_empty() {
                ExitCode::SUCCESS
            } else if s.stopped.is_some() {
                ExitCode::from(EXIT_PAUSED)
            } else {
                ExitCode::FAILURE
            })
        }
    }
}

fn quota_cmd(q: QuotaCmd) -> anyhow::Result<ExitCode> {
    match q {
        QuotaCmd::Set { mb, hours, state } => {
            let c = open_catalog(&state)?;
            let quota = rdm_model::settings::Quota {
                limit_bytes: mb.saturating_mul(1_000_000),
                window_secs: (i64::from(hours.max(1)) * 3600)
                    .min(rdm_model::settings::MAX_WINDOW_SECS),
            };
            c.update_settings(&SettingsPatch {
                quota: Some(Some(quota)),
                ..SettingsPatch::default()
            })?;
        }
        QuotaCmd::Off { state } => {
            let c = open_catalog(&state)?;
            c.update_settings(&SettingsPatch {
                quota: Some(None),
                ..SettingsPatch::default()
            })?;
        }
    }
    Ok(ExitCode::SUCCESS)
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
