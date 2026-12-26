use std::collections::HashSet;

use crate::db::apply_domain_patch;
use crate::domain::{DomainPatch, EntryState, EntryStatus};
use crate::error::{Result, TaggyError};
use crate::id::EntryId;

use super::Workspace;

impl Workspace {
    /// Atomically commit a user-initiated mutation to SQLite, update in-memory state,
    /// and push an entry onto the bounded Undo stack.
    pub(crate) fn commit_patch(
        &mut self,
        patch: DomainPatch,
        label: impl Into<String>,
    ) -> Result<()> {
        if patch.is_empty() {
            return Ok(());
        }
        self.sync_if_externally_modified()?;
        apply_domain_patch(&mut self.conn, &patch, true)?;
        self.state.apply_patch(&patch, true);
        self.prune_stale_recent_tags();
        self.undo.push(label, patch);
        Ok(())
    }

    /// Atomically commit a maintenance/system mutation (reconciler, fingerprint backfill,
    /// filesystem move/relink) without pushing to or clearing the Undo/Redo stack.
    pub(crate) fn commit_system_patch(&mut self, patch: DomainPatch) -> Result<()> {
        if patch.is_empty() {
            return Ok(());
        }
        self.sync_if_externally_modified()?;
        apply_domain_patch(&mut self.conn, &patch, true)?;
        self.state.apply_patch(&patch, true);
        self.prune_stale_recent_tags();
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Atomic Undo / Redo (bounded to MAX_UNDO_STEPS)
    // -------------------------------------------------------------------------

    pub fn can_undo(&self) -> bool {
        self.undo.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.undo.can_redo()
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.undo_label()
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.undo.redo_label()
    }

    pub fn undo(&mut self) -> Result<Option<String>> {
        if self.sync_if_externally_modified()? {
            return Ok(None);
        }
        let Some(entry) = self.undo.pop_undo() else {
            return Ok(None);
        };
        if let Err(err) = self.check_patch_entry_path_conflicts(&entry.patch, false) {
            self.undo.push_undo_without_clearing_redo(entry);
            return Err(err);
        }
        if let Err(err) = apply_domain_patch(&mut self.conn, &entry.patch, false) {
            self.undo.push_undo_without_clearing_redo(entry);
            return Err(err);
        }
        self.state.apply_patch(&entry.patch, false);
        self.prune_stale_recent_tags();
        let label = entry.label.clone();
        self.undo.push_redo(entry);
        Ok(Some(label))
    }

    pub fn redo(&mut self) -> Result<Option<String>> {
        if self.sync_if_externally_modified()? {
            return Ok(None);
        }
        let Some(entry) = self.undo.pop_redo() else {
            return Ok(None);
        };
        if let Err(err) = self.check_patch_entry_path_conflicts(&entry.patch, true) {
            self.undo.push_redo(entry);
            return Err(err);
        }
        if let Err(err) = apply_domain_patch(&mut self.conn, &entry.patch, true) {
            self.undo.push_redo(entry);
            return Err(err);
        }
        self.state.apply_patch(&entry.patch, true);
        self.prune_stale_recent_tags();
        let label = entry.label.clone();
        self.undo.push_undo_without_clearing_redo(entry);
        Ok(Some(label))
    }

    pub(super) fn check_patch_entry_path_conflicts(
        &self,
        patch: &DomainPatch,
        forward: bool,
    ) -> Result<()> {
        fn rel_paths_collide(a: &str, b: &str) -> bool {
            #[cfg(any(windows, target_os = "macos"))]
            {
                a.eq_ignore_ascii_case(b)
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                a == b
            }
        }

        let effective_entry = |id: EntryId| -> Option<&EntryState> {
            if let Some((before, after)) = patch.entries.get(&id) {
                if forward {
                    after.as_ref()
                } else {
                    before.as_ref()
                }
            } else {
                self.state.entries.get(&id)
            }
        };

        let mut all_ids: HashSet<EntryId> = self.state.entries.keys().copied().collect();
        all_ids.extend(patch.entries.keys().copied());

        for (&eid, (before, after)) in &patch.entries {
            let to = if forward { after } else { before };
            let Some(target_e) = to else { continue };
            if target_e.status != EntryStatus::Present {
                continue;
            }
            for &other_id in &all_ids {
                if other_id == eid {
                    continue;
                }
                if let Some(other) = effective_entry(other_id)
                    && other.status == EntryStatus::Present
                    && rel_paths_collide(&other.rel_path, &target_e.rel_path)
                {
                    return Err(TaggyError::InvalidPath(format!(
                        "path already managed by another entry: {}",
                        other.rel_path
                    )));
                }
            }
        }
        Ok(())
    }
}
