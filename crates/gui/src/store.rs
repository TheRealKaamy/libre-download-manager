//! Client-side model: the snapshot plus the events after it, and a cached
//! filtered and sorted index, rebuilt only when items or the view change.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use rdm_ipc::api::{
    CategoryView, CountdownView, DetailView, Event, EventMsg, HostInfo, ItemId, ItemStatus,
    ItemView, Phase, ProgressView, QueueId, QueueView, Settings, Snapshot, WhenDone,
};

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

#[derive(Debug, Default)]
pub struct Store {
    pub ready: bool,
    pub info: Option<HostInfo>,
    pub items: BTreeMap<ItemId, ItemView>,
    pub progress: HashMap<ItemId, ProgressView>,
    pub detail: Option<DetailView>,
    pub queues: Vec<QueueView>,
    pub categories: Vec<CategoryView>,
    /// A "when done" countdown in progress.
    pub countdown: Option<CountdownView>,
    /// False while rdm waits for the network.
    pub offline: bool,
    /// The global speed limit in force (bytes/s).
    pub global_limit: Option<u64>,
    /// The user's settings, as last read or changed.
    pub settings: Settings,
    snapshot_seq: u64,
    view: Option<View>,
    sort: Option<Sort>,
    filter: String,
    filter_all: bool,
    index: Vec<ItemId>,
    dirty: bool,
    live_dirty: bool,
    last_live_sort: Option<Instant>,
    /// Bumped whenever `index` changes (for widgets caching per-row data).
    pub generation: u64,
}

/// Who holds the one "when done" action (a download or a queue).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    Item(ItemId),
    Queue(rdm_ipc::api::QueueId),
}

/// The armed "when done" action and where it is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Armed {
    pub action: WhenDone,
    pub holder: Holder,
    /// `the queue "main"` or `"file.zip"`, for sentences (long names shortened).
    pub what: String,
}

impl Store {
    /// The "when done" action, if one is set (the host keeps at most one).
    pub fn armed(&self) -> Option<Armed> {
        if let Some(q) = self
            .queues
            .iter()
            .find_map(|q| rdm_model::actions::when_done_of(&q.actions).map(|a| (q, a)))
        {
            return Some(Armed {
                action: q.1,
                holder: Holder::Queue(q.0.id),
                what: format!("the queue \"{}\"", rdm_model::queue_display_name(&q.0.name)),
            });
        }
        self.items.values().find_map(|i| {
            i.when_done.map(|a| Armed {
                action: a,
                holder: Holder::Item(i.id),
                what: format!("\"{}\"", crate::fmt::middle_ellipsis(&i.name, 32)),
            })
        })
    }

    pub fn new() -> Self {
        Self {
            view: Some(View::All),
            sort: Some(Sort {
                col: Col::Added,
                asc: false,
            }),
            dirty: true,
            ..Self::default()
        }
    }

    pub fn apply_snapshot(&mut self, s: Snapshot) {
        self.snapshot_seq = s.seq;
        self.info = Some(s.info);
        self.items = s.items.into_iter().map(|i| (i.id, i)).collect();
        self.progress = s.progress.into_iter().map(|p| (p.id, p)).collect();
        self.queues = s.queues;
        self.categories = s.categories;
        self.countdown = s.countdown;
        self.offline = !s.online;
        self.global_limit = s.global_limit;
        self.ready = true;
        if let Some(View::Queue(q)) = &self.view
            && !self.queues.iter().any(|x| x.id == *q)
        {
            self.view = Some(View::All);
        }
        self.dirty = true;
    }

    /// Apply one event. Returns `true` when a full resync is needed.
    pub fn apply(&mut self, m: &EventMsg) -> bool {
        if m.seq != 0 && m.seq <= self.snapshot_seq {
            return false; // already in the snapshot
        }
        match &m.event {
            Event::ItemAdded(v) | Event::ItemChanged(v) => {
                self.items.insert(v.id, v.clone());
                self.dirty = true;
            }
            Event::ItemRemoved(id) => {
                self.items.remove(id);
                self.progress.remove(id);
                self.dirty = true;
            }
            Event::Progress(ps) => {
                for p in ps {
                    self.progress.insert(p.id, p.clone());
                }
                self.live_dirty = true;
            }
            Event::Idle(id) => {
                self.progress.remove(id);
                if self.detail.as_ref().is_some_and(|d| d.progress.id == *id) {
                    self.detail = None;
                }
                self.dirty = true;
            }
            Event::Detail(d) => self.detail = Some(d.clone()),
            Event::QueueChanged(q) => {
                match self.queues.iter_mut().find(|x| x.id == q.id) {
                    Some(x) => *x = q.clone(),
                    None => self.queues.push(q.clone()),
                }
                self.dirty = true;
            }
            Event::QueueRemoved(id) => {
                self.queues.retain(|q| q.id != *id);
                if self.view == Some(View::Queue(*id)) {
                    self.view = Some(View::All);
                }
                self.dirty = true;
            }
            Event::CategoriesChanged(c) => {
                self.categories.clone_from(c);
                self.dirty = true;
            }
            Event::Resync => return true,
            Event::Countdown(c) => self.countdown = Some(c.clone()),
            Event::CountdownCancelled => self.countdown = None,
            Event::Network { online } => self.offline = !*online,
            Event::GlobalLimit(r) => self.global_limit = *r,
            Event::SettingsChanged(s) => self.settings = (**s).clone(),
            Event::ShowUi { .. }
            | Event::Finished { .. }
            | Event::Notice { .. }
            | Event::Captured
            | Event::Quitting => {}
        }
        false
    }

    pub fn view(&self) -> &View {
        self.view.as_ref().unwrap_or(&View::All)
    }

    pub fn set_view(&mut self, v: View) {
        if self.view.as_ref() != Some(&v) {
            self.view = Some(v);
            self.filter_all = false;
            self.dirty = true;
        }
    }

    pub fn sort(&self) -> Sort {
        self.sort.unwrap_or(Sort {
            col: Col::Added,
            asc: false,
        })
    }

    /// Click on a header: same column flips direction, new column sorts ascending
    /// (dates and sizes descending, which is what people want first).
    pub fn sort_by(&mut self, col: Col) {
        let cur = self.sort();
        let asc = if cur.col == col {
            !cur.asc
        } else {
            !matches!(col, Col::Added | Col::LastTry | Col::Size | Col::Speed)
        };
        self.sort = Some(Sort { col, asc });
        self.dirty = true;
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// `all`: search the whole list instead of the current view (F3).
    pub fn set_filter(&mut self, f: &str, all: bool) {
        if self.filter != f || self.filter_all != all {
            self.filter = f.to_string();
            self.filter_all = all;
            self.dirty = true;
        }
    }

    pub fn filter_all(&self) -> bool {
        self.filter_all
    }

    pub fn in_view(&self, it: &ItemView, v: &View) -> bool {
        match v {
            View::All => true,
            View::Category(c) => it.category.as_deref() == Some(c.as_str()),
            View::Unfinished => it.status != ItemStatus::Completed,
            View::Finished => it.status == ItemStatus::Completed,
            View::Downloading => it.status == ItemStatus::Downloading,
            View::Failed => it.status == ItemStatus::Failed,
            View::Queue(q) => it.queue == Some(*q),
        }
    }

    pub fn count(&self, v: &View) -> usize {
        self.items.values().filter(|it| self.in_view(it, v)).count()
    }

    fn matches_filter(&self, it: &ItemView) -> bool {
        if self.filter.is_empty() {
            return true;
        }
        let f = self.filter.to_lowercase();
        it.name.to_lowercase().contains(&f)
            || it.url.to_lowercase().contains(&f)
            || it
                .description
                .as_deref()
                .is_some_and(|d| d.to_lowercase().contains(&f))
    }

    /// The visible rows, in order. Rebuilt only when something relevant changed; a
    /// sort on a live column re-sorts at most once per second (rows don't jump).
    pub fn index(&mut self) -> &[ItemId] {
        if self.live_dirty {
            self.live_dirty = false;
            if self.sort().col.is_live() {
                let due = self
                    .last_live_sort
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
                if due {
                    self.dirty = true;
                }
            }
        }
        if self.dirty {
            self.rebuild();
        }
        &self.index
    }

    /// When a deferred live re-sort is pending, how long until it's due.
    pub fn resort_due_in(&self) -> Option<Duration> {
        if !self.sort().col.is_live() || self.progress.is_empty() {
            return None;
        }
        self.last_live_sort
            .map(|t| Duration::from_secs(1).saturating_sub(t.elapsed()))
    }

    fn rebuild(&mut self) {
        self.dirty = false;
        let view = if self.filter_all && !self.filter.is_empty() {
            View::All
        } else {
            self.view().clone()
        };
        let mut ids: Vec<ItemId> = self
            .items
            .values()
            .filter(|it| self.in_view(it, &view) && self.matches_filter(it))
            .map(|it| it.id)
            .collect();
        let sort = self.sort();
        let queue_pos: HashMap<ItemId, usize> = match &view {
            View::Queue(q) => self
                .queues
                .iter()
                .find(|x| x.id == *q)
                .map(|x| x.items.iter().enumerate().map(|(i, id)| (*id, i)).collect())
                .unwrap_or_default(),
            _ => HashMap::new(),
        };
        let key = |id: &ItemId| -> SortKey {
            let Some(it) = self.items.get(id) else {
                return SortKey::Num(0.0);
            };
            let p = self.progress.get(id);
            match sort.col {
                Col::Name => SortKey::Text(it.name.to_lowercase()),
                Col::Size => SortKey::Num(it.total.unwrap_or(0) as f64),
                Col::Progress => SortKey::Num(progress_fraction(it, p)),
                Col::Speed => SortKey::Num(p.map_or(0.0, |p| p.speed)),
                Col::Eta => SortKey::Num(p.and_then(|p| p.eta_secs).map_or(f64::MAX, |s| s as f64)),
                Col::Status => SortKey::Num(f64::from(shown(it, p) as u8)),
                Col::Queue => match &view {
                    View::Queue(_) => {
                        SortKey::Num(queue_pos.get(id).copied().unwrap_or(usize::MAX) as f64)
                    }
                    _ => SortKey::Text(
                        it.queue
                            .and_then(|q| self.queues.iter().find(|x| x.id == q))
                            .map_or_else(|| "\u{10FFFF}".into(), |q| q.name.to_lowercase()),
                    ),
                },
                Col::Added => SortKey::Num(it.added_unix as f64),
                Col::LastTry => SortKey::Num(it.last_try_unix.unwrap_or(0) as f64),
                Col::Description => {
                    SortKey::Text(it.description.clone().unwrap_or_default().to_lowercase())
                }
                Col::Url => SortKey::Text(it.url.to_lowercase()),
            }
        };
        let mut keyed: Vec<(SortKey, ItemId)> = ids.drain(..).map(|id| (key(&id), id)).collect();
        keyed.sort_by(|a, b| {
            let o = a.0.cmp(&b.0).then(a.1.cmp(&b.1));
            if sort.asc { o } else { o.reverse() }
        });
        self.index = keyed.into_iter().map(|(_, id)| id).collect();
        if sort.col.is_live() {
            self.last_live_sort = Some(Instant::now());
        }
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn total_speed(&self) -> f64 {
        self.progress.values().map(|p| p.speed).sum()
    }

    pub fn queue_name(&self, id: QueueId) -> Option<&str> {
        self.queues
            .iter()
            .find(|q| q.id == id)
            .map(|q| q.name.as_str())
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

#[derive(Debug, PartialEq)]
enum SortKey {
    Num(f64),
    Text(String),
}

impl Eq for SortKey {}

impl PartialOrd for SortKey {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for SortKey {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        match (self, o) {
            (SortKey::Num(a), SortKey::Num(b)) => a.total_cmp(b),
            (SortKey::Text(a), SortKey::Text(b)) => a.cmp(b),
            (SortKey::Num(_), SortKey::Text(_)) => std::cmp::Ordering::Less,
            (SortKey::Text(_), SortKey::Num(_)) => std::cmp::Ordering::Greater,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rdm_ipc::api::QueueKind;

    pub fn ids(n: &[i64]) -> Vec<ItemId> {
        n.iter().copied().map(ItemId).collect()
    }

    pub fn item(id: ItemId, name: &str, status: ItemStatus, added: i64) -> ItemView {
        ItemView {
            id,
            url: format!("http://example.invalid/{name}"),
            name: name.into(),
            dest_dir: "/tmp".into(),
            path: None,
            category: None,
            description: None,
            status,
            total: Some(1000),
            done: if status == ItemStatus::Completed {
                1000
            } else {
                100
            },
            resumable: true,
            added_unix: added,
            last_try_unix: None,
            last_error: None,
            queue: None,
            referer: None,
            speed_limit: None,
            when_done: None,
            checksum: None,
            verified: None,
            checksum_source: None,
        }
    }

    pub fn snapshot(items: Vec<ItemView>) -> Snapshot {
        Snapshot {
            seq: 10,
            info: HostInfo {
                version: "0".into(),
                protocol: 1,
                default_dir: "/tmp".into(),
            },
            items,
            queues: vec![QueueView {
                id: QueueId(1),
                name: "main".into(),
                kind: QueueKind::Download,
                builtin: true,
                max_parallel: 4,
                retry_cap: None,
                schedule: None,
                actions: vec![],
                running: false,
                items: vec![],
                next_start_unix: None,
            }],
            categories: vec![],
            progress: vec![],
            countdown: None,
            online: true,
            global_limit: None,
        }
    }

    #[test]
    fn views_filters_and_sorting() {
        let mut s = Store::new();
        s.apply_snapshot(snapshot(vec![
            item(ItemId(1), "b.iso", ItemStatus::Completed, 10),
            item(ItemId(2), "a.zip", ItemStatus::Paused, 20),
            item(ItemId(3), "c.mp4", ItemStatus::Queued, 30),
        ]));
        assert_eq!(s.index(), ids(&[3, 2, 1]), "newest first");
        s.sort_by(Col::Name);
        assert_eq!(s.index(), ids(&[2, 1, 3]));
        s.sort_by(Col::Name);
        assert_eq!(s.index(), ids(&[3, 1, 2]));
        s.set_view(View::Unfinished);
        assert_eq!(s.index(), ids(&[3, 2]));
        s.set_filter("ZIP", false);
        assert_eq!(s.index(), ids(&[2]));
        s.set_view(View::Finished);
        s.set_filter("zip", true);
        assert_eq!(s.index(), ids(&[2]), "F3 searches everything");
    }

    #[test]
    fn downloading_and_failed_views() {
        let mut s = Store::new();
        s.apply_snapshot(snapshot(vec![
            item(ItemId(1), "a", ItemStatus::Downloading, 10),
            item(ItemId(2), "b", ItemStatus::Failed, 20),
            item(ItemId(3), "c", ItemStatus::Paused, 30),
        ]));
        s.set_view(View::Downloading);
        assert_eq!(s.index(), ids(&[1]));
        s.set_view(View::Failed);
        assert_eq!(s.index(), ids(&[2]));
        assert_eq!(s.count(&View::Failed), 1);
    }

    #[test]
    fn events_after_snapshot_apply_older_ones_dont() {
        let mut s = Store::new();
        s.apply_snapshot(snapshot(vec![item(ItemId(1), "a", ItemStatus::Paused, 1)]));
        let old = EventMsg {
            seq: 9,
            event: Event::ItemRemoved(ItemId(1)),
        };
        assert!(!s.apply(&old));
        assert!(s.items.contains_key(&ItemId(1)));
        let new = EventMsg {
            seq: 11,
            event: Event::ItemChanged(item(ItemId(1), "a", ItemStatus::Completed, 1)),
        };
        s.apply(&new);
        assert_eq!(s.items[&ItemId(1)].status, ItemStatus::Completed);
        assert!(s.apply(&EventMsg {
            seq: 0,
            event: Event::Resync
        }));
    }

    #[test]
    fn index_rebuilds_only_on_change() {
        let mut s = Store::new();
        s.apply_snapshot(snapshot(vec![item(ItemId(1), "a", ItemStatus::Paused, 1)]));
        s.index();
        let g = s.generation;
        s.index();
        assert_eq!(s.generation, g, "no change, no rebuild");
        // Progress doesn't rebuild unless sorting by a live column.
        s.apply(&EventMsg {
            seq: 12,
            event: Event::Progress(vec![ProgressView {
                id: ItemId(1),
                phase: Phase::Downloading,
                name: None,
                total: Some(1000),
                received: 500,
                durable: 400,
                speed: 10.0,
                eta_secs: Some(50),
                resumable: true,
                live: 2,
                attempt: 1,
                spans: vec![],
            }]),
        });
        s.index();
        assert_eq!(s.generation, g);
        s.sort_by(Col::Speed);
        s.index();
        assert_ne!(s.generation, g);
    }
}
