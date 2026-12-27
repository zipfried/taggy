use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use rusqlite::{Connection, TransactionBehavior, params};

use crate::domain::{DomainState, EntryKind, EntryState, EntryStatus, SavedViewState, TagState};
use crate::error::Result;
use crate::id::{EntryId, SavedViewId, TagId};

use super::LoadDiagnostics;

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
    if link_count > 0 {
        return Ok(false);
    }
    let view_count: i64 = conn.query_row("SELECT COUNT(*) FROM saved_views", [], |r| r.get(0))?;
    Ok(view_count == 0)
}

pub fn load_domain_state_with_diagnostics(
    conn: &Connection,
) -> Result<(DomainState, LoadDiagnostics)> {
    let mut diag = LoadDiagnostics::default();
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
                diag.skipped_tags += 1;
                continue;
            };
            let parent_id = match parent_s {
                Some(s) => match TagId::from_str(&s) {
                    Ok(pid) => Some(pid),
                    Err(_) => {
                        diag.invalid_tag_parents += 1;
                        None
                    }
                },
                None => None,
            };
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
                diag.skipped_entries += 1;
                continue;
            };
            let kind = match EntryKind::try_parse(&kind_s) {
                Some(k) => k,
                None => {
                    diag.invalid_entry_kinds += 1;
                    EntryKind::File
                }
            };
            let status = match EntryStatus::try_parse(&status_s) {
                Some(s) => s,
                None => {
                    diag.invalid_entry_statuses += 1;
                    EntryStatus::Present
                }
            };
            entries.insert(
                id,
                EntryState {
                    id,
                    kind,
                    rel_path,
                    size: size.map(|v| v.max(0) as u64),
                    mtime_ms,
                    quick_hash,
                    content_hash,
                    dir_sig,
                    status,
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
            } else {
                diag.skipped_entry_tags += 1;
            }
        }
    }

    let mut saved_views: HashMap<SavedViewId, SavedViewState> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, name, query, sort_order, dir_scope, dir_recursive, sort_idx
             FROM saved_views",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
            ))
        })?;
        for row in rows {
            let (id_s, name, query, sort_order, dir_scope, dir_recursive, sort_idx) = row?;
            let Ok(id) = SavedViewId::from_str(&id_s) else {
                diag.skipped_saved_views += 1;
                continue;
            };
            saved_views.insert(
                id,
                SavedViewState {
                    id,
                    name,
                    query,
                    sort_order,
                    dir_scope,
                    dir_recursive: dir_recursive != 0,
                    sort_idx,
                },
            );
        }
    }

    let mut tag_aliases: HashMap<TagId, Vec<String>> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT tag_id, alias FROM tag_aliases ORDER BY rowid")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (ts, alias) = row?;
            if let Ok(tid) = TagId::from_str(&ts)
                && tags.get(&tid).is_some_and(|t| !t.is_divider)
                && !alias.trim().is_empty()
            {
                tag_aliases.entry(tid).or_default().push(alias);
            } else {
                diag.skipped_tag_aliases += 1;
            }
        }
    }

    let mut state = DomainState {
        tags,
        entries,
        entry_tags,
        saved_views,
        tag_aliases,
        ..Default::default()
    };
    state.finalize();
    Ok((state, diag))
}

pub fn load_domain_state(conn: &Connection) -> Result<DomainState> {
    let (state, diag) = load_domain_state_with_diagnostics(conn)?;
    if !diag.is_clean() {
        eprintln!("[taggy-core] load_domain_state encountered corrupt/coerced rows: {diag:?}");
    }
    Ok(state)
}

pub fn replace_domain_state(conn: &mut Connection, state: &DomainState) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "DELETE FROM entry_tags;
         DELETE FROM tag_aliases;
         DELETE FROM entries;
         DELETE FROM tags;
         DELETE FROM saved_views;",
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
    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO saved_views (id, name, query, sort_order, dir_scope, dir_recursive, sort_idx)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        for v in state.saved_views.values() {
            stmt.execute(params![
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
    {
        let mut stmt = tx.prepare_cached(
            "INSERT OR IGNORE INTO tag_aliases (tag_id, alias, alias_lower) VALUES (?1, ?2, ?3)",
        )?;
        for (&tid, aliases) in &state.tag_aliases {
            if state.tags.get(&tid).is_some_and(|t| !t.is_divider) {
                let tid_s = tid.to_string();
                for alias in aliases {
                    stmt.execute(params![&tid_s, alias, alias.to_lowercase()])?;
                }
            }
        }
    }
    tx.commit()?;
    Ok(())
}
