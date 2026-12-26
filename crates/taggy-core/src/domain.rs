use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::id::{EntryId, TagId};
use crate::os_id::OsFileId;
use crate::workspace::TagCounts;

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

    pub fn try_parse(s: &str) -> Option<Self> {
        match s {
            "file" => Some(EntryKind::File),
            "dir" => Some(EntryKind::Dir),
            _ => None,
        }
    }

    pub fn parse(s: &str) -> Self {
        Self::try_parse(s).unwrap_or(EntryKind::File)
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

    pub fn try_parse(s: &str) -> Option<Self> {
        match s {
            "present" => Some(EntryStatus::Present),
            "missing" => Some(EntryStatus::Missing),
            _ => None,
        }
    }

    pub fn parse(s: &str) -> Self {
        Self::try_parse(s).unwrap_or(EntryStatus::Present)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagState {
    pub id: TagId,
    pub parent_id: Option<TagId>,
    pub is_divider: bool,
    pub name: String,
    pub color: Option<String>,
    pub sort_order: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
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
}

/// Authoritative in-memory domain state backed by `.taggy/taggy.sqlite`.
#[derive(Debug, Clone, Default)]
pub struct DomainState {
    // Raw persisted tables
    pub tags: HashMap<TagId, TagState>,
    pub entries: HashMap<EntryId, EntryState>,
    pub entry_tags: HashSet<(EntryId, TagId)>,

    // Derived materialized views (recomputed by `finalize`)
    pub effective_parent: HashMap<TagId, Option<TagId>>,
    pub resolved_names: HashMap<TagId, String>,
    pub ancestors: HashMap<TagId, HashSet<TagId>>,
    pub descendants: HashMap<TagId, HashSet<TagId>>,
    pub tag_paths: HashMap<TagId, String>,
    pub effective_status: HashMap<EntryId, EntryStatus>,
    pub present_path_to_entry: HashMap<String, EntryId>,
    pub present_path_lower_to_entry: HashMap<String, EntryId>,
    pub explicit_tags: HashMap<EntryId, Vec<TagId>>,
    pub tag_counts: HashMap<TagId, TagCounts>,
}

pub type FileIdSnapshot = Option<(OsFileId, i64)>;

/// Local media-metadata cache update executed atomically alongside a `DomainPatch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaMetaOp {
    Rename { old_rel: String, new_rel: String },
    RenameBatch(Vec<(String, String)>),
    Delete { rel_path: String },
}

/// Exact row-level diff capturing before/after values for atomic SQLite transactions
/// and bounded Undo/Redo.
#[derive(Debug, Clone, Default)]
pub struct DomainPatch {
    pub tags: HashMap<TagId, (Option<TagState>, Option<TagState>)>,
    pub entries: HashMap<EntryId, (Option<EntryState>, Option<EntryState>)>,
    pub entry_tags: HashMap<(EntryId, TagId), (bool, bool)>,
    pub file_ids: HashMap<EntryId, (FileIdSnapshot, FileIdSnapshot)>,
    pub media_meta_ops: Vec<MediaMetaOp>,
}

impl DomainPatch {
    pub fn is_empty(&self) -> bool {
        self.tags.is_empty()
            && self.entries.is_empty()
            && self.entry_tags.is_empty()
            && self.file_ids.is_empty()
            && self.media_meta_ops.is_empty()
    }

    pub fn record_tag(&mut self, state: &DomainState, id: TagId, after: Option<TagState>) {
        let before = self
            .tags
            .get(&id)
            .map(|(b, _)| b.clone())
            .unwrap_or_else(|| state.tags.get(&id).cloned());
        if before == after {
            self.tags.remove(&id);
        } else {
            self.tags.insert(id, (before, after));
        }
    }

    pub fn record_entry(&mut self, state: &DomainState, id: EntryId, after: Option<EntryState>) {
        let before = self
            .entries
            .get(&id)
            .map(|(b, _)| b.clone())
            .unwrap_or_else(|| state.entries.get(&id).cloned());
        if before == after {
            self.entries.remove(&id);
        } else {
            self.entries.insert(id, (before, after));
        }
    }

    pub fn record_entry_tag(
        &mut self,
        state: &DomainState,
        entry_id: EntryId,
        tag_id: TagId,
        after: bool,
    ) {
        let key = (entry_id, tag_id);
        let before = self
            .entry_tags
            .get(&key)
            .map(|&(b, _)| b)
            .unwrap_or_else(|| state.entry_tags.contains(&key));
        if before == after {
            self.entry_tags.remove(&key);
        } else {
            self.entry_tags.insert(key, (before, after));
        }
    }

    pub fn record_file_id(
        &mut self,
        entry_id: EntryId,
        before: Option<(OsFileId, i64)>,
        after: Option<(OsFileId, i64)>,
    ) {
        let orig_before = self
            .file_ids
            .get(&entry_id)
            .map(|(b, _)| b.clone())
            .unwrap_or(before);
        if orig_before == after {
            self.file_ids.remove(&entry_id);
        } else {
            self.file_ids.insert(entry_id, (orig_before, after));
        }
    }
}

impl DomainState {
    /// Apply a `DomainPatch` in-memory (`forward = true` applies after-state; `false` restores before-state)
    /// and recompute all derived indexes.
    pub fn apply_patch(&mut self, patch: &DomainPatch, forward: bool) {
        for (&id, (before, after)) in &patch.tags {
            let target = if forward { after } else { before };
            match target {
                Some(t) => {
                    self.tags.insert(id, t.clone());
                }
                None => {
                    self.tags.remove(&id);
                }
            }
        }
        for (&id, (before, after)) in &patch.entries {
            let target = if forward { after } else { before };
            match target {
                Some(e) => {
                    self.entries.insert(id, e.clone());
                }
                None => {
                    self.entries.remove(&id);
                }
            }
        }
        for (&key, &(before, after)) in &patch.entry_tags {
            let target = if forward { after } else { before };
            if target {
                self.entry_tags.insert(key);
            } else {
                self.entry_tags.remove(&key);
            }
        }
        // Drop any dangling entry_tags left after removing tags or entries.
        self.entry_tags
            .retain(|(eid, tid)| self.entries.contains_key(eid) && self.tags.contains_key(tid));
        self.finalize();
    }

    /// Recompute all derived indexes deterministically from raw tables.
    pub fn finalize(&mut self) {
        self.effective_parent.clear();
        self.resolved_names.clear();
        self.ancestors.clear();
        self.descendants.clear();
        self.tag_paths.clear();
        self.effective_status.clear();
        self.present_path_to_entry.clear();
        self.present_path_lower_to_entry.clear();
        self.explicit_tags.clear();
        self.tag_counts.clear();

        // 1. Effective parent for every tag/divider: skip missing, cyclic, or divider ancestors.
        let mut active_ids: Vec<TagId> = self.tags.keys().copied().collect();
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
                if !parent.is_divider {
                    found = Some(pid);
                    break;
                }
                cur = parent.parent_id;
            }
            self.effective_parent.insert(id, found);
        }

        // 2. Deterministic sibling name collision resolution for non-divider tags.
        // Dividers may be unnamed ("") or share duplicate labels freely.
        let mut by_order = active_ids.clone();
        by_order.sort_by_key(|id| {
            let t = &self.tags[id];
            (t.sort_order, t.id)
        });
        let mut used_names: HashSet<(Option<TagId>, String)> = HashSet::new();
        for id in by_order {
            let t = &self.tags[&id];
            if t.is_divider {
                self.resolved_names.insert(id, t.name.clone());
                continue;
            }
            let scope_parent = self.effective_parent.get(&id).copied().flatten();
            let key = (scope_parent, t.name.to_lowercase());
            if used_names.insert(key) {
                self.resolved_names.insert(id, t.name.clone());
                continue;
            }
            let mut n = 2_u32;
            loop {
                let candidate = format!("{} ({n})", t.name);
                let cand_key = (scope_parent, candidate.to_lowercase());
                if used_names.insert(cand_key) {
                    self.resolved_names.insert(id, candidate);
                    break;
                }
                n += 1;
            }
        }

        // 3. Ancestors, descendants, and canonical tag paths for non-divider tags.
        for &id in &active_ids {
            if self.tags[&id].is_divider {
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
                cur = self.effective_parent.get(&tid).copied().flatten();
            }
            parts.reverse();
            self.tag_paths.insert(id, parts.join("/"));
            self.ancestors.insert(id, ancs);
            self.tag_counts.insert(id, TagCounts::default());
        }

        // 4. Entry status and present path lookup (present entries are unique by rel_path via partial index).
        let mut entry_ids: Vec<EntryId> = self.entries.keys().copied().collect();
        entry_ids.sort();
        for id in entry_ids {
            let e = &self.entries[&id];
            self.effective_status.insert(id, e.status);
            if e.status == EntryStatus::Present {
                self.present_path_to_entry.insert(e.rel_path.clone(), id);
                self.present_path_lower_to_entry
                    .insert(e.rel_path.to_lowercase(), id);
            }
        }

        // 5. Canonical antichain explicit tags per entry and tag counts.
        let mut raw_entry_tags: HashMap<EntryId, Vec<TagId>> = HashMap::new();
        for &(eid, tid) in &self.entry_tags {
            let entry_ok = self.entries.contains_key(&eid);
            let tag_ok = self.tags.get(&tid).is_some_and(|t| !t.is_divider);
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
                        d != a && self.ancestors.get(&d).is_some_and(|ancs| ancs.contains(&a))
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
        self.tags.contains_key(&tag_id)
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

    /// Look up a `Present` entry by relative path. On case-insensitive filesystems
    /// (Windows/macOS), falls back to case-folded lookup so case-only variants reuse
    /// the existing managed entry instead of creating duplicates.
    pub fn find_present_entry_by_path(&self, rel_path: &str) -> Option<EntryId> {
        if let Some(&id) = self.present_path_to_entry.get(rel_path) {
            return Some(id);
        }
        #[cfg(any(windows, target_os = "macos"))]
        {
            self.present_path_lower_to_entry
                .get(&rel_path.to_lowercase())
                .copied()
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        None
    }
}
