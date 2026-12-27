use std::collections::{HashMap, HashSet};

use crate::db::get_local_file_id_row;
use crate::domain::{DomainPatch, EntryKind, EntryState, EntryStatus};
use crate::error::{Result, TaggyError};
use crate::id::{EntryId, TagId};
use crate::path::{join_rel_path, normalize_rel_str, rel_name};

use super::Workspace;

impl Workspace {
    pub fn entry_needs_fingerprint(&self, entry_id: EntryId) -> bool {
        let Some(e) = self.state.entries.get(&entry_id) else {
            return false;
        };
        match e.kind {
            EntryKind::File => {
                e.quick_hash.is_none()
                    || (e
                        .size
                        .is_some_and(|s| s <= self.config.eager_hash_max_bytes)
                        && e.content_hash.is_none())
            }
            EntryKind::Dir => e.dir_sig.is_none(),
        }
    }

    pub(crate) fn record_antichain_tag_add(
        &self,
        patch: &mut DomainPatch,
        entry_id: EntryId,
        tag_id: TagId,
    ) {
        if let Some(ancs) = self.state.ancestors.get(&tag_id) {
            let to_remove: Vec<TagId> = self
                .state
                .active_entry_tags(entry_id)
                .iter()
                .copied()
                .filter(|et| *et != tag_id && ancs.contains(et))
                .collect();
            for anc in to_remove {
                patch.record_entry_tag(&self.state, entry_id, anc, false);
            }
        }
        patch.record_entry_tag(&self.state, entry_id, tag_id, true);
    }

    pub(crate) fn is_covered_by_tag(&self, entry_id: EntryId, tag_id: TagId) -> bool {
        self.state.active_entry_tags(entry_id).iter().any(|et| {
            self.state
                .ancestors
                .get(et)
                .is_some_and(|ancs| ancs.contains(&tag_id))
        })
    }

    /// Tag an entry using Canonical Antichain semantics.
    pub fn tag_entry(&mut self, entry_id: EntryId, tag_id: TagId) -> Result<()> {
        self.sync_if_externally_modified()?;
        let tag = self.get_tag(tag_id)?;
        if tag.is_divider {
            return Err(TaggyError::CannotTagDivider(tag_id));
        }
        let Some(entry) = self.state.entries.get(&entry_id) else {
            return Err(TaggyError::EntryNotFound(entry_id));
        };
        if self.is_covered_by_tag(entry_id, tag_id) {
            self.record_recent_tag(tag_id);
            return Ok(());
        }
        let label = format!("Tag '{}' with '{}'", rel_name(&entry.rel_path), tag.name);
        let mut patch = DomainPatch::default();
        self.record_antichain_tag_add(&mut patch, entry_id, tag_id);
        self.commit_patch(patch, label)?;
        self.record_recent_tag(tag_id);
        Ok(())
    }

    /// Stat-only probe for newly tagged entries: reads `size` and `mtime_ms` via a single
    /// `symlink_metadata` call and rejects symlinks, deferring file hashing and OS file-ID
    /// probing to background fingerprinting so UI-thread tagging never blocks on disk I/O.
    pub(crate) fn probe_new_entry(&self, norm: &str, kind: EntryKind) -> Result<EntryState> {
        let abs = join_rel_path(&self.root, norm);
        let mut size = None;
        let mut mtime_ms = None;

        if let Ok(meta) = std::fs::symlink_metadata(&abs) {
            if meta.file_type().is_symlink() {
                return Err(TaggyError::InvalidPath(format!(
                    "symlinks are not supported: {norm}"
                )));
            }
            if kind == EntryKind::File {
                size = Some(meta.len());
            }
            mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64);
        }

        let entry_id = EntryId::new_v7();
        Ok(EntryState {
            id: entry_id,
            kind,
            rel_path: norm.to_string(),
            size,
            mtime_ms,
            quick_hash: None,
            content_hash: None,
            dir_sig: None,
            status: EntryStatus::Present,
        })
    }

    /// Tag a path on disk directly, creating an entry in SQLite only when tagged.
    pub fn tag_path(&mut self, rel_path: &str, kind: EntryKind, tag_id: TagId) -> Result<EntryId> {
        self.sync_if_externally_modified()?;
        let tag = self.get_tag(tag_id)?;
        if tag.is_divider {
            return Err(TaggyError::CannotTagDivider(tag_id));
        }
        let norm = normalize_rel_str(rel_path)?;
        let abs = join_rel_path(&self.root, &norm);
        if let Ok(meta) = std::fs::symlink_metadata(&abs)
            && meta.file_type().is_symlink()
        {
            return Err(TaggyError::InvalidPath(format!(
                "symlinks are not supported: {norm}"
            )));
        }

        if let Some(existing_id) = self.state.find_present_entry_by_path(&norm) {
            self.tag_entry(existing_id, tag_id)?;
            return Ok(existing_id);
        }

        let entry = self.probe_new_entry(&norm, kind)?;
        let entry_id = entry.id;
        let label = format!("Tag '{}' with '{}'", rel_name(&norm), tag.name);

        let mut patch = DomainPatch::default();
        patch.record_entry(&self.state, entry_id, Some(entry));
        patch.record_entry_tag(&self.state, entry_id, tag_id, true);
        self.commit_patch(patch, label)?;
        self.record_recent_tag(tag_id);
        Ok(entry_id)
    }

    /// Atomically tag multiple paths with `tag_id` in a single SQLite transaction
    /// and a single Undo step.
    pub fn tag_paths(
        &mut self,
        items: &[(&str, EntryKind)],
        tag_id: TagId,
    ) -> Result<Vec<EntryId>> {
        self.tag_paths_multi(items, &[tag_id])
    }

    /// Atomically tag multiple paths with multiple tags in a single SQLite transaction
    /// and a single Undo step, maintaining canonical antichain semantics.
    pub fn tag_paths_multi(
        &mut self,
        items: &[(&str, EntryKind)],
        tag_ids: &[TagId],
    ) -> Result<Vec<EntryId>> {
        self.sync_if_externally_modified()?;
        let mut unique_tag_ids = Vec::with_capacity(tag_ids.len());
        let mut seen_tags = HashSet::new();
        for &tid in tag_ids {
            let tag = self.get_tag(tid)?;
            if tag.is_divider {
                return Err(TaggyError::CannotTagDivider(tid));
            }
            if seen_tags.insert(tid) {
                unique_tag_ids.push(tid);
            }
        }
        if unique_tag_ids.is_empty() || items.is_empty() {
            return Ok(Vec::new());
        }

        // Reduce `unique_tag_ids` to its canonical antichain so applying an ancestor and
        // descendant together never records the redundant ancestor.
        let minimal_tag_ids: Vec<TagId> = unique_tag_ids
            .iter()
            .copied()
            .filter(|&tid| {
                !unique_tag_ids.iter().any(|&other| {
                    other != tid
                        && self
                            .state
                            .ancestors
                            .get(&other)
                            .is_some_and(|ancs| ancs.contains(&tid))
                })
            })
            .collect();

        let mut patch = DomainPatch::default();
        let mut result_ids = Vec::with_capacity(items.len());
        let mut seen_new: HashMap<String, EntryId> = HashMap::new();
        let mut affected_entries: HashSet<EntryId> = HashSet::new();
        let mut last_affected_name = String::new();

        for &(rel_path, kind) in items {
            let norm = normalize_rel_str(rel_path)?;

            if let Some(existing_id) = self.state.find_present_entry_by_path(&norm) {
                let mut changed = false;
                for &tid in &minimal_tag_ids {
                    if !self.is_covered_by_tag(existing_id, tid) {
                        self.record_antichain_tag_add(&mut patch, existing_id, tid);
                        changed = true;
                    }
                }
                if changed {
                    affected_entries.insert(existing_id);
                    last_affected_name = rel_name(&norm).to_string();
                }
                result_ids.push(existing_id);
                continue;
            }
            #[cfg(any(windows, target_os = "macos"))]
            let seen_key = norm.to_lowercase();
            #[cfg(not(any(windows, target_os = "macos")))]
            let seen_key = norm.clone();
            if let Some(&new_id) = seen_new.get(&seen_key) {
                result_ids.push(new_id);
                continue;
            }

            let entry = self.probe_new_entry(&norm, kind)?;
            let entry_id = entry.id;
            seen_new.insert(seen_key, entry_id);
            affected_entries.insert(entry_id);
            last_affected_name = rel_name(&norm).to_string();
            patch.record_entry(&self.state, entry_id, Some(entry));
            for &tid in &minimal_tag_ids {
                patch.record_entry_tag(&self.state, entry_id, tid, true);
            }
            result_ids.push(entry_id);
        }

        if !patch.is_empty() {
            let item_count = affected_entries.len();
            let label = if minimal_tag_ids.len() == 1 {
                let tag_name = self
                    .state
                    .resolved_names
                    .get(&minimal_tag_ids[0])
                    .cloned()
                    .or_else(|| {
                        self.state
                            .tags
                            .get(&minimal_tag_ids[0])
                            .map(|t| t.name.clone())
                    })
                    .unwrap_or_else(|| "tag".to_string());
                if item_count == 1 {
                    format!("Tag '{last_affected_name}' with '{tag_name}'")
                } else {
                    format!("Tag {item_count} items with '{tag_name}'")
                }
            } else {
                let tag_count = minimal_tag_ids.len();
                if item_count == 1 {
                    format!("Tag '{last_affected_name}' with {tag_count} tags")
                } else {
                    format!("Tag {item_count} items with {tag_count} tags")
                }
            };
            self.commit_patch(patch, label)?;
        }
        for tid in unique_tag_ids {
            self.record_recent_tag(tid);
        }
        Ok(result_ids)
    }

    pub fn untag_entry(&mut self, entry_id: EntryId, tag_id: TagId) -> Result<()> {
        self.untag_entries_batch(&[entry_id], tag_id)?;
        Ok(())
    }

    /// Atomically remove `tag_id` from all given entries that directly hold it,
    /// deleting any managed entry that loses its last tag, in a single SQLite
    /// transaction and a single Undo step. Returns the number of modified entries.
    pub fn untag_entries_batch(&mut self, entry_ids: &[EntryId], tag_id: TagId) -> Result<usize> {
        self.sync_if_externally_modified()?;
        let tag_name = self
            .state
            .resolved_names
            .get(&tag_id)
            .cloned()
            .or_else(|| self.state.tags.get(&tag_id).map(|t| t.name.clone()))
            .unwrap_or_else(|| "tag".to_string());

        let mut patch = DomainPatch::default();
        let mut seen = HashSet::new();
        let mut modified = 0usize;

        for &entry_id in entry_ids {
            if !seen.insert(entry_id) || !self.state.entry_tags.contains(&(entry_id, tag_id)) {
                continue;
            }
            modified += 1;
            patch.record_entry_tag(&self.state, entry_id, tag_id, false);
            let remaining = self
                .state
                .active_entry_tags(entry_id)
                .iter()
                .filter(|&&t| t != tag_id)
                .count();
            if remaining == 0 {
                patch.record_entry(&self.state, entry_id, None);
                for &(e, t) in &self.state.entry_tags {
                    if e == entry_id {
                        patch.record_entry_tag(&self.state, e, t, false);
                    }
                }
                let old_fid = get_local_file_id_row(&self.conn, entry_id).ok().flatten();
                if old_fid.is_some() {
                    patch.record_file_id(entry_id, old_fid, None);
                }
            }
        }

        if modified == 0 {
            return Ok(0);
        }
        let label = if modified == 1 {
            format!("Untag '{tag_name}'")
        } else {
            format!("Untag '{tag_name}' from {modified} items")
        };
        self.commit_patch(patch, label)?;
        Ok(modified)
    }

    /// Replace an explicit child tag on an entry with its parent tag.
    /// If there is no parent tag and no other tags remain, deletes the entry.
    pub fn promote_entry_tag_to_parent(&mut self, entry_id: EntryId, tag_id: TagId) -> Result<()> {
        self.promote_entries_tag_batch(&[entry_id], tag_id)?;
        Ok(())
    }

    /// Atomically replace an explicit child tag with its parent tag across all
    /// given entries that directly hold it, maintaining canonical antichain semantics
    /// and deleting entries that lose their last tag, in a single SQLite transaction
    /// and a single Undo step. Returns the number of modified entries.
    pub fn promote_entries_tag_batch(
        &mut self,
        entry_ids: &[EntryId],
        tag_id: TagId,
    ) -> Result<usize> {
        self.sync_if_externally_modified()?;
        let tag = self.get_tag(tag_id)?;
        let parent_id = self.state.effective_parent.get(&tag_id).copied().flatten();
        let mut patch = DomainPatch::default();
        let mut seen = HashSet::new();
        let mut modified = 0usize;

        for &entry_id in entry_ids {
            if !seen.insert(entry_id) || !self.state.entry_tags.contains(&(entry_id, tag_id)) {
                continue;
            }
            modified += 1;
            patch.record_entry_tag(&self.state, entry_id, tag_id, false);

            if let Some(pid) = parent_id {
                let covered = self.state.active_entry_tags(entry_id).iter().any(|et| {
                    *et != tag_id
                        && self
                            .state
                            .ancestors
                            .get(et)
                            .is_some_and(|ancs| ancs.contains(&pid))
                });
                if !covered {
                    patch.record_entry_tag(&self.state, entry_id, pid, true);
                }
            } else {
                let remaining = self
                    .state
                    .active_entry_tags(entry_id)
                    .iter()
                    .filter(|&&t| t != tag_id)
                    .count();
                if remaining == 0 {
                    patch.record_entry(&self.state, entry_id, None);
                    for &(e, t) in &self.state.entry_tags {
                        if e == entry_id {
                            patch.record_entry_tag(&self.state, e, t, false);
                        }
                    }
                    let old_fid = get_local_file_id_row(&self.conn, entry_id).ok().flatten();
                    if old_fid.is_some() {
                        patch.record_file_id(entry_id, old_fid, None);
                    }
                }
            }
        }

        if modified == 0 {
            return Ok(0);
        }
        let label = match parent_id.and_then(|pid| self.state.resolved_names.get(&pid)) {
            Some(pname) if modified == 1 => format!("Promote '{}' to '{pname}'", tag.name),
            Some(pname) => format!("Promote '{}' to '{pname}' ({modified} items)", tag.name),
            None if modified == 1 => format!("Remove tag '{}'", tag.name),
            None => format!("Remove tag '{}' from {modified} items", tag.name),
        };
        self.commit_patch(patch, label)?;
        if let Some(pid) = parent_id {
            self.record_recent_tag(pid);
        }
        Ok(modified)
    }

    pub fn entry_explicit_tags(&self, entry_id: EntryId) -> Vec<TagId> {
        self.state.active_entry_tags(entry_id).to_vec()
    }

    pub fn entry_effective_tags(&self, entry_id: EntryId) -> HashSet<TagId> {
        let mut out = HashSet::new();
        for tid in self.state.active_entry_tags(entry_id) {
            if let Some(ancs) = self.state.ancestors.get(tid) {
                out.extend(ancs.iter().copied());
            }
        }
        out
    }

    /// Lookup map of `rel_path -> (EntryId, explicit_tags)` for all managed present entries.
    pub fn explicit_tags_by_path(&self) -> HashMap<String, (EntryId, Vec<TagId>)> {
        self.state
            .present_path_to_entry
            .iter()
            .map(|(rel, &eid)| {
                (
                    rel.clone(),
                    (eid, self.state.active_entry_tags(eid).to_vec()),
                )
            })
            .collect()
    }
}
