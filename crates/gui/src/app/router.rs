//! Requests, answers and events, and the other windows: each request remembers
//! who sent it, so its answer goes back there; windows ask for everything else
//! with [`Act`]s, carried out here.

use std::cmp::Reverse;
use std::time::Instant;

use egui::{Ui, ViewportCommand};
use ldm_ipc::api::{
    ApiError, AppReq, BrowserReq, Event, Incoming, ItemId, ItemReq, NoticeLevel, ProgressView,
    QueueId, QueuePatch, QueueReq, Reply, Request, SettingsReq, WhenDone,
};
use ldm_model::actions::{when_done_of, with_when_done};

use super::{Action, Flow, LdmApp};
use crate::store::Holder;
use crate::win::progress::{OnDone, ProgressWin};
use crate::win::{Act, Complete, Countdown, Open, Shared, Win, failure_message};

/// Requests whose change the store shows before the host answers (see
/// [`Act::PatchQueue`], [`Act::Reorder`], [`Act::SpeedLimit`] and
/// `set_when_done`).
fn shown_at_once(req: &Request) -> bool {
    matches!(
        req,
        Request::Queues(QueueReq::Update { .. } | QueueReq::SetOrder { .. })
            | Request::Items(ItemReq::SetSpeedLimit { .. })
            | Request::App(AppReq::SetWhenDone { .. })
    )
}

/// Who sent a request: its answer goes back there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum From {
    App,
    Win(u64),
}

impl LdmApp {
    /// Send a request of the app's own.
    pub(crate) fn request(&mut self, req: impl Into<Request>) {
        self.send(From::App, req.into());
    }

    fn send(&mut self, from: From, req: Request) {
        let tag = self.next_tag;
        self.next_tag += 1;
        self.pending.insert(tag, (from, req.clone()));
        self.client.send(tag, req);
    }

    /// Drain everything the host sent since the last frame.
    pub fn intake(&mut self) {
        while let Some(m) = self.client.try_recv() {
            match m {
                Incoming::Event(e) => {
                    self.on_event(&e.event);
                    if self.store.apply(&e) {
                        // Events were missed: the list, and the settings
                        // (a missed SettingsChanged isn't in the snapshot).
                        self.request(AppReq::Snapshot);
                        self.request(SettingsReq::Get);
                    }
                }
                Incoming::Reply { tag, result } => match self.pending.remove(&tag) {
                    Some((from, req)) => self.on_reply(from, &req, result),
                    None => {
                        if let Err(e) = result {
                            self.notify(NoticeLevel::Error, e.message);
                        }
                    }
                },
            }
        }
    }

    fn on_event(&mut self, e: &Event) {
        match e {
            Event::Progress(ps) => {
                self.sample_speed();
                self.sample_download_speeds(ps);
            }
            Event::Notice { level, text, .. } => self.notify(*level, text.clone()),
            Event::Finished { id, by_queue } => self.progress_finished(*id, *by_queue),
            // The watched download stopped: watch again to get its saved map
            // instead of live detail.
            Event::Idle(id) if self.watched == Some(*id) => self.watched = None,
            Event::Captured => {
                self.focus_main();
                self.request(BrowserReq::Take);
                self.request(BrowserReq::TakeLinks);
            }
            Event::Quitting => {
                self.quit_confirmed = true;
                self.act(Action::CloseWindow);
            }
            Event::ShowUi {
                add_url,
                batch,
                quit,
            } => {
                self.focus_main();
                self.show_requested(add_url.clone(), *batch, *quit);
            }
            Event::LinksCopied(links) => self.links_copied(links),
            Event::ItemRemoved(id) => {
                self.wins.retain(|w| w.win.item() != Some(*id));
                self.sel.remove(id);
                if self.cursor == Some(*id) {
                    self.cursor = None;
                }
            }
            _ => {}
        }
    }

    pub(super) fn focus_main(&self) {
        if let Some(ctx) = &self.ctx {
            // A minimized window can't take the focus.
            if ctx.input(|i| i.viewport().minimized) == Some(true) {
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::Minimized(false));
            }
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::Focus);
        }
    }

    fn on_reply(&mut self, from: From, req: &Request, r: Result<Reply, ApiError>) {
        // A refused change that the list already showed: read the list again,
        // also when the window that made it has closed meanwhile.
        let reload = r.is_err() && shown_at_once(req);
        let win = match from {
            From::Win(id) => self.wins.iter_mut().find(|w| w.id == id),
            From::App => None,
        };
        if let Some(w) = win {
            let acts = w.win.on_reply(req, r);
            if reload && !acts.iter().any(|a| matches!(a, Act::Reload)) {
                self.request(AppReq::Snapshot);
            }
            self.run_acts(from, acts);
        } else {
            if reload {
                self.request(AppReq::Snapshot);
            }
            self.app_reply(req, r);
        }
    }

    /// Answers to the app's own requests, and to windows that closed since.
    fn app_reply(&mut self, req: &Request, r: Result<Reply, ApiError>) {
        match (req, r) {
            (_, Ok(Reply::Settings(s))) => self.settings_loaded(*s),
            (Request::Settings(SettingsReq::Update(_)), Err(e)) => {
                self.notify(NoticeLevel::Error, failure_message(req, &e));
                // Show what is stored again.
                self.request(SettingsReq::Get);
            }
            (_, Ok(Reply::Snapshot(s))) => {
                self.store.apply_snapshot(*s);
                let items = &self.store.items;
                self.sel.retain(|id| items.contains_key(id));
            }
            (_, Ok(Reply::Captures(c))) => self.captures.extend(c),
            (_, Ok(Reply::Update(found))) => self.update_checked(found),
            (_, Ok(Reply::LinkBatches(b))) => self.link_batches.extend(b),
            (_, Err(e)) => self.notify(NoticeLevel::Error, failure_message(req, &e)),
            _ => {}
        }
    }

    // -- windows -------------------------------------------------------------------

    /// Open a window; one that is open already gets the new state. Returns its id.
    pub(crate) fn open(&mut self, win: Win) -> u64 {
        if let Some(w) = self.wins.iter_mut().find(|w| w.win.same(&win)) {
            w.win = win;
            return w.id;
        }
        let id = self.next_win;
        self.next_win += 1;
        self.wins.push(Open { id, win });
        id
    }

    /// The open window this finds, if any.
    pub(crate) fn find_win(&mut self, f: impl Fn(&Win) -> bool) -> Option<&mut Open> {
        self.wins.iter_mut().find(|w| f(&w.win))
    }

    /// Bring an open window to the front.
    pub(crate) fn focus(&self, viewport: egui::ViewportId) {
        if let Some(ctx) = &self.ctx {
            ctx.send_viewport_cmd_to(viewport, ViewportCommand::Focus);
        }
    }

    pub(crate) fn any_dialog(&self) -> bool {
        !self.wins.is_empty() || self.store.countdown.is_some()
    }

    /// Draw every open window. In inline mode only the first in drawing order is
    /// drawn, into `root`. What they ask for is done afterwards.
    pub(crate) fn draw_windows(&mut self, ctx: &egui::Context, root: Option<&mut Ui>) {
        self.frames.focused = None;
        if self.closing {
            self.wins.clear();
        } else if self.store.countdown.is_some()
            && self.find_win(|w| matches!(w, Win::Countdown(_))).is_none()
        {
            self.open(Win::Countdown(Countdown::default()));
        }
        let mut order: Vec<usize> = (0..self.wins.len()).collect();
        order.sort_by_key(|&i| (self.wins[i].win.rank(), Reverse(self.wins[i].id)));
        let sh = Shared {
            store: &self.store,
            now: &self.now,
            density: self.density,
            font: self.font,
            graphics: self.graphics.as_ref(),
        };
        let mut inline = root;
        let mut out = Vec::new();
        for i in order {
            let w = &mut self.wins[i];
            let acts = w.win.draw(&mut self.frames, ctx, &mut inline, &sh);
            if !acts.is_empty() {
                out.push((w.id, acts));
            }
        }
        // Show at once what the acts opened or changed (timers excepted).
        if out
            .iter()
            .flat_map(|(_, a)| a)
            .any(|a| !matches!(a, Act::RepaintAfter(_) | Act::Attention))
        {
            ctx.request_repaint();
        }
        for (id, acts) in out {
            self.run_acts(From::Win(id), acts);
        }
        self.update_watch();
    }

    pub(crate) fn run_acts(&mut self, from: From, acts: Vec<Act>) {
        for a in acts {
            self.run_act(from, a);
        }
    }

    fn run_act(&mut self, from: From, a: Act) {
        match a {
            Act::Send(req) => self.send(from, req),
            Act::Close => {
                if let From::Win(id) = from {
                    self.wins.retain(|w| w.id != id);
                }
            }
            Act::Open(w) => {
                self.open(*w);
            }
            Act::Do(Action::SetWhenDone(holder, a)) => self.set_when_done(from, holder, a),
            Act::Do(a) => self.act(a),
            Act::Notify(level, text) => self.notify(level, text),
            Act::Settings(p) => self.update_settings(p),
            Act::Added { url, id, start } => self.added(&url, id, start),
            Act::AddStopped(e) => self.add_stopped(e),
            Act::PatchQueue(id, patch) => self.patch_queue(from, id, patch),
            Act::Reorder(id, order) => {
                if let Some(q) = self.store.queues.iter_mut().find(|q| q.id == id) {
                    q.items.clone_from(&order);
                }
                self.send(from, QueueReq::SetOrder { id, ids: order }.into());
            }
            Act::SpeedLimit(id, limit) => {
                if let Some(i) = self.store.items.get_mut(&id) {
                    i.speed_limit = limit;
                }
                self.send(from, ItemReq::SetSpeedLimit { id, limit }.into());
            }
            Act::Countdown(now) => {
                self.store.countdown = None;
                let req = if now {
                    AppReq::RunCountdownNow
                } else {
                    AppReq::CancelCountdown
                };
                self.send(from, req.into());
            }
            Act::QuitNow => {
                self.quit_confirmed = true;
                self.act(Action::Quit);
            }
            Act::Theme(t) => self.set_theme(t),
            Act::Font(f) => self.set_font(f),
            Act::Density(d) => self.set_density(d),
            Act::Attention => self.attention(from),
            Act::RepaintAfter(d) => {
                if let Some(ctx) = &self.ctx {
                    ctx.request_repaint_after(d);
                }
            }
            Act::Reload => self.request(AppReq::Snapshot),
        }
    }

    fn attention(&self, from: From) {
        let (Some(ctx), From::Win(id)) = (&self.ctx, from) else {
            return;
        };
        if let Some(w) = self.wins.iter().find(|w| w.id == id) {
            let v = w.win.viewport();
            ctx.send_viewport_cmd_to(v, ViewportCommand::Focus);
            ctx.send_viewport_cmd_to(
                v,
                ViewportCommand::RequestUserAttention(egui::UserAttentionType::Critical),
            );
        }
    }

    // -- the add flow ----------------------------------------------------------------

    /// A download was added: its windows close, it is selected, and its download
    /// window opens if it started.
    fn added(&mut self, url: &str, id: ItemId, start: bool) {
        self.remember_url(url);
        self.wins.retain(|w| !w.win.in_add_flow());
        self.select_only(id);
        if start && Flow::of(&self.store.settings).progress {
            self.show_progress(id);
        }
    }

    /// The add flow stopped: the duplicate question closes, and the window that
    /// started the add shows the error (or anything it can).
    fn add_stopped(&mut self, error: Option<String>) {
        self.wins.retain(|w| !matches!(w.win, Win::Duplicate(_)));
        let mut shown = false;
        for w in &mut self.wins {
            shown |= w.win.add_stopped(error.as_deref());
        }
        if let (false, Some(e)) = (shown, error) {
            self.notify(NoticeLevel::Error, e);
        }
    }

    /// Start the add flow for the next download from the browser once nothing
    /// else is being added; link lists open the batch window, one at a time.
    pub(super) fn next_capture(&mut self) {
        if self.find_win(|w| matches!(w, Win::Batch(_))).is_none()
            && let Some(b) = self.link_batches.pop_front()
        {
            let queue = self.default_batch_queue();
            let w = Win::Batch(Box::new(crate::win::batch::Batch::from_browser(b, queue)));
            self.focus(w.viewport());
            self.open(w);
        }
        if self.wins.iter().any(|w| w.win.in_add_flow()) {
            return;
        }
        let Some(c) = self.captures.pop_front() else {
            return;
        };
        let mut a = crate::win::AddUrl::new(c.url, None);
        a.referer = c.referer.unwrap_or_default();
        a.browser = Some(crate::win::BrowserContext {
            cookies: c.cookies,
            user_agent: c.user_agent,
            file_name: c.file_name,
        });
        let acts = a.probe(Flow::of(&self.store.settings).file_info);
        let id = self.open(Win::AddUrl(a));
        self.run_acts(From::Win(id), acts);
    }

    // -- download windows ------------------------------------------------------------

    /// Open (or bring forward) the download window of `id`.
    pub(crate) fn show_progress(&mut self, id: ItemId) {
        let w = Win::Progress(Box::new(ProgressWin::new(id, &self.store)));
        if self.wins.iter().any(|x| x.win.same(&w)) {
            self.focus(w.viewport());
        } else {
            self.open(w);
        }
    }

    pub(crate) fn show_complete(&mut self, id: ItemId) {
        let w = Win::Complete(Complete::new(id));
        if !self.wins.iter().any(|x| x.win.same(&w)) {
            self.open(w);
        }
    }

    /// A download finished: close its window and do what it was told to.
    fn progress_finished(&mut self, id: ItemId, by_queue: bool) {
        let on_done = self.wins.iter().find_map(|w| match &w.win {
            Win::Progress(p) if p.id == id => Some(p.on_done),
            _ => None,
        });
        self.wins
            .retain(|w| !matches!(&w.win, Win::Progress(p) if p.id == id));
        match on_done {
            Some(OnDone::ShowWindow) => self.show_complete(id),
            Some(OnDone::OpenFile) => self.act(Action::Open(id)),
            Some(OnDone::OpenFolder) => self.act(Action::OpenFolder(id)),
            // No window: the setting decides; never for queue runs.
            None if Flow::of(&self.store.settings).complete && !by_queue => self.show_complete(id),
            Some(OnDone::Nothing) | None => {}
        }
    }

    /// New progress samples for the open download windows.
    fn sample_download_speeds(&mut self, ps: &[ProgressView]) {
        for w in &mut self.wins {
            if let Win::Progress(pw) = &mut w.win
                && let Some(p) = ps.iter().find(|p| p.id == pw.id)
            {
                pw.sample(p);
            }
        }
    }

    /// Ask the host for connection detail of the newest download window (the
    /// average speed comes with it, details shown or not).
    fn update_watch(&mut self) {
        let want = self
            .wins
            .iter()
            .filter_map(|w| match &w.win {
                Win::Progress(p) => Some((w.id, p.id)),
                _ => None,
            })
            .max()
            .map(|(_, id)| id);
        if want != self.watched {
            self.watched = want;
            self.request(ItemReq::WatchDetail { id: want });
        }
    }

    fn sample_speed(&mut self) {
        let now = Instant::now();
        if self
            .speed_hist
            .back()
            .is_some_and(|(t, _)| now.duration_since(*t) < std::time::Duration::from_millis(900))
        {
            return;
        }
        // Progress events arrive before the store applies them; sample next frame's
        // total instead of this partial one by reading after apply in `ui`.
        self.speed_hist.push_back((now, f64::NAN));
        while self
            .speed_hist
            .front()
            .is_some_and(|(t, _)| now.duration_since(*t) > std::time::Duration::from_secs(60))
        {
            self.speed_hist.pop_front();
        }
    }

    pub(crate) fn fill_speed_sample(&mut self) {
        let total = self.store.total_speed();
        if let Some(last) = self.speed_hist.back_mut()
            && last.1.is_nan()
        {
            last.1 = total;
        }
        if self.store.progress.is_empty() {
            self.speed_hist.clear();
        }
    }

    // -- changes shown at once ------------------------------------------------------

    /// Set (or clear) the one "when done" action on a download or a queue. The store
    /// shows the move at once: the host takes it away from every other holder.
    pub(crate) fn set_when_done(&mut self, from: From, holder: Holder, a: Option<WhenDone>) {
        if a.is_some() {
            for it in self.store.items.values_mut() {
                if holder != Holder::Item(it.id) {
                    it.when_done = None;
                }
            }
            for q in &mut self.store.queues {
                if holder != Holder::Queue(q.id) && when_done_of(&q.actions).is_some() {
                    q.actions = with_when_done(&q.actions, None);
                }
            }
        }
        match holder {
            Holder::Item(id) => {
                if let Some(it) = self.store.items.get_mut(&id) {
                    it.when_done = a;
                }
                self.send(from, AppReq::SetWhenDone { id, action: a }.into());
            }
            Holder::Queue(id) => {
                let Some(actions) = self
                    .store
                    .queues
                    .iter()
                    .find(|q| q.id == id)
                    .map(|q| with_when_done(&q.actions, a))
                else {
                    return;
                };
                let patch = QueuePatch {
                    actions: Some(actions),
                    ..QueuePatch::default()
                };
                self.patch_queue(from, id, patch);
            }
        }
    }

    /// Change a queue now in the store (so the form shows it) and tell the host.
    fn patch_queue(&mut self, from: From, id: QueueId, patch: QueuePatch) {
        if let Some(q) = self.store.queues.iter_mut().find(|q| q.id == id) {
            if let Some(n) = &patch.name {
                q.name.clone_from(n);
            }
            if let Some(n) = patch.max_parallel {
                q.max_parallel = n;
            }
            if let Some(r) = patch.retry_cap {
                q.retry_cap = r;
            }
            if let Some(s) = &patch.schedule {
                q.schedule.clone_from(s);
            }
            if let Some(a) = &patch.actions {
                q.actions.clone_from(a);
            }
        }
        self.send(from, QueueReq::Update { id, patch }.into());
    }
}

impl LdmApp {
    /// The answer to Help > Check for updates.
    fn update_checked(&mut self, found: Option<ldm_ipc::api::UpdateView>) {
        match found {
            Some(view) => {
                self.store.update = Some(view.clone());
                self.open(Win::Update(crate::win::Update { view }));
            }
            None => self.notify(
                NoticeLevel::Info,
                format!("LDM {} is the newest version", env!("CARGO_PKG_VERSION")),
            ),
        }
    }
}
