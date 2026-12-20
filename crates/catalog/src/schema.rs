//! The catalog's tables and how older files are brought up to date.
//!
//! The schema version is SQLite's `PRAGMA user_version`. Each entry of
//! [`MIGRATIONS`] takes a file one version further, in its own transaction.
//! An entry is never changed once a version that ran it has been released: a
//! change is a new entry. So applying the first N entries builds exactly the
//! schema that a version at schema N created, which is what the tests use.
//!
//! Released versions and their schema: 0.1 and 0.2 at 4, 0.3.0 at 5, 0.3.1 at
//! 6, 0.4.0 and later at 7.

use rdm_model::num;
use rusqlite::Connection;

use crate::CatalogError;

/// Current schema version (`PRAGMA user_version`).
pub const SCHEMA_VERSION: i64 = 7;

const MIGRATIONS: &[&str] = &[
    // v1
    r"
    CREATE TABLE downloads (
      id               INTEGER PRIMARY KEY,
      key              TEXT    NOT NULL UNIQUE,
      state            TEXT    NOT NULL,
      part_path        TEXT    NOT NULL,
      dest_path        TEXT    NOT NULL,
      total_size       INTEGER,
      resumable        INTEGER NOT NULL,
      etag             TEXT,
      etag_weak        INTEGER,
      last_modified    TEXT,
      content_type     TEXT,
      content_encoding TEXT,
      cd_filename      TEXT,
      digest_algo      TEXT,
      digest_expected  BLOB,
      digest_origin    TEXT,
      digest_actual    BLOB,
      bytes_durable    INTEGER NOT NULL DEFAULT 0,
      journal_gen      INTEGER NOT NULL DEFAULT 0,
      updated_unix     INTEGER NOT NULL
    );
    CREATE TABLE sources (
      download_id  INTEGER NOT NULL REFERENCES downloads(id) ON DELETE CASCADE,
      position     INTEGER NOT NULL,
      original_url TEXT    NOT NULL,
      final_url    TEXT,
      headers_json TEXT    NOT NULL,
      PRIMARY KEY (download_id, position)
    ) WITHOUT ROWID;
    CREATE TABLE segments (
      download_id INTEGER NOT NULL REFERENCES downloads(id) ON DELETE CASCADE,
      seg_start   INTEGER NOT NULL,
      seg_end     INTEGER NOT NULL,
      durable     INTEGER NOT NULL,
      PRIMARY KEY (download_id, seg_start)
    ) WITHOUT ROWID;
    CREATE TABLE host_state (
      host            TEXT PRIMARY KEY,
      host_cap        INTEGER,
      cap_expires_at  INTEGER,
      latency_ms_ewma REAL
    );
    ",
    // v2 (additive): the downloads the user sees, queues, categories, site rules,
    // settings.
    r"
    CREATE TABLE items (
      id            INTEGER PRIMARY KEY,
      key           TEXT    NOT NULL UNIQUE,     -- journal key (downloads.key)
      url           TEXT    NOT NULL,
      dest_dir      TEXT    NOT NULL,
      file_name     TEXT,
      headers_json  TEXT    NOT NULL DEFAULT '[]',
      description   TEXT,
      category      TEXT,
      status        TEXT    NOT NULL DEFAULT 'queued',
      added_unix    INTEGER NOT NULL,
      last_try_unix INTEGER,
      last_error    TEXT
    );
    CREATE TABLE queues (
      id           INTEGER PRIMARY KEY,
      name         TEXT    NOT NULL UNIQUE,
      kind         TEXT    NOT NULL,             -- download / sync
      builtin      INTEGER NOT NULL DEFAULT 0,
      max_parallel INTEGER NOT NULL DEFAULT 4,
      retry_cap    INTEGER,
      schedule_json TEXT,
      actions_json TEXT    NOT NULL DEFAULT '[]'
    );
    CREATE TABLE queue_items (
      queue_id INTEGER NOT NULL REFERENCES queues(id) ON DELETE CASCADE,
      item_id  INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
      position INTEGER NOT NULL,
      PRIMARY KEY (queue_id, item_id)
    ) WITHOUT ROWID;
    CREATE TABLE categories (
      name       TEXT PRIMARY KEY,
      extensions TEXT NOT NULL,                  -- space-separated, lower case
      folder     TEXT,
      position   INTEGER NOT NULL
    );
    CREATE TABLE rules (
      id           INTEGER PRIMARY KEY,
      position     INTEGER NOT NULL,
      enabled      INTEGER NOT NULL DEFAULT 1,
      name         TEXT,
      match_json   TEXT NOT NULL,
      actions_json TEXT NOT NULL
    );
    CREATE TABLE settings (key TEXT PRIMARY KEY, value_json TEXT NOT NULL);
    INSERT INTO queues (name, kind, builtin) VALUES ('main', 'download', 1), ('sync', 'sync', 1);
    INSERT INTO categories (name, extensions, position) VALUES
      ('Compressed', 'zip rar 7z gz bz2 xz zst tar tgz iso', 0),
      ('Documents', 'pdf doc docx xls xlsx ppt pptx odt ods odp txt rtf epub', 1),
      ('Music', 'mp3 flac wav ogg oga m4a aac opus wma', 2),
      ('Video', 'mp4 mkv avi mov webm m4v wmv flv mpg mpeg ts', 3),
      ('Programs', 'exe msi deb rpm appimage dmg pkg apk flatpak snap', 4);
    ",
    // v3 (additive): the user chose "Overwrite" for a duplicate.
    r"
    ALTER TABLE items ADD COLUMN overwrite INTEGER NOT NULL DEFAULT 0;
    ",
    // v4 (additive): per-download speed limit in bytes/s; NULL means none.
    r"
    ALTER TABLE items ADD COLUMN speed_limit INTEGER;
    ",
    // v5 (additive): a checksum the user pasted ("sha-256:<hex>", also md5,
    // sha-1, sha-512) and whether the finished file matched it (NULL: not checked).
    r"
    ALTER TABLE items ADD COLUMN checksum TEXT;
    ALTER TABLE items ADD COLUMN verified INTEGER;
    ",
    // v6 (additive): a batch's "when every part is done" action, kept
    // across restarts. `action_json` is rdm-ipc's GroupAction; position 0 is the
    // first file. Removing an item drops its membership.
    r"
    CREATE TABLE batches (
      id          INTEGER PRIMARY KEY,
      action_json TEXT    NOT NULL,
      added_unix  INTEGER NOT NULL
    );
    CREATE TABLE batch_items (
      batch_id INTEGER NOT NULL REFERENCES batches(id) ON DELETE CASCADE,
      item_id  INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
      position INTEGER NOT NULL,
      PRIMARY KEY (batch_id, item_id)
    ) WITHOUT ROWID;
    CREATE INDEX batch_items_item ON batch_items(item_id);
    ",
    // v7 (additive): where an item's checksum came from. NULL: the user typed or
    // pasted it; "server": the server's headers; "checksum-file": a checksum file
    // next to the download. Server checksums are stored once the file matched them.
    r"
    ALTER TABLE items ADD COLUMN checksum_source TEXT;
    ",
];

/// Bring `conn` up to [`SCHEMA_VERSION`]. A file from a newer version is
/// refused, untouched.
pub(crate) fn migrate(conn: &Connection) -> Result<(), CatalogError> {
    let found: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if found > SCHEMA_VERSION {
        return Err(CatalogError::TooNew { found });
    }
    let done = usize::try_from(found).unwrap_or(0);
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(done) {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", num::usize_to_i64(i + 1))?;
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
