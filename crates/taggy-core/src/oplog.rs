use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::db::load_sync_cursors;
use crate::error::Result;
use crate::hlc::{Hlc, HlcClock};
use crate::id::{DeviceId, EntryId, OpId, TagId};
use crate::workspace::TagCounts;
use crate::workspace_fs::{oplog_dir, oplog_file_path};

fn is_false(b: &bool) -> bool {
    !*b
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
    CreateTag {
        tag_id: TagId,
        parent_id: Option<TagId>,
        #[serde(default, skip_serializing_if = "is_false")]
        is_group: bool,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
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

/// Read all ops from `.taggy/oplog/*.jsonl`, tolerating truncated/malformed lines cleanly.
pub fn read_all_ops(root: &Path) -> Result<(Vec<Op>, HashMap<String, u64>)> {
    let mut ops = Vec::new();
    let mut file_sizes = HashMap::new();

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
            file_sizes.insert(stem, meta.len());

            let file = File::open(&path)?;
            let reader = BufReader::new(file);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(op) = serde_json::from_str::<Op>(trimmed) {
                    ops.push(op);
                }
            }
        }
    }

    ops.sort_by_key(|a| (a.hlc, a.op_id));
    Ok((ops, file_sizes))
}

/// Returns true if any device oplog file grew or appeared compared to `sync_cursors`.
pub fn has_pending_oplog_changes(root: &Path, conn: &Connection) -> Result<bool> {
    let cursors = load_sync_cursors(conn)?;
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
            .unwrap_or_default();
        let len = std::fs::metadata(&path)?.len();
        if cursors.get(stem).copied().unwrap_or(0) != len {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Debug, Clone)]
pub struct TagState {
    pub id: TagId,
    pub parent_id: Option<TagId>,
    pub is_group: bool,
    pub name: String,
    pub color: Option<String>,
    pub sort_order: i64,
    pub deleted: bool,
    pub name_hlc: Hlc,
    pub parent_hlc: Hlc,
    pub color_hlc: Hlc,
    pub sort_order_hlc: Hlc,
    pub updated_hlc: Hlc,
}

#[derive(Debug, Clone)]
pub struct EntryState {
    pub id: EntryId,
    pub kind: EntryKind,
    pub rel_path: String,
    pub size: Option<u64>,
    pub mtime_ms: Option<i64>,
    pub quick_hash: Option<String>,
    pub content_hash: Option<String>,
    pub dir_sig: Option<String>,
    pub status: EntryStatus,
    pub deleted: bool,
    pub created_hlc: Hlc,
    pub updated_hlc: Hlc,
    pub path_hlc: Hlc,
    pub status_hlc: Hlc,
}

/// Single authoritative in-memory CRDT state machine used for both local writes
/// and remote oplog replay.
#[derive(Debug, Clone, Default)]
pub struct DomainState {
    // Raw CRDT state
    pub tags: HashMap<TagId, TagState>,
    pub entries: HashMap<EntryId, EntryState>,
    pub entry_tags: HashMap<(EntryId, TagId), (bool, Hlc)>,

    // Derived materialized views (recomputed by `finalize`)
    pub effective_parent: HashMap<TagId, Option<TagId>>,
    pub semantic_parent: HashMap<TagId, Option<TagId>>,
    pub resolved_names: HashMap<TagId, String>,
    pub ancestors: HashMap<TagId, HashSet<TagId>>,
    pub descendants: HashMap<TagId, HashSet<TagId>>,
    pub tag_paths: HashMap<TagId, String>,
    pub effective_status: HashMap<EntryId, EntryStatus>,
    pub present_path_to_entry: HashMap<String, EntryId>,
    pub explicit_tags: HashMap<EntryId, Vec<TagId>>,
    pub tag_counts: HashMap<TagId, TagCounts>,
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

fn collect_tree_descendants(tags: &HashMap<TagId, TagState>, root_id: TagId) -> Vec<TagId> {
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

impl DomainState {
    pub fn from_ops(ops: &[Op], clock: &mut HlcClock) -> (Self, HashMap<String, Hlc>) {
        let mut sorted: Vec<&Op> = ops.iter().collect();
        sorted.sort_by_key(|a| (a.hlc, a.op_id));

        let mut state = Self::default();
        let mut last_hlc_per_device: HashMap<String, Hlc> = HashMap::new();

        for op in sorted {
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
            state.apply_raw_op(op);
        }
        state.finalize();
        (state, last_hlc_per_device)
    }

    pub fn apply_ops(&mut self, ops: &[Op]) {
        if ops.is_empty() {
            return;
        }
        for op in ops {
            self.apply_raw_op(op);
        }
        self.finalize();
    }

    fn apply_raw_op(&mut self, op: &Op) {
        match &op.kind {
            OpKind::CreateTag {
                tag_id,
                parent_id,
                is_group,
                name,
                color,
                sort_order,
            } => {
                self.tags.entry(*tag_id).or_insert_with(|| TagState {
                    id: *tag_id,
                    parent_id: *parent_id,
                    is_group: *is_group,
                    name: name.clone(),
                    color: color.clone(),
                    sort_order: *sort_order,
                    deleted: false,
                    name_hlc: op.hlc,
                    parent_hlc: op.hlc,
                    color_hlc: op.hlc,
                    sort_order_hlc: op.hlc,
                    updated_hlc: op.hlc,
                });
            }
            OpKind::RenameTag { tag_id, name } => {
                if let Some(t) = self.tags.get_mut(tag_id)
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
                if let Some(t) = self.tags.get(tag_id)
                    && op.hlc >= t.parent_hlc
                    && !would_create_cycle(&self.tags, *tag_id, *new_parent_id)
                    && let Some(t) = self.tags.get_mut(tag_id)
                {
                    t.parent_id = *new_parent_id;
                    t.parent_hlc = op.hlc;
                    t.updated_hlc = t.updated_hlc.max(op.hlc);
                }
            }
            OpKind::RecolorTag { tag_id, color } => {
                if let Some(t) = self.tags.get_mut(tag_id)
                    && op.hlc >= t.color_hlc
                {
                    t.color = color.clone();
                    t.color_hlc = op.hlc;
                    t.updated_hlc = t.updated_hlc.max(op.hlc);
                }
            }
            OpKind::ReorderTag { tag_id, sort_order } => {
                if let Some(t) = self.tags.get_mut(tag_id)
                    && op.hlc >= t.sort_order_hlc
                {
                    t.sort_order = *sort_order;
                    t.sort_order_hlc = op.hlc;
                    t.updated_hlc = t.updated_hlc.max(op.hlc);
                }
            }
            OpKind::DeleteTag { tag_id, mode } => {
                if let Some(target) = self.tags.get(tag_id) {
                    let parent_of_deleted = target.parent_id;
                    match mode {
                        DeleteTagMode::PromoteChildren => {
                            for t in self.tags.values_mut() {
                                if !t.deleted && t.parent_id == Some(*tag_id) {
                                    t.parent_id = parent_of_deleted;
                                    t.parent_hlc = t.parent_hlc.max(op.hlc);
                                    t.updated_hlc = t.updated_hlc.max(op.hlc);
                                }
                            }
                            if let Some(t) = self.tags.get_mut(tag_id) {
                                t.deleted = true;
                                t.updated_hlc = t.updated_hlc.max(op.hlc);
                            }
                        }
                        DeleteTagMode::Cascade => {
                            let desc = collect_tree_descendants(&self.tags, *tag_id);
                            for id in desc {
                                if let Some(t) = self.tags.get_mut(&id) {
                                    t.deleted = true;
                                    t.updated_hlc = t.updated_hlc.max(op.hlc);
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
                self.entries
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
                if let Some(e) = self.entries.get_mut(entry_id)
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
                if let Some(e) = self.entries.get_mut(entry_id)
                    && op.hlc >= e.status_hlc
                {
                    e.status = EntryStatus::Missing;
                    e.status_hlc = op.hlc;
                    e.updated_hlc = e.updated_hlc.max(op.hlc);
                }
            }
            OpKind::DeleteEntry { entry_id } => {
                if let Some(e) = self.entries.get_mut(entry_id)
                    && op.hlc >= e.status_hlc
                {
                    e.deleted = true;
                    e.status_hlc = op.hlc;
                    e.updated_hlc = e.updated_hlc.max(op.hlc);
                }
            }
            OpKind::TagEntry { entry_id, tag_id } => {
                let key = (*entry_id, *tag_id);
                let accept = self
                    .entry_tags
                    .get(&key)
                    .map(|(_, h)| op.hlc >= *h)
                    .unwrap_or(true);
                if accept {
                    self.entry_tags.insert(key, (true, op.hlc));
                }
            }
            OpKind::UntagEntry { entry_id, tag_id } => {
                let key = (*entry_id, *tag_id);
                let accept = self
                    .entry_tags
                    .get(&key)
                    .map(|(_, h)| op.hlc >= *h)
                    .unwrap_or(true);
                if accept {
                    self.entry_tags.insert(key, (false, op.hlc));
                }
            }
        }
    }

    /// Recompute all derived indexes deterministically from raw CRDT state.
    pub fn finalize(&mut self) {
        self.effective_parent.clear();
        self.semantic_parent.clear();
        self.resolved_names.clear();
        self.ancestors.clear();
        self.descendants.clear();
        self.tag_paths.clear();
        self.effective_status.clear();
        self.present_path_to_entry.clear();
        self.explicit_tags.clear();
        self.tag_counts.clear();

        // 1. Effective parent for every active tag/group: skip deleted/missing/cyclic ancestors.
        let mut active_ids: Vec<TagId> = self
            .tags
            .values()
            .filter(|t| !t.deleted)
            .map(|t| t.id)
            .collect();
        active_ids.sort();

        for &id in &active_ids {
            let mut cur = self.tags[&id].parent_id;
            let mut seen = HashSet::new();
            seen.insert(id);
            let mut found = None;
            while let Some(pid) = cur {
                if !seen.insert(pid) {
                    break;
                }
                let Some(parent) = self.tags.get(&pid) else {
                    break;
                };
                if !parent.deleted {
                    found = Some(pid);
                    break;
                }
                cur = parent.parent_id;
            }
            self.effective_parent.insert(id, found);
        }

        // 2. Semantic parent for every active non-group tag: skip group nodes.
        for &id in &active_ids {
            if self.tags[&id].is_group {
                continue;
            }
            let mut cur = self.effective_parent.get(&id).copied().flatten();
            let mut seen = HashSet::new();
            seen.insert(id);
            let mut sem = None;
            while let Some(pid) = cur {
                if !seen.insert(pid) {
                    break;
                }
                let parent = &self.tags[&pid];
                if !parent.is_group {
                    sem = Some(pid);
                    break;
                }
                cur = self.effective_parent.get(&pid).copied().flatten();
            }
            self.semantic_parent.insert(id, sem);
        }

        // 3. Deterministic sibling name collision resolution.
        let mut by_hlc = active_ids.clone();
        by_hlc.sort_by_key(|id| {
            let t = &self.tags[id];
            (t.name_hlc, t.id)
        });
        let mut used_names: HashSet<(bool, Option<TagId>, String)> = HashSet::new();
        for id in by_hlc {
            let t = &self.tags[&id];
            let scope_parent = if t.is_group {
                self.effective_parent.get(&id).copied().flatten()
            } else {
                self.semantic_parent.get(&id).copied().flatten()
            };
            let key = (t.is_group, scope_parent, t.name.to_lowercase());
            if used_names.insert(key) {
                self.resolved_names.insert(id, t.name.clone());
                continue;
            }
            let mut n = 2_u32;
            loop {
                let candidate = format!("{} ({n})", t.name);
                let cand_key = (t.is_group, scope_parent, candidate.to_lowercase());
                if used_names.insert(cand_key) {
                    self.resolved_names.insert(id, candidate);
                    break;
                }
                n += 1;
            }
        }

        // 4. Semantic ancestors, descendants, and canonical tag paths for active non-group tags.
        for &id in &active_ids {
            if self.tags[&id].is_group {
                continue;
            }
            let mut ancs = HashSet::new();
            let mut parts: Vec<&str> = Vec::new();
            let mut cur = Some(id);
            while let Some(tid) = cur {
                if !ancs.insert(tid) {
                    break;
                }
                self.descendants.entry(tid).or_default().insert(id);
                if let Some(name) = self.resolved_names.get(&tid) {
                    parts.push(name.as_str());
                }
                cur = self.semantic_parent.get(&tid).copied().flatten();
            }
            parts.reverse();
            self.tag_paths.insert(id, parts.join("/"));
            self.ancestors.insert(id, ancs);
            self.tag_counts.insert(id, TagCounts::default());
        }

        // 5. Resolve concurrent present rel_path collisions deterministically by (path_hlc, id).
        let mut entry_ids: Vec<EntryId> = self
            .entries
            .values()
            .filter(|e| !e.deleted)
            .map(|e| e.id)
            .collect();
        entry_ids.sort_by_key(|id| {
            let e = &self.entries[id];
            (e.path_hlc, e.id)
        });
        let mut path_winner: HashMap<String, (EntryId, Hlc)> = HashMap::new();
        for id in entry_ids {
            let e = &self.entries[&id];
            if e.status != EntryStatus::Present {
                self.effective_status.insert(id, EntryStatus::Missing);
                continue;
            }
            if let Some((prev_id, prev_hlc)) = path_winner.get(&e.rel_path).copied() {
                if e.path_hlc >= prev_hlc {
                    self.effective_status.insert(prev_id, EntryStatus::Missing);
                    self.effective_status.insert(id, EntryStatus::Present);
                    path_winner.insert(e.rel_path.clone(), (id, e.path_hlc));
                    self.present_path_to_entry.insert(e.rel_path.clone(), id);
                } else {
                    self.effective_status.insert(id, EntryStatus::Missing);
                }
            } else {
                self.effective_status.insert(id, EntryStatus::Present);
                path_winner.insert(e.rel_path.clone(), (id, e.path_hlc));
                self.present_path_to_entry.insert(e.rel_path.clone(), id);
            }
        }

        // 6. Compute canonical antichain explicit tags per active entry and tag counts.
        let mut raw_entry_tags: HashMap<EntryId, Vec<TagId>> = HashMap::new();
        for (&(eid, tid), &(active, _)) in &self.entry_tags {
            if !active {
                continue;
            }
            let entry_ok = self.entries.get(&eid).is_some_and(|e| !e.deleted);
            let tag_ok = self
                .tags
                .get(&tid)
                .is_some_and(|t| !t.deleted && !t.is_group);
            if entry_ok && tag_ok {
                raw_entry_tags.entry(eid).or_default().push(tid);
            }
        }

        for (eid, tids) in raw_entry_tags {
            let tid_set: HashSet<TagId> = tids.iter().copied().collect();
            let mut antichain: Vec<TagId> = tids
                .into_iter()
                .filter(|&a| {
                    // Drop `a` if any other tag `d` on the same entry has `a` as a strict ancestor.
                    !tid_set.iter().any(|&d| {
                        d != a
                            && self
                                .ancestors
                                .get(&d)
                                .is_some_and(|ancs| ancs.contains(&a))
                    })
                })
                .collect();
            antichain.sort_by(|a, b| {
                let na = self
                    .resolved_names
                    .get(a)
                    .map(|s| s.to_lowercase())
                    .unwrap_or_default();
                let nb = self
                    .resolved_names
                    .get(b)
                    .map(|s| s.to_lowercase())
                    .unwrap_or_default();
                na.cmp(&nb).then_with(|| a.cmp(b))
            });

            let mut covered_ancestors: HashSet<TagId> = HashSet::new();
            for &tid in &antichain {
                self.tag_counts.entry(tid).or_default().direct += 1;
                if let Some(ancs) = self.ancestors.get(&tid) {
                    covered_ancestors.extend(ancs.iter().copied());
                }
            }
            for anc in covered_ancestors {
                self.tag_counts.entry(anc).or_default().subtree += 1;
            }
            self.explicit_tags.insert(eid, antichain);
        }
    }

    pub fn active_entry_tags(&self, entry_id: EntryId) -> &[TagId] {
        self.explicit_tags
            .get(&entry_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn is_active_tag(&self, tag_id: TagId) -> bool {
        self.tags.get(&tag_id).is_some_and(|t| !t.deleted)
    }

    pub fn semantic_parent_for_parent(&self, parent_id: Option<TagId>) -> Option<TagId> {
        let mut cur = parent_id;
        let mut seen = HashSet::new();
        while let Some(pid) = cur {
            if !seen.insert(pid) {
                return None;
            }
            let t = self.tags.get(&pid)?;
            if t.deleted {
                cur = self.effective_parent.get(&pid).copied().flatten();
                continue;
            }
            if !t.is_group {
                return Some(pid);
            }
            cur = self.effective_parent.get(&pid).copied().flatten();
        }
        None
    }

    pub fn is_tree_ancestor_or_self(&self, candidate_ancestor: TagId, node: TagId) -> bool {
        let mut cur = Some(node);
        let mut seen = HashSet::new();
        while let Some(id) = cur {
            if id == candidate_ancestor {
                return true;
            }
            if !seen.insert(id) {
                return true;
            }
            cur = self.effective_parent.get(&id).copied().flatten();
        }
        false
    }

    pub fn entry_status(&self, entry_id: EntryId) -> Option<EntryStatus> {
        self.effective_status.get(&entry_id).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_op(hlc: Hlc, kind: OpKind) -> Op {
        Op {
            hlc,
            op_id: OpId::new_v7(),
            kind,
        }
    }

    #[test]
    fn concurrent_move_cycle_converges_regardless_of_order() {
        let d1 = DeviceId::new_v4();
        let d2 = DeviceId::new_v4();
        let a = TagId::new_v7();
        let b = TagId::new_v7();

        let ops = vec![
            mk_op(
                Hlc::new(100, 0, d1),
                OpKind::CreateTag {
                    tag_id: a,
                    parent_id: None,
                    is_group: false,
                    name: "a".into(),
                    color: None,
                    sort_order: 0,
                },
            ),
            mk_op(
                Hlc::new(100, 0, d2),
                OpKind::CreateTag {
                    tag_id: b,
                    parent_id: None,
                    is_group: false,
                    name: "b".into(),
                    color: None,
                    sort_order: 0,
                },
            ),
            mk_op(
                Hlc::new(200, 0, d1),
                OpKind::MoveTag {
                    tag_id: a,
                    new_parent_id: Some(b),
                },
            ),
            mk_op(
                Hlc::new(201, 0, d2),
                OpKind::MoveTag {
                    tag_id: b,
                    new_parent_id: Some(a),
                },
            ),
        ];
        let mut rev = ops.clone();
        rev.reverse();

        let (s1, _) = DomainState::from_ops(&ops, &mut HlcClock::new(d1));
        let (s2, _) = DomainState::from_ops(&rev, &mut HlcClock::new(d2));

        assert_eq!(s1.effective_parent, s2.effective_parent);
        assert_eq!(s1.effective_parent.get(&a), Some(&Some(b)));
        assert_eq!(s1.effective_parent.get(&b), Some(&None));
    }

    #[test]
    fn concurrent_duplicate_sibling_names_resolve_deterministically() {
        let d1 = DeviceId::new_v4();
        let d2 = DeviceId::new_v4();
        let g = TagId::new_v7();
        let t1 = TagId::new_v7();
        let t2 = TagId::new_v7();
        let g2 = TagId::new_v7();

        let ops = vec![
            mk_op(
                Hlc::new(90, 0, d1),
                OpKind::CreateTag {
                    tag_id: g,
                    parent_id: None,
                    is_group: true,
                    name: "Mood".into(),
                    color: None,
                    sort_order: 0,
                },
            ),
            mk_op(
                Hlc::new(91, 0, d2),
                OpKind::CreateTag {
                    tag_id: g2,
                    parent_id: None,
                    is_group: true,
                    name: "mood".into(),
                    color: None,
                    sort_order: 1,
                },
            ),
            mk_op(
                Hlc::new(100, 0, d1),
                OpKind::CreateTag {
                    tag_id: t1,
                    parent_id: None,
                    is_group: false,
                    name: "sfx".into(),
                    color: None,
                    sort_order: 0,
                },
            ),
            // Same semantic parent (root) despite being placed inside a group!
            mk_op(
                Hlc::new(101, 0, d2),
                OpKind::CreateTag {
                    tag_id: t2,
                    parent_id: Some(g),
                    is_group: false,
                    name: "SFX".into(),
                    color: None,
                    sort_order: 0,
                },
            ),
        ];

        let mut rev = ops.clone();
        rev.reverse();
        let (s1, _) = DomainState::from_ops(&ops, &mut HlcClock::new(d1));
        let (s2, _) = DomainState::from_ops(&rev, &mut HlcClock::new(d2));
        assert_eq!(s1.resolved_names, s2.resolved_names);
        assert_eq!(s1.resolved_names.get(&g).map(String::as_str), Some("Mood"));
        assert_eq!(
            s1.resolved_names.get(&g2).map(String::as_str),
            Some("mood (2)")
        );
        assert_eq!(s1.resolved_names.get(&t1).map(String::as_str), Some("sfx"));
        assert_eq!(
            s1.resolved_names.get(&t2).map(String::as_str),
            Some("SFX (2)")
        );
        // Group name never prefixes semantic tag path.
        assert_eq!(s1.tag_paths.get(&t2).map(String::as_str), Some("SFX (2)"));
    }

    #[test]
    fn concurrent_delete_parent_tag_orphans_become_reachable_roots() {
        let d1 = DeviceId::new_v4();
        let d2 = DeviceId::new_v4();
        let parent = TagId::new_v7();
        let existing_root = TagId::new_v7();
        let orphan_child = TagId::new_v7();

        let ops = vec![
            mk_op(
                Hlc::new(10, 0, d1),
                OpKind::CreateTag {
                    tag_id: parent,
                    parent_id: None,
                    is_group: false,
                    name: "drums".into(),
                    color: None,
                    sort_order: 0,
                },
            ),
            mk_op(
                Hlc::new(11, 0, d1),
                OpKind::CreateTag {
                    tag_id: existing_root,
                    parent_id: None,
                    is_group: false,
                    name: "kick".into(),
                    color: None,
                    sort_order: 1,
                },
            ),
            // d1 deletes parent, while d2 concurrently creates a child under parent named "kick"
            mk_op(
                Hlc::new(20, 0, d1),
                OpKind::DeleteTag {
                    tag_id: parent,
                    mode: DeleteTagMode::Cascade,
                },
            ),
            mk_op(
                Hlc::new(21, 0, d2),
                OpKind::CreateTag {
                    tag_id: orphan_child,
                    parent_id: Some(parent),
                    is_group: false,
                    name: "kick".into(),
                    color: None,
                    sort_order: 0,
                },
            ),
        ];

        let (s, _) = DomainState::from_ops(&ops, &mut HlcClock::new(d1));
        assert_eq!(s.effective_parent.get(&orphan_child), Some(&None));
        assert_eq!(s.semantic_parent.get(&orphan_child), Some(&None));
        assert_eq!(
            s.resolved_names.get(&orphan_child).map(String::as_str),
            Some("kick (2)")
        );
        assert_eq!(
            s.tag_paths.get(&orphan_child).map(String::as_str),
            Some("kick (2)")
        );
    }

    #[test]
    fn replay_enforces_antichain_after_move_tag_and_group() {
        let d1 = DeviceId::new_v4();
        let foo = TagId::new_v7();
        let bar = TagId::new_v7();
        let grp = TagId::new_v7();
        let baz = TagId::new_v7();
        let e1 = EntryId::new_v7();
        let e2 = EntryId::new_v7();

        let ops = vec![
            mk_op(
                Hlc::new(10, 0, d1),
                OpKind::CreateTag {
                    tag_id: foo,
                    parent_id: None,
                    is_group: false,
                    name: "foo".into(),
                    color: None,
                    sort_order: 0,
                },
            ),
            mk_op(
                Hlc::new(11, 0, d1),
                OpKind::CreateTag {
                    tag_id: bar,
                    parent_id: None,
                    is_group: false,
                    name: "bar".into(),
                    color: None,
                    sort_order: 1,
                },
            ),
            mk_op(
                Hlc::new(12, 0, d1),
                OpKind::CreateTag {
                    tag_id: grp,
                    parent_id: None,
                    is_group: true,
                    name: "G".into(),
                    color: None,
                    sort_order: 2,
                },
            ),
            mk_op(
                Hlc::new(13, 0, d1),
                OpKind::CreateTag {
                    tag_id: baz,
                    parent_id: Some(grp),
                    is_group: false,
                    name: "baz".into(),
                    color: None,
                    sort_order: 0,
                },
            ),
            mk_op(
                Hlc::new(14, 0, d1),
                OpKind::UpsertEntry {
                    entry_id: e1,
                    entry_kind: EntryKind::File,
                    rel_path: "a.wav".into(),
                    size: Some(10),
                    mtime_ms: None,
                    quick_hash: None,
                    content_hash: None,
                    dir_sig: None,
                },
            ),
            mk_op(
                Hlc::new(15, 0, d1),
                OpKind::UpsertEntry {
                    entry_id: e2,
                    entry_kind: EntryKind::File,
                    rel_path: "b.wav".into(),
                    size: Some(10),
                    mtime_ms: None,
                    quick_hash: None,
                    content_hash: None,
                    dir_sig: None,
                },
            ),
            mk_op(
                Hlc::new(16, 0, d1),
                OpKind::TagEntry {
                    entry_id: e1,
                    tag_id: foo,
                },
            ),
            mk_op(
                Hlc::new(17, 0, d1),
                OpKind::TagEntry {
                    entry_id: e1,
                    tag_id: bar,
                },
            ),
            mk_op(
                Hlc::new(18, 0, d1),
                OpKind::TagEntry {
                    entry_id: e2,
                    tag_id: foo,
                },
            ),
            mk_op(
                Hlc::new(19, 0, d1),
                OpKind::TagEntry {
                    entry_id: e2,
                    tag_id: baz,
                },
            ),
            // Move bar under foo -> e1 drops foo
            mk_op(
                Hlc::new(20, 0, d1),
                OpKind::MoveTag {
                    tag_id: bar,
                    new_parent_id: Some(foo),
                },
            ),
            // Move group G (containing baz) under foo -> e2 drops foo!
            mk_op(
                Hlc::new(21, 0, d1),
                OpKind::MoveTag {
                    tag_id: grp,
                    new_parent_id: Some(foo),
                },
            ),
        ];

        let (s, _) = DomainState::from_ops(&ops, &mut HlcClock::new(d1));
        assert_eq!(s.active_entry_tags(e1), &[bar]);
        assert_eq!(s.active_entry_tags(e2), &[baz]);
        assert_eq!(s.tag_paths.get(&baz).map(String::as_str), Some("foo/baz"));
    }

    #[test]
    fn delete_tag_promote_children_preserves_child_groups() {
        let d1 = DeviceId::new_v4();
        let parent = TagId::new_v7();
        let grp = TagId::new_v7();
        let leaf = TagId::new_v7();

        let ops = vec![
            mk_op(
                Hlc::new(10, 0, d1),
                OpKind::CreateTag {
                    tag_id: parent,
                    parent_id: None,
                    is_group: false,
                    name: "drums".into(),
                    color: None,
                    sort_order: 0,
                },
            ),
            mk_op(
                Hlc::new(11, 0, d1),
                OpKind::CreateTag {
                    tag_id: grp,
                    parent_id: Some(parent),
                    is_group: true,
                    name: "Acoustic".into(),
                    color: None,
                    sort_order: 0,
                },
            ),
            mk_op(
                Hlc::new(12, 0, d1),
                OpKind::CreateTag {
                    tag_id: leaf,
                    parent_id: Some(grp),
                    is_group: false,
                    name: "kick".into(),
                    color: None,
                    sort_order: 0,
                },
            ),
            mk_op(
                Hlc::new(20, 0, d1),
                OpKind::DeleteTag {
                    tag_id: parent,
                    mode: DeleteTagMode::PromoteChildren,
                },
            ),
        ];

        let (s, _) = DomainState::from_ops(&ops, &mut HlcClock::new(d1));
        assert!(!s.is_active_tag(parent));
        assert!(s.is_active_tag(grp));
        assert_eq!(s.effective_parent.get(&grp), Some(&None));
        assert_eq!(s.effective_parent.get(&leaf), Some(&Some(grp)));
        assert_eq!(s.semantic_parent.get(&leaf), Some(&None));
        assert_eq!(s.tag_paths.get(&leaf).map(String::as_str), Some("kick"));
    }
}
