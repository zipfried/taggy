use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::error::Result;
use crate::id::{EntryId, TagId};
use crate::os_id::OsFileId;
use crate::workspace::{MediaDimsCache, MediaDimsRow};

use super::{MediaMeta, MediaMetaCache};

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
    conn: &mut Connection,
    entry_id: EntryId,
    fid: &OsFileId,
    now_ms: i64,
) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let es = entry_id.to_string();
    tx.execute(
        "DELETE FROM local_file_ids WHERE (volume_id = ?1 AND file_id = ?2) OR entry_id = ?3",
        params![fid.volume_id, fid.file_id, es],
    )?;
    tx.execute(
        "INSERT INTO local_file_ids (entry_id, volume_id, file_id, updated_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![es, fid.volume_id, fid.file_id, now_ms],
    )?;
    tx.commit()?;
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
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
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
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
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

pub(super) fn rename_media_meta_in_tx(
    tx: &Transaction<'_>,
    old_rel: &str,
    new_rel: &str,
) -> Result<()> {
    if old_rel == new_rel {
        return Ok(());
    }
    let lo = format!("{old_rel}/");
    let hi = format!("{old_rel}0");
    let existing: Vec<String> = {
        let mut stmt = tx.prepare(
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
        tx.execute(
            "DELETE FROM local_media_meta WHERE rel_path = ?1",
            params![updated],
        )?;
        tx.execute(
            "UPDATE local_media_meta SET rel_path = ?1 WHERE rel_path = ?2",
            params![updated, cur],
        )?;
    }
    Ok(())
}

pub(super) fn delete_media_meta_in_tx(tx: &Transaction<'_>, rel_path: &str) -> Result<()> {
    let lo = format!("{rel_path}/");
    let hi = format!("{rel_path}0");
    tx.execute(
        "DELETE FROM local_media_meta WHERE rel_path = ?1 OR (rel_path >= ?2 AND rel_path < ?3)",
        params![rel_path, lo, hi],
    )?;
    Ok(())
}

pub fn rename_media_meta(conn: &mut Connection, old_rel: &str, new_rel: &str) -> Result<()> {
    if old_rel == new_rel {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    rename_media_meta_in_tx(&tx, old_rel, new_rel)?;
    tx.commit()?;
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

/// Remove cached `local_media_meta` rows whose `rel_path` is no longer present in `live_paths`.
/// Returns the number of pruned rows.
pub fn prune_orphan_media_meta(
    conn: &mut Connection,
    live_paths: &HashSet<String>,
) -> Result<usize> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let stale: Vec<String> = {
        let mut stmt = tx.prepare("SELECT rel_path FROM local_media_meta")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            let rel = row?;
            if !live_paths.contains(&rel) {
                out.push(rel);
            }
        }
        out
    };
    if stale.is_empty() {
        return Ok(0);
    }
    {
        let mut del = tx.prepare_cached("DELETE FROM local_media_meta WHERE rel_path = ?1")?;
        for rel in &stale {
            del.execute(params![rel])?;
        }
    }
    tx.commit()?;
    Ok(stale.len())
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
    conn: &mut Connection,
    tag_id: TagId,
    last_used_at: i64,
    max_rows: usize,
) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if max_rows == 0 {
        tx.execute("DELETE FROM local_recent_tags", [])?;
    } else {
        tx.execute(
            "INSERT INTO local_recent_tags (tag_id, last_used_at)
             VALUES (?1, ?2)
             ON CONFLICT(tag_id) DO UPDATE SET
                 last_used_at = MAX(local_recent_tags.last_used_at, excluded.last_used_at)",
            params![tag_id.to_string(), last_used_at],
        )?;
        tx.execute(
            "DELETE FROM local_recent_tags
             WHERE tag_id NOT IN (
                 SELECT tag_id FROM local_recent_tags
                 ORDER BY last_used_at DESC, tag_id ASC
                 LIMIT ?1
             )",
            params![max_rows as i64],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn trim_recent_tags(conn: &mut Connection, max_rows: usize) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if max_rows == 0 {
        tx.execute("DELETE FROM local_recent_tags", [])?;
    } else {
        tx.execute(
            "DELETE FROM local_recent_tags
             WHERE tag_id NOT IN (
                 SELECT tag_id FROM local_recent_tags
                 ORDER BY last_used_at DESC, tag_id ASC
                 LIMIT ?1
             )",
            params![max_rows as i64],
        )?;
    }
    tx.commit()?;
    Ok(())
}
