//! `rdm-cli get`: add one download to the app, start it, and follow it until
//! it is done, failed or paused.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, bail};
use rdm_ipc::api::{
    AddOutcome, AddRequest, AppReq, DuplicateChoice, Event, ItemId, ItemReq, ItemStatus, ItemView,
    Reply, Snapshot,
};
use rdm_ipc::local::Conn;
use std::io::IsTerminal;

use crate::show::{Ticker, human, out};
use crate::{EXIT_PAUSED, ctrl_c};

#[derive(Debug, clap::Args)]
pub struct GetArgs {
    /// URL to download.
    url: String,
    /// Destination folder.
    #[arg(short = 'o', long = "dir", default_value = ".")]
    dir: PathBuf,
    /// File name (default: from the server).
    #[arg(short = 'O', long = "name")]
    name: Option<String>,
    /// A checksum the file must match (MD5, SHA-1, SHA-256 or SHA-512 in hex).
    #[arg(long, alias = "sha256")]
    checksum: Option<String>,
    /// Extra request header, like `-H 'Referer: https://example.com/'`. Repeatable.
    #[arg(short = 'H', long = "header")]
    headers: Vec<String>,
    /// Replace an existing file instead of saving as "name (1).ext".
    #[arg(long)]
    overwrite: bool,
    /// No progress output.
    #[arg(short, long)]
    quiet: bool,
}

/// `Name: value` pairs from `-H` arguments.
pub fn parse_headers(raw: &[String]) -> anyhow::Result<Vec<(String, String)>> {
    raw.iter()
        .map(|h| {
            let (k, v) = h
                .split_once(':')
                .with_context(|| format!("bad header {h:?}, expected 'Name: value'"))?;
            Ok((k.trim().to_string(), v.trim().to_string()))
        })
        .collect()
}

/// The folder, made and as an absolute path: the app runs elsewhere.
pub fn absolute_dir(dir: &std::path::Path) -> anyhow::Result<String> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let d = std::fs::canonicalize(dir)?;
    Ok(d.to_string_lossy().into_owned())
}

pub async fn run(conn: &mut Conn, a: GetArgs) -> anyhow::Result<ExitCode> {
    let req = AddRequest {
        url: a.url.clone(),
        dest_dir: Some(absolute_dir(&a.dir)?),
        file_name: a.name.clone(),
        checksum: a.checksum.clone(),
        headers: parse_headers(&a.headers)?,
        start: true,
        ..AddRequest::default()
    };
    conn.subscribe().await?;
    let id = add(conn, req, a.overwrite).await?;
    let show = !a.quiet && std::io::stderr().is_terminal();
    follow(conn, id, show, a.quiet).await
}

/// Add and start the download. The same address, unfinished, in the list:
/// resume that one. Only a file of that name, or a finished download: a new
/// one with a numbered name, or replacing the file with `--overwrite`.
async fn add(conn: &mut Conn, req: AddRequest, overwrite: bool) -> anyhow::Result<ItemId> {
    let (existing, path_exists) = match conn.call(ItemReq::Add(req.clone())).await? {
        Reply::Added(AddOutcome::Added(id) | AddOutcome::Existing(id)) => return Ok(id),
        Reply::Added(AddOutcome::Duplicate {
            existing,
            path_exists,
        }) => (existing, path_exists),
        other => bail!("unexpected answer from rdm: {other:?}"),
    };
    let unfinished = match existing {
        Some(id) => {
            item(&snapshot(conn).await?, id).is_some_and(|i| i.status != ItemStatus::Completed)
        }
        None => false,
    };
    let choice = if unfinished {
        DuplicateChoice::ShowExisting
    } else if overwrite {
        DuplicateChoice::Overwrite
    } else {
        if let Some(p) = path_exists {
            eprintln!("{p} exists: saving under a new name");
        }
        DuplicateChoice::Rename
    };
    let again = AddRequest {
        on_duplicate: Some(choice),
        ..req
    };
    match conn.call(ItemReq::Add(again)).await? {
        Reply::Added(AddOutcome::Added(id) | AddOutcome::Existing(id)) => Ok(id),
        other => bail!("unexpected answer from rdm: {other:?}"),
    }
}

pub async fn snapshot(conn: &mut Conn) -> anyhow::Result<Snapshot> {
    match conn.call(AppReq::Snapshot).await? {
        Reply::Snapshot(s) => Ok(*s),
        other => bail!("unexpected answer from rdm: {other:?}"),
    }
}

fn item(s: &Snapshot, id: ItemId) -> Option<&ItemView> {
    s.items.iter().find(|i| i.id == id)
}

/// How a followed download ended.
enum End {
    Done(ItemView),
    Failed(ItemView),
    /// Paused here (Ctrl-C) or in the app.
    Paused(ItemView),
    /// The app quit or closed the connection.
    Gone,
}

/// Wait for the download to end, drawing progress meanwhile.
async fn follow(conn: &mut Conn, id: ItemId, show: bool, quiet: bool) -> anyhow::Result<ExitCode> {
    let mut ticker = Ticker::new(show);
    let end = watch(conn, id, &mut ticker).await?;
    ticker.clear();
    Ok(match end {
        End::Done(v) => {
            let path = v
                .path
                .clone()
                .unwrap_or_else(|| format!("{}/{}", v.dest_dir, v.name));
            if !quiet {
                let size = v.total.unwrap_or(v.done);
                let checked = if v.verified == Some(true) {
                    ", checksum matches"
                } else {
                    ""
                };
                eprintln!("done: {path} ({}){checked}", human(size));
            }
            out!("{path}");
            ExitCode::SUCCESS
        }
        End::Failed(v) => {
            let why = v.last_error.unwrap_or_else(|| "unknown error".into());
            eprintln!("failed: {why}");
            ExitCode::FAILURE
        }
        End::Paused(v) => {
            eprintln!(
                "paused at {} of {}; run the same command again to resume",
                human(v.done),
                v.total.map_or("unknown".to_string(), human)
            );
            ExitCode::from(EXIT_PAUSED)
        }
        End::Gone => {
            eprintln!("rdm stopped; run the same command again to resume");
            ExitCode::from(EXIT_PAUSED)
        }
    })
}

/// The end of the download, from the snapshot and then from events.
///
/// While a run starts, the item can still show its old status ("paused"), so
/// "paused" and "failed" count only once the run has stopped: the host sends
/// [`Event::Idle`] right before the item's final status. A pause asked for
/// here also counts (it may come before any run).
///
/// The run can also end before the snapshot is read (a quick failure): then
/// its events are older than the snapshot, so the snapshot itself must end
/// the wait.
async fn watch(conn: &mut Conn, id: ItemId, ticker: &mut Ticker) -> anyhow::Result<End> {
    let mut snap = snapshot(conn).await?;
    let mut stopped = !snap.progress.iter().any(|p| p.id == id);
    if stopped {
        // The snapshot reads the list before the runs, so a run that ended
        // in between can show its old status. Its final status is saved
        // before it stops showing as running: a second read has it.
        snap = snapshot(conn).await?;
        stopped = !snap.progress.iter().any(|p| p.id == id);
    }
    let now = item(&snap, id).context("the download is not in rdm's list")?;
    if let Some(end) = ended(now.clone(), stopped) {
        return Ok(end);
    }
    let mut seen = snap.seq;
    let mut paused_here = false;
    let stop = ctrl_c();
    tokio::pin!(stop);
    loop {
        let msg = tokio::select! {
            () = &mut stop, if !paused_here => {
                ticker.clear();
                eprintln!("pausing (press Ctrl-C again to quit at once)");
                conn.call(ItemReq::Pause { ids: vec![id] }).await?;
                paused_here = true;
                continue;
            }
            m = conn.next_event() => m,
        };
        let Some(m) = msg else {
            return Ok(End::Gone);
        };
        if m.event != Event::Resync && m.seq <= seen {
            continue;
        }
        seen = seen.max(m.seq);
        let changed = match m.event {
            Event::Progress(ps) => {
                if let Some(p) = ps.iter().find(|p| p.id == id) {
                    ticker.draw(p);
                }
                None
            }
            Event::Idle(x) if x == id => {
                stopped = true;
                None
            }
            Event::ItemChanged(v) if v.id == id => Some(v),
            Event::ItemRemoved(x) if x == id => bail!("the download was removed in rdm"),
            Event::Quitting => return Ok(End::Gone),
            Event::Resync => {
                let s = snapshot(conn).await?;
                seen = s.seq;
                stopped = !s.progress.iter().any(|p| p.id == id);
                item(&s, id).cloned()
            }
            _ => None,
        };
        if let Some(end) = changed.and_then(|v| ended(v, stopped || paused_here)) {
            return Ok(end);
        }
    }
}

/// The end of the wait, if this status ends it. `stopped`: no run is going.
fn ended(v: ItemView, stopped: bool) -> Option<End> {
    match v.status {
        ItemStatus::Completed => Some(End::Done(v)),
        ItemStatus::Failed if stopped => Some(End::Failed(v)),
        ItemStatus::Paused if stopped => Some(End::Paused(v)),
        _ => None,
    }
}
