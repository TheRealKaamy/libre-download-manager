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
use rdm_ipc::api::{ApiError, ErrorCode, Event, EventMsg, ItemId, NoticeLevel, QueueId};
use rdm_sched::manager::Manager;
use serde::de::DeserializeOwned;
use tokio::sync::broadcast;
use url::Url;

use crate::host::HostConfig;

/// Settings key: download folder used when no category folder applies (overrides
/// [`HostConfig::default_dir`]).
pub const DEFAULT_DIR_KEY: &str = "downloads.default_dir";
/// Settings key: connections per download (1 to 32; site rules may lower it).
pub const MAX_CONNECTIONS_KEY: &str = "downloads.max_connections";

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

    /// A stored setting; `None` when unset or unreadable.
    pub(crate) async fn setting<T>(&self, key: &'static str) -> Option<T>
    where
        T: DeserializeOwned + Send + 'static,
    {
        self.call(move |c| c.setting::<T>(key)).await.ok().flatten()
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
        self.setting::<String>(DEFAULT_DIR_KEY)
            .await
            .filter(|d| !d.trim().is_empty())
            .map_or_else(|| self.cfg.default_dir.clone(), PathBuf::from)
    }

    /// Base policy with the user's settings applied.
    pub(crate) async fn policy(&self) -> Policy {
        let mut p = self.cfg.policy.clone();
        if let Some(n) = self.setting::<u32>(MAX_CONNECTIONS_KEY).await {
            p.max_connections = n.clamp(1, 32);
        }
        if let Some(on) = self.setting::<bool>(rdm_ipc::api::CHECKSUM_FILES_KEY).await {
            p.checksum_files = on;
        }
        p
    }
}
