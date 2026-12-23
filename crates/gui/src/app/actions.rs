//! Commands of the main window (menus, toolbar, tray, keys) and the windows
//! they open.

use egui::{Key, Modifiers};
use ldm_ipc::api::{AppReq, ItemId, ItemReq, NoticeLevel, QueueId, QueueReq};
use ldm_model::num;

use super::{Action, LdmApp};
use crate::store::View;
use crate::win::batch::{Batch, Source};
use crate::win::options::OptionsWin;
use crate::win::queues::QueuesWin;
use crate::win::{AddUrl, Delete, NewAddress, Properties, Quit, Win};

impl LdmApp {
    /// Something outside the window asked for it (tray, second launch): open Add
    /// URL (`Some("")`: blank) or the batch window, or quit.
    pub fn show_requested(&mut self, add_url: Option<String>, batch: bool, quit: bool) {
        if quit {
            self.act(Action::Quit);
        }
        if batch {
            self.act(Action::Batch(None));
        }
        if let Some(t) = add_url {
            self.act(Action::AddUrl(Some(t).filter(|t| !t.trim().is_empty())));
        }
    }

    /// Queue an action for the end of the frame.
    pub fn act(&mut self, a: Action) {
        self.actions.push(a);
    }

    pub(crate) fn run_actions(&mut self, ctx: &egui::Context) {
        let actions = std::mem::take(&mut self.actions);
        if !actions.is_empty() {
            // Actions run after drawing: show what they opened or changed.
            ctx.request_repaint();
        }
        for a in actions {
            self.run_action(a, ctx);
        }
    }

    fn run_action(&mut self, a: Action, ctx: &egui::Context) {
        match a {
            Action::AddUrl(Some(t)) if crate::win::batch::links_in(&t).len() > 1 => {
                self.open_batch(Some(&t));
            }
            Action::Batch(links) => self.open_batch(links.as_deref()),
            Action::AddUrl(prefill) => self.open_add_url(prefill),
            Action::ShowProgress(id) => self.show_progress(id),
            Action::Properties(id) => {
                if let Some(it) = self.store.items.get(&id) {
                    let w = Win::Properties(Properties::new(it));
                    self.focus(w.viewport());
                    self.open(w);
                }
            }
            Action::NewAddress(id) => {
                let w = Win::NewAddress(NewAddress::new(id));
                self.focus(w.viewport());
                self.open(w);
            }
            Action::Resume
            | Action::Stop
            | Action::StopAll
            | Action::DeleteCompleted
            | Action::StartQueue(_)
            | Action::StopQueue(_)
            | Action::MoveToQueue(_) => self.send_command(&a),
            Action::Delete => self.ask_delete(),
            Action::Open(id) => self.open_file(id),
            Action::OpenFolder(id) => self.open_folder(id),
            Action::CopyUrl(id) => {
                if let Some(it) = self.store.items.get(&id) {
                    ctx.copy_text(it.url.clone());
                }
            }
            Action::Queues(q) => self.open_queues(q),
            Action::Options => self.open_options(None),
            Action::CheckUpdates => self.request(ldm_ipc::api::AppReq::CheckUpdates),
            Action::ShowUpdate => {
                let open = self.find_win(|w| matches!(w, Win::Update(_)));
                if let Some(viewport) = open.map(|w| w.win.viewport()) {
                    self.focus(viewport);
                } else if self.store.update.is_some() {
                    self.open(Win::Update(crate::win::Update::default()));
                }
            }
            Action::SkipUpdate(version) => {
                self.store.update = None;
                self.request(ldm_ipc::api::AppReq::SkipUpdate { version });
            }
            Action::SelectAll => {
                self.sel = self.store.index().iter().copied().collect();
            }
            Action::ToggleSidebar => self.sidebar_open = !self.sidebar_open,
            Action::Zoom(d) => self.zoom(ctx, d),
            Action::FocusFilter { all } => {
                self.focus_filter = true;
                if all {
                    let f = self.filter_text.clone();
                    self.store.set_filter(&f, true);
                }
            }
            Action::SetWhenDone(holder, action) => {
                self.set_when_done(super::From::App, holder, action);
            }
            Action::Quit => {
                let running = self.running_count();
                if running > 0 && !self.quit_confirmed {
                    self.open(Win::Quit(Quit { running }));
                    return;
                }
                self.quit_confirmed = true;
                self.request(AppReq::Quit);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Action::CloseWindow => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    /// Commands that are one request to the host.
    fn send_command(&mut self, a: &Action) {
        let sel: Vec<ItemId> = self.sel.iter().copied().collect();
        match a {
            Action::Resume => {
                let ids: Vec<ItemId> = self
                    .selected_shown()
                    .filter(|(_, s)| !s.is_active() && *s != crate::store::Shown::Completed)
                    .map(|(id, _)| id)
                    .collect();
                if !ids.is_empty() {
                    self.request(ItemReq::Start { ids });
                }
            }
            Action::Stop if !sel.is_empty() => self.request(ItemReq::Pause { ids: sel }),
            Action::StopAll => self.request(ItemReq::PauseAll),
            Action::DeleteCompleted => self.request(ItemReq::RemoveCompleted),
            Action::StartQueue(id) => self.request(QueueReq::Start { id: *id }),
            Action::StopQueue(id) => self.request(QueueReq::Stop { id: *id }),
            Action::MoveToQueue(to) if !sel.is_empty() => {
                self.request(QueueReq::MoveItems { ids: sel, to: *to });
            }
            _ => {}
        }
    }

    fn ask_delete(&mut self) {
        if self.sel.is_empty() {
            return;
        }
        let ids: Vec<ItemId> = self.sel.iter().copied().collect();
        let unfinished = ids
            .iter()
            .filter_map(|id| self.store.items.get(id))
            .filter(|i| i.status != ldm_ipc::api::ItemStatus::Completed)
            .count();
        self.open(Win::Delete(Delete::new(ids, unfinished)));
    }

    fn open_file(&mut self, id: ItemId) {
        if let Some(p) = self.store.items.get(&id).and_then(|i| i.path.clone())
            && let Err(e) = open::that_detached(&p)
        {
            self.notify(NoticeLevel::Error, format!("Couldn't open {p}: {e}"));
        }
    }

    fn open_folder(&mut self, id: ItemId) {
        let Some(it) = self.store.items.get(&id) else {
            return;
        };
        let dir = it
            .path
            .as_deref()
            .and_then(|p| std::path::Path::new(p).parent())
            .map_or_else(|| it.dest_dir.clone().into(), std::path::Path::to_path_buf);
        if let Err(e) = open::that_detached(&dir) {
            self.notify(
                NoticeLevel::Error,
                format!("Couldn't open {}: {e}", dir.display()),
            );
        }
    }

    /// Add URL, or the open one with the new address; File Info if that is open.
    pub(super) fn open_add_url(&mut self, prefill: Option<String>) {
        if let Some(w) = self.find_win(|w| matches!(w, Win::AddUrl(_))) {
            if let (Win::AddUrl(a), Some(t)) = (&mut w.win, prefill) {
                a.url = t;
                a.copied = false;
                a.error = None;
            }
            let v = w.win.viewport();
            self.focus(v);
        } else if let Some(w) = self.find_win(|w| matches!(w, Win::FileInfo(_))) {
            let v = w.win.viewport();
            self.focus(v);
        } else {
            let queue = match self.store.view() {
                View::Queue(q) => Some(*q),
                _ => None,
            };
            self.open(Win::AddUrl(AddUrl::new(prefill.unwrap_or_default(), queue)));
        }
    }

    pub(crate) fn open_batch(&mut self, links: Option<&str>) {
        let queue = self.default_batch_queue();
        if let Some(w) = self.find_win(|w| matches!(w, Win::Batch(_))) {
            if let (Win::Batch(b), Some(t)) = (&mut w.win, links) {
                b.source = Source::Pasted;
                b.pasted = t.trim().to_string();
            }
        } else {
            let b = match links {
                Some(t) => Batch::from_links(t, queue),
                None => Batch::new(queue),
            };
            self.open(Win::Batch(Box::new(b)));
        }
        if let Some(w) = self.find_win(|w| matches!(w, Win::Batch(_))) {
            let v = w.win.viewport();
            self.focus(v);
        }
    }

    /// The queue the user is looking at, else the main queue.
    pub(crate) fn default_batch_queue(&self) -> Option<QueueId> {
        match self.store.view() {
            View::Queue(q) => Some(*q),
            _ => self.store.queues.iter().find(|q| q.is_main()).map(|q| q.id),
        }
    }

    pub(crate) fn open_queues(&mut self, sel: Option<QueueId>) {
        let sel = sel.or_else(|| self.store.queues.first().map(|q| q.id));
        match self.find_win(|w| matches!(w, Win::Queues(_))) {
            Some(w) => {
                if let (Win::Queues(q), Some(s)) = (&mut w.win, sel) {
                    q.sel = Some(s);
                }
                let v = w.win.viewport();
                self.focus(v);
            }
            None => {
                self.open(Win::Queues(Box::new(QueuesWin::new(sel))));
            }
        }
    }

    /// Options, on `page` if given; it asks the host for what only it knows.
    pub(crate) fn open_options(&mut self, page: Option<usize>) {
        if let Some(w) = self.find_win(|w| matches!(w, Win::Options(_))) {
            if let (Win::Options(o), Some(p)) = (&mut w.win, page) {
                o.page = p;
            }
            let v = w.win.viewport();
            self.focus(v);
            return;
        }
        let dir = self
            .store
            .info
            .as_ref()
            .map(|i| i.default_dir.clone())
            .unwrap_or_default();
        let mut o = OptionsWin::new(dir, &self.store.categories);
        o.load(&self.store.settings);
        if let Some(p) = page {
            o.page = p;
        }
        let id = self.open(Win::Options(Box::new(o)));
        let from = super::From::Win(id);
        self.run_acts(
            from,
            vec![
                crate::win::Act::Send(ldm_ipc::api::BrowserReq::List.into()),
                crate::win::Act::Send(ldm_ipc::api::SettingsReq::Autostart.into()),
            ],
        );
    }

    /// Global shortcuts; the list's keys only when no text field has focus.
    pub(super) fn keyboard(&mut self, ctx: &egui::Context) {
        let typing = ctx.egui_wants_keyboard_input();
        // Dialogs are their own windows with their own keyboard; only when they're
        // embedded (no multi-window backend) do they share the main window's keys.
        let modal = self.any_dialog() && ctx.embed_viewports();
        let mut paste = None;
        ctx.input(|i| {
            for e in &i.events {
                if let egui::Event::Paste(t) = e
                    && !typing
                    && !modal
                {
                    paste = Some(t.trim().to_string());
                }
            }
        });
        if let Some(t) = paste
            && (t.starts_with("http://") || t.starts_with("https://"))
        {
            self.act(Action::AddUrl(Some(t)));
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::N)) {
            self.act(Action::Batch(None));
        }
        let cmd = |k: Key| ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, k));
        if cmd(Key::N) {
            self.act(Action::AddUrl(None));
        }
        if cmd(Key::F) {
            self.act(Action::FocusFilter { all: false });
        }
        if cmd(Key::Q) {
            self.act(Action::Quit);
        }
        if cmd(Key::B) {
            self.act(Action::ToggleSidebar);
        }
        if cmd(Key::Comma) {
            self.act(Action::Options);
        }
        if cmd(Key::Plus) || cmd(Key::Equals) {
            self.act(Action::Zoom(1));
        }
        if cmd(Key::Minus) {
            self.act(Action::Zoom(-1));
        }
        if cmd(Key::Num0) {
            self.act(Action::Zoom(0));
        }
        // An open menu owns the arrows, Enter and Escape.
        if !typing && !modal && !egui::Popup::is_any_open(ctx) {
            self.list_keys(ctx);
        }
    }

    /// Keys of the download list.
    fn list_keys(&mut self, ctx: &egui::Context) {
        let rows = num::f32_to_usize(self.list_viewport.1 / self.row_h());
        let page = isize::try_from(rows.saturating_sub(1).max(1)).unwrap_or(1);
        let cmd = |k: Key| ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, k));
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F3)) {
            self.act(Action::FocusFilter { all: true });
        }
        if cmd(Key::A) {
            self.act(Action::SelectAll);
        }
        let (shift, plain) = (Modifiers::SHIFT, Modifiers::NONE);
        for (k, d) in [
            (Key::ArrowDown, 1),
            (Key::ArrowUp, -1),
            (Key::PageDown, page),
            (Key::PageUp, -page),
            (Key::Home, isize::MIN / 2),
            (Key::End, isize::MAX / 2),
        ] {
            // Shift first: `consume_key` matches logically, so the plain variant
            // would also swallow Shift+key.
            if ctx.input_mut(|i| i.consume_key(shift, k)) {
                self.move_cursor(d, true);
            }
            if ctx.input_mut(|i| i.consume_key(plain, k)) {
                self.move_cursor(d, false);
            }
        }
        if ctx.input_mut(|i| i.consume_key(plain, Key::Space)) {
            if self.can_stop() && !self.can_resume() {
                self.act(Action::Stop);
            } else {
                self.act(Action::Resume);
            }
        }
        if ctx.input_mut(|i| i.consume_key(plain, Key::Delete)) {
            self.act(Action::Delete);
        }
        if ctx.input_mut(|i| i.consume_key(plain, Key::Enter))
            && let Some(id) = self.cursor
        {
            self.activate(id);
        }
        if !self.filter_text.is_empty() && ctx.input_mut(|i| i.consume_key(plain, Key::Escape)) {
            self.filter_text.clear();
            self.store.set_filter("", false);
        }
    }

    /// Double-click / Enter: open a finished file; otherwise its progress window.
    pub(crate) fn activate(&mut self, id: ItemId) {
        if let Some(a) = crate::win::activate(&self.store, id) {
            self.act(a);
        }
    }
}
