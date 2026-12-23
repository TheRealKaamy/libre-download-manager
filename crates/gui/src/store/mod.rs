//! Client-side model: the snapshot plus the events after it, and a cached
//! filtered and sorted index, rebuilt only when items or the view change.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use ldm_ipc::api::{
    CategoryView, CountdownView, DetailView, Event, EventMsg, HostInfo, ItemId, ItemStatus,
    ItemView, ProgressView, QueueId, QueueView, Settings, Snapshot, UpdateView, WhenDone,
};

mod view;

pub use view::{Col, Shown, Sort, View, progress_fraction, shown};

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
    /// False while LDM waits for the network.
    pub offline: bool,
    /// The global speed limit in force (bytes/s).
    pub global_limit: Option<u64>,
    /// A newer version of LDM, while not skipped or dismissed.
    pub update: Option<UpdateView>,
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
    Queue(ldm_ipc::api::QueueId),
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
            .find_map(|q| ldm_model::actions::when_done_of(&q.actions).map(|a| (q, a)))
        {
            return Some(Armed {
                action: q.1,
                holder: Holder::Queue(q.0.id),
                what: format!("the queue \"{}\"", ldm_model::queue_display_name(&q.0.name)),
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
        self.update = s.update;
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
            Event::UpdateAvailable(u) | Event::UpdateChanged(u) => self.update = Some(u.clone()),
            Event::SettingsChanged(s) => self.settings = (**s).clone(),
            Event::ShowUi { .. }
            | Event::LinksCopied(_)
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
pub(crate) mod tests;
