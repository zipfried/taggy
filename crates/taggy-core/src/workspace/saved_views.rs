use crate::domain::{DomainPatch, SavedViewState};
use crate::error::{Result, TaggyError};
use crate::id::SavedViewId;
use crate::path::normalize_rel_str;

use super::{SavedViewRecord, Workspace};

impl Workspace {
    pub fn list_saved_views(&self) -> Vec<SavedViewRecord> {
        let mut out: Vec<SavedViewRecord> = self
            .state
            .saved_views
            .values()
            .map(SavedViewRecord::from)
            .collect();
        out.sort_by(|a, b| {
            a.sort_idx
                .cmp(&b.sort_idx)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });
        out
    }

    pub fn create_saved_view(
        &mut self,
        name: &str,
        query: &str,
        sort_order: Option<String>,
        dir_scope: Option<String>,
        dir_recursive: bool,
    ) -> Result<SavedViewRecord> {
        self.sync_if_externally_modified()?;
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            return Err(TaggyError::InvalidSavedView(
                "saved view name cannot be empty".into(),
            ));
        }
        let trimmed_query = query.trim();
        let norm_dir_scope = match dir_scope.as_deref().map(str::trim) {
            Some(s) if !s.is_empty() => Some(normalize_rel_str(s)?),
            _ => None,
        };
        if trimmed_query.is_empty() && norm_dir_scope.is_none() {
            return Err(TaggyError::InvalidSavedView(
                "saved view requires a non-empty query or directory scope".into(),
            ));
        }
        let sort_order = sort_order
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let sort_idx = self
            .state
            .saved_views
            .values()
            .map(|v| v.sort_idx)
            .max()
            .map_or(0, |m| m + 1);
        let id = SavedViewId::new_v7();
        let sv = SavedViewState {
            id,
            name: trimmed_name.to_string(),
            query: trimmed_query.to_string(),
            sort_order,
            dir_scope: norm_dir_scope,
            dir_recursive,
            sort_idx,
        };
        let mut patch = DomainPatch::default();
        patch.record_saved_view(&self.state, id, Some(sv.clone()));
        self.commit_patch(patch, format!("Save view '{trimmed_name}'"))?;
        Ok(SavedViewRecord::from(&sv))
    }

    pub fn rename_saved_view(&mut self, id: SavedViewId, new_name: &str) -> Result<()> {
        self.sync_if_externally_modified()?;
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(TaggyError::InvalidSavedView(
                "saved view name cannot be empty".into(),
            ));
        }
        let existing = self
            .state
            .saved_views
            .get(&id)
            .ok_or(TaggyError::SavedViewNotFound(id))?;
        if existing.name == trimmed {
            return Ok(());
        }
        let mut updated = existing.clone();
        updated.name = trimmed.to_string();
        let mut patch = DomainPatch::default();
        patch.record_saved_view(&self.state, id, Some(updated));
        self.commit_patch(patch, format!("Rename view '{trimmed}'"))
    }

    pub fn delete_saved_view(&mut self, id: SavedViewId) -> Result<()> {
        self.sync_if_externally_modified()?;
        let existing = self
            .state
            .saved_views
            .get(&id)
            .ok_or(TaggyError::SavedViewNotFound(id))?;
        let name = existing.name.clone();
        let mut patch = DomainPatch::default();
        patch.record_saved_view(&self.state, id, None);
        self.commit_patch(patch, format!("Delete view '{name}'"))
    }
}
