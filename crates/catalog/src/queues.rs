//! Download items, queues, categories and settings. Rows only: nothing here
//! touches downloaded files.

use std::collections::HashMap;
use std::path::PathBuf;

use rdm_core::journal::{JournalError, RecordState};
use rdm_model::num;
use rdm_model::settings::{Settings, SettingsPatch};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{Catalog, now_unix, st};

/// Catalog results: rows and journal records share one error type.
pub type Result<T> = std::result::Result<T, JournalError>;

pub use rdm_model::{ChecksumSource, ItemId, ItemStatus, QueueId, QueueKind};

/// A download to add to the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewItem {
    /// Where to download from.
    pub url: String,
    /// The folder to save into.
    pub dest_dir: PathBuf,
    /// The name to save as; `None` takes the server's name.
    pub file_name: Option<String>,
    /// Extra request headers (cookies, User-Agent, referrer and the user's own).
    pub headers: Vec<(String, String)>,
    /// The user's note.
    pub description: Option<String>,
    /// The category name, if one was chosen or matched.
    pub category: Option<String>,
    /// Replace an existing file at the destination instead of numbering the name.
    pub overwrite: bool,
}

/// A download in the list, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// The row id.
    pub id: ItemId,
    /// Journal key of the download.
    pub key: String,
    /// Where to download from.
    pub url: String,
    /// The folder to save into.
    pub dest_dir: PathBuf,
    /// The name to save as; `None` takes the server's name.
    pub file_name: Option<String>,
    /// Extra request headers, sent with every request.
    pub headers: Vec<(String, String)>,
    /// The user's note.
    pub description: Option<String>,
    /// The category name.
    pub category: Option<String>,
    /// Where the download stands.
    pub status: ItemStatus,
    /// When it was added, unix seconds.
    pub added_unix: i64,
    /// When it last ran, unix seconds.
    pub last_try_unix: Option<i64>,
    /// Why the last run failed, for the user.
    pub last_error: Option<String>,
    /// Replace an existing file at the destination (the user chose "Overwrite").
    pub overwrite: bool,
    /// Speed limit in bytes/s.
    pub speed_limit: Option<u64>,
    /// A checksum from the user, as "algo:hex" (like "sha-256:9f0a").
    pub checksum: Option<String>,
    /// Whether the finished file matched `checksum`; `None`: not checked.
    pub verified: Option<bool>,
    /// Where `checksum` came from: `None` for the user.
    pub checksum_source: Option<ChecksumSource>,
}

/// A queue, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueRow {
    /// The row id.
    pub id: QueueId,
    /// The name, unique among queues.
    pub name: String,
    /// Download queue or synchronization queue.
    pub kind: QueueKind,
    /// Made by rdm (the main queue and the synchronization queue): it can't be deleted.
    pub builtin: bool,
    /// How many of its downloads run at once.
    pub max_parallel: u32,
    /// How many times one download is tried before the queue moves on; `None`: no cap.
    pub retry_cap: Option<u32>,
    /// `rdm_model::schedule::Schedule` as JSON.
    pub schedule_json: Option<String>,
    /// `Vec<rdm_model::CompletionAction>` as JSON.
    pub actions_json: String,
}

/// A download category: file extensions and where such files go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Category {
    /// The name shown in the sidebar.
    pub name: String,
    /// Extensions in lower case, without the dot.
    pub extensions: Vec<String>,
    /// The folder for these files; `None`: the default folder.
    pub folder: Option<PathBuf>,
}

/// Engine-side facts about an item, from its journal record (if any).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemFacts {
    /// The file size, once known.
    pub total: Option<u64>,
    /// Bytes durable on disk.
    pub durable: u64,
    /// Final destination path (known after the probe).
    pub dest_path: Option<PathBuf>,
    /// The server allows resuming (it answers range requests).
    pub resumable: bool,
    /// Journal record state.
    pub state: Option<RecordState>,
    /// When the journal record last changed, unix seconds.
    pub updated_unix: Option<i64>,
}

/// Editable item fields (`None` = unchanged).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemEdit {
    /// The new address.
    pub url: Option<String>,
    /// The new note.
    pub description: Option<String>,
    /// The new category.
    pub category: Option<String>,
    /// The new request headers.
    pub headers: Option<Vec<(String, String)>>,
    /// The new file name; `Some(None)` goes back to the server's name.
    pub file_name: Option<Option<String>>,
}

const ITEM_COLS: &str = "id, key, url, dest_dir, file_name, headers_json, description, category, status, \
                         added_unix, last_try_unix, last_error, overwrite, speed_limit, checksum, verified, \
                         checksum_source";

fn item_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(Item, String)> {
    Ok((
        Item {
            id: r.get(0)?,
            key: r.get(1)?,
            url: r.get(2)?,
            dest_dir: PathBuf::from(r.get::<_, String>(3)?),
            file_name: r.get(4)?,
            headers: Vec::new(),
            description: r.get(6)?,
            category: r.get(7)?,
            status: ItemStatus::parse(&r.get::<_, String>(8)?),
            added_unix: r.get(9)?,
            last_try_unix: r.get(10)?,
            last_error: r.get(11)?,
            overwrite: r.get(12)?,
            speed_limit: r.get::<_, Option<i64>>(13)?.map(num::i64_to_u64),
            checksum: r.get(14)?,
            verified: r.get(15)?,
            checksum_source: r.get(16)?,
        },
        r.get(5)?,
    ))
}

fn finish_item((mut it, hj): (Item, String)) -> Result<Item> {
    it.headers = serde_json::from_str(&hj).map_err(|e| JournalError::Corrupt(e.to_string()))?;
    Ok(it)
}

fn queue_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<QueueRow> {
    Ok(QueueRow {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: r.get(2)?,
        builtin: r.get(3)?,
        max_parallel: num::i64_to_u32(r.get::<_, i64>(4)?.clamp(1, 64)),
        retry_cap: r
            .get::<_, Option<i64>>(5)?
            .map(|v| num::i64_to_u32(v.clamp(1, 10_000))),
        schedule_json: r.get(6)?,
        actions_json: r.get(7)?,
    })
}

/// A batch with an action for when all of its items are done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    /// The row id.
    pub id: i64,
    /// Item ids in order; the first is the first file.
    pub items: Vec<ItemId>,
    /// The action as JSON (an `rdm_ipc` group action).
    pub action_json: String,
}

const QUEUE_COLS: &str =
    "id, name, kind, builtin, max_parallel, retry_cap, schedule_json, actions_json";

impl Catalog {
    // -- items ---------------------------------------------------------------

    /// Add an item with the given journal key. Returns its id.
    pub fn add_item(&self, it: &NewItem, key: &str) -> Result<ItemId> {
        let conn = self.lock()?;
        let hj = serde_json::to_string(&it.headers).map_err(st)?;
        conn.query_row(
            "INSERT INTO items (key, url, dest_dir, file_name, headers_json, description, category, added_unix, overwrite)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9) RETURNING id",
            params![
                key,
                it.url,
                it.dest_dir.to_string_lossy(),
                it.file_name,
                hj,
                it.description,
                it.category,
                now_unix(),
                it.overwrite
            ],
            |r| r.get(0),
        )
        .map_err(st)
    }

    /// Set or clear (`None`) an item's speed limit.
    pub fn set_item_speed_limit(&self, id: ItemId, limit: Option<u64>) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE items SET speed_limit = ?2 WHERE id = ?1",
            params![id, limit.map(num::u64_to_i64)],
        )
        .map_err(st)?;
        Ok(())
    }

    /// Set or clear an item's checksum ("algo:hex") as the user's; it is no
    /// longer verified.
    pub fn set_item_checksum(&self, id: ItemId, checksum: Option<&str>) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE items SET checksum = ?2, verified = NULL, checksum_source = NULL WHERE id = ?1",
            params![id, checksum],
        )
        .map_err(st)?;
        Ok(())
    }

    /// Record a checksum the server offered ("algo:hex", `source` "server" or
    /// "checksum-file") that the finished file matched. A checksum the user set
    /// meanwhile wins: then nothing changes.
    pub fn set_item_server_checksum(
        &self,
        id: ItemId,
        checksum: &str,
        source: ChecksumSource,
    ) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE items SET checksum = ?2, checksum_source = ?3, verified = 1 \
             WHERE id = ?1 AND (checksum IS NULL OR checksum_source IS NOT NULL)",
            params![id, checksum, source],
        )
        .map_err(st)?;
        Ok(())
    }

    /// Record whether the finished file matched the checksum.
    pub fn set_item_verified(&self, id: ItemId, verified: Option<bool>) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE items SET verified = ?2 WHERE id = ?1",
            params![id, verified],
        )
        .map_err(st)?;
        Ok(())
    }

    /// The download with this id.
    pub fn item(&self, id: ItemId) -> Result<Option<Item>> {
        let conn = self.lock()?;
        let row = conn
            .query_row(
                &format!("SELECT {ITEM_COLS} FROM items WHERE id = ?1"),
                params![id],
                item_row,
            )
            .optional()
            .map_err(st)?;
        row.map(finish_item).transpose()
    }

    /// The download with this journal key.
    pub fn item_by_key(&self, key: &str) -> Result<Option<Item>> {
        let conn = self.lock()?;
        let row = conn
            .query_row(
                &format!("SELECT {ITEM_COLS} FROM items WHERE key = ?1"),
                params![key],
                item_row,
            )
            .optional()
            .map_err(st)?;
        row.map(finish_item).transpose()
    }

    /// Every download, in the order they were added.
    pub fn items(&self) -> Result<Vec<Item>> {
        let conn = self.lock()?;
        let mut q = conn
            .prepare(&format!("SELECT {ITEM_COLS} FROM items ORDER BY id"))
            .map_err(st)?;
        let rows = q.query_map([], item_row).map_err(st)?;
        rows.map(|r| r.map_err(st).and_then(finish_item)).collect()
    }

    /// Update status; `Downloading` also stamps `last_try`. `error` is kept as given.
    pub fn set_item_status(
        &self,
        id: ItemId,
        status: ItemStatus,
        error: Option<&str>,
    ) -> Result<()> {
        let conn = self.lock()?;
        if status == ItemStatus::Downloading {
            conn.execute(
                "UPDATE items SET status = ?2, last_try_unix = ?3, last_error = NULL WHERE id = ?1",
                params![id, status.as_str(), now_unix()],
            )
        } else {
            conn.execute(
                "UPDATE items SET status = ?2, last_error = ?3 WHERE id = ?1",
                params![id, status.as_str(), error],
            )
        }
        .map_err(st)?;
        Ok(())
    }

    /// Remove an item row (and its queue and batch membership; a batch left
    /// without items goes too). Downloaded files are untouched.
    pub fn remove_item(&self, id: ItemId) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(st)?;
        tx.execute("DELETE FROM items WHERE id = ?1", params![id])
            .map_err(st)?;
        tx.execute(
            "DELETE FROM batches WHERE id NOT IN (SELECT batch_id FROM batch_items)",
            [],
        )
        .map_err(st)?;
        tx.commit().map_err(st)
    }

    // -- batches -------------------------------------------------------------

    /// Save a batch action over `items` (in order; the first is the first file).
    /// Ids that are not in the list are skipped; `None` when none are.
    pub fn add_batch(&self, items: &[ItemId], action_json: &str) -> Result<Option<i64>> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(st)?;
        let id: i64 = tx
            .query_row(
                "INSERT INTO batches (action_json, added_unix) VALUES (?1, ?2) RETURNING id",
                params![action_json, now_unix()],
                |r| r.get(0),
            )
            .map_err(st)?;
        let mut n = 0;
        for (pos, item) in items.iter().enumerate() {
            n += tx
                .execute(
                    "INSERT OR IGNORE INTO batch_items (batch_id, item_id, position)
                     SELECT ?1, id, ?3 FROM items WHERE id = ?2",
                    params![id, item, num::usize_to_i64(pos)],
                )
                .map_err(st)?;
        }
        if n == 0 {
            return Ok(None); // the transaction rolls back
        }
        tx.commit().map_err(st)?;
        Ok(Some(id))
    }

    /// Every saved batch, oldest first.
    pub fn batches(&self) -> Result<Vec<Batch>> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT b.id, b.action_json, i.item_id FROM batches b
                 JOIN batch_items i ON i.batch_id = b.id
                 ORDER BY b.id, i.position",
            )
            .map_err(st)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, ItemId>(2)?,
                ))
            })
            .map_err(st)?;
        let mut out: Vec<Batch> = Vec::new();
        for row in rows {
            let (id, action_json, item) = row.map_err(st)?;
            match out.last_mut() {
                Some(b) if b.id == id => b.items.push(item),
                _ => out.push(Batch {
                    id,
                    action_json,
                    items: vec![item],
                }),
            }
        }
        Ok(out)
    }

    /// Remove a batch. True if this call removed it (so exactly one caller runs
    /// its action).
    pub fn remove_batch(&self, id: i64) -> Result<bool> {
        let conn = self.lock()?;
        let n = conn
            .execute("DELETE FROM batches WHERE id = ?1", params![id])
            .map_err(st)?;
        Ok(n > 0)
    }

    /// Journal facts for every item that has a journal record, by item id.
    pub fn item_facts(&self) -> Result<HashMap<ItemId, ItemFacts>> {
        let conn = self.lock()?;
        let mut q = conn
            .prepare(
                "SELECT i.id, d.total_size, d.bytes_durable, d.dest_path, d.resumable, d.state, d.updated_unix
                 FROM items i JOIN downloads d ON d.key = i.key",
            )
            .map_err(st)?;
        let rows = q
            .query_map([], |r| {
                Ok((
                    r.get::<_, ItemId>(0)?,
                    ItemFacts {
                        total: r.get::<_, Option<i64>>(1)?.map(num::i64_to_u64),
                        durable: num::i64_to_u64(r.get::<_, i64>(2)?),
                        dest_path: r.get::<_, Option<String>>(3)?.map(PathBuf::from),
                        resumable: r.get(4)?,
                        state: r
                            .get::<_, Option<String>>(5)?
                            .as_deref()
                            .and_then(RecordState::parse),
                        updated_unix: r.get(6)?,
                    },
                ))
            })
            .map_err(st)?;
        rows.map(|r| r.map_err(st)).collect()
    }

    /// The queue each queued item belongs to.
    pub fn item_queues(&self) -> Result<HashMap<ItemId, QueueId>> {
        let conn = self.lock()?;
        let mut q = conn
            .prepare("SELECT item_id, queue_id FROM queue_items")
            .map_err(st)?;
        let rows = q
            .query_map([], |r| {
                Ok((r.get::<_, ItemId>(0)?, r.get::<_, QueueId>(1)?))
            })
            .map_err(st)?;
        rows.map(|r| r.map_err(st)).collect()
    }

    /// Items with exactly this URL (to find duplicates).
    pub fn items_by_url(&self, url: &str) -> Result<Vec<ItemId>> {
        let conn = self.lock()?;
        let mut q = conn
            .prepare("SELECT id FROM items WHERE url = ?1 ORDER BY id")
            .map_err(st)?;
        let rows = q.query_map(params![url], |r| r.get(0)).map_err(st)?;
        rows.map(|r| r.map_err(st)).collect()
    }

    /// Change editable fields of an item.
    pub fn edit_item(&self, id: ItemId, e: &ItemEdit) -> Result<()> {
        let conn = self.lock()?;
        if let Some(u) = &e.url {
            conn.execute("UPDATE items SET url = ?2 WHERE id = ?1", params![id, u])
                .map_err(st)?;
        }
        if let Some(d) = &e.description {
            let d = Some(d.as_str()).filter(|s| !s.is_empty());
            conn.execute(
                "UPDATE items SET description = ?2 WHERE id = ?1",
                params![id, d],
            )
            .map_err(st)?;
        }
        if let Some(c) = &e.category {
            let c = Some(c.as_str()).filter(|s| !s.is_empty());
            conn.execute(
                "UPDATE items SET category = ?2 WHERE id = ?1",
                params![id, c],
            )
            .map_err(st)?;
        }
        if let Some(h) = &e.headers {
            let hj = serde_json::to_string(h).map_err(st)?;
            conn.execute(
                "UPDATE items SET headers_json = ?2 WHERE id = ?1",
                params![id, hj],
            )
            .map_err(st)?;
        }
        if let Some(n) = &e.file_name {
            conn.execute(
                "UPDATE items SET file_name = ?2 WHERE id = ?1",
                params![id, n],
            )
            .map_err(st)?;
        }
        Ok(())
    }

    // -- queues --------------------------------------------------------------

    /// Every queue, in the order they were made (the built-in ones first).
    pub fn queues(&self) -> Result<Vec<QueueRow>> {
        let conn = self.lock()?;
        let mut q = conn
            .prepare(&format!("SELECT {QUEUE_COLS} FROM queues ORDER BY id"))
            .map_err(st)?;
        let rows = q.query_map([], queue_row).map_err(st)?;
        rows.map(|r| r.map_err(st)).collect()
    }

    /// The queue with this name.
    pub fn queue_by_name(&self, name: &str) -> Result<Option<QueueRow>> {
        let conn = self.lock()?;
        conn.query_row(
            &format!("SELECT {QUEUE_COLS} FROM queues WHERE name = ?1"),
            params![name],
            queue_row,
        )
        .optional()
        .map_err(st)
    }

    /// Add an empty queue and return its id. Fails when the name is taken.
    pub fn create_queue(&self, name: &str, kind: QueueKind) -> Result<QueueId> {
        let conn = self.lock()?;
        conn.query_row(
            "INSERT INTO queues (name, kind) VALUES (?1, ?2) RETURNING id",
            params![name, kind],
            |r| r.get(0),
        )
        .map_err(st)
    }

    /// Save a queue's settings. A built-in queue keeps its kind.
    pub fn update_queue(&self, q: &QueueRow) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE queues SET max_parallel = ?2, retry_cap = ?3, schedule_json = ?4, actions_json = ?5,
                kind = CASE WHEN builtin = 1 THEN kind ELSE ?6 END WHERE id = ?1",
            params![
                q.id,
                i64::from(q.max_parallel.clamp(1, 64)),
                q.retry_cap.map(i64::from),
                q.schedule_json,
                q.actions_json,
                q.kind
            ],
        )
        .map_err(st)?;
        Ok(())
    }

    /// Rename a custom queue (built-in names are fixed).
    pub fn rename_queue(&self, id: QueueId, name: &str) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE queues SET name = ?2 WHERE id = ?1 AND builtin = 0",
            params![id, name],
        )
        .map_err(st)?;
        Ok(())
    }

    /// Delete a custom queue (built-in ones are kept). Items stay in the list.
    pub fn delete_queue(&self, id: QueueId) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM queues WHERE id = ?1 AND builtin = 0",
            params![id],
        )
        .map_err(st)?;
        Ok(())
    }

    /// Item ids of a queue, in order.
    pub fn queue_items(&self, queue_id: QueueId) -> Result<Vec<ItemId>> {
        let conn = self.lock()?;
        let mut q = conn
            .prepare(
                "SELECT item_id FROM queue_items WHERE queue_id = ?1 ORDER BY position, item_id",
            )
            .map_err(st)?;
        let rows = q.query_map(params![queue_id], |r| r.get(0)).map_err(st)?;
        rows.map(|r| r.map_err(st)).collect()
    }

    /// Put an item at the end of a queue. An item is in at most one queue.
    pub fn enqueue(&self, queue_id: QueueId, item_id: ItemId) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(st)?;
        tx.execute(
            "DELETE FROM queue_items WHERE item_id = ?1",
            params![item_id],
        )
        .map_err(st)?;
        tx.execute(
            "INSERT INTO queue_items (queue_id, item_id, position)
             VALUES (?1, ?2, COALESCE((SELECT MAX(position) + 1 FROM queue_items WHERE queue_id = ?1), 0))",
            params![queue_id, item_id],
        )
        .map_err(st)?;
        tx.commit().map_err(st)
    }

    /// Take a download out of whatever queue holds it.
    pub fn dequeue(&self, item_id: ItemId) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM queue_items WHERE item_id = ?1",
            params![item_id],
        )
        .map_err(st)?;
        Ok(())
    }

    /// Rewrite a queue's order (ids not in the queue are ignored).
    pub fn set_queue_order(&self, queue_id: QueueId, order: &[ItemId]) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(st)?;
        for (pos, id) in order.iter().enumerate() {
            tx.execute(
                "UPDATE queue_items SET position = ?3 WHERE queue_id = ?1 AND item_id = ?2",
                params![queue_id, id, num::usize_to_i64(pos)],
            )
            .map_err(st)?;
        }
        tx.commit().map_err(st)
    }

    // -- categories and settings ---------------------------------------------

    /// Every category, in its saved order.
    pub fn categories(&self) -> Result<Vec<Category>> {
        let conn = self.lock()?;
        let mut q = conn
            .prepare("SELECT name, extensions, folder FROM categories ORDER BY position")
            .map_err(st)?;
        let rows = q
            .query_map([], |r| {
                Ok(Category {
                    name: r.get(0)?,
                    extensions: r
                        .get::<_, String>(1)?
                        .split_whitespace()
                        .map(str::to_string)
                        .collect(),
                    folder: r.get::<_, Option<String>>(2)?.map(PathBuf::from),
                })
            })
            .map_err(st)?;
        rows.map(|r| r.map_err(st)).collect()
    }

    /// Add a category or replace the one with the same name.
    pub fn set_category(&self, c: &Category) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO categories (name, extensions, folder, position)
             VALUES (?1, ?2, ?3, COALESCE((SELECT MAX(position) + 1 FROM categories), 0))
             ON CONFLICT(name) DO UPDATE SET extensions = excluded.extensions, folder = excluded.folder",
            params![
                c.name,
                c.extensions.iter().map(|e| e.to_ascii_lowercase()).collect::<Vec<_>>().join(" "),
                c.folder.as_ref().map(|f| f.to_string_lossy().into_owned())
            ],
        )
        .map_err(st)?;
        Ok(())
    }

    /// A stored setting; `None` when it was never set.
    pub fn setting<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let conn = self.lock()?;
        let v: Option<String> = conn
            .query_row(
                "SELECT value_json FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(st)?;
        v.map(|v| {
            serde_json::from_str(&v)
                .map_err(|e| JournalError::Corrupt(format!("setting {key}: {e}")))
        })
        .transpose()
    }

    /// Store a setting, replacing the old value.
    pub fn set_setting<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let conn = self.lock()?;
        let v = serde_json::to_string(value).map_err(st)?;
        conn.execute(
            "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            params![key, v],
        )
        .map_err(st)?;
        Ok(())
    }

    /// The user's settings. A missing key has its default; so has a stored
    /// value that doesn't read as its type (it is left as it is, and the
    /// first change of that setting replaces it).
    pub fn settings(&self) -> Result<Settings> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT key, value_json FROM settings")
            .map_err(st)?;
        let stored: HashMap<String, String> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(st)?
            .collect::<std::result::Result<_, _>>()
            .map_err(st)?;
        let (s, _unreadable) = Settings::from_stored(|k| {
            stored
                .get(k)
                .map(|v| serde_json::from_str(v).unwrap_or(serde_json::Value::Null))
        });
        Ok(s)
    }

    /// Store the settings in `p`: all of them or, on an error, none.
    pub fn update_settings(&self, p: &SettingsPatch) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(st)?;
        for (key, value) in Settings::entries(p) {
            tx.execute(
                "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                params![key, value.to_string()],
            )
            .map_err(st)?;
        }
        tx.commit().map_err(st)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_item(n: u32) -> NewItem {
        NewItem {
            url: format!("http://h/f{n}"),
            dest_dir: "/tmp/x".into(),
            file_name: None,
            headers: vec![("Referer".into(), "http://h/".into())],
            description: Some("d".into()),
            category: None,
            overwrite: false,
        }
    }

    #[test]
    fn checksum_is_stored_and_verifying_resets_when_it_changes() {
        let c = Catalog::open_in_memory().unwrap();
        let a = c.add_item(&new_item(1), "k1").unwrap();
        let it = c.item(a).unwrap().unwrap();
        assert_eq!((it.checksum, it.verified), (None, None));
        c.set_item_checksum(a, Some("md5:d41d8cd98f00b204e9800998ecf8427e"))
            .unwrap();
        c.set_item_verified(a, Some(true)).unwrap();
        let it = c.item(a).unwrap().unwrap();
        assert_eq!(
            (it.checksum.as_deref(), it.verified),
            (Some("md5:d41d8cd98f00b204e9800998ecf8427e"), Some(true))
        );
        c.set_item_checksum(a, None).unwrap();
        let it = c.item(a).unwrap().unwrap();
        assert_eq!((it.checksum, it.verified), (None, None));
    }

    #[test]
    fn batches_keep_order_skip_unknown_ids_and_go_with_their_items() {
        let c = Catalog::open_in_memory().unwrap();
        let a = c.add_item(&new_item(1), "ka").unwrap();
        let b = c.add_item(&new_item(2), "kb").unwrap();
        assert_eq!(c.add_batch(&[ItemId(9999)], "{}").unwrap(), None);
        assert_eq!(c.batches().unwrap(), Vec::<Batch>::new());
        let id = c
            .add_batch(&[b, ItemId(9999), a, b], r#""open_folder""#)
            .unwrap()
            .unwrap();
        let got = c.batches().unwrap();
        assert_eq!(
            got,
            [Batch {
                id,
                items: vec![b, a],
                action_json: r#""open_folder""#.into()
            }]
        );
        c.remove_item(b).unwrap();
        assert_eq!(c.batches().unwrap()[0].items, [a]);
        c.remove_item(a).unwrap();
        assert_eq!(c.batches().unwrap(), Vec::<Batch>::new());
        assert!(!c.remove_batch(id).unwrap());
        let c2 = c.add_item(&new_item(3), "kc").unwrap();
        let id2 = c.add_batch(&[c2], "x").unwrap().unwrap();
        assert!(c.remove_batch(id2).unwrap());
        assert!(!c.remove_batch(id2).unwrap());
    }

    #[test]
    fn speed_limit_is_stored_per_item() {
        let c = Catalog::open_in_memory().unwrap();
        let a = c.add_item(&new_item(1), "ka").unwrap();
        assert_eq!(c.item(a).unwrap().unwrap().speed_limit, None);
        c.set_item_speed_limit(a, Some(250_000)).unwrap();
        assert_eq!(c.item(a).unwrap().unwrap().speed_limit, Some(250_000));
        c.set_item_speed_limit(a, None).unwrap();
        assert_eq!(c.item(a).unwrap().unwrap().speed_limit, None);
    }

    #[test]
    fn facts_queues_lookup_and_edit() {
        use rdm_core::alloc::SegSnap;
        use rdm_core::journal::{Journal, JournalRecord, RecordState};
        let c = Catalog::open_in_memory().unwrap();
        let a = c.add_item(&new_item(1), "ka").unwrap();
        let b = c.add_item(&new_item(2), "kb").unwrap();
        c.commit(&JournalRecord {
            key: "ka".into(),
            state: RecordState::Paused,
            sources: vec![],
            part_path: "/tmp/x/f1.rdm-part".into(),
            dest_path: "/tmp/x/f1".into(),
            resumable: true,
            identity: rdm_core::proto::Identity {
                total: Some(100),
                ..Default::default()
            },
            expected_digest: None,
            actual_sha256: None,
            segments: vec![SegSnap {
                start: 0,
                end: 100,
                mark: 40,
            }],
        })
        .unwrap();
        let f = c.item_facts().unwrap();
        assert_eq!(f.len(), 1, "only items with a journal record");
        let fa = &f[&a];
        assert_eq!((fa.total, fa.durable, fa.resumable), (Some(100), 40, true));
        assert_eq!(
            fa.dest_path.as_deref(),
            Some(std::path::Path::new("/tmp/x/f1"))
        );

        let main = c.queue_by_name("main").unwrap().unwrap();
        c.enqueue(main.id, b).unwrap();
        assert_eq!(c.item_queues().unwrap(), HashMap::from([(b, main.id)]));

        assert_eq!(c.items_by_url("http://h/f2").unwrap(), vec![b]);
        c.edit_item(
            b,
            &ItemEdit {
                url: Some("http://h/new".into()),
                description: Some(String::new()),
                ..Default::default()
            },
        )
        .unwrap();
        let it = c.item(b).unwrap().unwrap();
        assert_eq!((it.url.as_str(), it.description), ("http://h/new", None));
    }

    #[test]
    fn builtins_and_categories_exist() {
        let c = Catalog::open_in_memory().unwrap();
        let names: Vec<_> = c
            .queues()
            .unwrap()
            .into_iter()
            .map(|q| (q.name, q.kind, q.builtin))
            .collect();
        assert_eq!(
            names,
            vec![
                ("main".into(), QueueKind::Download, true),
                ("sync".into(), QueueKind::Sync, true)
            ]
        );
        assert!(
            c.categories()
                .unwrap()
                .iter()
                .any(|c| c.name == "Video" && c.extensions.contains(&"mkv".into()))
        );
    }

    #[test]
    fn items_queues_order_and_status() {
        let c = Catalog::open_in_memory().unwrap();
        let main = c.queue_by_name("main").unwrap().unwrap();
        let ids: Vec<ItemId> = (0..3)
            .map(|n| c.add_item(&new_item(n), &format!("k{n}")).unwrap())
            .collect();
        for id in &ids {
            c.enqueue(main.id, *id).unwrap();
        }
        assert_eq!(c.queue_items(main.id).unwrap(), ids);
        c.set_queue_order(main.id, &[ids[2], ids[0], ids[1]])
            .unwrap();
        assert_eq!(
            c.queue_items(main.id).unwrap(),
            vec![ids[2], ids[0], ids[1]]
        );
        let q2 = c.create_queue("night", QueueKind::Download).unwrap();
        c.enqueue(q2, ids[0]).unwrap();
        assert_eq!(
            c.queue_items(main.id).unwrap(),
            vec![ids[2], ids[1]],
            "an item is in one queue"
        );
        c.set_item_status(ids[0], ItemStatus::Downloading, None)
            .unwrap();
        c.set_item_status(ids[0], ItemStatus::Failed, Some("HTTP 404"))
            .unwrap();
        let it = c.item(ids[0]).unwrap().unwrap();
        assert_eq!(
            (it.status, it.last_error.as_deref()),
            (ItemStatus::Failed, Some("HTTP 404"))
        );
        assert!(it.last_try_unix.is_some());
        assert_eq!(
            it.headers,
            vec![("Referer".to_string(), "http://h/".to_string())]
        );
        c.delete_queue(q2).unwrap();
        c.delete_queue(main.id).unwrap();
        assert!(
            c.queue_by_name("main").unwrap().is_some(),
            "built-in queues can't be deleted"
        );
        c.remove_item(ids[1]).unwrap();
        assert_eq!(c.queue_items(main.id).unwrap(), vec![ids[2]]);
    }

    #[test]
    fn settings_roundtrip() {
        let c = Catalog::open_in_memory().unwrap();
        assert_eq!(c.setting::<u32>("x").unwrap(), None);
        c.set_setting("x", &42u32).unwrap();
        c.set_setting("x", &43u32).unwrap();
        assert_eq!(c.setting::<u32>("x").unwrap(), Some(43));
    }

    #[test]
    fn typed_settings_use_the_same_keys() {
        let c = Catalog::open_in_memory().unwrap();
        c.set_setting("downloads.max_total", &7u32).unwrap();
        c.set_setting("ui.zoom", &"not a number").unwrap();
        let s = c.settings().unwrap();
        assert_eq!(s.max_total, 7);
        assert!(
            (s.zoom - 1.0).abs() < f32::EPSILON,
            "unreadable keeps the default"
        );
        let p = SettingsPatch {
            keep_awake: Some(false),
            ..SettingsPatch::default()
        };
        c.update_settings(&p).unwrap();
        assert_eq!(
            c.setting::<bool>("downloads.keep_awake").unwrap(),
            Some(false)
        );
        assert!(!c.settings().unwrap().keep_awake);
    }
}
