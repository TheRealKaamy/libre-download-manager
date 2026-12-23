//! Windows other than the main one. Each is a component: a struct with its own
//! state, drawn by `show`, which reads what the app shares ([`Shared`]) and
//! changes nothing outside the window. Whatever else should happen, it returns as
//! [`Act`]s, which the app carries out after drawing. The answer to a request a
//! window sent comes back to that window's `on_reply`, with the request.
//!
//! Each window is its own OS window (see [`frame`]) with the title in the title
//! bar, the default button on Enter and Esc to cancel; no overlay over the main
//! window. Where the backend can't open windows (tests), egui embeds them in the
//! main window.
//!
//! The add flow (each step can be turned off in settings): Add URL, then the
//! probe, then File Info, then Start (the download window, then Download
//! complete) or Download later.

mod add_url;
pub(crate) mod batch;
mod complete;
mod confirm;
mod countdown;
mod duplicate;
mod file_info;
pub(crate) mod frame;
mod new_address;
pub(crate) mod options;
pub(crate) mod progress;
mod properties;
pub(crate) mod queues;
mod update;

pub use options::GraphicsInfo;
use std::time::Duration;

use egui::{Ui, ViewportId};
use ldm_ipc::api::{
    ApiError, ItemId, ItemReq, NoticeLevel, QueueId, QueuePatch, Reply, Request, SettingsPatch,
};

pub(crate) use add_url::{AddUrl, BrowserContext};
pub(crate) use complete::Complete;
pub(crate) use confirm::{Delete, Quit};
pub(crate) use countdown::Countdown;
pub(crate) use duplicate::Duplicate;
pub(crate) use file_info::FileInfo;
pub(crate) use frame::{Frames, Spec, WindowMode};
pub(crate) use new_address::NewAddress;
pub(crate) use properties::Properties;
pub(crate) use update::Update;

use crate::app::{Action, Density, Flow};
use crate::store::Store;
use crate::theme::UiFont;
use crate::win::batch::Batch;
use crate::win::options::OptionsWin;
use crate::win::progress::ProgressWin;
use crate::win::queues::QueuesWin;
pub(crate) use frame::close_requested;

/// A window other than the main one.
pub(crate) trait Window {
    /// What to draw this frame: title, size, key. `None`: nothing to show now.
    fn spec(&mut self, sh: &Shared) -> Option<Spec>;

    /// Draw the body. Changes nothing outside the window: returns what else
    /// should happen.
    fn show(&mut self, ui: &mut Ui, sh: &Shared) -> Vec<Act>;

    /// The answer to a request this window sent. By default a failure is
    /// reported and anything else needs nothing.
    fn on_reply(&mut self, req: &Request, r: Result<Reply, ApiError>) -> Vec<Act> {
        r.err().map(|e| failed(req, &e)).into_iter().collect()
    }
}

/// What windows may read.
pub(crate) struct Shared<'a> {
    pub store: &'a Store,
    pub now: &'a jiff::Zoned,
    pub density: Density,
    pub font: UiFont,
    pub graphics: Option<&'a crate::win::GraphicsInfo>,
}

impl Shared<'_> {
    /// Which windows the add flow shows.
    pub(crate) fn flow(&self) -> Flow {
        Flow::of(&self.store.settings)
    }

    /// The folder downloads go to when nothing else decides.
    pub(crate) fn default_dir(&self) -> String {
        self.store
            .info
            .as_ref()
            .map(|i| i.default_dir.clone())
            .unwrap_or_default()
    }
}

/// What a window asks the app to do.
#[derive(Debug)]
pub(crate) enum Act {
    /// Send a request; the answer comes back to the window's `on_reply`.
    Send(Request),
    /// Close this window.
    Close,
    /// Open another window.
    Open(Box<Win>),
    /// A command of the main window (open a file, show a download...).
    Do(Action),
    Notify(NoticeLevel, String),
    /// Change settings: shown at once, saved at once.
    Settings(SettingsPatch),
    /// The add flow added a download (or found it already in the list).
    Added {
        url: String,
        id: ItemId,
        start: bool,
    },
    /// The add flow stopped, with an error or because the user cancelled.
    AddStopped(Option<String>),
    /// Change a queue: shown at once, then sent.
    PatchQueue(QueueId, QueuePatch),
    /// Put a queue's downloads in this order: shown at once, then sent.
    Reorder(QueueId, Vec<ItemId>),
    /// Change a download's speed limit: shown at once, then sent.
    SpeedLimit(ItemId, Option<u64>),
    /// The user said yes to "Quit LDM?".
    QuitNow,
    /// The countdown was answered: run the action now (`true`) or cancel it.
    Countdown(bool),
    Theme(egui::ThemePreference),
    Font(UiFont),
    Density(Density),
    /// Bring this window forward and ask for the user's attention.
    Attention,
    /// Draw again after this long (animations, clocks).
    RepaintAfter(Duration),
    /// Read the download list again (a change was refused after being shown).
    Reload,
}

/// The usual answer to a failed request: say what failed, and why.
pub(crate) fn failed(req: &Request, e: &ApiError) -> Act {
    Act::Notify(NoticeLevel::Error, failure_message(req, e))
}

/// "Couldn't ...: why", or only why.
pub(crate) fn failure_message(req: &Request, e: &ApiError) -> String {
    match failure_text(req) {
        Some(what) => format!("{what}: {}", e.message),
        None => e.message.clone(),
    }
}

/// "Couldn't ..." for a request that failed.
pub(crate) fn failure_text(req: &Request) -> Option<&'static str> {
    use ldm_ipc::api::{AppReq, QueueReq};
    Some(match req {
        Request::Items(r) => match r {
            ItemReq::Start { .. } => "Couldn't resume",
            ItemReq::Pause { .. } | ItemReq::PauseAll => "Couldn't stop",
            ItemReq::Remove { .. } => "Couldn't remove",
            ItemReq::RemoveCompleted => "Couldn't remove finished downloads",
            ItemReq::SetSpeedLimit { .. } => "Couldn't set the speed limit",
            ItemReq::WatchDetail { .. } => "Couldn't read download details",
            _ => return None,
        },
        Request::Queues(r) => match r {
            QueueReq::Start { .. } => "Couldn't start the queue",
            QueueReq::Stop { .. } => "Couldn't stop the queue",
            QueueReq::MoveItems { to: None, .. } => "Couldn't remove from the queue",
            QueueReq::MoveItems { .. } => "Couldn't move to the queue",
            QueueReq::Create { .. } => "Couldn't create the queue",
            QueueReq::Update { patch, .. } if patch.name.is_some() => "Couldn't rename the queue",
            QueueReq::Update { .. } => "Couldn't change the queue",
            QueueReq::Delete { .. } => "Couldn't delete the queue",
            QueueReq::SetOrder { .. } => "Couldn't reorder the queue",
            QueueReq::SetCategory(_) => "Couldn't save the category",
            QueueReq::List => return None,
        },
        Request::App(r) => match r {
            AppReq::Quit => "Couldn't quit",
            AppReq::SetWhenDone { .. } => "Couldn't set that",
            AppReq::SetGroupAction { .. } => "Couldn't set the batch action",
            AppReq::CancelCountdown => "Couldn't cancel",
            AppReq::RunCountdownNow => "Couldn't do that",
            AppReq::SkipUpdate { .. } => "Couldn't skip that version",
            AppReq::InstallUpdate { .. } => "Couldn't update LDM",
            AppReq::CancelUpdate => "Couldn't cancel the update",
            _ => return None,
        },
        Request::Settings(ldm_ipc::api::SettingsReq::Update(_)) => "Couldn't save the setting",
        _ => return None,
    })
}

/// Double-click or Enter on a download: open a finished file, otherwise show
/// its download window.
pub(crate) fn activate(store: &Store, id: ItemId) -> Option<Action> {
    let it = store.items.get(&id)?;
    Some(if it.status == ldm_ipc::api::ItemStatus::Completed {
        Action::Open(id)
    } else {
        Action::ShowProgress(id)
    })
}

/// An open window, with the id its requests are answered by.
#[derive(Debug)]
pub(crate) struct Open {
    pub id: u64,
    pub win: Win,
}

/// Every kind of window.
#[derive(Debug)]
pub(crate) enum Win {
    AddUrl(AddUrl),
    FileInfo(Box<FileInfo>),
    Duplicate(Duplicate),
    Batch(Box<Batch>),
    Delete(Delete),
    Quit(Quit),
    Properties(Properties),
    NewAddress(NewAddress),
    Progress(Box<ProgressWin>),
    Complete(Complete),
    Queues(Box<QueuesWin>),
    Options(Box<OptionsWin>),
    Countdown(Countdown),
    Update(Update),
}

impl Win {
    /// The OS window it is drawn in; also how an open one is brought forward.
    pub(crate) fn viewport(&self) -> ViewportId {
        match self {
            Win::Progress(w) => frame::viewport_id(("progress", w.id)),
            Win::Complete(w) => frame::viewport_id(("complete", w.id)),
            w => frame::viewport_id(w.key()),
        }
    }

    /// The key of a window there is only one of.
    fn key(&self) -> &'static str {
        match self {
            Win::AddUrl(_) => add_url::KEY,
            Win::FileInfo(_) => file_info::KEY,
            Win::Duplicate(_) => duplicate::KEY,
            Win::Batch(_) => batch::KEY,
            Win::Delete(_) => confirm::DELETE_KEY,
            Win::Quit(_) => confirm::QUIT_KEY,
            Win::Properties(_) => properties::KEY,
            Win::NewAddress(_) => new_address::KEY,
            Win::Queues(_) => crate::win::queues::KEY,
            Win::Options(_) => crate::win::options::KEY,
            Win::Countdown(_) => countdown::KEY,
            Win::Update(_) => update::KEY,
            Win::Progress(_) | Win::Complete(_) => "",
        }
    }

    /// Drawing order, lowest first. Inline (renders), only the first is drawn.
    pub(crate) fn rank(&self) -> u8 {
        match self {
            Win::Duplicate(_) => 0,
            Win::Options(_) => 1,
            Win::Queues(_) => 2,
            Win::FileInfo(_) => 3,
            Win::AddUrl(_) => 4,
            Win::Batch(_) => 5,
            Win::Delete(_) => 6,
            Win::Properties(_) => 7,
            Win::Quit(_) => 8,
            Win::NewAddress(_) => 9,
            Win::Complete(_) => 10,
            Win::Progress(_) => 11,
            Win::Countdown(_) => 12,
            Win::Update(_) => 13,
        }
    }

    /// The same window: opening it again brings the open one forward.
    pub(crate) fn same(&self, other: &Win) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
            && self.viewport() == other.viewport()
    }

    /// The download it is about: it closes when the download goes away.
    pub(crate) fn item(&self) -> Option<ItemId> {
        match self {
            Win::Properties(w) => Some(w.id),
            Win::NewAddress(w) => Some(w.id),
            Win::Progress(w) => Some(w.id),
            Win::Complete(w) => Some(w.id),
            _ => None,
        }
    }

    /// Draw the window. Returns what it asks for.
    pub(crate) fn draw(
        &mut self,
        frames: &mut Frames,
        ctx: &egui::Context,
        inline: &mut Option<&mut Ui>,
        sh: &Shared,
    ) -> Vec<Act> {
        let Some(spec) = self.spec(sh) else {
            // A download window waits for its download (the add's answer can come
            // first); the others close when theirs is gone.
            return match self {
                Win::Progress(_) => Vec::new(),
                _ => vec![Act::Close],
            };
        };
        let mut acts = Vec::new();
        frames.show(ctx, inline, &spec, |ui| acts = self.show(ui, sh));
        acts
    }

    fn spec(&mut self, sh: &Shared) -> Option<Spec> {
        self.as_window().spec(sh)
    }

    pub(crate) fn show(&mut self, ui: &mut Ui, sh: &Shared) -> Vec<Act> {
        self.as_window().show(ui, sh)
    }

    /// The answer to a request this window sent.
    pub(crate) fn on_reply(&mut self, req: &Request, r: Result<Reply, ApiError>) -> Vec<Act> {
        self.as_window().on_reply(req, r)
    }

    fn as_window(&mut self) -> &mut dyn Window {
        match self {
            Win::AddUrl(w) => w,
            Win::FileInfo(w) => w.as_mut(),
            Win::Duplicate(w) => w,
            Win::Batch(w) => w.as_mut(),
            Win::Delete(w) => w,
            Win::Quit(w) => w,
            Win::Properties(w) => w,
            Win::NewAddress(w) => w,
            Win::Progress(w) => w.as_mut(),
            Win::Complete(w) => w,
            Win::Queues(w) => w.as_mut(),
            Win::Options(w) => w.as_mut(),
            Win::Countdown(w) => w,
            Win::Update(w) => w,
        }
    }

    /// The add flow stopped (`error`, or cancelled): the window that started it
    /// shows it. False if this isn't such a window.
    pub(crate) fn add_stopped(&mut self, error: Option<&str>) -> bool {
        match self {
            Win::FileInfo(w) => {
                w.stopped(error);
                true
            }
            Win::AddUrl(w) => {
                w.stopped(error);
                true
            }
            _ => false,
        }
    }

    /// Part of the add flow (closes once the download is added).
    pub(crate) fn in_add_flow(&self) -> bool {
        matches!(self, Win::AddUrl(_) | Win::FileInfo(_) | Win::Duplicate(_))
    }
}

/// An answer to a window of the add flow. `Err`: the add failed, with why;
/// the window shows it. Other requests that fail are reported as usual.
pub(crate) fn add_answer(req: &Request, r: Result<Reply, ApiError>) -> Result<Vec<Act>, String> {
    use ldm_ipc::api::AddOutcome;
    let Request::Items(ItemReq::Add(add)) = req else {
        return Ok(r.err().map(|e| failed(req, &e)).into_iter().collect());
    };
    match r {
        Ok(Reply::Added(AddOutcome::Added(id) | AddOutcome::Existing(id))) => {
            Ok(vec![Act::Added {
                url: add.url.clone(),
                id,
                start: add.start,
            }])
        }
        Ok(Reply::Added(AddOutcome::Duplicate {
            existing,
            path_exists,
        })) => Ok(vec![Act::Open(Box::new(Win::Duplicate(Duplicate::new(
            add.clone(),
            existing,
            path_exists,
        ))))]),
        Ok(_) => Ok(Vec::new()),
        Err(e) => Err(e.message),
    }
}
