//! Journal interface: what the engine saves so a download can resume after a
//! crash. The SQLite implementation lives in
//! `rdm-catalog`; [`MemJournal`] is for tests.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::alloc::SegSnap;
use crate::proto::{ETag, ExpectedDigest, Identity};

/// Persisted lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordState {
    Downloading,
    Paused,
    /// Committed before the rename; carries `dest_path`.
    Finalizing,
    Completed,
    Failed,
}

impl RecordState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Downloading => "downloading",
            Self::Paused => "paused",
            Self::Finalizing => "finalizing",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "downloading" => Self::Downloading,
            "paused" => Self::Paused,
            "finalizing" => Self::Finalizing,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            _ => return None,
        })
    }
}

/// One source. Downloads use a single source today; the record can hold more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRecord {
    pub original_url: String,
    pub final_url: Option<String>,
    /// Headers sent with every request (Referer, Cookie, User-Agent and so on).
    pub headers: Vec<(String, String)>,
}

/// Everything needed to resume a download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalRecord {
    /// Caller-chosen stable key (the host uses the download id; the CLI derives one).
    pub key: String,
    pub state: RecordState,
    pub sources: Vec<SourceRecord>,
    pub part_path: PathBuf,
    pub dest_path: PathBuf,
    pub resumable: bool,
    pub identity: Identity,
    pub expected_digest: Option<ExpectedDigest>,
    pub actual_sha256: Option<Vec<u8>>,
    /// Durable facts only: `mark` = durable offset.
    pub segments: Vec<SegSnap>,
}

impl JournalRecord {
    pub fn durable_bytes(&self) -> u64 {
        self.segments.iter().map(|s| s.mark - s.start).sum()
    }

    pub fn strong_etag(&self) -> Option<&ETag> {
        self.identity.strong_etag()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("journal storage: {0}")]
    Storage(String),
    #[error("journal record is corrupt: {0}")]
    Corrupt(String),
}

/// Atomic, durable persistence of [`JournalRecord`]s. `commit` must be atomic and
/// durable when it returns. Calls are blocking; the engine
/// runs them on the blocking pool.
pub trait Journal: Send + Sync + 'static {
    fn load(&self, key: &str) -> Result<Option<JournalRecord>, JournalError>;
    fn commit(&self, rec: &JournalRecord) -> Result<(), JournalError>;
    fn remove(&self, key: &str) -> Result<(), JournalError>;

    /// Connection cap learned for a host (`host:port`), if still valid.
    fn host_cap(&self, _host: &str) -> Result<Option<u32>, JournalError> {
        Ok(None)
    }

    /// Remember (`Some`) or forget (`None`) a host's connection cap.
    fn set_host_cap(&self, _host: &str, _cap: Option<u32>) -> Result<(), JournalError> {
        Ok(())
    }
}

/// In-memory journal for tests.
#[derive(Debug, Default)]
pub struct MemJournal {
    recs: Mutex<HashMap<String, JournalRecord>>,
    hosts: Mutex<HashMap<String, u32>>,
}

impl Journal for MemJournal {
    fn load(&self, key: &str) -> Result<Option<JournalRecord>, JournalError> {
        let g = self
            .recs
            .lock()
            .map_err(|e| JournalError::Storage(e.to_string()))?;
        Ok(g.get(key).cloned())
    }

    fn commit(&self, rec: &JournalRecord) -> Result<(), JournalError> {
        let mut g = self
            .recs
            .lock()
            .map_err(|e| JournalError::Storage(e.to_string()))?;
        g.insert(rec.key.clone(), rec.clone());
        Ok(())
    }

    fn remove(&self, key: &str) -> Result<(), JournalError> {
        let mut g = self
            .recs
            .lock()
            .map_err(|e| JournalError::Storage(e.to_string()))?;
        g.remove(key);
        Ok(())
    }

    fn host_cap(&self, host: &str) -> Result<Option<u32>, JournalError> {
        let g = self
            .hosts
            .lock()
            .map_err(|e| JournalError::Storage(e.to_string()))?;
        Ok(g.get(host).copied())
    }

    fn set_host_cap(&self, host: &str, cap: Option<u32>) -> Result<(), JournalError> {
        let mut g = self
            .hosts
            .lock()
            .map_err(|e| JournalError::Storage(e.to_string()))?;
        match cap {
            Some(c) => g.insert(host.to_string(), c),
            None => g.remove(host),
        };
        Ok(())
    }
}
