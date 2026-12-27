use rusqlite::{Connection, TransactionBehavior, params};

use crate::domain::{DomainPatch, MediaMetaOp};
use crate::error::Result;

use super::local::{delete_media_meta_in_tx, rename_media_meta_in_tx};

/// Atomically persist a `DomainPatch` (`forward = true` applies after-state; `false` restores before-state)
/// in a single SQLite transaction. Preserves `entry_tags` on entry updates and avoids partial unique index
/// `idx_entries_present_rel_path` collisions during swaps/renames.
pub fn apply_domain_patch(conn: &mut Connection, patch: &DomainPatch, forward: bool) -> Result<()> {
    if patch.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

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
    //    `idx_entries_present_rel_path` collisions during swaps or case-only renames without cascading entry_tags.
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

    // 6b. Delete removed saved_views and upsert active saved_views.
    if !patch.saved_views.is_empty() {
        let mut del_sv = tx.prepare_cached("DELETE FROM saved_views WHERE id = ?1")?;
        let mut upsert_sv = tx.prepare_cached(
            "INSERT INTO saved_views (id, name, query, sort_order, dir_scope, dir_recursive, sort_idx)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                 name = excluded.name,
                 query = excluded.query,
                 sort_order = excluded.sort_order,
                 dir_scope = excluded.dir_scope,
                 dir_recursive = excluded.dir_recursive,
                 sort_idx = excluded.sort_idx",
        )?;
        for (&id, (before, after)) in &patch.saved_views {
            let target = if forward { after } else { before };
            match target {
                None => {
                    del_sv.execute(params![id.to_string()])?;
                }
                Some(v) => {
                    upsert_sv.execute(params![
                        v.id.to_string(),
                        v.name,
                        v.query,
                        v.sort_order,
                        v.dir_scope,
                        i64::from(v.dir_recursive),
                        v.sort_idx,
                    ])?;
                }
            }
        }
    }

    // 6c. Sync tag_aliases for modified tags (after tags are upserted so FK holds on Undo).
    if !patch.tag_aliases.is_empty() {
        let mut del_aliases = tx.prepare_cached("DELETE FROM tag_aliases WHERE tag_id = ?1")?;
        let mut ins_alias = tx.prepare_cached(
            "INSERT OR IGNORE INTO tag_aliases (tag_id, alias, alias_lower) VALUES (?1, ?2, ?3)",
        )?;
        for (&tid, (before, after)) in &patch.tag_aliases {
            let target = if forward { after } else { before };
            let tid_s = tid.to_string();
            del_aliases.execute(params![&tid_s])?;
            for alias in target {
                ins_alias.execute(params![&tid_s, alias, alias.to_lowercase()])?;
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

    // 8. Apply local_media_meta cache renames/deletes atomically in the same transaction.
    if forward && !patch.media_meta_ops.is_empty() {
        for op in &patch.media_meta_ops {
            match op {
                MediaMetaOp::Rename { old_rel, new_rel } => {
                    rename_media_meta_in_tx(&tx, old_rel, new_rel)?;
                }
                MediaMetaOp::RenameBatch(pairs) => {
                    if pairs.len() == 1 {
                        rename_media_meta_in_tx(&tx, &pairs[0].0, &pairs[0].1)?;
                    } else if pairs.len() > 1 {
                        let sentinels: Vec<String> = pairs
                            .iter()
                            .enumerate()
                            .map(|(i, _)| format!("__taggy_mv__:{i}"))
                            .collect();
                        for ((old_rel, _), sentinel) in pairs.iter().zip(&sentinels) {
                            rename_media_meta_in_tx(&tx, old_rel, sentinel)?;
                        }
                        for (sentinel, (_, new_rel)) in sentinels.iter().zip(pairs) {
                            rename_media_meta_in_tx(&tx, sentinel, new_rel)?;
                        }
                    }
                }
                MediaMetaOp::Delete { rel_path } => {
                    delete_media_meta_in_tx(&tx, rel_path)?;
                }
            }
        }
    }

    tx.commit()?;
    Ok(())
}
