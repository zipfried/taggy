use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::domain::{DomainPatch, DomainState, EntryKind, EntryState, EntryStatus, TagState};
use crate::error::{Result, TaggyError};
use crate::id::{EntryId, TagId};
use crate::os_id::OsFileId;
use crate::workspace::{MediaDimsCache, MediaDimsRow};

pub const DB_VERSION: i32 = 4;
pub const MAX_RECENT_TAGS: usize = 50;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS tags (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    parent_id  TEXT,
    color      TEXT,
    is_divider INTEGER NOT NULL DEFAULT 0,
    sort_order INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_tags_parent ON tags(parent_id);

CREATE TABLE IF NOT EXISTS entries (
    id           TEXT PRIMARY KEY,
    rel_path     TEXT NOT NULL,
    kind         TEXT NOT NULL,
    status       TEXT NOT NULL,
    size         INTEGER,
    mtime_ms     INTEGER,
    quick_hash   TEXT,
    content_hash TEXT,
    dir_sig_json TEXT
);
CREATE INDEX IF NOT EXISTS idx_entries_rel_path ON entries(rel_path);
CREATE UNIQUE INDEX IF NOT EXISTS idx_entries_present_rel_path ON entries(rel_path) WHERE status = 'present';
CREATE INDEX IF NOT EXISTS idx_entries_status ON entries(status);
CREATE INDEX IF NOT EXISTS idx_entries_quick_hash ON entries(quick_hash);
CREATE INDEX IF NOT EXISTS idx_entries_content_hash ON entries(content_hash);

CREATE TABLE IF NOT EXISTS entry_tags (
    entry_id TEXT NOT NULL,
    tag_id   TEXT NOT NULL,
    PRIMARY KEY (entry_id, tag_id),
    FOREIGN KEY (entry_id) REFERENCES entries(id) ON DELETE CASCADE,
    FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_entry_tags_tag ON entry_tags(tag_id);

CREATE TABLE IF NOT EXISTS local_file_ids (
    entry_id   TEXT PRIMARY KEY,
    volume_id  TEXT NOT NULL,
    file_id    TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (volume_id, file_id)
);

CREATE TABLE IF NOT EXISTS local_media_meta (
    rel_path    TEXT PRIMARY KEY,
    size        INTEGER NOT NULL,
    mtime_ms    INTEGER NOT NULL,
    width       INTEGER,
    height      INTEGER,
    duration_ms INTEGER
);

CREATE TABLE IF NOT EXISTS local_recent_tags (
    tag_id       TEXT PRIMARY KEY,
    last_used_at INTEGER NOT NULL,
    FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_local_recent_tags_used ON local_recent_tags(last_used_at DESC);
"#;

/// Unified local media metadata cache row for both images (dimensions) and videos (dimensions + duration).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaMeta {
    pub size: u64,
    pub mtime_ms: i64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: Option<u64>,
}

pub type MediaMetaCache = HashMap<String, MediaMeta>;

pub(crate) fn current_wall_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn open_db(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    init_connection(&conn)?;
    Ok(conn)
}

#[cfg(test)]
pub fn open_in_memory() -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    init_connection(&conn)?;
    Ok(conn)
}

fn init_connection(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA busy_timeout = 5000;
         PRAGMA foreign_keys = ON;",
    )?;
    let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    match version.cmp(&DB_VERSION) {
        std::cmp::Ordering::Equal => {
            conn.execute_batch(SCHEMA_SQL)?;
        }
        std::cmp::Ordering::Greater => {
            return Err(TaggyError::DatabaseTooNew {
                db_version: version,
                app_version: DB_VERSION,
            });
        }
        std::cmp::Ordering::Less => {
            if version == 0 {
                conn.execute_batch(SCHEMA_SQL)?;
                conn.execute_batch(&format!("PRAGMA user_version = {DB_VERSION};"))?;
            } else {
                upgrade_schema(conn, version)?;
            }
        }
    }
    Ok(())
}

/// Incremental schema upgrade hook for older database versions (`0 < version < DB_VERSION`).
fn upgrade_schema(conn: &Connection, from_version: i32) -> Result<()> {
    match from_version {
        3 => migrate_v3_to_v4(conn),
        _ => Err(TaggyError::UnsupportedDatabaseVersion {
            db_version: from_version,
            app_version: DB_VERSION,
        }),
    }
}

/// Migrate schema v3 -> v4: replace table-level `UNIQUE(rel_path)` on `entries`
/// with a partial unique index `WHERE status = 'present'` so a `Present` entry
/// and a `Missing` entry can coexist at the same relative path.
fn migrate_v3_to_v4(conn: &Connection) -> Result<()> {
    conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
    let res = (|| -> Result<()> {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "CREATE TABLE entries_v4 (
                id           TEXT PRIMARY KEY,
                rel_path     TEXT NOT NULL,
                kind         TEXT NOT NULL,
                status       TEXT NOT NULL,
                size         INTEGER,
                mtime_ms     INTEGER,
                quick_hash   TEXT,
                content_hash TEXT,
                dir_sig_json TEXT
            );
            INSERT INTO entries_v4 (id, rel_path, kind, status, size, mtime_ms, quick_hash, content_hash, dir_sig_json)
            SELECT id, rel_path, kind, status, size, mtime_ms, quick_hash, content_hash, dir_sig_json
            FROM entries;
            DROP TABLE entries;
            ALTER TABLE entries_v4 RENAME TO entries;",
        )?;
        tx.execute_batch(SCHEMA_SQL)?;
        tx.execute_batch(&format!("PRAGMA user_version = {DB_VERSION};"))?;
        tx.commit()?;
        Ok(())
    })();
    let _ = conn.execute_batch("PRAGMA foreign_keys = ON;");
    res
}

// -------------------------------------------------------------------------
// Domain State Persistence (tags, entries, entry_tags)
// -------------------------------------------------------------------------

pub fn is_domain_empty(conn: &Connection) -> Result<bool> {
    let tag_count: i64 = conn.query_row("SELECT COUNT(*) FROM tags", [], |r| r.get(0))?;
    if tag_count > 0 {
        return Ok(false);
    }
    let entry_count: i64 = conn.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))?;
    if entry_count > 0 {
        return Ok(false);
    }
    let link_count: i64 = conn.query_row("SELECT COUNT(*) FROM entry_tags", [], |r| r.get(0))?;
    Ok(link_count == 0)
}

pub fn load_domain_state(conn: &Connection) -> Result<DomainState> {
    let mut tags: HashMap<TagId, TagState> = HashMap::new();
    {
        let mut stmt =
            conn.prepare("SELECT id, name, parent_id, color, is_divider, sort_order FROM tags")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?;
        for row in rows {
            let (id_s, name, parent_s, color, is_divider, sort_order) = row?;
            let Ok(id) = TagId::from_str(&id_s) else {
                continue;
            };
            let parent_id = parent_s.and_then(|s| TagId::from_str(&s).ok());
            tags.insert(
                id,
                TagState {
                    id,
                    parent_id,
                    is_divider: is_divider != 0,
                    name,
                    color,
                    sort_order,
                },
            );
        }
    }

    let mut entries: HashMap<EntryId, EntryState> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, rel_path, kind, status, size, mtime_ms, quick_hash, content_hash, dir_sig_json
             FROM entries",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
            ))
        })?;
        for row in rows {
            let (
                id_s,
                rel_path,
                kind_s,
                status_s,
                size,
                mtime_ms,
                quick_hash,
                content_hash,
                dir_sig,
            ) = row?;
            let Ok(id) = EntryId::from_str(&id_s) else {
                continue;
            };
            entries.insert(
                id,
                EntryState {
                    id,
                    kind: EntryKind::parse(&kind_s),
                    rel_path,
                    size: size.map(|v| v.max(0) as u64),
                    mtime_ms,
                    quick_hash,
                    content_hash,
                    dir_sig,
                    status: EntryStatus::parse(&status_s),
                },
            );
        }
    }

    let mut entry_tags: HashSet<(EntryId, TagId)> = HashSet::new();
    {
        let mut stmt = conn.prepare("SELECT entry_id, tag_id FROM entry_tags")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (es, ts) = row?;
            if let (Ok(eid), Ok(tid)) = (EntryId::from_str(&es), TagId::from_str(&ts))
                && entries.contains_key(&eid)
                && tags.contains_key(&tid)
            {
                entry_tags.insert((eid, tid));
            }
        }
    }

    let mut state = DomainState {
        tags,
        entries,
        entry_tags,
        ..Default::default()
    };
    state.finalize();
    Ok(state)
}

pub fn replace_domain_state(conn: &mut Connection, state: &DomainState) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(
        "DELETE FROM entry_tags;
         DELETE FROM entries;
         DELETE FROM tags;",
    )?;
    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO tags (id, name, parent_id, color, is_divider, sort_order)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for t in state.tags.values() {
            stmt.execute(params![
                t.id.to_string(),
                t.name,
                t.parent_id.map(|p| p.to_string()),
                t.color,
                i64::from(t.is_divider),
                t.sort_order,
            ])?;
        }
    }
    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO entries (id, rel_path, kind, status, size, mtime_ms, quick_hash, content_hash, dir_sig_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?;
        for e in state.entries.values() {
            stmt.execute(params![
                e.id.to_string(),
                e.rel_path,
                e.kind.as_str(),
                e.status.as_str(),
                e.size.map(|s| s as i64),
                e.mtime_ms,
                e.quick_hash,
                e.content_hash,
                e.dir_sig,
            ])?;
        }
    }
    {
        let mut stmt = tx.prepare_cached(
            "INSERT OR IGNORE INTO entry_tags (entry_id, tag_id) VALUES (?1, ?2)",
        )?;
        for &(eid, tid) in &state.entry_tags {
            if state.entries.contains_key(&eid) && state.tags.contains_key(&tid) {
                stmt.execute(params![eid.to_string(), tid.to_string()])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

/// Atomically persist a `DomainPatch` (`forward = true` applies after-state; `false` restores before-state)
/// in a single SQLite transaction. Preserves `entry_tags` on entry updates and avoids `UNIQUE(rel_path)`
/// collisions during swaps/renames.
pub fn apply_domain_patch(conn: &mut Connection, patch: &DomainPatch, forward: bool) -> Result<()> {
    if patch.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;

    // 1. Remove deselected entry_tags first.
    {
        let mut stmt =
            tx.prepare_cached("DELETE FROM entry_tags WHERE entry_id = ?1 AND tag_id = ?2")?;
        for (&(eid, tid), &(before, after)) in &patch.entry_tags {
            let target = if forward { after } else { before };
            if !target {
                stmt.execute(params![eid.to_string(), tid.to_string()])?;
            }
        }
    }

    // 2. Delete removed tags (ON DELETE CASCADE removes any lingering entry_tags).
    {
        let mut stmt = tx.prepare_cached("DELETE FROM tags WHERE id = ?1")?;
        for (&id, (before, after)) in &patch.tags {
            let target = if forward { after } else { before };
            if target.is_none() {
                stmt.execute(params![id.to_string()])?;
            }
        }
    }

    // 3. Delete removed entries (ON DELETE CASCADE removes any lingering entry_tags).
    {
        let mut stmt = tx.prepare_cached("DELETE FROM entries WHERE id = ?1")?;
        for (&id, (before, after)) in &patch.entries {
            let target = if forward { after } else { before };
            if target.is_none() {
                stmt.execute(params![id.to_string()])?;
            }
        }
    }

    // 4. Upsert active tags.
    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO tags (id, name, parent_id, color, is_divider, sort_order)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET
                 name = excluded.name,
                 parent_id = excluded.parent_id,
                 color = excluded.color,
                 is_divider = excluded.is_divider,
                 sort_order = excluded.sort_order",
        )?;
        for (before, after) in patch.tags.values() {
            let target = if forward { after } else { before };
            if let Some(t) = target {
                stmt.execute(params![
                    t.id.to_string(),
                    t.name,
                    t.parent_id.map(|p| p.to_string()),
                    t.color,
                    i64::from(t.is_divider),
                    t.sort_order,
                ])?;
            }
        }
    }

    // 5. Clear rel_path with a unique sentinel on existing entries being updated to prevent
    //    UNIQUE(rel_path) collisions during swaps or case-only renames without cascading entry_tags.
    {
        let mut stmt_tmp = tx.prepare_cached("UPDATE entries SET rel_path = ?1 WHERE id = ?2")?;
        for (&id, (before, after)) in &patch.entries {
            let target = if forward { after } else { before };
            if target.is_some() {
                let id_s = id.to_string();
                stmt_tmp.execute(params![format!("__taggy_tmp__:{id_s}"), id_s])?;
            }
        }
    }
    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO entries (id, rel_path, kind, status, size, mtime_ms, quick_hash, content_hash, dir_sig_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                 rel_path = excluded.rel_path,
                 kind = excluded.kind,
                 status = excluded.status,
                 size = excluded.size,
                 mtime_ms = excluded.mtime_ms,
                 quick_hash = excluded.quick_hash,
                 content_hash = excluded.content_hash,
                 dir_sig_json = excluded.dir_sig_json",
        )?;
        for (before, after) in patch.entries.values() {
            let target = if forward { after } else { before };
            if let Some(e) = target {
                stmt.execute(params![
                    e.id.to_string(),
                    e.rel_path,
                    e.kind.as_str(),
                    e.status.as_str(),
                    e.size.map(|s| s as i64),
                    e.mtime_ms,
                    e.quick_hash,
                    e.content_hash,
                    e.dir_sig,
                ])?;
            }
        }
    }

    // 6. Insert newly active entry_tags.
    {
        let mut stmt = tx.prepare_cached(
            "INSERT OR IGNORE INTO entry_tags (entry_id, tag_id) VALUES (?1, ?2)",
        )?;
        for (&(eid, tid), &(before, after)) in &patch.entry_tags {
            let target = if forward { after } else { before };
            if target {
                stmt.execute(params![eid.to_string(), tid.to_string()])?;
            }
        }
    }

    // 7. Apply local_file_ids patch atomically.
    if !patch.file_ids.is_empty() {
        let mut del_by_entry =
            tx.prepare_cached("DELETE FROM local_file_ids WHERE entry_id = ?1")?;
        let mut del_conflict = tx.prepare_cached(
            "DELETE FROM local_file_ids WHERE (volume_id = ?1 AND file_id = ?2) OR entry_id = ?3",
        )?;
        let mut ins = tx.prepare_cached(
            "INSERT INTO local_file_ids (entry_id, volume_id, file_id, updated_at)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for (&eid, (before, after)) in &patch.file_ids {
            let target = if forward { after } else { before };
            let es = eid.to_string();
            match target {
                None => {
                    del_by_entry.execute(params![es])?;
                }
                Some((fid, updated_at)) => {
                    del_conflict.execute(params![fid.volume_id, fid.file_id, es])?;
                    ins.execute(params![es, fid.volume_id, fid.file_id, *updated_at])?;
                }
            }
        }
    }

    tx.commit()?;
    Ok(())
}

// -------------------------------------------------------------------------
// Local OS File ID Cache
// -------------------------------------------------------------------------

pub fn load_local_file_ids(conn: &Connection) -> Result<HashMap<EntryId, OsFileId>> {
    let mut map = HashMap::new();
    let mut stmt = conn.prepare("SELECT entry_id, volume_id, file_id FROM local_file_ids")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (es, volume_id, file_id) = row?;
        if let Ok(entry_id) = EntryId::from_str(&es) {
            map.insert(entry_id, OsFileId { volume_id, file_id });
        }
    }
    Ok(map)
}

pub fn get_local_file_id_row(
    conn: &Connection,
    entry_id: EntryId,
) -> Result<Option<(OsFileId, i64)>> {
    let row = conn
        .query_row(
            "SELECT volume_id, file_id, updated_at FROM local_file_ids WHERE entry_id = ?1",
            params![entry_id.to_string()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?;
    Ok(row.map(|(volume_id, file_id, updated_at)| (OsFileId { volume_id, file_id }, updated_at)))
}

pub fn set_local_file_id(
    conn: &Connection,
    entry_id: EntryId,
    fid: &OsFileId,
    now_ms: i64,
) -> Result<()> {
    let es = entry_id.to_string();
    conn.execute(
        "DELETE FROM local_file_ids WHERE (volume_id = ?1 AND file_id = ?2) OR entry_id = ?3",
        params![fid.volume_id, fid.file_id, es],
    )?;
    conn.execute(
        "INSERT INTO local_file_ids (entry_id, volume_id, file_id, updated_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![es, fid.volume_id, fid.file_id, now_ms],
    )?;
    Ok(())
}

pub fn delete_local_file_id(conn: &Connection, entry_id: EntryId) -> Result<()> {
    conn.execute(
        "DELETE FROM local_file_ids WHERE entry_id = ?1",
        params![entry_id.to_string()],
    )?;
    Ok(())
}

// -------------------------------------------------------------------------
// Unified Local Media Metadata Cache (images + videos)
// -------------------------------------------------------------------------

fn row_to_media_meta(r: &rusqlite::Row<'_>) -> rusqlite::Result<(String, MediaMeta)> {
    let rel: String = r.get(0)?;
    let sz: i64 = r.get(1)?;
    let mt: i64 = r.get(2)?;
    let w: Option<i64> = r.get(3)?;
    let h: Option<i64> = r.get(4)?;
    let dur: Option<i64> = r.get(5)?;
    let width = w.filter(|&v| v > 0).map(|v| v as u32);
    let height = h.filter(|&v| v > 0).map(|v| v as u32);
    let duration_ms = dur.filter(|&v| v >= 0).map(|v| v as u64);
    Ok((
        rel,
        MediaMeta {
            size: sz.max(0) as u64,
            mtime_ms: mt,
            width,
            height,
            duration_ms,
        },
    ))
}

pub fn load_media_meta_cache(conn: &Connection) -> Result<MediaMetaCache> {
    let mut map = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT rel_path, size, mtime_ms, width, height, duration_ms FROM local_media_meta",
    )?;
    let rows = stmt.query_map([], row_to_media_meta)?;
    for row in rows {
        let (rel, meta) = row?;
        map.insert(rel, meta);
    }
    Ok(map)
}

pub fn get_media_meta(conn: &Connection, rel_path: &str) -> Result<Option<MediaMeta>> {
    let row = conn
        .query_row(
            "SELECT rel_path, size, mtime_ms, width, height, duration_ms
             FROM local_media_meta WHERE rel_path = ?1",
            params![rel_path],
            row_to_media_meta,
        )
        .optional()?;
    Ok(row.map(|(_, m)| m))
}

pub fn upsert_media_meta(conn: &mut Connection, rows: &[(String, MediaMeta)]) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO local_media_meta (rel_path, size, mtime_ms, width, height, duration_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(rel_path) DO UPDATE SET
                 size = excluded.size,
                 mtime_ms = excluded.mtime_ms,
                 width = excluded.width,
                 height = excluded.height,
                 duration_ms = excluded.duration_ms",
        )?;
        for (rel, m) in rows {
            stmt.execute(params![
                rel,
                m.size as i64,
                m.mtime_ms,
                m.width.map(|v| v as i64),
                m.height.map(|v| v as i64),
                m.duration_ms.map(|v| v as i64),
            ])?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn load_media_dims_cache(conn: &Connection) -> Result<MediaDimsCache> {
    let mut map = HashMap::new();
    let mut stmt =
        conn.prepare("SELECT rel_path, size, mtime_ms, width, height FROM local_media_meta")?;
    let rows = stmt.query_map([], |r| {
        let rel: String = r.get(0)?;
        let sz: i64 = r.get(1)?;
        let mt: i64 = r.get(2)?;
        let w: Option<i64> = r.get(3)?;
        let h: Option<i64> = r.get(4)?;
        let dims = match (w, h) {
            (Some(w), Some(h)) if w > 0 && h > 0 => Some((w as u32, h as u32)),
            _ => None,
        };
        Ok((rel, (sz.max(0) as u64, mt, dims)))
    })?;
    for row in rows {
        let (rel, val) = row?;
        map.insert(rel, val);
    }
    Ok(map)
}

pub fn upsert_media_dims(conn: &mut Connection, rows: &[MediaDimsRow]) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO local_media_meta (rel_path, size, mtime_ms, width, height, duration_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL)
             ON CONFLICT(rel_path) DO UPDATE SET
                 size = excluded.size,
                 mtime_ms = excluded.mtime_ms,
                 width = excluded.width,
                 height = excluded.height,
                 duration_ms = CASE
                     WHEN local_media_meta.size = excluded.size
                      AND local_media_meta.mtime_ms = excluded.mtime_ms
                     THEN local_media_meta.duration_ms
                     ELSE NULL
                 END",
        )?;
        for (rel, sz, mt, dims) in rows {
            let (w, h) = match dims {
                Some((w, h)) => (Some(*w as i64), Some(*h as i64)),
                None => (None, None),
            };
            stmt.execute(params![rel, *sz as i64, *mt, w, h])?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn rename_media_meta(conn: &Connection, old_rel: &str, new_rel: &str) -> Result<()> {
    if old_rel == new_rel {
        return Ok(());
    }
    let lo = format!("{old_rel}/");
    let hi = format!("{old_rel}0");
    let existing: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT rel_path FROM local_media_meta
             WHERE rel_path = ?1 OR (rel_path >= ?2 AND rel_path < ?3)",
        )?;
        let rows = stmt.query_map(params![old_rel, lo, hi], |r| r.get::<_, String>(0))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };
    if existing.is_empty() {
        return Ok(());
    }
    for cur in existing {
        let updated = if cur == old_rel {
            new_rel.to_string()
        } else if let Some(suffix) = cur.strip_prefix(&lo) {
            format!("{new_rel}/{suffix}")
        } else {
            continue;
        };
        conn.execute(
            "DELETE FROM local_media_meta WHERE rel_path = ?1",
            params![updated],
        )?;
        conn.execute(
            "UPDATE local_media_meta SET rel_path = ?1 WHERE rel_path = ?2",
            params![updated, cur],
        )?;
    }
    Ok(())
}

pub fn delete_media_meta(conn: &Connection, rel_path: &str) -> Result<()> {
    let lo = format!("{rel_path}/");
    let hi = format!("{rel_path}0");
    conn.execute(
        "DELETE FROM local_media_meta WHERE rel_path = ?1 OR (rel_path >= ?2 AND rel_path < ?3)",
        params![rel_path, lo, hi],
    )?;
    Ok(())
}

// -------------------------------------------------------------------------
// Local Recent Tags Cache
// -------------------------------------------------------------------------

pub fn load_recent_tags(conn: &Connection) -> Result<HashMap<TagId, i64>> {
    let mut map = HashMap::new();
    let mut stmt = conn.prepare("SELECT tag_id, last_used_at FROM local_recent_tags")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    for row in rows {
        let (ts, last_used_at) = row?;
        if let Ok(tag_id) = TagId::from_str(&ts) {
            map.insert(tag_id, last_used_at);
        }
    }
    Ok(map)
}

pub fn upsert_recent_tag(
    conn: &Connection,
    tag_id: TagId,
    last_used_at: i64,
    max_rows: usize,
) -> Result<()> {
    conn.execute(
        "INSERT INTO local_recent_tags (tag_id, last_used_at)
         VALUES (?1, ?2)
         ON CONFLICT(tag_id) DO UPDATE SET
             last_used_at = MAX(local_recent_tags.last_used_at, excluded.last_used_at)",
        params![tag_id.to_string(), last_used_at],
    )?;
    conn.execute(
        "DELETE FROM local_recent_tags
         WHERE tag_id NOT IN (
             SELECT tag_id FROM local_recent_tags
             ORDER BY last_used_at DESC, tag_id ASC
             LIMIT ?1
         )",
        params![max_rows as i64],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_database_initializes_to_current_version() {
        let conn = Connection::open_in_memory().unwrap();
        init_connection(&conn).unwrap();

        let version: i32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, DB_VERSION);
        assert!(is_domain_empty(&conn).unwrap());
        assert!(load_local_file_ids(&conn).unwrap().is_empty());
        assert!(load_media_meta_cache(&conn).unwrap().is_empty());
    }

    #[test]
    fn newer_database_version_errors_without_dropping_data() {
        let conn = Connection::open_in_memory().unwrap();
        let future_version = DB_VERSION + 1;
        conn.execute_batch(&format!(
            "CREATE TABLE tags (id TEXT PRIMARY KEY, name TEXT);
             INSERT INTO tags (id, name) VALUES ('t1', 'keep-me');
             PRAGMA user_version = {future_version};"
        ))
        .unwrap();

        let err = init_connection(&conn).unwrap_err();
        assert!(matches!(
            err,
            TaggyError::DatabaseTooNew {
                db_version,
                app_version,
            } if db_version == future_version && app_version == DB_VERSION
        ));

        let preserved: String = conn
            .query_row("SELECT name FROM tags WHERE id = 't1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(preserved, "keep-me");
    }

    #[test]
    fn older_unrecognized_database_version_errors_without_dropping_data() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE tags (id TEXT PRIMARY KEY, name TEXT);
             INSERT INTO tags (id, name) VALUES ('t1', 'legacy-row');
             PRAGMA user_version = 2;",
        )
        .unwrap();

        let err = init_connection(&conn).unwrap_err();
        assert!(matches!(
            err,
            TaggyError::UnsupportedDatabaseVersion {
                db_version: 2,
                app_version,
            } if app_version == DB_VERSION
        ));

        let preserved: String = conn
            .query_row("SELECT name FROM tags WHERE id = 't1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(preserved, "legacy-row");
    }

    #[test]
    fn local_file_ids_replaces_conflicting_entry_or_inode() {
        let conn = open_in_memory().unwrap();
        let e1 = EntryId::new_v7();
        let e2 = EntryId::new_v7();
        let fid_a = OsFileId {
            volume_id: "dev:1".into(),
            file_id: "ino:10".into(),
        };
        let fid_b = OsFileId {
            volume_id: "dev:1".into(),
            file_id: "ino:20".into(),
        };

        set_local_file_id(&conn, e1, &fid_a, 100).unwrap();
        assert_eq!(load_local_file_ids(&conn).unwrap().get(&e1), Some(&fid_a));

        set_local_file_id(&conn, e2, &fid_a, 200).unwrap();
        let loaded = load_local_file_ids(&conn).unwrap();
        assert!(!loaded.contains_key(&e1));
        assert_eq!(loaded.get(&e2), Some(&fid_a));

        set_local_file_id(&conn, e2, &fid_b, 300).unwrap();
        assert_eq!(load_local_file_ids(&conn).unwrap().get(&e2), Some(&fid_b));

        delete_local_file_id(&conn, e2).unwrap();
        assert!(load_local_file_ids(&conn).unwrap().is_empty());
    }

    #[test]
    fn unified_media_meta_upsert_rename_delete_and_dims_compat() {
        let mut conn = open_in_memory().unwrap();
        upsert_media_meta(
            &mut conn,
            &[
                (
                    "dir/clip.mp4".into(),
                    MediaMeta {
                        size: 500,
                        mtime_ms: 42,
                        width: Some(1920),
                        height: Some(1080),
                        duration_ms: Some(12_345),
                    },
                ),
                (
                    "dir_other/b.png".into(),
                    MediaMeta {
                        size: 200,
                        mtime_ms: 20,
                        width: Some(100),
                        height: Some(100),
                        duration_ms: None,
                    },
                ),
            ],
        )
        .unwrap();

        // upsert_media_dims with same size/mtime preserves duration_ms.
        upsert_media_dims(
            &mut conn,
            &[("dir/clip.mp4".into(), 500, 42, Some((1920, 1080)))],
        )
        .unwrap();
        assert_eq!(
            get_media_meta(&conn, "dir/clip.mp4")
                .unwrap()
                .unwrap()
                .duration_ms,
            Some(12_345)
        );

        // Rename migrates both dimensions and duration_ms.
        rename_media_meta(&conn, "dir", "renamed").unwrap();
        assert!(get_media_meta(&conn, "dir/clip.mp4").unwrap().is_none());
        assert_eq!(
            get_media_meta(&conn, "renamed/clip.mp4").unwrap(),
            Some(MediaMeta {
                size: 500,
                mtime_ms: 42,
                width: Some(1920),
                height: Some(1080),
                duration_ms: Some(12_345),
            })
        );

        // upsert_media_dims with changed size clears stale duration_ms.
        upsert_media_dims(
            &mut conn,
            &[("renamed/clip.mp4".into(), 999, 42, Some((1280, 720)))],
        )
        .unwrap();
        assert_eq!(
            get_media_meta(&conn, "renamed/clip.mp4")
                .unwrap()
                .unwrap()
                .duration_ms,
            None
        );

        delete_media_meta(&conn, "renamed").unwrap();
        assert!(get_media_meta(&conn, "renamed/clip.mp4").unwrap().is_none());
        assert!(get_media_meta(&conn, "dir_other/b.png").unwrap().is_some());
    }

    #[test]
    fn recent_tags_upsert_prunes_cascades_and_upgrades_existing_v3_db() {
        let conn = open_in_memory().unwrap();
        let t1 = TagId::new_v7();
        let t2 = TagId::new_v7();
        let t3 = TagId::new_v7();
        for (id, name) in [(t1, "a"), (t2, "b"), (t3, "c")] {
            conn.execute(
                "INSERT INTO tags (id, name, is_divider, sort_order) VALUES (?1, ?2, 0, 0)",
                params![id.to_string(), name],
            )
            .unwrap();
        }

        upsert_recent_tag(&conn, t1, 100, 2).unwrap();
        upsert_recent_tag(&conn, t2, 200, 2).unwrap();
        upsert_recent_tag(&conn, t3, 300, 2).unwrap();

        let loaded = load_recent_tags(&conn).unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(!loaded.contains_key(&t1));
        assert_eq!(loaded.get(&t2), Some(&200));
        assert_eq!(loaded.get(&t3), Some(&300));

        // Deleting a tag cascades into local_recent_tags.
        conn.execute("DELETE FROM tags WHERE id = ?1", params![t3.to_string()])
            .unwrap();
        let after_delete = load_recent_tags(&conn).unwrap();
        assert_eq!(after_delete.len(), 1);
        assert_eq!(after_delete.get(&t2), Some(&200));

        // Existing v3 DB without local_recent_tags gets upgraded non-destructively.
        conn.execute("DROP TABLE local_recent_tags", []).unwrap();
        init_connection(&conn).unwrap();
        assert!(load_recent_tags(&conn).unwrap().is_empty());
        let tag_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM tags", [], |r| r.get(0))
            .unwrap();
        assert_eq!(tag_count, 2);
    }

    #[test]
    fn upgrades_v3_database_to_v4_preserving_entries_and_tags() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE tags (
                 id         TEXT PRIMARY KEY,
                 name       TEXT NOT NULL,
                 parent_id  TEXT,
                 color      TEXT,
                 is_divider INTEGER NOT NULL DEFAULT 0,
                 sort_order INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE entries (
                 id           TEXT PRIMARY KEY,
                 rel_path     TEXT NOT NULL UNIQUE,
                 kind         TEXT NOT NULL,
                 status       TEXT NOT NULL,
                 size         INTEGER,
                 mtime_ms     INTEGER,
                 quick_hash   TEXT,
                 content_hash TEXT,
                 dir_sig_json TEXT
             );
             CREATE TABLE entry_tags (
                 entry_id TEXT NOT NULL,
                 tag_id   TEXT NOT NULL,
                 PRIMARY KEY (entry_id, tag_id),
                 FOREIGN KEY (entry_id) REFERENCES entries(id) ON DELETE CASCADE,
                 FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
             );
             INSERT INTO tags (id, name) VALUES ('t1', 'fav');
             INSERT INTO entries (id, rel_path, kind, status, size, mtime_ms)
             VALUES ('e1', '2.png', 'file', 'missing', 10, 100);
             INSERT INTO entry_tags (entry_id, tag_id) VALUES ('e1', 't1');
             PRAGMA user_version = 3;",
        )
        .unwrap();

        init_connection(&conn).unwrap();

        let version: i32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, DB_VERSION);
        let fk: i32 = conn
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fk, 1);

        let tag_links: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM entry_tags WHERE entry_id = 'e1' AND tag_id = 't1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tag_links, 1);

        // A present entry can now coexist with a missing entry at the same rel_path.
        conn.execute(
            "INSERT INTO entries (id, rel_path, kind, status, size, mtime_ms)
             VALUES ('e2', '2.png', 'file', 'present', 20, 200)",
            [],
        )
        .unwrap();

        // Two present entries at the same rel_path must still be rejected.
        let dup_present = conn.execute(
            "INSERT INTO entries (id, rel_path, kind, status, size, mtime_ms)
             VALUES ('e3', '2.png', 'file', 'present', 30, 300)",
            [],
        );
        assert!(dup_present.is_err());
    }
}
