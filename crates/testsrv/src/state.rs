//! Shared server state: per-key versions, scripts, stats, signed tokens, edges.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::faults::Script;

/// Per-edge behavior (an edge = one HTTP listener sharing the resource registry).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EdgeConfig {
    /// Appended to `ETags` served by this edge (same bytes, different validator).
    pub etag_salt: String,
    /// Added to the content version on this edge (stale or different content).
    pub version_offset: u64,
    /// Overrides the per-connection rate on this edge (bytes/s).
    pub rate_override: Option<u64>,
    /// Added before response headers.
    pub extra_latency_ms: u64,
    /// Accept, then close immediately.
    pub down: bool,
}

/// One logged request.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReqLog {
    /// 1-based request number for the key.
    pub n: u64,
    pub conn_id: u64,
    pub edge: usize,
    pub tls: bool,
    pub http_version: String,
    pub method: String,
    pub range: Option<String>,
    pub if_range: Option<String>,
    pub accept_encoding: Option<String>,
    pub status: u16,
    /// Inclusive byte range served in the body, if any.
    pub served: Option<(u64, u64)>,
    pub bytes_sent: u64,
}

/// Counters for one key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KeyStats {
    pub requests: u64,
    /// Distinct TCP connections that carried requests for this key.
    pub connections: u64,
    pub peak_active: u32,
    pub active: u32,
    pub bytes_sent: u64,
    pub version: u64,
    pub statuses: BTreeMap<u16, u64>,
    /// Requests refused because their signed token had expired.
    pub expired: u64,
    pub log: Vec<ReqLog>,
}

/// Whole-server counters.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GlobalStats {
    pub tcp_accepts_per_edge: Vec<u64>,
    pub tls_accepts: u64,
    pub tls_handshakes_ok: u64,
    pub ftp_accepts: u64,
    pub ftp_rejected: u64,
}

#[derive(Debug, Default)]
pub(crate) struct KeyState {
    pub version: u64,
    pub script: Script,
    pub requests: u64,
    pub conn_ids: BTreeSet<u64>,
    pub active: u32,
    pub peak_active: u32,
    pub bytes_sent: u64,
    pub statuses: BTreeMap<u16, u64>,
    pub expired: u64,
    pub log: Vec<ReqLog>,
    pub agg: Option<Arc<AggBucket>>,
}

#[derive(Debug)]
pub(crate) struct Token {
    pub expires: Option<Instant>,
    pub uses_left: Option<u64>,
}

#[derive(Debug, Default)]
pub(crate) struct Inner {
    pub keys: HashMap<String, KeyState>,
    pub edges: Vec<EdgeConfig>,
    pub tls_delay_ms: u64,
    pub tokens: HashMap<String, Token>,
    pub token_seq: u64,
    pub digests: HashMap<(u64, u64, u64), [u8; 32]>,
    pub global: GlobalStats,
    pub ftp_active: u32,
    /// Fixed files served at `/blob/NAME`.
    pub blobs: HashMap<String, Vec<u8>>,
}

/// FTP server options fixed at start.
#[derive(Debug, Clone, Default)]
pub struct FtpOptions {
    /// Reply 421 at greeting when this many control connections are open.
    pub max_conns: Option<u32>,
    /// Reply 502 to `REST`.
    pub no_rest: bool,
    /// Require this user/password (any accepted when `None`).
    pub credentials: Option<(String, String)>,
}

/// Shared, cheaply clonable server state.
#[derive(Debug)]
pub struct State {
    inner: Mutex<Inner>,
    conn_seq: AtomicU64,
    pub(crate) ftp: FtpOptions,
}

impl State {
    pub(crate) fn new(edges: usize, ftp: FtpOptions) -> Arc<Self> {
        let inner = Inner {
            edges: vec![EdgeConfig::default(); edges.max(1)],
            global: GlobalStats {
                tcp_accepts_per_edge: vec![0; edges.max(1)],
                ..GlobalStats::default()
            },
            ..Inner::default()
        };
        Arc::new(Self {
            inner: Mutex::new(inner),
            conn_seq: AtomicU64::new(1),
            ftp,
        })
    }

    /// Lock the state. A panic while holding the lock would only happen in a test
    /// that is already failing, so recover from poisoning instead of propagating it.
    pub(crate) fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn next_conn_id(&self) -> u64 {
        self.conn_seq.fetch_add(1, Ordering::Relaxed)
    }

    pub fn stats(&self, key: &str) -> KeyStats {
        let g = self.lock();
        g.keys.get(key).map(KeyState::snapshot).unwrap_or_default()
    }

    pub fn all_stats(&self) -> BTreeMap<String, KeyStats> {
        let g = self.lock();
        g.keys
            .iter()
            .map(|(k, v)| (k.clone(), v.snapshot()))
            .collect()
    }

    pub fn global_stats(&self) -> GlobalStats {
        self.lock().global.clone()
    }

    pub fn set_script(&self, key: &str, script: Script) {
        self.lock().keys.entry(key.to_string()).or_default().script = script;
    }

    /// Serve `bytes` at `/blob/NAME` (`None` removes it).
    pub fn set_blob(&self, name: &str, bytes: Option<Vec<u8>>) {
        let mut g = self.lock();
        match bytes {
            Some(b) => g.blobs.insert(name.to_string(), b),
            None => g.blobs.remove(name),
        };
    }

    pub(crate) fn blob(&self, name: &str) -> Option<Vec<u8>> {
        self.lock().blobs.get(name).cloned()
    }

    pub fn bump(&self, key: &str) -> u64 {
        let mut g = self.lock();
        let ks = g.keys.entry(key.to_string()).or_default();
        ks.version += 1;
        ks.version
    }

    pub fn version(&self, key: &str) -> u64 {
        self.lock().keys.get(key).map_or(0, |k| k.version)
    }

    pub fn set_edge(&self, edge: usize, cfg: EdgeConfig) -> bool {
        let mut g = self.lock();
        match g.edges.get_mut(edge) {
            Some(e) => {
                *e = cfg;
                true
            }
            None => false,
        }
    }

    pub fn edge(&self, edge: usize) -> EdgeConfig {
        self.lock().edges.get(edge).cloned().unwrap_or_default()
    }

    pub fn set_tls_handshake_delay(&self, ms: u64) {
        self.lock().tls_delay_ms = ms;
    }

    pub fn expire_all_tokens(&self) {
        self.lock().tokens.clear();
    }

    /// Clear stats, scripts, versions and tokens (edge configs are kept).
    /// Drop everything about one key (stats, request log, script, version).
    pub fn forget(&self, key: &str) {
        self.lock().keys.remove(key);
    }

    pub fn reset(&self) {
        let mut g = self.lock();
        g.keys.clear();
        g.tokens.clear();
        let n = g.edges.len();
        g.global = GlobalStats {
            tcp_accepts_per_edge: vec![0; n],
            ..GlobalStats::default()
        };
    }

    /// SHA-256 of a resource, cached.
    pub(crate) fn digest(&self, size: u64, seed: u64, version: u64) -> [u8; 32] {
        if let Some(d) = self.lock().digests.get(&(size, seed, version)) {
            return *d;
        }
        let d = crate::content::sha256(size, seed, version);
        self.lock().digests.insert((size, seed, version), d);
        d
    }
}

impl KeyState {
    fn snapshot(&self) -> KeyStats {
        KeyStats {
            requests: self.requests,
            connections: self.conn_ids.len() as u64,
            peak_active: self.peak_active,
            active: self.active,
            bytes_sent: self.bytes_sent,
            version: self.version,
            statuses: self.statuses.clone(),
            expired: self.expired,
            log: self.log.clone(),
        }
    }
}

/// Decrements the key's active count when the response body is finished or dropped.
#[derive(Debug)]
pub(crate) struct ActiveGuard {
    pub state: Arc<State>,
    pub key: String,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let mut g = self.state.lock();
        if let Some(ks) = g.keys.get_mut(&self.key) {
            ks.active = ks.active.saturating_sub(1);
        }
    }
}

/// Aggregate throttle shared by all responses of a key: a virtual-time leaky bucket.
/// Each reservation of `n` bytes is scheduled after the previous one, so concurrent
/// senders share the rate fairly in FIFO order.
#[derive(Debug)]
pub(crate) struct AggBucket {
    rate: u64,
    next: Mutex<Instant>,
}

impl AggBucket {
    pub fn new(rate: u64) -> Self {
        Self {
            rate: rate.max(1),
            next: Mutex::new(Instant::now()),
        }
    }

    pub fn rate(&self) -> u64 {
        self.rate
    }

    /// Returns the instant at which `n` bytes may be sent.
    pub fn reserve(&self, n: u64) -> Instant {
        let mut next = self
            .next
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        let start = (*next).max(now);
        *next = start + Duration::from_secs_f64(n as f64 / self.rate as f64);
        start
    }
}
