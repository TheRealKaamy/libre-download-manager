//! What the list shows: views, columns, sorting, and the state a row is drawn in.

use rdm_ipc::api::{ItemStatus, ItemView, Phase, ProgressView, QueueId};

/// What the list shows (sidebar selection).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum View {
    All,
    Category(String),
    Unfinished,
    Finished,
    /// Transferring now.
    Downloading,
    /// Stopped with an error (to retry or give a new address).
    Failed,
    Queue(QueueId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Col {
    Name,
    Size,
    Progress,
    Speed,
    Eta,
    Status,
    Queue,
    Added,
    LastTry,
    Description,
    Url,
}

impl Col {
    pub const ALL: [Col; 11] = [
        Col::Name,
        Col::Size,
        Col::Progress,
        Col::Speed,
        Col::Eta,
        Col::Status,
        Col::Queue,
        Col::Added,
        Col::LastTry,
        Col::Description,
        Col::Url,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Col::Name => "Name",
            Col::Size => "Size",
            Col::Progress => "Progress",
            Col::Speed => "Speed",
            Col::Eta => "Time left",
            Col::Status => "Status",
            Col::Queue => "Queue",
            Col::Added => "Added",
            Col::LastTry => "Last try",
            Col::Description => "Description",
            Col::Url => "Address",
        }
    }

    /// Stable key for saved settings.
    pub fn key(self) -> &'static str {
        match self {
            Col::Name => "name",
            Col::Size => "size",
            Col::Progress => "progress",
            Col::Speed => "speed",
            Col::Eta => "eta",
            Col::Status => "status",
            Col::Queue => "queue",
            Col::Added => "added",
            Col::LastTry => "last_try",
            Col::Description => "description",
            Col::Url => "url",
        }
    }

    pub fn from_key(k: &str) -> Option<Col> {
        Col::ALL.into_iter().find(|c| c.key() == k)
    }

    /// Changes with every progress update.
    pub fn is_live(self) -> bool {
        matches!(self, Col::Progress | Col::Speed | Col::Eta)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub col: Col,
    pub asc: bool,
}

/// How an item reads in the list, combining its stored status and live progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    Waiting,
    Probing,
    Downloading,
    Finalizing,
    Retrying,
    WaitingForSpace,
    Queued,
    Paused,
    Completed,
    Failed,
}

impl Shown {
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Shown::Waiting
                | Shown::Probing
                | Shown::Downloading
                | Shown::Finalizing
                | Shown::Retrying
                | Shown::WaitingForSpace
        )
    }
}

pub fn shown(it: &ItemView, p: Option<&ProgressView>) -> Shown {
    if let Some(p) = p {
        return match p.phase {
            Phase::Waiting => Shown::Waiting,
            Phase::Probing => Shown::Probing,
            Phase::Downloading => Shown::Downloading,
            Phase::Finalizing => Shown::Finalizing,
            Phase::Retrying => Shown::Retrying,
            Phase::WaitingForSpace => Shown::WaitingForSpace,
            Phase::Completed => Shown::Completed,
            Phase::Paused => Shown::Paused,
        };
    }
    match it.status {
        ItemStatus::Queued => Shown::Queued,
        ItemStatus::Downloading => Shown::Downloading,
        ItemStatus::Paused => Shown::Paused,
        ItemStatus::Completed => Shown::Completed,
        ItemStatus::Failed => Shown::Failed,
    }
}

pub fn progress_fraction(it: &ItemView, p: Option<&ProgressView>) -> f64 {
    let (done, total) = match p {
        Some(p) => (p.received, p.total.or(it.total)),
        None => (it.done, it.total),
    };
    match total {
        Some(t) if t > 0 => done.min(t) as f64 / t as f64,
        _ if it.status == ItemStatus::Completed => 1.0,
        _ => 0.0,
    }
}
