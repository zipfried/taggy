use crate::db::{current_wall_ms, get_local_file_id_row};
use crate::domain::{DomainPatch, EntryKind, EntryStatus};
use crate::error::{Result, TaggyError};
use crate::hash::{DirSignature, compute_full_hash, compute_quick_hash};
use crate::id::{EntryId, TagId};
use crate::path::{join_rel_path, normalize_rel_str, rel_name, validate_fs_name};
use crate::workspace::Workspace;

use super::matching::{meta_mtime_ms, os_id_from_meta};

impl Workspace {
    pub fn create_dir(&mut self, parent_rel: Option<&str>, name: &str) -> Result<String> {
        let seg = validate_fs_name(name)?;
        let rel = match parent_rel.filter(|p| !p.trim().is_empty()) {
            Some(p) => normalize_rel_str(&format!("{p}/{seg}"))?,
            None => normalize_rel_str(seg)?,
        };
        let abs = join_rel_path(&self.root, &rel);
        std::fs::create_dir_all(&abs)?;
        Ok(rel)
    }

    pub fn rename_entry(&mut self, entry_id: EntryId, new_name: &str) -> Result<String> {
        let old_rel = self
            .state
            .entries
            .get(&entry_id)
            .map(|e| e.rel_path.clone())
            .ok_or(TaggyError::EntryNotFound(entry_id))?;
        self.rename_path(&old_rel, new_name)
    }

    pub fn move_entry(&mut self, entry_id: EntryId, dest_dir_rel: Option<&str>) -> Result<String> {
        let old_rel = self
            .state
            .entries
            .get(&entry_id)
            .map(|e| e.rel_path.clone())
            .ok_or(TaggyError::EntryNotFound(entry_id))?;
        self.move_path(&old_rel, dest_dir_rel)
    }

    /// Manually relink a `missing` managed entry to an existing relative path on disk.
    /// If `target_rel_path` is already a present managed entry, merges tags into it and
    /// deletes the missing entry.
    pub fn relink_missing(
        &mut self,
        missing_entry_id: EntryId,
        target_rel_path: &str,
    ) -> Result<()> {
        self.sync_if_externally_modified()?;
        // Validate `missing_entry_id` exists BEFORE touching disk or DB.
        let Some(entry_state) = self.state.entries.get(&missing_entry_id).cloned() else {
            return Err(TaggyError::EntryNotFound(missing_entry_id));
        };
        let target_rel = normalize_rel_str(target_rel_path)?;
        let abs = join_rel_path(&self.root, &target_rel);
        if !abs.exists() {
            return Err(TaggyError::EntryPathNotFound(target_rel));
        }
        let meta = std::fs::symlink_metadata(&abs)?;
        if meta.file_type().is_symlink() {
            return Err(TaggyError::InvalidPath(format!(
                "symlinks are not supported: {target_rel}"
            )));
        }

        if let Some(target_id) = self
            .state
            .find_present_entry_by_path(&target_rel)
            .filter(|&id| id != missing_entry_id)
        {
            let tag_ids: Vec<TagId> = self.state.active_entry_tags(missing_entry_id).to_vec();
            let mut patch = DomainPatch::default();
            for tid in tag_ids {
                if !self.is_covered_by_tag(target_id, tid) {
                    self.record_antichain_tag_add(&mut patch, target_id, tid);
                }
            }
            patch.record_entry(&self.state, missing_entry_id, None);
            for &(e, t) in &self.state.entry_tags {
                if e == missing_entry_id {
                    patch.record_entry_tag(&self.state, e, t, false);
                }
            }
            let old_fid = get_local_file_id_row(&self.conn, missing_entry_id)?;
            if old_fid.is_some() {
                patch.record_file_id(missing_entry_id, old_fid, None);
            }
            return self.commit_system_patch(patch);
        }

        let size = if meta.is_file() {
            Some(meta.len())
        } else {
            None
        };
        let mtime_ms = meta_mtime_ms(&meta);
        let os_id = os_id_from_meta(&abs, &meta);
        const SYNC_FULL_HASH_MAX_BYTES: u64 = 1024 * 1024;
        let (quick_hash, content_hash, dir_sig) = if meta.is_file() {
            let qh = compute_quick_hash(&abs).ok();
            let ch = if meta.len() <= self.config.eager_hash_max_bytes
                && meta.len() <= SYNC_FULL_HASH_MAX_BYTES
            {
                compute_full_hash(&abs).ok()
            } else {
                None
            };
            (qh, ch, None)
        } else {
            let ds = DirSignature::from_dir(&abs, &self.config)
                .ok()
                .and_then(|s| s.to_json().ok());
            (None, None, ds)
        };
        let old_rel = entry_state.rel_path.clone();
        let mut next = entry_state;
        next.kind = if meta.is_dir() {
            EntryKind::Dir
        } else {
            EntryKind::File
        };
        next.rel_path = target_rel.clone();
        next.size = size;
        next.mtime_ms = mtime_ms;
        next.quick_hash = quick_hash;
        next.content_hash = content_hash;
        next.dir_sig = dir_sig;
        next.status = EntryStatus::Present;
        let mut patch = DomainPatch::default();
        patch.record_entry(&self.state, missing_entry_id, Some(next));
        if let Some(fid) = os_id {
            patch.record_file_id(missing_entry_id, None, Some((fid, current_wall_ms())));
        }
        self.commit_system_patch(patch)?;
        if old_rel != target_rel {
            self.undo
                .rebase_entry_path(missing_entry_id, &old_rel, &target_rel);
        }
        Ok(())
    }

    /// Permanently delete a missing entry and its tag associations (undoable).
    pub fn purge_missing(&mut self, missing_entry_id: EntryId) -> Result<()> {
        self.sync_if_externally_modified()?;
        let Some(entry) = self.state.entries.get(&missing_entry_id) else {
            return Ok(());
        };
        let name = rel_name(&entry.rel_path).to_string();
        let mut patch = DomainPatch::default();
        patch.record_entry(&self.state, missing_entry_id, None);
        for &(e, t) in &self.state.entry_tags {
            if e == missing_entry_id {
                patch.record_entry_tag(&self.state, e, t, false);
            }
        }
        let old_fid = get_local_file_id_row(&self.conn, missing_entry_id)
            .ok()
            .flatten();
        if old_fid.is_some() {
            patch.record_file_id(missing_entry_id, old_fid, None);
        }
        self.commit_patch(patch, format!("Purge missing '{name}'"))
    }

    pub fn missing_count(&self) -> usize {
        self.state
            .effective_status
            .values()
            .filter(|&&s| s == EntryStatus::Missing)
            .count()
    }
}
