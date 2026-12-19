use std::collections::HashMap;
use std::path::Path;
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, params};

use crate::error::Result;
use crate::hlc::Hlc;
use crate::id::EntryId;
use crate::os_id::OsFileId;
use crate::workspace::{MediaDimsCache, MediaDimsRow};

const LOCAL_DB_VERSION: i32 = 2;

const LOCAL_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS local_file_ids (
    entry_id   TEXT PRIMARY KEY,
    volume_id  TEXT NOT NULL,
    file_id    TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (volume_id, file_id)
);

CREATE TABLE IF NOT EXISTS local_media_meta (
    rel_path TEXT PRIMARY KEY,
    size     INTEGER NOT NULL,
    mtime_ms INTEGER NOT NULL,
    width    INTEGER,
    height   INTEGER
);

CREATE TABLE IF NOT EXISTS sync_cursors (
    device_id   TEXT PRIMARY KEY,
    byte_offset INTEGER NOT NULL DEFAULT 0,
    last_hlc    TEXT NOT NULL DEFAULT ''
);
"#;

const DROP_ALL_TABLES_SQL: &str = r#"
PRAGMA foreign_keys = OFF;
DROP TABLE IF EXISTS entries_fts;
DROP TABLE IF EXISTS entry_tags;
DROP TABLE IF EXISTS tag_closure;
DROP TABLE IF EXISTS tags;
DROP TABLE IF EXISTS tag_groups;
DROP TABLE IF EXISTS entries;
DROP TABLE IF EXISTS local_file_ids;
DROP TABLE IF EXISTS local_media_meta;
DROP TABLE IF EXISTS sync_cursors;
PRAGMA foreign_keys = ON;
"#;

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
         PRAGMA busy_timeout = 5000;",
    )?;
    let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version != LOCAL_DB_VERSION {
        conn.execute_batch(DROP_ALL_TABLES_SQL)?;
        conn.execute_batch(LOCAL_SCHEMA_SQL)?;
        conn.execute_batch(&format!("PRAGMA user_version = {LOCAL_DB_VERSION};"))?;
    } else {
        conn.execute_batch(LOCAL_SCHEMA_SQL)?;
    }
    Ok(())
}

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
            "INSERT INTO local_media_meta (rel_path, size, mtime_ms, width, height)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(rel_path) DO UPDATE SET
                 size = excluded.size,
                 mtime_ms = excluded.mtime_ms,
                 width = excluded.width,
                 height = excluded.height",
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

pub fn load_sync_cursors(conn: &Connection) -> Result<HashMap<String, u64>> {
    let mut cursors = HashMap::new();
    let mut stmt = conn.prepare("SELECT device_id, byte_offset FROM sync_cursors")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    for row in rows {
        let (dev, off) = row?;
        cursors.insert(dev, off.max(0) as u64);
    }
    Ok(cursors)
}

pub fn max_sync_hlc(conn: &Connection) -> Result<Option<Hlc>> {
    let max_hlc: Option<String> = conn
        .query_row("SELECT MAX(last_hlc) FROM sync_cursors", [], |r| r.get(0))
        .optional()?
        .flatten();
    Ok(max_hlc.and_then(|s| Hlc::from_str(&s).ok()))
}

pub fn upsert_sync_cursor(
    conn: &Connection,
    device_id: &str,
    byte_offset: u64,
    last_hlc: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO sync_cursors (device_id, byte_offset, last_hlc)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(device_id) DO UPDATE SET byte_offset = excluded.byte_offset, last_hlc = excluded.last_hlc",
        params![device_id, byte_offset as i64, last_hlc],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_version_mismatch_wipes_legacy_tables() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE tags (id TEXT PRIMARY KEY, name TEXT);
             CREATE TABLE entries (id TEXT PRIMARY KEY, rel_path TEXT);
             PRAGMA user_version = 1;",
        )
        .unwrap();
        init_connection(&conn).unwrap();

        let version: i32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, LOCAL_DB_VERSION);

        let legacy_exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='tags')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!legacy_exists);
        assert!(load_local_file_ids(&conn).unwrap().is_empty());
        assert!(load_media_dims_cache(&conn).unwrap().is_empty());
        assert!(load_sync_cursors(&conn).unwrap().is_empty());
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

        // Same inode moves to e2 -> e1 mapping evicted
        set_local_file_id(&conn, e2, &fid_a, 200).unwrap();
        let loaded = load_local_file_ids(&conn).unwrap();
        assert!(!loaded.contains_key(&e1));
        assert_eq!(loaded.get(&e2), Some(&fid_a));

        // e2 gets new inode -> old evicted
        set_local_file_id(&conn, e2, &fid_b, 300).unwrap();
        assert_eq!(load_local_file_ids(&conn).unwrap().get(&e2), Some(&fid_b));

        delete_local_file_id(&conn, e2).unwrap();
        assert!(load_local_file_ids(&conn).unwrap().is_empty());
    }

    #[test]
    fn media_meta_upsert_rename_and_delete() {
        let mut conn = open_in_memory().unwrap();
        upsert_media_dims(
            &mut conn,
            &[
                ("dir/a.png".into(), 100, 10, Some((800, 600))),
                ("dir_other/b.png".into(), 200, 20, Some((100, 100))),
            ],
        )
        .unwrap();

        rename_media_meta(&conn, "dir", "renamed").unwrap();
        let cache = load_media_dims_cache(&conn).unwrap();
        assert!(!cache.contains_key("dir/a.png"));
        assert_eq!(cache.get("renamed/a.png"), Some(&(100, 10, Some((800, 600)))));
        assert_eq!(
            cache.get("dir_other/b.png"),
            Some(&(200, 20, Some((100, 100))))
        );

        delete_media_meta(&conn, "renamed").unwrap();
        let cache = load_media_dims_cache(&conn).unwrap();
        assert!(!cache.contains_key("renamed/a.png"));
        assert!(cache.contains_key("dir_other/b.png"));
    }
}
