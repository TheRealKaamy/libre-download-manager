//! What every service shares: the catalog thread, the download manager, the
//! configuration and the event stream. It also holds the steps nearly every
//! request repeats: calling the catalog with its error mapped once, looking up
//! a download or queue with "not found" built in, and sending events.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rdm_catalog::Catalog;
use rdm_catalog::Db;
use rdm_catalog::queues::{Item, QueueRow};
use rdm_core::download::Policy;
use rdm_core::journal::JournalError;
use rdm_ipc::api::{ApiError, ErrorCode, Event, EventMsg, ItemId, NoticeLevel, QueueId, Settings};
use rdm_model::settings::MAX_PARALLEL;
use rdm_sched::manager::Manager;
use tokio::sync::broadcast;
use tracing::warn;
use url::Url;

use crate::host::HostConfig;

pub(crate) type ApiResult<T> = Result<T, ApiError>;

pub(crate) fn err(code: ErrorCode, m: impl Into<String>) -> ApiError {
    ApiError::new(code, m)
}

pub(crate) fn internal(e: impl std::fmt::Display) -> ApiError {
    err(ErrorCode::Internal, e.to_string())
}

fn not_found(what: &str, id: impl std::fmt::Display) -> ApiError {
    err(ErrorCode::NotFound, format!("no {what} with id {id}"))
}

/// A web address the user gave: trimmed, parsed, and only http or https.
pub(crate) fn parse_url(s: &str) -> ApiResult<Url> {
    let url = Url::parse(s.trim()).map_err(|e| {
        err(
            ErrorCode::InvalidRequest,
            format!("not a valid address: {e}"),
        )
    })?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(err(
            ErrorCode::InvalidRequest,
            format!("{}: addresses aren't supported yet", url.scheme()),
        ));
    }
    Ok(url)
}

pub(crate) struct Ctx {
    pub(crate) db: Db,
    pub(crate) manager: Arc<Manager>,
    pub(crate) cfg: HostConfig,
    seq: AtomicU64,
    events: broadcast::Sender<EventMsg>,
}

impl Ctx {
    pub(crate) fn new(db: Db, manager: Arc<Manager>, cfg: HostConfig) -> Self {
        Self {
            db,
            manager,
            cfg,
            seq: AtomicU64::new(0),
            events: broadcast::channel(1024).0,
        }
    }

    /// Run `f` on the catalog thread. A catalog error is an internal error.
    pub(crate) async fn call<T, F>(&self, f: F) -> ApiResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Catalog) -> Result<T, JournalError> + Send + 'static,
    {
        self.db.call(f).await.map_err(internal)
    }

    pub(crate) async fn item(&self, id: ItemId) -> ApiResult<Item> {
        self.call(move |c| c.item(id))
            .await?
            .ok_or_else(|| not_found("download", id))
    }

    pub(crate) async fn queue_row(&self, id: QueueId) -> ApiResult<QueueRow> {
        self.call(move |c| Ok(c.queues()?.into_iter().find(|q| q.id == id)))
            .await?
            .ok_or_else(|| not_found("queue", id))
    }

    /// The user's settings (the defaults if the catalog can't be read).
    pub(crate) async fn settings(&self) -> Settings {
        match self.call(Catalog::settings).await {
            Ok(s) => s,
            Err(e) => {
                warn!(%e, "could not read the settings; using the defaults");
                Settings::default()
            }
        }
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<EventMsg> {
        self.events.subscribe()
    }

    /// The number of the last event sent.
    pub(crate) fn seq(&self) -> u64 {
        self.seq.load(Ordering::SeqCst)
    }

    pub(crate) fn emit(&self, event: Event) {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.events.send(EventMsg { seq, event });
    }

    pub(crate) fn notice(&self, level: NoticeLevel, text: String, item: Option<ItemId>) {
        self.emit(Event::Notice { level, text, item });
    }

    /// The download folder setting, else the configured one.
    pub(crate) async fn default_dir(&self) -> PathBuf {
        let dir = self.settings().await.default_dir;
        if dir.trim().is_empty() {
            self.cfg.default_dir.clone()
        } else {
            PathBuf::from(dir.trim())
        }
    }

    /// Base policy with the user's settings applied.
    pub(crate) async fn policy(&self) -> Policy {
        let s = self.settings().await;
        Policy {
            max_connections: s.max_connections.clamp(1, MAX_PARALLEL),
            checksum_files: s.checksum_files,
            ..self.cfg.policy.clone()
        }
    }
}
