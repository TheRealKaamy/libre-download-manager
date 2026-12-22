//! `ldm-cli get`: add one download to the app, start it, and follow it until
//! it is done, failed or paused.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, bail};
use ldm_ipc::api::{
    AddOutcome, AddRequest, DuplicateChoice, Event, ItemId, ItemReq, ItemStatus, ItemView,
    ItemsView, Reply,
};
use ldm_ipc::local::Conn;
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
    let d = crate::connect::full_path(dir)?;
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
        other => bail!("unexpected answer from LDM: {other:?}"),
    };
    let unfinished = match existing {
        Some(id) => items(conn, vec![id])
            .await?
            .items
            .first()
            .is_some_and(|i| i.status != ItemStatus::Completed),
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
        other => bail!("unexpected answer from LDM: {other:?}"),
    }
}

/// Some downloads and their live progress, read together (not the whole
/// list: that can be big).
pub async fn items(conn: &mut Conn, ids: Vec<ItemId>) -> anyhow::Result<ItemsView> {
    match conn.call(ItemReq::Get { ids }).await? {
        Reply::Items(v) => Ok(v),
        other => bail!("unexpected answer from LDM: {other:?}"),
    }
}

/// One download from [`items`], and whether it has no run now.
async fn one(conn: &mut Conn, id: ItemId) -> anyhow::Result<(u64, ItemView, bool)> {
    let v = items(conn, vec![id]).await?;
    let stopped = !v.progress.iter().any(|p| p.id == id);
    let it = v
        .items
        .into_iter()
        .next()
        .context("the download is not in LDM's list")?;
    Ok((v.seq, it, stopped))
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
            eprintln!("LDM stopped; run the same command again to resume");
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
/// The run can also end before the item is read (a quick failure): then its
/// events are older than the answer, so the answer itself must end the wait.
/// The host reads the runs before the list, so a download without a run has
/// its final status there.
async fn watch(conn: &mut Conn, id: ItemId, ticker: &mut Ticker) -> anyhow::Result<End> {
    let (mut seen, now, mut stopped) = one(conn, id).await?;
    if let Some(end) = ended(now, stopped) {
        return Ok(end);
    }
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
            Event::ItemRemoved(x) if x == id => bail!("the download was removed in LDM"),
            Event::Quitting => return Ok(End::Gone),
            Event::Resync => {
                let (seq, it, no_run) = one(conn, id).await?;
                seen = seq;
                stopped = no_run;
                Some(it)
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
