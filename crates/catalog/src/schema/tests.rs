//! Every older catalog file opens in this version with its data intact.
//!
//! For each schema version, a file is built the way a version at that schema
//! built it (the first N migrations; they never change once released), filled
//! with rows in the forms such a version wrote them, and opened with
//! [`Catalog::open`]. The rows must read back through today's API.

use std::path::PathBuf;

use ldm_core::journal::{Journal, RecordState};
use ldm_model::schedule::Schedule;
use ldm_model::settings::Quota;
use ldm_model::{ChecksumSource, CompletionAction, ItemId, ItemStatus};
use ldm_testkit::TmpDir;
use rusqlite::Connection;

use super::{MIGRATIONS, SCHEMA_VERSION};
use crate::{Catalog, CatalogError};

/// The engine's journal and the host's rate memory (schema 1 on).
const V1_ROWS: &str = r#"
INSERT INTO downloads (id, key, state, part_path, dest_path, total_size, resumable, etag,
  etag_weak, last_modified, content_type, bytes_durable, journal_gen, updated_unix)
VALUES (1, 'host|18f0a-0', 'paused', '/d/a.bin.ldm-part', '/d/a.bin', 1000, 1, '"abc"', 0,
  'Wed, 21 Oct 2015 07:28:00 GMT', 'application/octet-stream', 400, 3, 1700000000);
INSERT INTO sources VALUES
  (1, 0, 'http://example.test/a.bin', 'http://cdn.example.test/a.bin',
   '[["Referer","http://example.test/"]]');
INSERT INTO segments VALUES (1, 0, 500, 300), (1, 500, 1000, 600);
INSERT INTO host_state VALUES ('example.test', 2, 4102444800, 12.5);
"#;

/// The download list, a queue with a schedule and an action, settings
/// (schema 2 on). `quota_window` is state 0.1 kept with the settings; later
/// versions ignore it.
const V2_ROWS: &str = r#"
INSERT INTO items (id, key, url, dest_dir, file_name, headers_json, description, category,
  status, added_unix, last_try_unix, last_error)
VALUES (1, 'host|18f0a-0', 'http://example.test/a.bin', '/d', 'a.bin',
  '[["Referer","http://example.test/"]]', 'a note', 'Compressed', 'paused', 1700000000,
  1700000050, 'connection reset');
INSERT INTO items (id, key, url, dest_dir, status, added_unix)
VALUES (2, 'host|18f0a-1', 'http://example.test/b.iso', '/d', 'completed', 1700000100);
INSERT INTO queues (name, kind, max_parallel, retry_cap, schedule_json, actions_json)
VALUES ('nightly', 'download', 2, 5,
  '{"start":["09:00:00",{"weekdays":32}],"stop":"17:00:00","sync_every":"PT15M"}',
  '[{"kind":"exit_app"}]');
INSERT INTO queue_items VALUES
  ((SELECT id FROM queues WHERE name = 'main'), 1, 0),
  ((SELECT id FROM queues WHERE name = 'nightly'), 2, 0);
UPDATE categories SET folder = '/d/zips' WHERE name = 'Compressed';
INSERT INTO settings VALUES
  ('downloads.max_total', '3'),
  ('ui.theme', '"dark"'),
  ('quota', '{"limit_bytes":1000000,"window_secs":3600}'),
  ('quota_window', '{"used":[[1700000000,500]]}');
"#;

/// What each later schema added, in the forms those versions wrote.
const LATER_ROWS: [&str; 5] = [
    // 3: "Overwrite" chosen for a duplicate.
    "UPDATE items SET overwrite = 1 WHERE id = 1;",
    // 4: a per-download speed limit.
    "UPDATE items SET speed_limit = 50000 WHERE id = 1;",
    // 5: a pasted checksum, and that the file matched it.
    "UPDATE items SET checksum = 'sha-256:00ff', verified = 1 WHERE id = 2;",
    // 6: a batch with an action for when both parts are done.
    r#"INSERT INTO batches VALUES (1, '{"kind":"open_folder"}', 1700000200);
       INSERT INTO batch_items VALUES (1, 1, 0), (1, 2, 1);"#,
    // 7: the checksum came from the server.
    "UPDATE items SET checksum_source = 'server' WHERE id = 2;",
];

/// A catalog file as a version at `schema` left it.
fn old_file(dir: &TmpDir, schema: usize) -> PathBuf {
    let path = dir.join(format!("schema-{schema}.db"));
    let conn = Connection::open(&path).unwrap();
    for sql in &MIGRATIONS[..schema] {
        conn.execute_batch(sql).unwrap();
    }
    conn.pragma_update(None, "user_version", i64::try_from(schema).unwrap())
        .unwrap();
    conn.execute_batch(V1_ROWS).unwrap();
    if schema >= 2 {
        conn.execute_batch(V2_ROWS).unwrap();
    }
    for (rows, _) in LATER_ROWS.iter().zip(3..=schema) {
        conn.execute_batch(rows).unwrap();
    }
    path
}

fn user_version(path: &std::path::Path) -> i64 {
    Connection::open(path)
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap()
}

/// The table definitions, to compare a migrated file with a new one.
fn tables(path: &std::path::Path) -> Vec<String> {
    let conn = Connection::open(path).unwrap();
    let mut q = conn
        .prepare("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name")
        .unwrap();
    q.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|s| s.unwrap().split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn every_older_schema_opens_with_its_data() {
    let dir = TmpDir::new("ldm-cat-", "migrate");
    for schema in 1..MIGRATIONS.len() {
        let path = old_file(&dir, schema);
        let c = Catalog::open(&path).unwrap();
        assert_eq!(user_version(&path), SCHEMA_VERSION, "schema {schema}");
        check_journal(&c);
        if schema >= 2 {
            check_list(&c, schema);
        }
        drop(c);
        // Opening again changes nothing.
        let again = Catalog::open(&path).unwrap();
        assert_eq!(
            again.items().unwrap().len(),
            if schema >= 2 { 2 } else { 0 }
        );
    }
    dir.remove();
}

fn check_journal(c: &Catalog) {
    let rec = c
        .load("host|18f0a-0")
        .unwrap()
        .expect("the journal record stays");
    assert_eq!(rec.state, RecordState::Paused);
    assert_eq!(rec.durable_bytes(), 400);
    assert_eq!(rec.segments.len(), 2);
    assert_eq!(rec.sources[0].original_url, "http://example.test/a.bin");
    assert_eq!(
        rec.sources[0].headers,
        [("Referer".to_string(), "http://example.test/".to_string())]
    );
    assert_eq!(rec.strong_etag().map(|e| e.tag.as_str()), Some("\"abc\""));
    assert_eq!(c.host_cap("example.test").unwrap(), Some(2));
}

fn check_list(c: &Catalog, schema: usize) {
    let items = c.items().unwrap();
    let (a, b) = (&items[0], &items[1]);
    assert_eq!((a.id, a.status), (ItemId(1), ItemStatus::Paused));
    assert_eq!(a.file_name.as_deref(), Some("a.bin"));
    assert_eq!(a.last_error.as_deref(), Some("connection reset"));
    assert_eq!(b.status, ItemStatus::Completed);
    // Columns added later: their defaults before, the stored values after.
    assert_eq!(a.overwrite, schema >= 3);
    assert_eq!(a.speed_limit, (schema >= 4).then_some(50_000));
    assert_eq!(
        b.checksum.as_deref(),
        (schema >= 5).then_some("sha-256:00ff")
    );
    assert_eq!(b.verified, (schema >= 5).then_some(true));
    assert_eq!(
        b.checksum_source,
        (schema >= 7).then_some(ChecksumSource::Server)
    );
    assert_eq!(c.batches().unwrap().len(), usize::from(schema >= 6));

    let main = c.queue_by_name("main").unwrap().unwrap();
    assert_eq!(c.queue_items(main.id).unwrap(), [ItemId(1)]);
    let q = c.queue_by_name("nightly").unwrap().unwrap();
    assert_eq!((q.max_parallel, q.retry_cap), (2, Some(5)));
    let sched: Schedule = serde_json::from_str(q.schedule_json.as_deref().unwrap()).unwrap();
    assert!(sched.start.is_some() && sched.stop.is_some());
    let actions: Vec<CompletionAction> = serde_json::from_str(&q.actions_json).unwrap();
    assert_eq!(actions, [CompletionAction::ExitApp]);
    assert_eq!(c.queue_items(q.id).unwrap(), [ItemId(2)]);

    let zips = c
        .categories()
        .unwrap()
        .into_iter()
        .find(|c| c.name == "Compressed")
        .unwrap();
    assert_eq!(zips.folder, Some(PathBuf::from("/d/zips")));
    let s = c.settings().unwrap();
    assert_eq!(s.max_total, 3);
    assert_eq!(s.theme, "dark");
    let quota = Quota {
        limit_bytes: 1_000_000,
        window_secs: 3600,
    };
    assert_eq!(s.quota, Some(quota));
}

#[test]
fn a_migrated_file_has_the_same_tables_as_a_new_one() {
    let dir = TmpDir::new("ldm-cat-", "same-tables");
    let new = dir.join("new.db");
    drop(Catalog::open(&new).unwrap());
    for schema in 1..MIGRATIONS.len() {
        let path = old_file(&dir, schema);
        drop(Catalog::open(&path).unwrap());
        assert_eq!(tables(&path), tables(&new), "from schema {schema}");
    }
    dir.remove();
}

#[test]
fn a_file_from_a_newer_version_is_refused_and_left_alone() {
    let dir = TmpDir::new("ldm-cat-", "too-new");
    let path = dir.join("newer.db");
    let conn = Connection::open(&path).unwrap();
    for sql in MIGRATIONS {
        conn.execute_batch(sql).unwrap();
    }
    conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    drop(conn);
    let err = Catalog::open(&path).unwrap_err();
    assert!(matches!(err, CatalogError::TooNew { found } if found == SCHEMA_VERSION + 1));
    assert_eq!(user_version(&path), SCHEMA_VERSION + 1);
    dir.remove();
}

#[test]
fn the_schema_version_counts_the_migrations() {
    assert_eq!(SCHEMA_VERSION, i64::try_from(MIGRATIONS.len()).unwrap());
}
