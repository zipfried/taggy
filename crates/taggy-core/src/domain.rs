use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::id::{EntryId, SavedViewId, TagId};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedViewState {
    pub id: SavedViewId,
    pub name: String,
    pub query: String,
    pub sort_order: Option<String>,
    pub dir_scope: Option<String>,
    pub dir_recursive: bool,
    pub sort_idx: i64,
}

/// Authoritative in-memory domain state backed by `.taggy/taggy.sqlite`.
#[derive(Debug, Clone, Default)]
pub struct DomainState {
    // Raw persisted tables
    pub tags: HashMap<TagId, TagState>,
    pub entries: HashMap<EntryId, EntryState>,
    pub entry_tags: HashSet<(EntryId, TagId)>,
    pub saved_views: HashMap<SavedViewId, SavedViewState>,
    pub tag_aliases: HashMap<TagId, Vec<String>>,

    // Derived materialized views (recomputed by `finalize`)
    pub effective_parent: HashMap<TagId, Option<TagId>>,
    pub resolved_names: HashMap<TagId, String>,
    pub alias_to_tags: HashMap<String, Vec<TagId>>,
    pub ancestors: HashMap<TagId, HashSet<TagId>>,
    pub descendants: HashMap<TagId, HashSet<TagId>>,
    pub tag_paths: HashMap<TagId, String>,
    pub effective_status: HashMap<EntryId, EntryStatus>,
    pub present_path_to_entry: HashMap<String, EntryId>,
    pub present_path_lower_to_entry: HashMap<String, EntryId>,
    pub explicit_tags: HashMap<EntryId, Vec<TagId>>,
    pub tag_counts: HashMap<TagId, TagCounts>,
    pub(crate) raw_tags_by_entry: HashMap<EntryId, HashSet<TagId>>,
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
    pub saved_views: HashMap<SavedViewId, (Option<SavedViewState>, Option<SavedViewState>)>,
    pub tag_aliases: HashMap<TagId, (Vec<String>, Vec<String>)>,
    pub file_ids: HashMap<EntryId, (FileIdSnapshot, FileIdSnapshot)>,
    pub media_meta_ops: Vec<MediaMetaOp>,
}

impl DomainPatch {
    pub fn is_empty(&self) -> bool {
        self.tags.is_empty()
            && self.entries.is_empty()
            && self.entry_tags.is_empty()
            && self.saved_views.is_empty()
            && self.tag_aliases.is_empty()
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

    pub fn record_saved_view(
        &mut self,
        state: &DomainState,
        id: SavedViewId,
        after: Option<SavedViewState>,
    ) {
        let before = self
            .saved_views
            .get(&id)
            .map(|(b, _)| b.clone())
            .unwrap_or_else(|| state.saved_views.get(&id).cloned());
        if before == after {
            self.saved_views.remove(&id);
        } else {
            self.saved_views.insert(id, (before, after));
        }
    }

    pub fn record_tag_aliases(&mut self, state: &DomainState, tag_id: TagId, after: Vec<String>) {
        let before = self
            .tag_aliases
            .get(&tag_id)
            .map(|(b, _)| b.clone())
            .unwrap_or_else(|| state.tag_aliases.get(&tag_id).cloned().unwrap_or_default());
        if before == after {
            self.tag_aliases.remove(&tag_id);
        } else {
            self.tag_aliases.insert(tag_id, (before, after));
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
    /// and update derived indexes. Uses an O(K) incremental fast path when `patch.tags.is_empty()`
    /// and derived tag tables are already materialized; falls back to full `finalize()` otherwise.
    pub fn apply_patch(&mut self, patch: &DomainPatch, forward: bool) {
        self.apply_saved_views_patch(patch, forward);
        if patch.tags.is_empty() && (self.tags.is_empty() || !self.effective_parent.is_empty()) {
            self.apply_tag_aliases_patch(patch, forward);
            self.apply_patch_incremental(patch, forward);
            return;
        }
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
        for (&id, (before, after)) in &patch.tag_aliases {
            let target = if forward { after } else { before };
            if target.is_empty() {
                self.tag_aliases.remove(&id);
            } else {
                self.tag_aliases.insert(id, target.clone());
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

    fn apply_saved_views_patch(&mut self, patch: &DomainPatch, forward: bool) {
        for (&id, (before, after)) in &patch.saved_views {
            let target = if forward { after } else { before };
            match target {
                Some(v) => {
                    self.saved_views.insert(id, v.clone());
                }
                None => {
                    self.saved_views.remove(&id);
                }
            }
        }
    }

    fn apply_tag_aliases_patch(&mut self, patch: &DomainPatch, forward: bool) {
        if patch.tag_aliases.is_empty() {
            return;
        }
        for (&id, (before, after)) in &patch.tag_aliases {
            let target = if forward { after } else { before };
            if target.is_empty() || !self.tags.get(&id).is_some_and(|t| !t.is_divider) {
                self.tag_aliases.remove(&id);
            } else {
                self.tag_aliases.insert(id, target.clone());
            }
        }
        self.rebuild_alias_to_tags();
    }

    fn rebuild_alias_to_tags(&mut self) {
        self.alias_to_tags.clear();
        for (&tid, aliases) in &self.tag_aliases {
            if !self.tags.get(&tid).is_some_and(|t| !t.is_divider) {
                continue;
            }
            for alias in aliases {
                let key = alias.to_lowercase();
                if key.is_empty() {
                    continue;
                }
                self.alias_to_tags.entry(key).or_default().push(tid);
            }
        }
        for ids in self.alias_to_tags.values_mut() {
            ids.sort();
            ids.dedup();
        }
    }

    fn compute_entry_antichain(&self, raw_tids: impl IntoIterator<Item = TagId>) -> Vec<TagId> {
        let valid: Vec<TagId> = raw_tids
            .into_iter()
            .filter(|tid| self.tags.get(tid).is_some_and(|t| !t.is_divider))
            .collect();
        if valid.is_empty() {
            return Vec::new();
        }
        let tid_set: HashSet<TagId> = valid.iter().copied().collect();
        let mut antichain: Vec<TagId> = valid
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
        antichain
    }

    fn apply_patch_incremental(&mut self, patch: &DomainPatch, forward: bool) {
        let mut affected_entries: HashSet<EntryId> =
            HashSet::with_capacity(patch.entries.len() + patch.entry_tags.len());
        affected_entries.extend(patch.entries.keys().copied());
        affected_entries.extend(patch.entry_tags.keys().map(|&(eid, _)| eid));

        // 1. Subtract old contributions of every affected entry from derived maps & tag counts.
        for &eid in &affected_entries {
            if let Some(old_e) = self.entries.get(&eid)
                && old_e.status == EntryStatus::Present
            {
                if self.present_path_to_entry.get(&old_e.rel_path) == Some(&eid) {
                    self.present_path_to_entry.remove(&old_e.rel_path);
                }
                let lower = old_e.rel_path.to_lowercase();
                if self.present_path_lower_to_entry.get(&lower) == Some(&eid) {
                    self.present_path_lower_to_entry.remove(&lower);
                }
            }
            if let Some(old_antichain) = self.explicit_tags.remove(&eid) {
                let mut covered_ancs: HashSet<TagId> = HashSet::new();
                for &tid in &old_antichain {
                    if let Some(c) = self.tag_counts.get_mut(&tid) {
                        c.direct = c.direct.saturating_sub(1);
                    }
                    if let Some(ancs) = self.ancestors.get(&tid) {
                        covered_ancs.extend(ancs.iter().copied());
                    }
                }
                for anc in covered_ancs {
                    if let Some(c) = self.tag_counts.get_mut(&anc) {
                        c.subtree = c.subtree.saturating_sub(1);
                    }
                }
            }
        }

        // 2. Apply raw entry mutations.
        for (&id, (before, after)) in &patch.entries {
            let target = if forward { after } else { before };
            match target {
                Some(e) => {
                    self.effective_status.insert(id, e.status);
                    self.entries.insert(id, e.clone());
                }
                None => {
                    self.entries.remove(&id);
                    self.effective_status.remove(&id);
                    if let Some(old_tids) = self.raw_tags_by_entry.remove(&id) {
                        for tid in old_tids {
                            self.entry_tags.remove(&(id, tid));
                        }
                    }
                }
            }
        }

        // 3. Apply raw entry_tag mutations (dropping any dangling links).
        for (&(eid, tid), &(before, after)) in &patch.entry_tags {
            let target = if forward { after } else { before };
            if target && self.entries.contains_key(&eid) && self.tags.contains_key(&tid) {
                self.entry_tags.insert((eid, tid));
                self.raw_tags_by_entry.entry(eid).or_default().insert(tid);
            } else {
                self.entry_tags.remove(&(eid, tid));
                if let Some(set) = self.raw_tags_by_entry.get_mut(&eid) {
                    set.remove(&tid);
                    if set.is_empty() {
                        self.raw_tags_by_entry.remove(&eid);
                    }
                }
            }
        }

        // 4. Re-add new contributions of affected entries (sorted deterministically by EntryId).
        let mut sorted_affected: Vec<EntryId> = affected_entries.into_iter().collect();
        sorted_affected.sort();
        for eid in sorted_affected {
            let Some(e) = self.entries.get(&eid) else {
                continue;
            };
            if e.status == EntryStatus::Present {
                self.present_path_to_entry.insert(e.rel_path.clone(), eid);
                self.present_path_lower_to_entry
                    .insert(e.rel_path.to_lowercase(), eid);
            }
            let Some(raw_set) = self.raw_tags_by_entry.get(&eid) else {
                continue;
            };
            let antichain = self.compute_entry_antichain(raw_set.iter().copied());
            if antichain.is_empty() {
                continue;
            }
            let mut covered_ancs: HashSet<TagId> = HashSet::new();
            for &tid in &antichain {
                self.tag_counts.entry(tid).or_default().direct += 1;
                if let Some(ancs) = self.ancestors.get(&tid) {
                    covered_ancs.extend(ancs.iter().copied());
                }
            }
            for anc in covered_ancs {
                self.tag_counts.entry(anc).or_default().subtree += 1;
            }
            self.explicit_tags.insert(eid, antichain);
        }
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
        self.raw_tags_by_entry.clear();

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
        for &(eid, tid) in &self.entry_tags {
            if self.entries.contains_key(&eid) && self.tags.contains_key(&tid) {
                self.raw_tags_by_entry.entry(eid).or_default().insert(tid);
            }
        }

        let entry_ids_with_tags: Vec<EntryId> = self.raw_tags_by_entry.keys().copied().collect();
        for eid in entry_ids_with_tags {
            let antichain =
                self.compute_entry_antichain(self.raw_tags_by_entry[&eid].iter().copied());
            if antichain.is_empty() {
                continue;
            }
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

        // 6. Drop aliases for deleted/divider tags and rebuild lowercase alias index.
        self.tag_aliases.retain(|tid, aliases| {
            !aliases.is_empty() && self.tags.get(tid).is_some_and(|t| !t.is_divider)
        });
        self.rebuild_alias_to_tags();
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

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0
        }
        fn usize(&mut self, n: usize) -> usize {
            (self.next() as usize) % n
        }
    }

    fn assert_state_matches_full_finalize(inc: &DomainState) {
        let mut fresh = DomainState {
            tags: inc.tags.clone(),
            entries: inc.entries.clone(),
            entry_tags: inc.entry_tags.clone(),
            tag_aliases: inc.tag_aliases.clone(),
            ..Default::default()
        };
        fresh.finalize();
        assert_eq!(inc.effective_parent, fresh.effective_parent);
        assert_eq!(inc.resolved_names, fresh.resolved_names);
        assert_eq!(inc.alias_to_tags, fresh.alias_to_tags);
        assert_eq!(inc.ancestors, fresh.ancestors);
        assert_eq!(inc.descendants, fresh.descendants);
        assert_eq!(inc.tag_paths, fresh.tag_paths);
        assert_eq!(inc.effective_status, fresh.effective_status);
        assert_eq!(inc.present_path_to_entry, fresh.present_path_to_entry);
        assert_eq!(
            inc.present_path_lower_to_entry,
            fresh.present_path_lower_to_entry
        );
        assert_eq!(inc.explicit_tags, fresh.explicit_tags);
        assert_eq!(inc.tag_counts, fresh.tag_counts);
    }

    #[test]
    fn incremental_apply_patch_matches_full_finalize_across_randomized_sequences() {
        let mut state = DomainState::default();
        // Build a 3-level tag hierarchy + a divider.
        let t_root = TagId::new_v7();
        let t_mid = TagId::new_v7();
        let t_leaf1 = TagId::new_v7();
        let t_leaf2 = TagId::new_v7();
        let t_other = TagId::new_v7();
        let t_div = TagId::new_v7();
        let all_tags = [t_root, t_mid, t_leaf1, t_leaf2, t_other, t_div];

        for (id, parent, is_div, name, order) in [
            (t_root, None, false, "music", 0),
            (t_mid, Some(t_root), false, "drums", 1000),
            (t_leaf1, Some(t_mid), false, "kick", 2000),
            (t_leaf2, Some(t_mid), false, "snare", 3000),
            (t_other, None, false, "fx", 4000),
            (t_div, None, true, "section", 5000),
        ] {
            state.tags.insert(
                id,
                TagState {
                    id,
                    parent_id: parent,
                    is_divider: is_div,
                    name: name.into(),
                    color: None,
                    sort_order: order,
                },
            );
        }
        state.finalize();

        let mut rng = Rng(0xDEAD_BEEF_CAFE_BABE);
        let entry_pool: Vec<EntryId> = (0..12).map(|_| EntryId::new_v7()).collect();
        let mut path_seq = 0usize;
        let mut history: Vec<DomainPatch> = Vec::new();

        for step in 0..350 {
            let mut patch = DomainPatch::default();
            let op = rng.usize(6);
            match op {
                // Create or update entry with random tags.
                0 | 1 => {
                    let eid = entry_pool[rng.usize(entry_pool.len())];
                    let rel = format!("dir_{}/file_{}.wav", rng.usize(3), path_seq);
                    path_seq += 1;
                    let status = if rng.usize(4) == 0 {
                        EntryStatus::Missing
                    } else {
                        EntryStatus::Present
                    };
                    patch.record_entry(
                        &state,
                        eid,
                        Some(EntryState {
                            id: eid,
                            kind: EntryKind::File,
                            rel_path: rel,
                            size: Some(rng.next() % 10_000),
                            mtime_ms: Some(step as i64),
                            quick_hash: None,
                            content_hash: None,
                            dir_sig: None,
                            status,
                        }),
                    );
                    for _ in 0..=rng.usize(3) {
                        let tid = all_tags[rng.usize(all_tags.len())];
                        patch.record_entry_tag(&state, eid, tid, rng.usize(2) == 0);
                    }
                }
                // Mutate tags on an existing entry (including ancestor + descendant combinations).
                2 => {
                    let eid = entry_pool[rng.usize(entry_pool.len())];
                    if state.entries.contains_key(&eid) {
                        for _ in 0..=rng.usize(3) {
                            let tid = all_tags[rng.usize(all_tags.len())];
                            patch.record_entry_tag(&state, eid, tid, rng.usize(2) == 0);
                        }
                    }
                }
                // Rename / swap paths of two existing entries.
                3 => {
                    let a = entry_pool[rng.usize(entry_pool.len())];
                    let b = entry_pool[rng.usize(entry_pool.len())];
                    if a != b
                        && let (Some(ea), Some(eb)) = (
                            state.entries.get(&a).cloned(),
                            state.entries.get(&b).cloned(),
                        )
                    {
                        let mut na = ea.clone();
                        let mut nb = eb.clone();
                        na.rel_path = eb.rel_path;
                        nb.rel_path = ea.rel_path;
                        patch.record_entry(&state, a, Some(na));
                        patch.record_entry(&state, b, Some(nb));
                    }
                }
                // Delete an entry (including dangling entry_tag cleanup).
                4 => {
                    let eid = entry_pool[rng.usize(entry_pool.len())];
                    if state.entries.contains_key(&eid) {
                        patch.record_entry(&state, eid, None);
                        for &(e, t) in &state.entry_tags {
                            if e == eid {
                                patch.record_entry_tag(&state, e, t, false);
                            }
                        }
                    }
                }
                // Undo then redo the previous patch!
                _ => {
                    if let Some(prev) = history.pop() {
                        state.apply_patch(&prev, false);
                        assert_state_matches_full_finalize(&state);
                        if rng.usize(2) == 0 {
                            state.apply_patch(&prev, true);
                            assert_state_matches_full_finalize(&state);
                            history.push(prev);
                        }
                    }
                    continue;
                }
            }

            if !patch.is_empty() {
                state.apply_patch(&patch, true);
                assert_state_matches_full_finalize(&state);
                history.push(patch);
            }
        }
    }
}
