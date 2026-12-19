use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::db::{
    canonicalize_all_entry_tags, delete_fts_entry, rebuild_tag_closure, upsert_fts_entry,
};
use crate::error::Result;
use crate::hlc::{Hlc, HlcClock};
use crate::id::{DeviceId, EntryId, OpId, TagGroupId, TagId};
use crate::workspace_fs::{oplog_dir, oplog_file_path, snapshots_dir};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotHeader {
    pub snapshot_hlc: Hlc,
    #[serde(default)]
    pub included_hlc: HashMap<String, Hlc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeleteTagMode {
    PromoteChildren,
    Cascade,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Dir,
}

impl EntryKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            EntryKind::File => "file",
            EntryKind::Dir => "dir",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "dir" => EntryKind::Dir,
            _ => EntryKind::File,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatus {
    Present,
    Missing,
}

impl EntryStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            EntryStatus::Present => "present",
            EntryStatus::Missing => "missing",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "missing" => EntryStatus::Missing,
            _ => EntryStatus::Present,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Op {
    pub hlc: Hlc,
    pub op_id: OpId,
    #[serde(flatten)]
    pub kind: OpKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OpKind {
    CreateTagGroup {
        group_id: TagGroupId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tag_id: Option<TagId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_group_id: Option<TagGroupId>,
        name: String,
        #[serde(default)]
        sort_order: i64,
    },
    MoveTagGroup {
        group_id: TagGroupId,
        new_parent_group_id: Option<TagGroupId>,
    },
    RenameTagGroup {
        group_id: TagGroupId,
        name: String,
    },
    ReorderTagGroup {
        group_id: TagGroupId,
        sort_order: i64,
    },
    DeleteTagGroup {
        group_id: TagGroupId,
    },
    CreateTag {
        tag_id: TagId,
        parent_id: Option<TagId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group_id: Option<TagGroupId>,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(default)]
        sort_order: i64,
    },
    SetTagGroup {
        tag_id: TagId,
        group_id: Option<TagGroupId>,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mtime_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quick_hash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content_hash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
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

/// Append a batch of ops to this device's own append-only JSONL oplog file.
pub fn append_ops(root: &Path, device_id: DeviceId, ops: &[Op]) -> Result<()> {
    if ops.is_empty() {
        return Ok(());
    }
    let dir = oplog_dir(root);
    std::fs::create_dir_all(&dir)?;
    let path = oplog_file_path(root, device_id);
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    for op in ops {
        let mut line = serde_json::to_string(op)?;
        line.push('\n');
        file.write_all(line.as_bytes())?;
    }
    file.flush()?;
    file.sync_data()?;
    Ok(())
}

/// Read all ops from the latest `.taggy/snapshots/*.jsonl` (if any) plus every
/// newer op from `oplog/*.jsonl`, tolerating a truncated/malformed line cleanly.
pub fn read_all_ops(root: &Path) -> Result<(Vec<Op>, HashMap<String, u64>)> {
    let mut ops = Vec::new();
    let mut file_sizes = HashMap::new();
    let mut included_hlc: HashMap<String, Hlc> = HashMap::new();

    // Load lexicographically latest snapshot if present.
    let sdir = snapshots_dir(root);
    if sdir.is_dir() {
        let mut snaps: Vec<_> = std::fs::read_dir(&sdir)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jsonl"))
            .collect();
        snaps.sort();
        if let Some(latest) = snaps.last() {
            let stem = latest
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let meta = std::fs::metadata(latest)?;
            file_sizes.insert(format!("snapshot:{stem}"), meta.len());

            let file = File::open(latest)?;
            let reader = BufReader::new(file);
            for (idx, line) in reader.lines().enumerate() {
                let Ok(line) = line else { break };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if idx == 0
                    && let Ok(header) = serde_json::from_str::<SnapshotHeader>(trimmed)
                {
                    included_hlc = header.included_hlc;
                    continue;
                }
                if let Ok(op) = serde_json::from_str::<Op>(trimmed) {
                    ops.push(op);
                }
            }
        }
    }

    let dir = oplog_dir(root);
    if dir.is_dir() {
        let mut files: Vec<_> = std::fs::read_dir(&dir)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jsonl"))
            .collect();
        files.sort();

        for path in files {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let meta = std::fs::metadata(&path)?;
            file_sizes.insert(stem.clone(), meta.len());
            let cutoff = included_hlc.get(&stem).copied();

            let file = File::open(&path)?;
            let reader = BufReader::new(file);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(op) = serde_json::from_str::<Op>(trimmed) {
                    if let Some(c) = cutoff
                        && op.hlc <= c
                    {
                        continue;
                    }
                    ops.push(op);
                }
            }
        }
    }

    ops.sort_by_key(|a| (a.hlc, a.op_id));
    Ok((ops, file_sizes))
}

#[derive(Debug, Clone)]
struct TagGroupState {
    id: TagGroupId,
    parent_tag_id: Option<TagId>,
    parent_group_id: Option<TagGroupId>,
    name: String,
    sort_order: i64,
    deleted: bool,
    name_hlc: Hlc,
    parent_group_hlc: Hlc,
    sort_order_hlc: Hlc,
    updated_hlc: Hlc,
}

#[derive(Debug, Clone)]
struct TagState {
    id: TagId,
    parent_id: Option<TagId>,
    group_id: Option<TagGroupId>,
    name: String,
    color: Option<String>,
    sort_order: i64,
    deleted: bool,
    name_hlc: Hlc,
    parent_hlc: Hlc,
    group_hlc: Hlc,
    color_hlc: Hlc,
    sort_order_hlc: Hlc,
    updated_hlc: Hlc,
}

#[derive(Debug, Clone)]
struct EntryState {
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
    created_hlc: Hlc,
    updated_hlc: Hlc,
    path_hlc: Hlc,
    status_hlc: Hlc,
}

fn would_create_cycle(
    tags: &HashMap<TagId, TagState>,
    tag_id: TagId,
    new_parent_id: Option<TagId>,
) -> bool {
    let mut cur = new_parent_id;
    let mut visited = HashSet::new();
    while let Some(pid) = cur {
        if pid == tag_id || !visited.insert(pid) {
            return true;
        }
        cur = tags.get(&pid).filter(|t| !t.deleted).and_then(|t| t.parent_id);
    }
    false
}

fn would_group_create_cycle(
    groups: &HashMap<TagGroupId, TagGroupState>,
    group_id: TagGroupId,
    new_parent_group_id: Option<TagGroupId>,
) -> bool {
    let mut cur = new_parent_group_id;
    let mut visited = HashSet::new();
    while let Some(pgid) = cur {
        if pgid == group_id || !visited.insert(pgid) {
            return true;
        }
        cur = groups
            .get(&pgid)
            .filter(|g| !g.deleted)
            .and_then(|g| g.parent_group_id);
    }
    false
}

fn collect_descendants(tags: &HashMap<TagId, TagState>, root_id: TagId) -> Vec<TagId> {
    let mut result = vec![root_id];
    let mut i = 0;
    while i < result.len() {
        let cur = result[i];
        i += 1;
        for t in tags.values() {
            if !t.deleted && t.parent_id == Some(cur) {
                result.push(t.id);
            }
        }
    }
    result
}

/// Deterministic conflict-free replay of all ops into the local SQLite database.
/// Preserves local-only `local_file_ids` and unmanaged disk entries.
pub fn replay_ops_into_db(
    conn: &mut Connection,
    clock: &mut HlcClock,
    ops: &[Op],
    file_sizes: &HashMap<String, u64>,
) -> Result<()> {
    let mut sorted: Vec<&Op> = ops.iter().collect();
    sorted.sort_by_key(|a| (a.hlc, a.op_id));

    let mut tag_groups: HashMap<TagGroupId, TagGroupState> = HashMap::new();
    let mut tags: HashMap<TagId, TagState> = HashMap::new();
    let mut entries: HashMap<EntryId, EntryState> = HashMap::new();
    let mut entry_tags: HashMap<(EntryId, TagId), (bool, Hlc)> = HashMap::new();
    let mut last_hlc_per_device: HashMap<String, Hlc> = HashMap::new();

    for op in &sorted {
        clock.observe(&op.hlc);
        let dev = op.hlc.device_id.to_string();
        last_hlc_per_device
            .entry(dev)
            .and_modify(|h| {
                if op.hlc > *h {
                    *h = op.hlc;
                }
            })
            .or_insert(op.hlc);

        match &op.kind {
            OpKind::CreateTagGroup {
                group_id,
                parent_tag_id,
                parent_group_id,
                name,
                sort_order,
            } => {
                tag_groups.entry(*group_id).or_insert_with(|| TagGroupState {
                    id: *group_id,
                    parent_tag_id: *parent_tag_id,
                    parent_group_id: *parent_group_id,
                    name: name.clone(),
                    sort_order: *sort_order,
                    deleted: false,
                    name_hlc: op.hlc,
                    parent_group_hlc: op.hlc,
                    sort_order_hlc: op.hlc,
                    updated_hlc: op.hlc,
                });
            }
            OpKind::MoveTagGroup {
                group_id,
                new_parent_group_id,
            } => {
                let can_move = if let Some(g) = tag_groups.get(group_id)
                    && op.hlc >= g.parent_group_hlc
                    && !would_group_create_cycle(&tag_groups, *group_id, *new_parent_group_id)
                {
                    match new_parent_group_id {
                        None => true,
                        Some(pgid) => tag_groups
                            .get(pgid)
                            .is_some_and(|pg| !pg.deleted && pg.parent_tag_id == g.parent_tag_id),
                    }
                } else {
                    false
                };
                if can_move && let Some(g) = tag_groups.get_mut(group_id) {
                    g.parent_group_id = *new_parent_group_id;
                    g.parent_group_hlc = op.hlc;
                    g.updated_hlc = g.updated_hlc.max(op.hlc);
                }
            }
            OpKind::RenameTagGroup { group_id, name } => {
                if let Some(g) = tag_groups.get_mut(group_id)
                    && op.hlc >= g.name_hlc
                {
                    g.name = name.clone();
                    g.name_hlc = op.hlc;
                    g.updated_hlc = g.updated_hlc.max(op.hlc);
                }
            }
            OpKind::ReorderTagGroup {
                group_id,
                sort_order,
            } => {
                if let Some(g) = tag_groups.get_mut(group_id)
                    && op.hlc >= g.sort_order_hlc
                {
                    g.sort_order = *sort_order;
                    g.sort_order_hlc = op.hlc;
                    g.updated_hlc = g.updated_hlc.max(op.hlc);
                }
            }
            OpKind::DeleteTagGroup { group_id } => {
                let parent_of_deleted = tag_groups.get(group_id).and_then(|g| g.parent_group_id);
                if let Some(g) = tag_groups.get_mut(group_id) {
                    g.deleted = true;
                    g.updated_hlc = g.updated_hlc.max(op.hlc);
                }
                for cg in tag_groups.values_mut() {
                    if !cg.deleted && cg.parent_group_id == Some(*group_id) {
                        cg.parent_group_id = parent_of_deleted;
                        cg.parent_group_hlc = cg.parent_group_hlc.max(op.hlc);
                        cg.updated_hlc = cg.updated_hlc.max(op.hlc);
                    }
                }
                for t in tags.values_mut() {
                    if t.group_id == Some(*group_id) && op.hlc >= t.group_hlc {
                        t.group_id = parent_of_deleted;
                        t.group_hlc = op.hlc;
                        t.updated_hlc = t.updated_hlc.max(op.hlc);
                    }
                }
            }
            OpKind::CreateTag {
                tag_id,
                parent_id,
                group_id,
                name,
                color,
                sort_order,
            } => {
                tags.entry(*tag_id).or_insert_with(|| TagState {
                    id: *tag_id,
                    parent_id: *parent_id,
                    group_id: *group_id,
                    name: name.clone(),
                    color: color.clone(),
                    sort_order: *sort_order,
                    deleted: false,
                    name_hlc: op.hlc,
                    parent_hlc: op.hlc,
                    group_hlc: op.hlc,
                    color_hlc: op.hlc,
                    sort_order_hlc: op.hlc,
                    updated_hlc: op.hlc,
                });
            }
            OpKind::SetTagGroup { tag_id, group_id } => {
                if let Some(t) = tags.get_mut(tag_id)
                    && op.hlc >= t.group_hlc
                {
                    t.group_id = *group_id;
                    t.group_hlc = op.hlc;
                    t.updated_hlc = t.updated_hlc.max(op.hlc);
                }
            }
            OpKind::RenameTag { tag_id, name } => {
                if let Some(t) = tags.get_mut(tag_id)
                    && op.hlc >= t.name_hlc
                {
                    t.name = name.clone();
                    t.name_hlc = op.hlc;
                    t.updated_hlc = t.updated_hlc.max(op.hlc);
                }
            }
            OpKind::MoveTag {
                tag_id,
                new_parent_id,
            } => {
                if let Some(t) = tags.get(tag_id)
                    && op.hlc >= t.parent_hlc
                    && !would_create_cycle(&tags, *tag_id, *new_parent_id)
                    && let Some(t) = tags.get_mut(tag_id)
                {
                    let changed_parent = t.parent_id != *new_parent_id;
                    t.parent_id = *new_parent_id;
                    t.parent_hlc = op.hlc;
                    if changed_parent {
                        t.group_id = None;
                        t.group_hlc = t.group_hlc.max(op.hlc);
                    }
                    t.updated_hlc = t.updated_hlc.max(op.hlc);
                }
            }
            OpKind::RecolorTag { tag_id, color } => {
                if let Some(t) = tags.get_mut(tag_id)
                    && op.hlc >= t.color_hlc
                {
                    t.color = color.clone();
                    t.color_hlc = op.hlc;
                    t.updated_hlc = t.updated_hlc.max(op.hlc);
                }
            }
            OpKind::ReorderTag { tag_id, sort_order } => {
                if let Some(t) = tags.get_mut(tag_id)
                    && op.hlc >= t.sort_order_hlc
                {
                    t.sort_order = *sort_order;
                    t.sort_order_hlc = op.hlc;
                    t.updated_hlc = t.updated_hlc.max(op.hlc);
                }
            }
            OpKind::DeleteTag { tag_id, mode } => {
                if tags.contains_key(tag_id) {
                    match mode {
                        DeleteTagMode::PromoteChildren => {
                            let (parent_of_deleted, group_of_deleted) = tags
                                .get(tag_id)
                                .map(|t| (t.parent_id, t.group_id))
                                .unwrap_or((None, None));
                            for g in tag_groups.values_mut() {
                                if !g.deleted && g.parent_tag_id == Some(*tag_id) {
                                    g.deleted = true;
                                    g.updated_hlc = g.updated_hlc.max(op.hlc);
                                }
                            }
                            for t in tags.values_mut() {
                                if !t.deleted && t.parent_id == Some(*tag_id) {
                                    t.parent_id = parent_of_deleted;
                                    t.parent_hlc = t.parent_hlc.max(op.hlc);
                                    if t.group_hlc <= op.hlc {
                                        t.group_id = group_of_deleted;
                                        t.group_hlc = op.hlc;
                                    }
                                    t.updated_hlc = t.updated_hlc.max(op.hlc);
                                }
                            }
                            if let Some(t) = tags.get_mut(tag_id) {
                                t.deleted = true;
                                t.updated_hlc = t.updated_hlc.max(op.hlc);
                            }
                        }
                        DeleteTagMode::Cascade => {
                            let desc: HashSet<TagId> =
                                collect_descendants(&tags, *tag_id).into_iter().collect();
                            for id in &desc {
                                if let Some(t) = tags.get_mut(id) {
                                    t.deleted = true;
                                    t.updated_hlc = t.updated_hlc.max(op.hlc);
                                }
                            }
                            for g in tag_groups.values_mut() {
                                if !g.deleted
                                    && g.parent_tag_id.is_some_and(|pid| desc.contains(&pid))
                                {
                                    g.deleted = true;
                                    g.updated_hlc = g.updated_hlc.max(op.hlc);
                                }
                            }
                        }
                    }
                }
            }
            OpKind::UpsertEntry {
                entry_id,
                entry_kind,
                rel_path,
                size,
                mtime_ms,
                quick_hash,
                content_hash,
                dir_sig,
            } => {
                entries
                    .entry(*entry_id)
                    .and_modify(|e| {
                        if op.hlc >= e.path_hlc {
                            e.rel_path = rel_path.clone();
                            e.path_hlc = op.hlc;
                        }
                        if op.hlc >= e.status_hlc {
                            e.status = EntryStatus::Present;
                            e.deleted = false;
                            e.status_hlc = op.hlc;
                        }
                        if op.hlc >= e.updated_hlc {
                            e.kind = *entry_kind;
                            if size.is_some() {
                                e.size = *size;
                            }
                            if mtime_ms.is_some() {
                                e.mtime_ms = *mtime_ms;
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
                            e.updated_hlc = op.hlc;
                        }
                    })
                    .or_insert_with(|| EntryState {
                        id: *entry_id,
                        kind: *entry_kind,
                        rel_path: rel_path.clone(),
                        size: *size,
                        mtime_ms: *mtime_ms,
                        quick_hash: quick_hash.clone(),
                        content_hash: content_hash.clone(),
                        dir_sig: dir_sig.clone(),
                        status: EntryStatus::Present,
                        deleted: false,
                        created_hlc: op.hlc,
                        updated_hlc: op.hlc,
                        path_hlc: op.hlc,
                        status_hlc: op.hlc,
                    });
            }
            OpKind::MoveEntry { entry_id, rel_path } => {
                if let Some(e) = entries.get_mut(entry_id)
                    && op.hlc >= e.path_hlc
                {
                    e.rel_path = rel_path.clone();
                    e.path_hlc = op.hlc;
                    if op.hlc >= e.status_hlc {
                        e.status = EntryStatus::Present;
                        e.deleted = false;
                        e.status_hlc = op.hlc;
                    }
                    e.updated_hlc = e.updated_hlc.max(op.hlc);
                }
            }
            OpKind::MarkMissing { entry_id } => {
                if let Some(e) = entries.get_mut(entry_id)
                    && op.hlc >= e.status_hlc
                {
                    e.status = EntryStatus::Missing;
                    e.status_hlc = op.hlc;
                    e.updated_hlc = e.updated_hlc.max(op.hlc);
                }
            }
            OpKind::DeleteEntry { entry_id } => {
                if let Some(e) = entries.get_mut(entry_id)
                    && op.hlc >= e.status_hlc
                {
                    e.deleted = true;
                    e.status_hlc = op.hlc;
                    e.updated_hlc = e.updated_hlc.max(op.hlc);
                }
            }
            OpKind::TagEntry { entry_id, tag_id } => {
                let key = (*entry_id, *tag_id);
                let accept = entry_tags
                    .get(&key)
                    .map(|(_, h)| op.hlc >= *h)
                    .unwrap_or(true);
                if accept {
                    entry_tags.insert(key, (true, op.hlc));
                }
            }
            OpKind::UntagEntry { entry_id, tag_id } => {
                let key = (*entry_id, *tag_id);
                let accept = entry_tags
                    .get(&key)
                    .map(|(_, h)| op.hlc >= *h)
                    .unwrap_or(true);
                if accept {
                    entry_tags.insert(key, (false, op.hlc));
                }
            }
        }
    }

    // Normalize active tags/groups and resolve scoped name collisions deterministically.
    resolve_sibling_name_collisions(&mut tags);
    let active_tag_ids: HashSet<TagId> = tags
        .values()
        .filter(|t| !t.deleted)
        .map(|t| t.id)
        .collect();
    let effective_tag_parents: HashMap<TagId, Option<TagId>> = tags
        .values()
        .map(|t| (t.id, t.parent_id.filter(|pid| active_tag_ids.contains(pid))))
        .collect();
    let mut active_group_ids: HashSet<TagGroupId> = HashSet::new();
    for g in tag_groups.values_mut() {
        if g.deleted {
            continue;
        }
        if let Some(pid) = g.parent_tag_id
            && !active_tag_ids.contains(&pid)
        {
            g.deleted = true;
            continue;
        }
        active_group_ids.insert(g.id);
    }
    let group_parent_tags: HashMap<TagGroupId, Option<TagId>> = tag_groups
        .iter()
        .map(|(id, g)| (*id, g.parent_tag_id))
        .collect();
    // Validate group parent_group_id pointers (must be active, match parent_tag_id, and stay acyclic).
    let mut normalized_parent_groups: HashMap<TagGroupId, Option<TagGroupId>> = HashMap::new();
    let mut gids_sorted: Vec<TagGroupId> = active_group_ids.iter().copied().collect();
    gids_sorted.sort();
    for gid in gids_sorted {
        let g = &tag_groups[&gid];
        let pg = g.parent_group_id.filter(|pgid| {
            active_group_ids.contains(pgid)
                && group_parent_tags.get(pgid).copied().flatten() == g.parent_tag_id
        });
        normalized_parent_groups.insert(gid, pg);
    }
    for gid in active_group_ids.iter().copied().collect::<Vec<_>>() {
        let mut cur = normalized_parent_groups.get(&gid).copied().flatten();
        let mut seen = HashSet::new();
        let mut cyclic = false;
        while let Some(pg) = cur {
            if pg == gid || !seen.insert(pg) {
                cyclic = true;
                break;
            }
            cur = normalized_parent_groups.get(&pg).copied().flatten();
        }
        if cyclic {
            normalized_parent_groups.insert(gid, None);
        }
    }
    for (gid, pg) in &normalized_parent_groups {
        if let Some(g) = tag_groups.get_mut(gid) {
            g.parent_group_id = *pg;
        }
    }
    resolve_tag_group_name_collisions(&mut tag_groups);

    // Ensure no two present entries claim the same rel_path (keep latest updated_hlc as present;
    // downgrade the older colliding entry to missing so tags are never lost).
    let mut path_winner: HashMap<String, (EntryId, Hlc)> = HashMap::new();
    let mut entry_ids: Vec<EntryId> = entries.keys().copied().collect();
    entry_ids.sort_by_key(|id| {
        let e = &entries[id];
        (e.path_hlc, e.id)
    });
    for id in entry_ids {
        let (rel_path, path_hlc) = {
            let e = &entries[&id];
            if e.deleted || e.status != EntryStatus::Present {
                continue;
            }
            (e.rel_path.clone(), e.path_hlc)
        };
        if let Some((prev_id, prev_hlc)) = path_winner.get(&rel_path).copied() {
            if path_hlc >= prev_hlc {
                if let Some(prev) = entries.get_mut(&prev_id) {
                    prev.status = EntryStatus::Missing;
                }
                path_winner.insert(rel_path, (id, path_hlc));
            } else if let Some(cur) = entries.get_mut(&id) {
                cur.status = EntryStatus::Missing;
            }
        } else {
            path_winner.insert(rel_path, (id, path_hlc));
        }
    }

    let tx = conn.transaction()?;

    // Save local_file_ids for managed entries before refreshing managed rows.
    let mut saved_file_ids: HashMap<String, (String, String, i64)> = HashMap::new();
    {
        let mut stmt = tx.prepare("SELECT entry_id, volume_id, file_id, updated_at FROM local_file_ids")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            let (eid, vol, fid, ts) = row?;
            saved_file_ids.insert(eid, (vol, fid, ts));
        }
    }

    // Remove unmanaged local entries that collide with incoming managed present paths.
    for e in entries.values() {
        if !e.deleted && e.status == EntryStatus::Present {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT id FROM entries WHERE managed = 0 AND status = 'present' AND rel_path = ?1",
                    params![e.rel_path],
                    |r| r.get(0),
                )
                .ok();
            if let Some(unmanaged_id) = existing {
                delete_fts_entry(&tx, &unmanaged_id)?;
                tx.execute("DELETE FROM entries WHERE id = ?1", params![unmanaged_id])?;
            }
        }
    }

    // Reset tag_group, tag & entry_tag tables cleanly in FK-safe order.
    tx.execute("DELETE FROM entry_tags", [])?;
    tx.execute("DELETE FROM tag_closure", [])?;
    tx.execute("UPDATE tags SET group_id = NULL", [])?;
    tx.execute("DELETE FROM tag_groups", [])?;
    tx.execute("DELETE FROM tags", [])?;

    // 1. Insert all tags with parent_id = NULL and group_id = NULL, then restore parent_id.
    let mut tag_list: Vec<&TagState> = tags.values().collect();
    tag_list.sort_by_key(|t| (t.updated_hlc, t.id));
    for t in &tag_list {
        tx.execute(
            "INSERT INTO tags (id, parent_id, group_id, name, color, sort_order, deleted, name_hlc, parent_hlc, group_hlc, color_hlc, sort_order_hlc, updated_hlc)
             VALUES (?1, NULL, NULL, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                t.id.to_string(),
                t.name,
                t.color,
                t.sort_order,
                if t.deleted { 1_i64 } else { 0_i64 },
                t.name_hlc.to_string(),
                t.parent_hlc.to_string(),
                t.group_hlc.to_string(),
                t.color_hlc.to_string(),
                t.sort_order_hlc.to_string(),
                t.updated_hlc.to_string(),
            ],
        )?;
    }
    for t in &tag_list {
        if let Some(pid) = t.parent_id
            && tags.contains_key(&pid)
        {
            tx.execute(
                "UPDATE tags SET parent_id = ?1 WHERE id = ?2",
                params![pid.to_string(), t.id.to_string()],
            )?;
        }
    }

    // 2. Insert all tag_groups with parent_group_id = NULL, then restore parent_group_id.
    let mut group_list: Vec<&TagGroupState> = tag_groups.values().collect();
    group_list.sort_by_key(|g| (g.updated_hlc, g.id));
    for g in &group_list {
        let effective_parent_tag_id = g.parent_tag_id.filter(|pid| tags.contains_key(pid));
        tx.execute(
            "INSERT INTO tag_groups (id, parent_tag_id, parent_group_id, name, sort_order, deleted, name_hlc, parent_group_hlc, sort_order_hlc, updated_hlc)
             VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                g.id.to_string(),
                effective_parent_tag_id.map(|p| p.to_string()),
                g.name,
                g.sort_order,
                if g.deleted { 1_i64 } else { 0_i64 },
                g.name_hlc.to_string(),
                g.parent_group_hlc.to_string(),
                g.sort_order_hlc.to_string(),
                g.updated_hlc.to_string(),
            ],
        )?;
    }
    for g in &group_list {
        if let Some(pgid) = g.parent_group_id
            && active_group_ids.contains(&pgid)
        {
            tx.execute(
                "UPDATE tag_groups SET parent_group_id = ?1 WHERE id = ?2",
                params![pgid.to_string(), g.id.to_string()],
            )?;
        }
    }

    // 3. Restore tags.group_id only when group is active and matches tag's effective parent_id.
    for t in &tag_list {
        if t.deleted {
            continue;
        }
        let eff_parent = effective_tag_parents.get(&t.id).copied().flatten();
        let eff_group = t.group_id.filter(|gid| {
            active_group_ids.contains(gid)
                && group_parent_tags.get(gid).copied().flatten() == eff_parent
        });
        if let Some(gid) = eff_group {
            tx.execute(
                "UPDATE tags SET group_id = ?1 WHERE id = ?2",
                params![gid.to_string(), t.id.to_string()],
            )?;
        }
    }

    rebuild_tag_closure(&tx)?;

    // Remove previous entries and reset FTS cleanly before inserting converged managed entries.
    tx.execute("DELETE FROM entries_fts", [])?;
    tx.execute("DELETE FROM entries", [])?;

    for e in entries.values() {
        if e.deleted {
            continue;
        }
        let eid = e.id.to_string();
        tx.execute(
            "INSERT INTO entries (id, kind, rel_path, managed, size, mtime_ms, quick_hash, content_hash, dir_sig, status, created_hlc, updated_hlc)
             VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                eid,
                e.kind.as_str(),
                e.rel_path,
                e.size.map(|v| v as i64),
                e.mtime_ms,
                e.quick_hash,
                e.content_hash,
                e.dir_sig,
                e.status.as_str(),
                e.created_hlc.to_string(),
                e.updated_hlc.to_string(),
            ],
        )?;
        upsert_fts_entry(&tx, &eid, &e.rel_path)?;
        if let Some((vol, fid, ts)) = saved_file_ids.get(&eid) {
            let _ = tx.execute(
                "INSERT OR IGNORE INTO local_file_ids (entry_id, volume_id, file_id, updated_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![eid, vol, fid, ts],
            );
        }
    }

    // Re-insert active entry_tags for non-deleted entries and non-deleted tags.
    for ((eid, tid), (active, hlc)) in &entry_tags {
        if !*active {
            continue;
        }
        let entry_ok = entries.get(eid).is_some_and(|e| !e.deleted);
        let tag_ok = tags.get(tid).is_some_and(|t| !t.deleted);
        if entry_ok && tag_ok {
            tx.execute(
                "INSERT OR REPLACE INTO entry_tags (entry_id, tag_id, updated_hlc) VALUES (?1, ?2, ?3)",
                params![eid.to_string(), tid.to_string(), hlc.to_string()],
            )?;
        }
    }

    // Final canonical antichain pass after all MoveTag operations settled.
    canonicalize_all_entry_tags(&tx)?;

    // Record synced file offsets.
    for (dev, size) in file_sizes {
        let last_hlc = last_hlc_per_device
            .get(dev)
            .map(ToString::to_string)
            .unwrap_or_default();
        tx.execute(
            "INSERT INTO sync_cursors (device_id, byte_offset, last_hlc)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(device_id) DO UPDATE SET byte_offset = excluded.byte_offset, last_hlc = excluded.last_hlc",
            params![dev, *size as i64, last_hlc],
        )?;
    }

    tx.commit()?;
    Ok(())
}

/// Returns true if any device oplog file or snapshot grew or appeared compared to `sync_cursors`.
pub fn has_pending_oplog_changes(root: &Path, conn: &Connection) -> Result<bool> {
    let mut cursors: HashMap<String, u64> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT device_id, byte_offset FROM sync_cursors")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (dev, off) = row?;
            cursors.insert(dev, off.max(0) as u64);
        }
    }

    let sdir = snapshots_dir(root);
    if sdir.is_dir() {
        let mut snaps: Vec<_> = std::fs::read_dir(&sdir)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jsonl"))
            .collect();
        snaps.sort();
        if let Some(latest) = snaps.last() {
            let stem = latest
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            let key = format!("snapshot:{stem}");
            let len = std::fs::metadata(latest)?.len();
            if cursors.get(&key).copied().unwrap_or(0) != len {
                return Ok(true);
            }
        }
    }

    let dir = oplog_dir(root);
    if !dir.is_dir() {
        return Ok(false);
    }

    for entry in std::fs::read_dir(&dir)? {
        let path = entry?.path();
        if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        let len = std::fs::metadata(&path)?.len();
        if cursors.get(&stem).copied().unwrap_or(0) != len {
            return Ok(true);
        }
    }
    Ok(false)
}

fn resolve_tag_group_name_collisions(groups: &mut HashMap<TagGroupId, TagGroupState>) {
    let mut ids: Vec<TagGroupId> = groups
        .values()
        .filter(|g| !g.deleted)
        .map(|g| g.id)
        .collect();
    ids.sort_by_key(|id| {
        let g = &groups[id];
        (g.name_hlc, g.id)
    });

    let mut used: HashSet<(Option<TagId>, Option<TagGroupId>, String)> = HashSet::new();
    for id in ids {
        let (pt, pg, name) = {
            let g = &groups[&id];
            (g.parent_tag_id, g.parent_group_id, g.name.clone())
        };
        let key = (pt, pg, name.to_lowercase());
        if used.insert(key) {
            continue;
        }
        let mut n = 2_u32;
        loop {
            let candidate = format!("{name} ({n})");
            let cand_key = (pt, pg, candidate.to_lowercase());
            if used.insert(cand_key) {
                if let Some(g) = groups.get_mut(&id) {
                    g.name = candidate;
                }
                break;
            }
            n += 1;
        }
    }
}

fn resolve_sibling_name_collisions(tags: &mut HashMap<TagId, TagState>) {
    let mut ids: Vec<TagId> = tags
        .values()
        .filter(|t| !t.deleted)
        .map(|t| t.id)
        .collect();
    ids.sort_by_key(|id| {
        let t = &tags[id];
        (t.name_hlc, t.id)
    });

    let mut used: HashSet<(Option<TagId>, String)> = HashSet::new();
    for id in ids {
        let (parent_id, name) = {
            let t = &tags[&id];
            (t.parent_id, t.name.clone())
        };
        let key = (parent_id, name.to_lowercase());
        if used.insert(key) {
            continue;
        }
        let mut n = 2_u32;
        loop {
            let candidate = format!("{name} ({n})");
            let cand_key = (parent_id, candidate.to_lowercase());
            if used.insert(cand_key) {
                if let Some(t) = tags.get_mut(&id) {
                    t.name = candidate;
                }
                break;
            }
            n += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;

    #[test]
    fn concurrent_move_cycle_converges_regardless_of_order() {
        let d1 = DeviceId::new_v4();
        let d2 = DeviceId::new_v4();
        let a = TagId::new_v7();
        let b = TagId::new_v7();

        let ops = vec![
            Op {
                hlc: Hlc::new(100, 0, d1),
                op_id: OpId::new_v7(),
                kind: OpKind::CreateTag {
                    tag_id: a,
                    parent_id: None,
                    group_id: None,
                    name: "a".into(),
                    color: None,
                    sort_order: 0,
                },
            },
            Op {
                hlc: Hlc::new(100, 0, d2),
                op_id: OpId::new_v7(),
                kind: OpKind::CreateTag {
                    tag_id: b,
                    parent_id: None,
                    group_id: None,
                    name: "b".into(),
                    color: None,
                    sort_order: 0,
                },
            },
            // Concurrent cycle: d1 moves a under b, d2 moves b under a
            Op {
                hlc: Hlc::new(200, 0, d1),
                op_id: OpId::new_v7(),
                kind: OpKind::MoveTag {
                    tag_id: a,
                    new_parent_id: Some(b),
                },
            },
            Op {
                hlc: Hlc::new(201, 0, d2),
                op_id: OpId::new_v7(),
                kind: OpKind::MoveTag {
                    tag_id: b,
                    new_parent_id: Some(a),
                },
            },
        ];

        let mut rev = ops.clone();
        rev.reverse();

        let mut db1 = open_in_memory().unwrap();
        let mut db2 = open_in_memory().unwrap();
        replay_ops_into_db(&mut db1, &mut HlcClock::new(d1), &ops, &HashMap::new()).unwrap();
        replay_ops_into_db(&mut db2, &mut HlcClock::new(d2), &rev, &HashMap::new()).unwrap();

        let q = |db: &Connection| -> Vec<(String, Option<String>)> {
            let mut s = db
                .prepare("SELECT id, parent_id FROM tags ORDER BY id")
                .unwrap();
            s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert_eq!(q(&db1), q(&db2));
        // a moved under b (hlc 200), b->a skipped because it would create cycle
        let a_parent: Option<String> = db1
            .query_row(
                "SELECT parent_id FROM tags WHERE id = ?1",
                params![a.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        let b_parent: Option<String> = db1
            .query_row(
                "SELECT parent_id FROM tags WHERE id = ?1",
                params![b.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(a_parent, Some(b.to_string()));
        assert_eq!(b_parent, None);
    }

    #[test]
    fn concurrent_duplicate_sibling_names_resolve_deterministically() {
        let d1 = DeviceId::new_v4();
        let d2 = DeviceId::new_v4();
        let t1 = TagId::new_v7();
        let t2 = TagId::new_v7();
        let ops = vec![
            Op {
                hlc: Hlc::new(100, 0, d1),
                op_id: OpId::new_v7(),
                kind: OpKind::CreateTag {
                    tag_id: t1,
                    parent_id: None,
                    group_id: None,
                    name: "sfx".into(),
                    color: None,
                    sort_order: 0,
                },
            },
            Op {
                hlc: Hlc::new(101, 0, d2),
                op_id: OpId::new_v7(),
                kind: OpKind::CreateTag {
                    tag_id: t2,
                    parent_id: None,
                    group_id: None,
                    name: "SFX".into(),
                    color: None,
                    sort_order: 0,
                },
            },
        ];

        let mut db = open_in_memory().unwrap();
        replay_ops_into_db(&mut db, &mut HlcClock::new(d1), &ops, &HashMap::new()).unwrap();
        let n1: String = db
            .query_row(
                "SELECT name FROM tags WHERE id = ?1",
                params![t1.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        let n2: String = db
            .query_row(
                "SELECT name FROM tags WHERE id = ?1",
                params![t2.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n1, "sfx");
        assert_eq!(n2, "SFX (2)");
    }

    #[test]
    fn replay_enforces_antichain_after_move_tag() {
        let d1 = DeviceId::new_v4();
        let foo = TagId::new_v7();
        let bar = TagId::new_v7();
        let e = EntryId::new_v7();
        let ops = vec![
            Op {
                hlc: Hlc::new(10, 0, d1),
                op_id: OpId::new_v7(),
                kind: OpKind::CreateTag {
                    tag_id: foo,
                    parent_id: None,
                    group_id: None,
                    name: "foo".into(),
                    color: None,
                    sort_order: 0,
                },
            },
            Op {
                hlc: Hlc::new(11, 0, d1),
                op_id: OpId::new_v7(),
                kind: OpKind::CreateTag {
                    tag_id: bar,
                    parent_id: None,
                    group_id: None,
                    name: "bar".into(),
                    color: None,
                    sort_order: 0,
                },
            },
            Op {
                hlc: Hlc::new(12, 0, d1),
                op_id: OpId::new_v7(),
                kind: OpKind::UpsertEntry {
                    entry_id: e,
                    entry_kind: EntryKind::File,
                    rel_path: "a.wav".into(),
                    size: Some(10),
                    mtime_ms: None,
                    quick_hash: None,
                    content_hash: None,
                    dir_sig: None,
                },
            },
            Op {
                hlc: Hlc::new(13, 0, d1),
                op_id: OpId::new_v7(),
                kind: OpKind::TagEntry {
                    entry_id: e,
                    tag_id: foo,
                },
            },
            Op {
                hlc: Hlc::new(14, 0, d1),
                op_id: OpId::new_v7(),
                kind: OpKind::TagEntry {
                    entry_id: e,
                    tag_id: bar,
                },
            },
            // Now move bar under foo -> foo must be dropped from entry e
            Op {
                hlc: Hlc::new(15, 0, d1),
                op_id: OpId::new_v7(),
                kind: OpKind::MoveTag {
                    tag_id: bar,
                    new_parent_id: Some(foo),
                },
            },
        ];

        let mut db = open_in_memory().unwrap();
        replay_ops_into_db(&mut db, &mut HlcClock::new(d1), &ops, &HashMap::new()).unwrap();
        let tags: Vec<String> = db
            .prepare("SELECT tag_id FROM entry_tags WHERE entry_id = ?1")
            .unwrap()
            .query_map(params![e.to_string()], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(tags, vec![bar.to_string()]);
    }

    #[test]
    fn concurrent_duplicate_group_names_resolve_deterministically() {
        let d1 = DeviceId::new_v4();
        let d2 = DeviceId::new_v4();
        let g1 = TagGroupId::new_v7();
        let g2 = TagGroupId::new_v7();
        let ops = vec![
            Op {
                hlc: Hlc::new(100, 0, d1),
                op_id: OpId::new_v7(),
                kind: OpKind::CreateTagGroup {
                    group_id: g1,
                    parent_tag_id: None,
                    parent_group_id: None,
                    name: "Mood".into(),
                    sort_order: 0,
                },
            },
            Op {
                hlc: Hlc::new(101, 0, d2),
                op_id: OpId::new_v7(),
                kind: OpKind::CreateTagGroup {
                    group_id: g2,
                    parent_tag_id: None,
                    parent_group_id: None,
                    name: "mood".into(),
                    sort_order: 0,
                },
            },
        ];

        let mut rev = ops.clone();
        rev.reverse();
        let mut db1 = open_in_memory().unwrap();
        let mut db2 = open_in_memory().unwrap();
        replay_ops_into_db(&mut db1, &mut HlcClock::new(d1), &ops, &HashMap::new()).unwrap();
        replay_ops_into_db(&mut db2, &mut HlcClock::new(d2), &rev, &HashMap::new()).unwrap();

        let q = |db: &Connection| -> Vec<(String, String)> {
            let mut s = db
                .prepare("SELECT id, name FROM tag_groups WHERE deleted = 0 ORDER BY id")
                .unwrap();
            s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert_eq!(q(&db1), q(&db2));
        let n1: String = db1
            .query_row(
                "SELECT name FROM tag_groups WHERE id = ?1",
                params![g1.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        let n2: String = db1
            .query_row(
                "SELECT name FROM tag_groups WHERE id = ?1",
                params![g2.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n1, "Mood");
        assert_eq!(n2, "mood (2)");
    }

    #[test]
    fn concurrent_delete_group_and_assign_tag_converges_cleanly() {
        let d1 = DeviceId::new_v4();
        let d2 = DeviceId::new_v4();
        let g = TagGroupId::new_v7();
        let t = TagId::new_v7();
        let ops = vec![
            Op {
                hlc: Hlc::new(10, 0, d1),
                op_id: OpId::new_v7(),
                kind: OpKind::CreateTagGroup {
                    group_id: g,
                    parent_tag_id: None,
                    parent_group_id: None,
                    name: "Temp".into(),
                    sort_order: 0,
                },
            },
            Op {
                hlc: Hlc::new(11, 0, d1),
                op_id: OpId::new_v7(),
                kind: OpKind::CreateTag {
                    tag_id: t,
                    parent_id: None,
                    group_id: None,
                    name: "orphan".into(),
                    color: None,
                    sort_order: 0,
                },
            },
            // d1 deletes group while d2 concurrently assigns tag to it at higher HLC
            Op {
                hlc: Hlc::new(20, 0, d1),
                op_id: OpId::new_v7(),
                kind: OpKind::DeleteTagGroup { group_id: g },
            },
            Op {
                hlc: Hlc::new(21, 0, d2),
                op_id: OpId::new_v7(),
                kind: OpKind::SetTagGroup {
                    tag_id: t,
                    group_id: Some(g),
                },
            },
        ];

        let mut db = open_in_memory().unwrap();
        replay_ops_into_db(&mut db, &mut HlcClock::new(d1), &ops, &HashMap::new()).unwrap();
        let assigned: Option<String> = db
            .query_row(
                "SELECT group_id FROM tags WHERE id = ?1",
                params![t.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(assigned, None);
    }

    #[test]
    fn concurrent_nested_group_cycle_and_delete_parent_tag_converge() {
        let d1 = DeviceId::new_v4();
        let d2 = DeviceId::new_v4();
        let p = TagId::new_v7();
        let ga = TagGroupId::new_v7();
        let gb = TagGroupId::new_v7();
        let g_other = TagGroupId::new_v7();

        let ops = vec![
            Op {
                hlc: Hlc::new(10, 0, d1),
                op_id: OpId::new_v7(),
                kind: OpKind::CreateTag {
                    tag_id: p,
                    parent_id: None,
                    group_id: None,
                    name: "drums".into(),
                    color: None,
                    sort_order: 0,
                },
            },
            Op {
                hlc: Hlc::new(11, 0, d1),
                op_id: OpId::new_v7(),
                kind: OpKind::CreateTagGroup {
                    group_id: ga,
                    parent_tag_id: Some(p),
                    parent_group_id: None,
                    name: "Acoustic".into(),
                    sort_order: 0,
                },
            },
            Op {
                hlc: Hlc::new(12, 0, d2),
                op_id: OpId::new_v7(),
                kind: OpKind::CreateTagGroup {
                    group_id: gb,
                    parent_tag_id: Some(p),
                    parent_group_id: None,
                    name: "Electronic".into(),
                    sort_order: 1000,
                },
            },
            // Same name "Acoustic" allowed at root (different parent_tag_id)
            Op {
                hlc: Hlc::new(13, 0, d2),
                op_id: OpId::new_v7(),
                kind: OpKind::CreateTagGroup {
                    group_id: g_other,
                    parent_tag_id: None,
                    parent_group_id: None,
                    name: "Acoustic".into(),
                    sort_order: 0,
                },
            },
            // Concurrent nested group cycle under p
            Op {
                hlc: Hlc::new(20, 0, d1),
                op_id: OpId::new_v7(),
                kind: OpKind::MoveTagGroup {
                    group_id: ga,
                    new_parent_group_id: Some(gb),
                },
            },
            Op {
                hlc: Hlc::new(21, 0, d2),
                op_id: OpId::new_v7(),
                kind: OpKind::MoveTagGroup {
                    group_id: gb,
                    new_parent_group_id: Some(ga),
                },
            },
        ];

        let mut rev = ops.clone();
        rev.reverse();
        let mut db1 = open_in_memory().unwrap();
        let mut db2 = open_in_memory().unwrap();
        replay_ops_into_db(&mut db1, &mut HlcClock::new(d1), &ops, &HashMap::new()).unwrap();
        replay_ops_into_db(&mut db2, &mut HlcClock::new(d2), &rev, &HashMap::new()).unwrap();

        let q = |db: &Connection| -> Vec<(String, Option<String>, String)> {
            let mut s = db
                .prepare("SELECT id, parent_group_id, name FROM tag_groups WHERE deleted = 0 ORDER BY id")
                .unwrap();
            s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert_eq!(q(&db1), q(&db2));
        let root_name: String = db1
            .query_row(
                "SELECT name FROM tag_groups WHERE id = ?1",
                params![g_other.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(root_name, "Acoustic");

        // Concurrent DeleteTag + CreateTagGroup under deleted tag converges cleanly
        let mut ops2 = ops;
        let g_late = TagGroupId::new_v7();
        ops2.push(Op {
            hlc: Hlc::new(30, 0, d1),
            op_id: OpId::new_v7(),
            kind: OpKind::DeleteTag {
                tag_id: p,
                mode: DeleteTagMode::PromoteChildren,
            },
        });
        ops2.push(Op {
            hlc: Hlc::new(31, 0, d2),
            op_id: OpId::new_v7(),
            kind: OpKind::CreateTagGroup {
                group_id: g_late,
                parent_tag_id: Some(p),
                parent_group_id: None,
                name: "Late".into(),
                sort_order: 0,
            },
        });
        let mut db3 = open_in_memory().unwrap();
        replay_ops_into_db(&mut db3, &mut HlcClock::new(d1), &ops2, &HashMap::new()).unwrap();
        let active_under_p: i64 = db3
            .query_row(
                "SELECT COUNT(*) FROM tag_groups WHERE parent_tag_id = ?1 AND deleted = 0",
                params![p.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(active_under_p, 0);
    }
}
