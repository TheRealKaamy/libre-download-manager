//! `rdm-cli queue` and `rdm-cli quota`: queues and the download limit, as
//! requests to the app.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, bail};
use jiff::civil::Time;
use rdm_ipc::api::{
    AddOutcome, AddRequest, DuplicateChoice, Event, ItemId, ItemReq, ItemStatus, QueueKind,
    QueuePatch, QueueReq, QueueView, QueuesView, Quota, Reply, SettingsPatch, SettingsReq,
};
use rdm_ipc::local::Conn;
use rdm_model::schedule::{Days, Schedule};

use crate::get::{absolute_dir, items, parse_headers};
use crate::show::out;
use crate::{EXIT_PAUSED, ctrl_c};

#[derive(Debug, clap::Subcommand)]
pub enum QueueCmd {
    /// Add URLs to a queue.
    Add {
        urls: Vec<String>,
        #[arg(short, long, default_value = rdm_model::MAIN_QUEUE)]
        queue: String,
        #[arg(short = 'o', long = "dir", default_value = ".")]
        dir: PathBuf,
        #[arg(short = 'O', long = "name")]
        name: Option<String>,
        #[arg(short = 'H', long = "header")]
        headers: Vec<String>,
    },
    /// List queues and their downloads.
    List {
        #[arg(short, long)]
        queue: Option<String>,
    },
    /// Start a queue and wait until it finishes (Ctrl-C stops it).
    Run {
        #[arg(short, long, default_value = rdm_model::MAIN_QUEUE)]
        queue: String,
    },
    /// Create a queue.
    Create {
        name: String,
        /// Synchronization queue (checks files again and downloads changed ones).
        #[arg(long)]
        sync: bool,
    },
    /// Change a queue's settings.
    Set {
        name: String,
        /// Downloads at the same time.
        #[arg(long)]
        parallel: Option<u32>,
        /// Failed attempts allowed per file (0 = no limit).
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
        /// Synchronization queues: check again every N minutes.
        #[arg(long)]
        sync_every: Option<i64>,
        /// Remove the schedule.
        #[arg(long)]
        clear_schedule: bool,
    },
    /// Remove a download from the list (its file stays).
    Remove { id: i64 },
    /// Move a download to a position in its queue (0 = first).
    Move {
        id: i64,
        position: usize,
        #[arg(short, long, default_value = rdm_model::MAIN_QUEUE)]
        queue: String,
    },
}

#[derive(Debug, clap::Subcommand)]
pub enum QuotaCmd {
    /// Allow at most MB megabytes per HOURS hours.
    Set { mb: u64, hours: u32 },
    /// Remove the download limit.
    Off,
}

pub async fn run(conn: &mut Conn, q: QueueCmd) -> anyhow::Result<ExitCode> {
    match q {
        QueueCmd::Add {
            urls,
            queue,
            dir,
            name,
            headers,
        } => {
            let base = AddRequest {
                dest_dir: Some(absolute_dir(&dir)?),
                file_name: name,
                headers: parse_headers(&headers)?,
                queue: Some(find(conn, &queue).await?.id),
                ..AddRequest::default()
            };
            for url in urls {
                add_to_queue(
                    conn,
                    AddRequest {
                        url,
                        ..base.clone()
                    },
                )
                .await?;
            }
        }
        QueueCmd::List { queue } => list(conn, queue.as_deref()).await?,
        QueueCmd::Run { queue } => return run_queue(conn, &queue).await,
        QueueCmd::Create { name, sync } => {
            let kind = if sync {
                QueueKind::Sync
            } else {
                QueueKind::Download
            };
            conn.call(QueueReq::Create { name, kind }).await?;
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
        } => {
            let q = find(conn, &name).await?;
            let when = ScheduleArgs {
                start,
                days,
                stop,
                sync_every,
                clear: clear_schedule,
            };
            let mut patch = QueuePatch {
                max_parallel: parallel,
                retry_cap: retries.map(|r| (r > 0).then_some(r)),
                ..QueuePatch::default()
            };
            when.apply(q.schedule, &mut patch)?;
            conn.call(QueueReq::Update { id: q.id, patch }).await?;
        }
        QueueCmd::Remove { id } => {
            let ids = vec![ItemId(id)];
            conn.call(ItemReq::Remove {
                ids,
                delete_files: false,
            })
            .await?;
        }
        QueueCmd::Move {
            id,
            position,
            queue,
        } => {
            let q = find(conn, &queue).await?;
            let mut order = q.items;
            let Some(i) = order.iter().position(|x| *x == ItemId(id)) else {
                bail!("download {id} is not in queue {queue}")
            };
            let v = order.remove(i);
            order.insert(position.min(order.len()), v);
            conn.call(QueueReq::SetOrder {
                id: q.id,
                ids: order,
            })
            .await?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn quota(conn: &mut Conn, q: QuotaCmd) -> anyhow::Result<ExitCode> {
    let quota = match q {
        QuotaCmd::Set { mb, hours } => Some(Quota {
            limit_bytes: mb.saturating_mul(1_000_000),
            window_secs: (i64::from(hours.max(1)) * 3600).min(rdm_model::settings::MAX_WINDOW_SECS),
        }),
        QuotaCmd::Off => None,
    };
    let patch = SettingsPatch {
        quota: Some(quota),
        ..SettingsPatch::default()
    };
    conn.call(SettingsReq::Update(Box::new(patch))).await?;
    Ok(ExitCode::SUCCESS)
}

/// Every queue.
async fn queues(conn: &mut Conn) -> anyhow::Result<QueuesView> {
    match conn.call(QueueReq::List).await? {
        Reply::Queues(v) => Ok(v),
        other => bail!("unexpected answer from rdm: {other:?}"),
    }
}

/// The queue with this stored name ("main", "sync", or one the user made),
/// and the event count it was read at.
async fn find_at(conn: &mut Conn, name: &str) -> anyhow::Result<(u64, QueueView)> {
    let v = queues(conn).await?;
    let q = v
        .queues
        .into_iter()
        .find(|q| q.name == name)
        .with_context(|| format!("no queue named {name:?} (see `rdm-cli queue list`)"))?;
    Ok((v.seq, q))
}

async fn find(conn: &mut Conn, name: &str) -> anyhow::Result<QueueView> {
    find_at(conn, name).await.map(|(_, q)| q)
}

/// Add one address to a queue. One already in the list is left alone; a file
/// of that name gets a numbered name.
async fn add_to_queue(conn: &mut Conn, req: AddRequest) -> anyhow::Result<()> {
    let url = req.url.clone();
    let id = match conn.call(ItemReq::Add(req.clone())).await? {
        Reply::Added(AddOutcome::Duplicate {
            existing: Some(id), ..
        }) => {
            eprintln!("{url}: already in the list as {id}");
            return Ok(());
        }
        Reply::Added(AddOutcome::Duplicate { .. }) => {
            let again = AddRequest {
                on_duplicate: Some(DuplicateChoice::Rename),
                ..req
            };
            match conn.call(ItemReq::Add(again)).await? {
                Reply::Added(AddOutcome::Added(id)) => id,
                other => bail!("unexpected answer from rdm: {other:?}"),
            }
        }
        Reply::Added(AddOutcome::Added(id) | AddOutcome::Existing(id)) => id,
        other => bail!("unexpected answer from rdm: {other:?}"),
    };
    out!("{id}\t{url}");
    Ok(())
}

async fn list(conn: &mut Conn, only: Option<&str>) -> anyhow::Result<()> {
    let shown: Vec<QueueView> = queues(conn)
        .await?
        .queues
        .into_iter()
        .filter(|q| only.is_none_or(|n| n == q.name))
        .collect();
    let ids = shown.iter().flat_map(|q| q.items.iter().copied()).collect();
    let found = items(conn, ids).await?.items;
    let items: HashMap<_, _> = found.iter().map(|i| (i.id, i)).collect();
    for q in &shown {
        let schedule = q
            .schedule
            .as_ref()
            .map_or(String::new(), |s| format!(", {}", describe(s)));
        out!(
            "[{}] {} queue, {} at once{schedule}",
            q.name,
            q.kind.as_str(),
            q.max_parallel
        );
        for it in q.items.iter().filter_map(|id| items.get(id)) {
            let err = it
                .last_error
                .as_ref()
                .map_or(String::new(), |e| format!("  ({e})"));
            out!("  {:>5}  {:<11} {}{err}", it.id, it.status.as_str(), it.url);
        }
    }
    Ok(())
}

/// A schedule in words: "starts 08:00 daily, stops 18:00".
fn describe(s: &Schedule) -> String {
    let hm = |t: &Time| format!("{:02}:{:02}", t.hour(), t.minute());
    let mut parts = Vec::new();
    if let Some((t, days)) = &s.start {
        let days = match days {
            Days::Daily => "daily".to_string(),
            Days::Once(d) => format!("on {d}"),
            Days::Weekdays(mask) => {
                const NAMES: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
                let on: Vec<_> = (0..7)
                    .filter(|i| mask & (1 << i) != 0)
                    .map(|i| NAMES[i])
                    .collect();
                on.join(",")
            }
        };
        parts.push(format!("starts {} {days}", hm(t)));
    }
    if let Some(t) = &s.stop {
        parts.push(format!("stops {}", hm(t)));
    }
    if let Some(d) = s.sync_every {
        let mut p = String::new();
        let _ = write!(p, "checks every {} min", d.as_mins());
        parts.push(p);
    }
    parts.join(", ")
}

/// The schedule options of `queue set`.
struct ScheduleArgs {
    start: Option<String>,
    days: Option<String>,
    stop: Option<String>,
    sync_every: Option<i64>,
    clear: bool,
}

impl ScheduleArgs {
    /// Put the new schedule into `patch`: nothing when no schedule option was
    /// given, no schedule when the result is empty.
    fn apply(self, old: Option<Schedule>, patch: &mut QueuePatch) -> anyhow::Result<()> {
        let given = self.start.is_some() || self.stop.is_some() || self.sync_every.is_some();
        if !given && !self.clear {
            if self.days.is_some() {
                bail!("--days goes with --start");
            }
            return Ok(());
        }
        let mut s = if self.clear {
            Schedule::default()
        } else {
            old.unwrap_or_default()
        };
        if let Some(t) = self.start {
            let days = self.days.as_deref().map(parse_days).transpose()?;
            s.start = Some((parse_hm(&t)?, days.unwrap_or(Days::Daily)));
        }
        if let Some(t) = self.stop {
            s.stop = Some(parse_hm(&t)?);
        }
        if let Some(m) = self.sync_every {
            s.sync_every = (m > 0).then(|| jiff::SignedDuration::from_mins(m));
        }
        patch.schedule = Some(s.is_set().then_some(s));
        Ok(())
    }
}

fn parse_hm(s: &str) -> anyhow::Result<Time> {
    let (h, m) = s.split_once(':').context("time must be HH:MM")?;
    Ok(Time::new(h.trim().parse()?, m.trim().parse()?, 0, 0)?)
}

fn parse_days(s: &str) -> anyhow::Result<Days> {
    use jiff::civil::Weekday::{Friday, Monday, Saturday, Sunday, Thursday, Tuesday, Wednesday};
    if s.eq_ignore_ascii_case("daily") {
        return Ok(Days::Daily);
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
    Ok(Days::weekdays(&days))
}

/// Start a queue and wait until it stops. Exit codes: 0 when every download
/// it had finished, 1 when one failed, 3 when it was stopped or one is paused.
async fn run_queue(conn: &mut Conn, name: &str) -> anyhow::Result<ExitCode> {
    conn.subscribe().await?;
    let q = find(conn, name).await?;
    let members = q.items.clone();
    conn.call(QueueReq::Start { id: q.id }).await?;
    let (mut seen, now) = find_at(conn, name).await?;
    let mut running = now.running;
    let mut stopped = false;
    let stop = ctrl_c();
    tokio::pin!(stop);
    while running {
        let msg = tokio::select! {
            () = &mut stop, if !stopped => {
                eprintln!("stopping the queue (press Ctrl-C again to quit at once)");
                conn.call(QueueReq::Stop { id: q.id }).await?;
                stopped = true;
                continue;
            }
            m = conn.next_event() => m,
        };
        let Some(m) = msg else {
            eprintln!("rdm stopped");
            return Ok(ExitCode::from(EXIT_PAUSED));
        };
        if m.event != Event::Resync && m.seq <= seen {
            continue;
        }
        seen = seen.max(m.seq);
        match m.event {
            Event::QueueChanged(v) if v.id == q.id => running = v.running,
            Event::QueueRemoved(x) if x == q.id => bail!("the queue was deleted in rdm"),
            Event::Quitting => {
                eprintln!("rdm stopped");
                return Ok(ExitCode::from(EXIT_PAUSED));
            }
            Event::Resync => {
                let s = queues(conn).await?;
                seen = s.seq;
                running = s.queues.iter().any(|v| v.id == q.id && v.running);
            }
            _ => {}
        }
    }
    summary(conn, &members, stopped).await
}

/// Count what became of the queue's downloads, and the exit code from that.
async fn summary(conn: &mut Conn, members: &[ItemId], stopped: bool) -> anyhow::Result<ExitCode> {
    let s = items(conn, members.to_vec()).await?;
    let (mut done, mut failed, mut left) = (0, Vec::new(), 0);
    for it in &s.items {
        match it.status {
            ItemStatus::Completed => done += 1,
            ItemStatus::Failed => failed.push(it),
            _ => left += 1,
        }
    }
    eprintln!(
        "completed {done}, failed {}, not finished {left}",
        failed.len()
    );
    for it in &failed {
        let why = it.last_error.as_deref().unwrap_or("unknown error");
        eprintln!("  failed {}: {why}", it.id);
    }
    Ok(if !failed.is_empty() {
        ExitCode::FAILURE
    } else if stopped || left > 0 {
        ExitCode::from(EXIT_PAUSED)
    } else {
        ExitCode::SUCCESS
    })
}
