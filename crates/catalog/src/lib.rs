//! SQLite catalog: the engine's journal (downloads, sources, segments), and the
//! download list, queues, categories, site rules and settings, with migrations.
//!
//! [`Catalog`] implements [`ldm_core::journal::Journal`]. The app reaches it through
//! [`Db`], which runs it on a thread of its own.
#![warn(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use ldm_core::alloc::SegSnap;
use ldm_core::journal::{Journal, JournalError, JournalRecord, RecordState, SourceRecord};
use ldm_core::proto::{DigestAlgo, DigestOrigin, ETag, ExpectedDigest, Identity};
use ldm_model::num;
use rusqlite::{Connection, OptionalExtension, params};

mod db;
pub mod queues;
pub mod rules;
mod schema;

pub use db::Db;
pub use schema::SCHEMA_VERSION;

/// Why the catalog couldn't be opened or used.
#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    /// The database failed.
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// The file was made by a newer LDM, with a schema this build doesn't know.
    #[error("catalog schema version {found} is newer than this build ({SCHEMA_VERSION})")]
    TooNew {
        /// The schema version found in the file.
        found: i64,
    },
    /// The catalog's folder couldn't be created.
    #[error("cannot create {path}: {source}")]
    Dir {
        /// The folder.
        path: PathBuf,
        /// What the system said.
        source: std::io::Error,
    },
}

/// The catalog database.
#[derive(Debug)]
pub struct Catalog {
    conn: Mutex<Connection>,
}

impl Catalog {
    /// Open (creating and migrating if needed) a catalog file.
    pub fn open(path: &Path) -> Result<Self, CatalogError> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|source| CatalogError::Dir {
                path: dir.to_path_buf(),
                source,
            })?;
        }
        Self::init(Connection::open(path)?)
    }

    /// A catalog that lives in memory only (tests, a throwaway host).
    pub fn open_in_memory() -> Result<Self, CatalogError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self, CatalogError> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        schema::migrate(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub(crate) fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, JournalError> {
        self.conn
            .lock()
            .map_err(|e| JournalError::Storage(e.to_string()))
    }
}

pub(crate) fn st(e: impl std::fmt::Display) -> JournalError {
    JournalError::Storage(e.to_string())
}

pub(crate) fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| num::u64_to_i64(d.as_secs()))
}

fn origin_str(o: DigestOrigin) -> &'static str {
    match o {
        DigestOrigin::User => "user",
        DigestOrigin::ReprDigest => "repr-digest",
        DigestOrigin::ContentDigest => "content-digest",
        DigestOrigin::Digest => "digest",
        DigestOrigin::GoogHash => "x-goog-hash",
        DigestOrigin::ContentMd5 => "content-md5",
        DigestOrigin::Sidecar => "checksum-file",
    }
}

fn parse_origin(s: &str) -> DigestOrigin {
    match s {
        "repr-digest" => DigestOrigin::ReprDigest,
        "content-digest" => DigestOrigin::ContentDigest,
        "digest" => DigestOrigin::Digest,
        "x-goog-hash" => DigestOrigin::GoogHash,
        "content-md5" => DigestOrigin::ContentMd5,
        "checksum-file" => DigestOrigin::Sidecar,
        _ => DigestOrigin::User,
    }
}

fn to_i64(v: u64) -> Result<i64, JournalError> {
    i64::try_from(v).map_err(|_| JournalError::Corrupt(format!("{v} exceeds i64")))
}

fn load_sources(conn: &Connection, id: i64) -> Result<Vec<SourceRecord>, JournalError> {
    let mut sources = Vec::new();
    let mut q = conn
        .prepare("SELECT original_url, final_url, headers_json FROM sources WHERE download_id = ?1 ORDER BY position")
        .map_err(st)?;
    let rows = q
        .query_map(params![id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(st)?;
    for row in rows {
        let (original_url, final_url, hj) = row.map_err(st)?;
        let headers: Vec<(String, String)> =
            serde_json::from_str(&hj).map_err(|e| JournalError::Corrupt(e.to_string()))?;
        sources.push(SourceRecord {
            original_url,
            final_url,
            headers,
        });
    }
    Ok(sources)
}

fn load_segments(conn: &Connection, id: i64) -> Result<Vec<SegSnap>, JournalError> {
    let mut segments = Vec::new();
    let mut q = conn
        .prepare("SELECT seg_start, seg_end, durable FROM segments WHERE download_id = ?1 ORDER BY seg_start")
        .map_err(st)?;
    let rows = q
        .query_map(params![id], |r| {
            Ok((
                num::i64_to_u64(r.get(0)?),
                num::i64_to_u64(r.get(1)?),
                num::i64_to_u64(r.get(2)?),
            ))
        })
        .map_err(st)?;
    for row in rows {
        let (a, b, d) = row.map_err(st)?;
        segments.push(SegSnap {
            start: a,
            end: b,
            mark: d,
        });
    }
    Ok(segments)
}

impl Journal for Catalog {
    fn load(&self, key: &str) -> Result<Option<JournalRecord>, JournalError> {
        let conn = self.lock()?;
        let row = conn
            .query_row(
                "SELECT id, state, part_path, dest_path, total_size, resumable, etag, etag_weak,
                        last_modified, content_type, content_encoding, cd_filename,
                        digest_algo, digest_expected, digest_origin, digest_actual
                 FROM downloads WHERE key = ?1",
                params![key],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                        r.get::<_, bool>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, Option<bool>>(7)?,
                        r.get::<_, Option<String>>(8)?,
                        r.get::<_, Option<String>>(9)?,
                        r.get::<_, Option<String>>(10)?,
                        r.get::<_, Option<String>>(11)?,
                        r.get::<_, Option<String>>(12)?,
                        r.get::<_, Option<Vec<u8>>>(13)?,
                        r.get::<_, Option<String>>(14)?,
                        r.get::<_, Option<Vec<u8>>>(15)?,
                    ))
                },
            )
            .optional()
            .map_err(st)?;
        let Some((
            id,
            state,
            part,
            dest,
            total,
            resumable,
            etag,
            weak,
            lm,
            ctype,
            cenc,
            cd,
            algo,
            dexp,
            dorig,
            dact,
        )) = row
        else {
            return Ok(None);
        };
        let state = RecordState::parse(&state)
            .ok_or_else(|| JournalError::Corrupt(format!("state {state:?}")))?;
        let etag = etag.map(|tag| ETag {
            weak: weak.unwrap_or(false),
            tag,
        });
        let expected_digest = match (algo.as_deref().and_then(DigestAlgo::parse), dexp) {
            (Some(algo), Some(value)) => Some(ExpectedDigest {
                algo,
                value,
                origin: parse_origin(dorig.as_deref().unwrap_or("user")),
            }),
            _ => None,
        };
        let sources = load_sources(&conn, id)?;
        let segments = load_segments(&conn, id)?;
        Ok(Some(JournalRecord {
            key: key.to_string(),
            state,
            sources,
            part_path: PathBuf::from(part),
            dest_path: PathBuf::from(dest),
            resumable,
            identity: Identity {
                total: total.map(num::i64_to_u64),
                etag,
                last_modified: lm,
                content_type: ctype,
                content_encoding: cenc,
                cd_filename: cd,
            },
            expected_digest,
            actual_sha256: dact,
            segments,
        }))
    }

    fn commit(&self, rec: &JournalRecord) -> Result<(), JournalError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(st)?;
        let total = rec.identity.total.map(to_i64).transpose()?;
        let (algo, dexp, dorig) = match &rec.expected_digest {
            Some(d) => (
                Some(d.algo.name()),
                Some(d.value.clone()),
                Some(origin_str(d.origin)),
            ),
            None => (None, None, None),
        };
        let id: i64 = tx
            .query_row(
                "INSERT INTO downloads (key, state, part_path, dest_path, total_size, resumable, etag, etag_weak,
                    last_modified, content_type, content_encoding, cd_filename, digest_algo, digest_expected,
                    digest_origin, digest_actual, bytes_durable, journal_gen, updated_unix)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,1,?18)
                 ON CONFLICT(key) DO UPDATE SET state=excluded.state, part_path=excluded.part_path,
                    dest_path=excluded.dest_path, total_size=excluded.total_size, resumable=excluded.resumable,
                    etag=excluded.etag, etag_weak=excluded.etag_weak, last_modified=excluded.last_modified,
                    content_type=excluded.content_type, content_encoding=excluded.content_encoding,
                    cd_filename=excluded.cd_filename, digest_algo=excluded.digest_algo,
                    digest_expected=excluded.digest_expected, digest_origin=excluded.digest_origin,
                    digest_actual=excluded.digest_actual, bytes_durable=excluded.bytes_durable,
                    journal_gen=downloads.journal_gen+1, updated_unix=excluded.updated_unix
                 RETURNING id",
                params![
                    rec.key,
                    rec.state.as_str(),
                    rec.part_path.to_string_lossy(),
                    rec.dest_path.to_string_lossy(),
                    total,
                    rec.resumable,
                    rec.identity.etag.as_ref().map(|e| e.tag.clone()),
                    rec.identity.etag.as_ref().map(|e| e.weak),
                    rec.identity.last_modified,
                    rec.identity.content_type,
                    rec.identity.content_encoding,
                    rec.identity.cd_filename,
                    algo,
                    dexp,
                    dorig,
                    rec.actual_sha256,
                    to_i64(rec.durable_bytes())?,
                    now_unix(),
                ],
                |r| r.get(0),
            )
            .map_err(st)?;
        tx.execute("DELETE FROM sources WHERE download_id = ?1", params![id])
            .map_err(st)?;
        for (pos, s) in rec.sources.iter().enumerate() {
            let hj = serde_json::to_string(&s.headers).map_err(st)?;
            tx.execute(
                "INSERT INTO sources (download_id, position, original_url, final_url, headers_json) VALUES (?1,?2,?3,?4,?5)",
                params![id, num::usize_to_i64(pos), s.original_url, s.final_url, hj],
            )
            .map_err(st)?;
        }
        tx.execute("DELETE FROM segments WHERE download_id = ?1", params![id])
            .map_err(st)?;
        {
            let mut ins = tx
                .prepare("INSERT INTO segments (download_id, seg_start, seg_end, durable) VALUES (?1,?2,?3,?4)")
                .map_err(st)?;
            for s in &rec.segments {
                ins.execute(params![
                    id,
                    to_i64(s.start)?,
                    to_i64(s.end)?,
                    to_i64(s.mark)?
                ])
                .map_err(st)?;
            }
        }
        tx.commit().map_err(st)
    }

    fn remove(&self, key: &str) -> Result<(), JournalError> {
        let conn = self.lock()?;
        conn.execute("DELETE FROM downloads WHERE key = ?1", params![key])
            .map_err(st)?;
        Ok(())
    }

    fn host_cap(&self, host: &str) -> Result<Option<u32>, JournalError> {
        let conn = self.lock()?;
        let cap: Option<i64> = conn
            .query_row(
                "SELECT host_cap FROM host_state WHERE host = ?1 AND cap_expires_at > ?2",
                params![host, now_unix()],
                |r| r.get(0),
            )
            .optional()
            .map_err(st)?
            .flatten();
        Ok(cap.and_then(|c| u32::try_from(c).ok()))
    }

    fn set_host_cap(&self, host: &str, cap: Option<u32>) -> Result<(), JournalError> {
        let conn = self.lock()?;
        match cap {
            Some(c) => conn.execute(
                "INSERT INTO host_state (host, host_cap, cap_expires_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(host) DO UPDATE SET host_cap = excluded.host_cap,
                     cap_expires_at = excluded.cap_expires_at",
                params![host, i64::from(c), now_unix() + HOST_CAP_TTL_SECS],
            ),
            None => conn.execute(
                "UPDATE host_state SET host_cap = NULL WHERE host = ?1",
                params![host],
            ),
        }
        .map_err(st)?;
        Ok(())
    }
}

/// How long a learned per-host connection cap is remembered.
const HOST_CAP_TTL_SECS: i64 = 7 * 24 * 3600;

#[cfg(test)]
mod tests {
    use super::*;

    fn rec() -> JournalRecord {
        JournalRecord {
            key: "k1".into(),
            state: RecordState::Downloading,
            sources: vec![SourceRecord {
                original_url: "http://a/x".into(),
                final_url: Some("http://b/x".into()),
                headers: vec![("Referer".into(), "http://a/".into())],
            }],
            part_path: "/tmp/x.ldm-part".into(),
            dest_path: "/tmp/x".into(),
            resumable: true,
            identity: Identity {
                total: Some(100),
                etag: ETag::parse("W/\"e\""),
                last_modified: Some("Mon, 01 Jan 2024 00:00:00 GMT".into()),
                content_type: Some("application/zip".into()),
                content_encoding: None,
                cd_filename: Some("x.zip".into()),
            },
            expected_digest: Some(ExpectedDigest {
                algo: DigestAlgo::Sha256,
                value: vec![1; 32],
                origin: DigestOrigin::ReprDigest,
            }),
            actual_sha256: None,
            segments: vec![
                SegSnap {
                    start: 0,
                    end: 50,
                    mark: 50,
                },
                SegSnap {
                    start: 50,
                    end: 100,
                    mark: 70,
                },
            ],
        }
    }

    #[test]
    fn roundtrip_and_update() {
        let c = Catalog::open_in_memory().unwrap();
        assert!(c.load("k1").unwrap().is_none());
        let mut r = rec();
        c.commit(&r).unwrap();
        assert_eq!(c.load("k1").unwrap().unwrap(), r);
        r.state = RecordState::Paused;
        r.segments = vec![SegSnap {
            start: 0,
            end: 100,
            mark: 90,
        }];
        c.commit(&r).unwrap();
        assert_eq!(c.load("k1").unwrap().unwrap(), r);
        c.remove("k1").unwrap();
        assert!(c.load("k1").unwrap().is_none());
    }

    #[test]
    fn host_caps() {
        let c = Catalog::open_in_memory().unwrap();
        assert_eq!(c.host_cap("h:443").unwrap(), None);
        c.set_host_cap("h:443", Some(3)).unwrap();
        assert_eq!(c.host_cap("h:443").unwrap(), Some(3));
        c.set_host_cap("h:443", Some(5)).unwrap();
        assert_eq!(c.host_cap("h:443").unwrap(), Some(5));
        c.set_host_cap("h:443", None).unwrap();
        assert_eq!(c.host_cap("h:443").unwrap(), None);
    }

    #[test]
    fn persists_across_reopen() {
        let p = std::env::temp_dir().join(format!("ldm-catalog-test-{}.db", std::process::id()));
        ldm_core::storage::remove_tree_within(&p, &std::env::temp_dir(), "ldm-catalog-test-")
            .unwrap();
        {
            let c = Catalog::open(&p).unwrap();
            c.commit(&rec()).unwrap();
        }
        let c = Catalog::open(&p).unwrap();
        assert_eq!(c.load("k1").unwrap().unwrap().durable_bytes(), 70);
        drop(c);
        for suffix in ["", "-wal", "-shm"] {
            let f = PathBuf::from(format!("{}{suffix}", p.display()));
            ldm_core::storage::remove_tree_within(&f, &std::env::temp_dir(), "ldm-catalog-test-")
                .unwrap();
        }
    }
}
