//! One-time read-only migration from legacy v1/v2 workspaces
//! (`.taggy/oplog/*.jsonl` + `.taggy/local/index.sqlite`) into `.taggy/taggy.sqlite`.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::str::FromStr;

use rusqlite::{Connection, OpenFlags, params};
use serde::Deserialize;

use crate::db::replace_domain_state;
use crate::domain::{DeleteTagMode, DomainState, EntryKind, EntryState, EntryStatus, TagState};
use crate::error::Result;
use crate::id::{EntryId, TagId};
use crate::workspace_fs::{legacy_index_db_path, legacy_oplog_dir};

#[derive(Debug, Deserialize)]
struct LegacyOp {
    hlc: String,
    op_id: String,
    #[serde(flatten)]
    kind: LegacyOpKind,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum LegacyOpKind {
    CreateTag {
        tag_id: TagId,
        parent_id: Option<TagId>,
        #[serde(default)]
        is_divider: bool,
        name: String,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        sort_order: i64,
    },
    RenameTag {
        tag_id: TagId,
        name: String,
    },
    MoveTag {
        tag_id: TagId,
        new_parent_id: Option<TagId>,
    },
    RecolorTag {
        tag_id: TagId,
        color: Option<String>,
    },
    ReorderTag {
        tag_id: TagId,
        sort_order: i64,
    },
    DeleteTag {
        tag_id: TagId,
        mode: DeleteTagMode,
    },
    UpsertEntry {
        entry_id: EntryId,
        entry_kind: EntryKind,
        rel_path: String,
        #[serde(default)]
        size: Option<u64>,
        #[serde(default)]
        mtime_ms: Option<i64>,
        #[serde(default)]
        quick_hash: Option<String>,
        #[serde(default)]
        content_hash: Option<String>,
        #[serde(default)]
        dir_sig: Option<String>,
    },
    MoveEntry {
        entry_id: EntryId,
        rel_path: String,
    },
    MarkMissing {
        entry_id: EntryId,
    },
    DeleteEntry {
        entry_id: EntryId,
    },
    TagEntry {
        entry_id: EntryId,
        tag_id: TagId,
    },
    UntagEntry {
        entry_id: EntryId,
        tag_id: TagId,
    },
}

struct LegacyTag {
    id: TagId,
    parent_id: Option<TagId>,
    is_divider: bool,
    name: String,
    color: Option<String>,
    sort_order: i64,
    deleted: bool,
    name_hlc: String,
    parent_hlc: String,
    color_hlc: String,
    sort_order_hlc: String,
    updated_hlc: String,
}

struct LegacyEntry {
    id: EntryId,
    kind: EntryKind,
    rel_path: String,
    size: Option<u64>,
    mtime_ms: Option<i64>,
    quick_hash: Option<String>,
    content_hash: Option<String>,
    dir_sig: Option<String>,
    status: EntryStatus,
    deleted: bool,
    updated_hlc: String,
    path_hlc: String,
    status_hlc: String,
}

pub(crate) fn has_legacy_oplogs(root: &Path) -> bool {
    let dir = legacy_oplog_dir(root);
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    rd.flatten()
        .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("jsonl"))
}

pub(crate) fn has_legacy_local_db(root: &Path) -> bool {
    legacy_index_db_path(root).is_file()
}

pub(crate) fn migrate_legacy_workspace(
    root: &Path,
    conn: &mut Connection,
    import_oplogs: bool,
    import_local_db: bool,
) -> Result<()> {
    if import_oplogs {
        let state = replay_legacy_oplogs(root)?;
        replace_domain_state(conn, &state)?;
    }
    if import_local_db {
        let _ = migrate_legacy_local_db(&legacy_index_db_path(root), conn);
    }
    Ok(())
}

fn read_legacy_ops(root: &Path) -> Result<Vec<LegacyOp>> {
    let mut ops = Vec::new();
    let dir = legacy_oplog_dir(root);
    if !dir.is_dir() {
        return Ok(ops);
    }
    let mut files: Vec<_> = std::fs::read_dir(&dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jsonl"))
        .collect();
    files.sort();

    for path in files {
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let reader = BufReader::new(file);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(op) = serde_json::from_str::<LegacyOp>(trimmed) {
                ops.push(op);
            }
        }
    }
    ops.sort_by(|a, b| a.hlc.cmp(&b.hlc).then_with(|| a.op_id.cmp(&b.op_id)));
    Ok(ops)
}

fn would_create_cycle(
    tags: &HashMap<TagId, LegacyTag>,
    tag_id: TagId,
    new_parent_id: Option<TagId>,
) -> bool {
    let mut cur = new_parent_id;
    let mut visited = HashSet::new();
    while let Some(pid) = cur {
        if pid == tag_id || !visited.insert(pid) {
            return true;
        }
        cur = tags
            .get(&pid)
            .filter(|t| !t.deleted)
            .and_then(|t| t.parent_id);
    }
    false
}

fn collect_tree_descendants(tags: &HashMap<TagId, LegacyTag>, root_id: TagId) -> Vec<TagId> {
    let mut result = vec![root_id];
    let mut i = 0;
    while i < result.len() {
        let cur = result[i];
        i += 1;
        for t in tags.values() {
            if !t.deleted && t.parent_id == Some(cur) && !result.contains(&t.id) {
                result.push(t.id);
            }
        }
    }
    result
}

fn replay_legacy_oplogs(root: &Path) -> Result<DomainState> {
    let ops = read_legacy_ops(root)?;
    let mut raw_tags: HashMap<TagId, LegacyTag> = HashMap::new();
    let mut raw_entries: HashMap<EntryId, LegacyEntry> = HashMap::new();
    let mut raw_entry_tags: HashMap<(EntryId, TagId), (bool, String)> = HashMap::new();

    for op in ops {
        let hlc = op.hlc;
        match op.kind {
            LegacyOpKind::CreateTag {
                tag_id,
                parent_id,
                is_divider,
                name,
                color,
                sort_order,
            } => {
                raw_tags.entry(tag_id).or_insert_with(|| LegacyTag {
                    id: tag_id,
                    parent_id,
                    is_divider,
                    name,
                    color,
                    sort_order,
                    deleted: false,
                    name_hlc: hlc.clone(),
                    parent_hlc: hlc.clone(),
                    color_hlc: hlc.clone(),
                    sort_order_hlc: hlc.clone(),
                    updated_hlc: hlc,
                });
            }
            LegacyOpKind::RenameTag { tag_id, name } => {
                if let Some(t) = raw_tags.get_mut(&tag_id)
                    && hlc >= t.name_hlc
                {
                    t.name = name;
                    t.name_hlc = hlc.clone();
                    if hlc > t.updated_hlc {
                        t.updated_hlc = hlc;
                    }
                }
            }
            LegacyOpKind::MoveTag {
                tag_id,
                new_parent_id,
            } => {
                let parent_ok = new_parent_id
                    .is_none_or(|pid| raw_tags.get(&pid).is_none_or(|p| !p.is_divider));
                if parent_ok
                    && let Some(t) = raw_tags.get(&tag_id)
                    && hlc >= t.parent_hlc
                    && !would_create_cycle(&raw_tags, tag_id, new_parent_id)
                    && let Some(t) = raw_tags.get_mut(&tag_id)
                {
                    t.parent_id = new_parent_id;
                    t.parent_hlc = hlc.clone();
                    if hlc > t.updated_hlc {
                        t.updated_hlc = hlc;
                    }
                }
            }
            LegacyOpKind::RecolorTag { tag_id, color } => {
                if let Some(t) = raw_tags.get_mut(&tag_id)
                    && hlc >= t.color_hlc
                {
                    t.color = color;
                    t.color_hlc = hlc.clone();
                    if hlc > t.updated_hlc {
                        t.updated_hlc = hlc;
                    }
                }
            }
            LegacyOpKind::ReorderTag { tag_id, sort_order } => {
                if let Some(t) = raw_tags.get_mut(&tag_id)
                    && hlc >= t.sort_order_hlc
                {
                    t.sort_order = sort_order;
                    t.sort_order_hlc = hlc.clone();
                    if hlc > t.updated_hlc {
                        t.updated_hlc = hlc;
                    }
                }
            }
            LegacyOpKind::DeleteTag { tag_id, mode } => {
                if let Some(target) = raw_tags.get(&tag_id) {
                    let parent_of_deleted = target.parent_id;
                    match mode {
                        DeleteTagMode::PromoteChildren => {
                            for t in raw_tags.values_mut() {
                                if !t.deleted && t.parent_id == Some(tag_id) {
                                    t.parent_id = parent_of_deleted;
                                    if hlc > t.parent_hlc {
                                        t.parent_hlc = hlc.clone();
                                    }
                                    if hlc > t.updated_hlc {
                                        t.updated_hlc = hlc.clone();
                                    }
                                }
                            }
                            if let Some(t) = raw_tags.get_mut(&tag_id) {
                                t.deleted = true;
                                if hlc > t.updated_hlc {
                                    t.updated_hlc = hlc;
                                }
                            }
                        }
                        DeleteTagMode::Cascade => {
                            let desc = collect_tree_descendants(&raw_tags, tag_id);
                            for id in desc {
                                if let Some(t) = raw_tags.get_mut(&id) {
                                    t.deleted = true;
                                    if hlc > t.updated_hlc {
                                        t.updated_hlc = hlc.clone();
                                    }
                                }
                            }
                        }
                    }
                }
            }
            LegacyOpKind::UpsertEntry {
                entry_id,
                entry_kind,
                rel_path,
                size,
                mtime_ms,
                quick_hash,
                content_hash,
                dir_sig,
            } => {
                raw_entries
                    .entry(entry_id)
                    .and_modify(|e| {
                        if hlc >= e.path_hlc {
                            e.rel_path = rel_path.clone();
                            e.path_hlc = hlc.clone();
                        }
                        if hlc >= e.status_hlc {
                            e.status = EntryStatus::Present;
                            e.deleted = false;
                            e.status_hlc = hlc.clone();
                        }
                        if hlc >= e.updated_hlc {
                            e.kind = entry_kind;
                            if size.is_some() {
                                e.size = size;
                            }
                            if mtime_ms.is_some() {
                                e.mtime_ms = mtime_ms;
                            }
                            if quick_hash.is_some() {
                                e.quick_hash = quick_hash.clone();
                            }
                            if content_hash.is_some() {
                                e.content_hash = content_hash.clone();
                            }
                            if dir_sig.is_some() {
                                e.dir_sig = dir_sig.clone();
                            }
                            e.updated_hlc = hlc.clone();
                        }
                    })
                    .or_insert_with(|| LegacyEntry {
                        id: entry_id,
                        kind: entry_kind,
                        rel_path,
                        size,
                        mtime_ms,
                        quick_hash,
                        content_hash,
                        dir_sig,
                        status: EntryStatus::Present,
                        deleted: false,
                        updated_hlc: hlc.clone(),
                        path_hlc: hlc.clone(),
                        status_hlc: hlc,
                    });
            }
            LegacyOpKind::MoveEntry { entry_id, rel_path } => {
                if let Some(e) = raw_entries.get_mut(&entry_id)
                    && hlc >= e.path_hlc
                {
                    e.rel_path = rel_path;
                    e.path_hlc = hlc.clone();
                    if hlc >= e.status_hlc {
                        e.status = EntryStatus::Present;
                        e.deleted = false;
                        e.status_hlc = hlc.clone();
                    }
                    if hlc > e.updated_hlc {
                        e.updated_hlc = hlc;
                    }
                }
            }
            LegacyOpKind::MarkMissing { entry_id } => {
                if let Some(e) = raw_entries.get_mut(&entry_id)
                    && hlc >= e.status_hlc
                {
                    e.status = EntryStatus::Missing;
                    e.status_hlc = hlc.clone();
                    if hlc > e.updated_hlc {
                        e.updated_hlc = hlc;
                    }
                }
            }
            LegacyOpKind::DeleteEntry { entry_id } => {
                if let Some(e) = raw_entries.get_mut(&entry_id)
                    && hlc >= e.status_hlc
                {
                    e.deleted = true;
                    e.status_hlc = hlc.clone();
                    if hlc > e.updated_hlc {
                        e.updated_hlc = hlc;
                    }
                }
            }
            LegacyOpKind::TagEntry { entry_id, tag_id } => {
                let key = (entry_id, tag_id);
                let accept = raw_entry_tags
                    .get(&key)
                    .map(|(_, h)| hlc >= *h)
                    .unwrap_or(true);
                if accept {
                    raw_entry_tags.insert(key, (true, hlc));
                }
            }
            LegacyOpKind::UntagEntry { entry_id, tag_id } => {
                let key = (entry_id, tag_id);
                let accept = raw_entry_tags
                    .get(&key)
                    .map(|(_, h)| hlc >= *h)
                    .unwrap_or(true);
                if accept {
                    raw_entry_tags.insert(key, (false, hlc));
                }
            }
        }
    }

    // Build clean tags (resolve effective parents & bake HLC-ordered collision names).
    let mut active_tag_ids: Vec<TagId> = raw_tags
        .values()
        .filter(|t| !t.deleted)
        .map(|t| t.id)
        .collect();
    active_tag_ids.sort_by(|a, b| {
        let ta = &raw_tags[a];
        let tb = &raw_tags[b];
        ta.name_hlc.cmp(&tb.name_hlc).then_with(|| a.cmp(b))
    });

    let mut eff_parent: HashMap<TagId, Option<TagId>> = HashMap::new();
    for &id in &active_tag_ids {
        let mut cur = raw_tags[&id].parent_id;
        let mut seen = HashSet::new();
        seen.insert(id);
        let mut found = None;
        while let Some(pid) = cur {
            if !seen.insert(pid) {
                break;
            }
            let Some(p) = raw_tags.get(&pid) else {
                break;
            };
            if !p.deleted && !p.is_divider {
                found = Some(pid);
                break;
            }
            cur = p.parent_id;
        }
        eff_parent.insert(id, found);
    }

    let mut used_names: HashSet<(Option<TagId>, String)> = HashSet::new();
    let mut tags: HashMap<TagId, TagState> = HashMap::new();
    for id in active_tag_ids {
        let t = &raw_tags[&id];
        let parent_id = eff_parent.get(&id).copied().flatten();
        let name = if t.is_divider {
            t.name.clone()
        } else {
            let key = (parent_id, t.name.to_lowercase());
            if used_names.insert(key) {
                t.name.clone()
            } else {
                let mut n = 2_u32;
                loop {
                    let cand = format!("{} ({n})", t.name);
                    if used_names.insert((parent_id, cand.to_lowercase())) {
                        break cand;
                    }
                    n += 1;
                }
            }
        };
        tags.insert(
            id,
            TagState {
                id,
                parent_id,
                is_divider: t.is_divider,
                name,
                color: t.color.clone(),
                sort_order: t.sort_order,
            },
        );
    }

    // Build clean entries, deduplicating rel_path by latest (path_hlc, id) to satisfy UNIQUE(rel_path).
    let mut active_entries: Vec<&LegacyEntry> =
        raw_entries.values().filter(|e| !e.deleted).collect();
    active_entries.sort_by(|a, b| {
        b.path_hlc
            .cmp(&a.path_hlc)
            .then_with(|| b.status.as_str().cmp(a.status.as_str()))
            .then_with(|| b.id.cmp(&a.id))
    });
    let mut used_paths: HashSet<String> = HashSet::new();
    let mut entries: HashMap<EntryId, EntryState> = HashMap::new();
    for e in active_entries {
        if !used_paths.insert(e.rel_path.clone()) {
            continue;
        }
        entries.insert(
            e.id,
            EntryState {
                id: e.id,
                kind: e.kind,
                rel_path: e.rel_path.clone(),
                size: e.size,
                mtime_ms: e.mtime_ms,
                quick_hash: e.quick_hash.clone(),
                content_hash: e.content_hash.clone(),
                dir_sig: e.dir_sig.clone(),
                status: e.status,
            },
        );
    }

    let mut entry_tags: HashSet<(EntryId, TagId)> = HashSet::new();
    for ((eid, tid), (active, _)) in raw_entry_tags {
        if active && entries.contains_key(&eid) && tags.get(&tid).is_some_and(|t| !t.is_divider) {
            entry_tags.insert((eid, tid));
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

fn migrate_legacy_local_db(legacy_path: &Path, target: &mut Connection) -> Result<()> {
    if !legacy_path.is_file() {
        return Ok(());
    }
    let old = Connection::open_with_flags(legacy_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tx = target.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

    if let Ok(mut stmt) =
        old.prepare("SELECT entry_id, volume_id, file_id, updated_at FROM local_file_ids")
    {
        let mut ins = tx.prepare_cached(
            "INSERT OR IGNORE INTO local_file_ids (entry_id, volume_id, file_id, updated_at)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows.flatten() {
            if EntryId::from_str(&row.0).is_ok() {
                let _ = ins.execute(params![row.0, row.1, row.2, row.3]);
            }
        }
    }

    if let Ok(mut stmt) =
        old.prepare("SELECT rel_path, size, mtime_ms, width, height FROM local_media_meta")
    {
        let mut ins = tx.prepare_cached(
            "INSERT OR IGNORE INTO local_media_meta (rel_path, size, mtime_ms, width, height, duration_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<i64>>(4)?,
            ))
        })?;
        for row in rows.flatten() {
            let _ = ins.execute(params![row.0, row.1, row.2, row.3, row.4]);
        }
    }

    tx.commit()?;
    Ok(())
}
