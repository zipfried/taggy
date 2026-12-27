use std::collections::{HashMap, HashSet};

use crate::db::get_local_file_id_row;
use crate::domain::{DeleteTagMode, DomainPatch, TagState};
use crate::error::{Result, TaggyError};
use crate::id::{EntryId, TagId};
use crate::path::{split_tag_path, validate_divider_name, validate_tag_name};

use super::{TagCounts, TagRecord, Workspace};

impl Workspace {
    pub fn list_tags(&self) -> Vec<TagRecord> {
        let mut out: Vec<TagRecord> = self
            .state
            .tags
            .values()
            .map(|t| TagRecord {
                id: t.id,
                parent_id: self.state.effective_parent.get(&t.id).copied().flatten(),
                is_divider: t.is_divider,
                name: self
                    .state
                    .resolved_names
                    .get(&t.id)
                    .cloned()
                    .unwrap_or_else(|| t.name.clone()),
                color: t.color.clone(),
                sort_order: t.sort_order,
            })
            .collect();
        out.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });
        out
    }

    pub fn get_tag(&self, tag_id: TagId) -> Result<TagRecord> {
        let t = self
            .state
            .tags
            .get(&tag_id)
            .ok_or(TaggyError::TagNotFound(tag_id))?;
        Ok(TagRecord {
            id: t.id,
            parent_id: self.state.effective_parent.get(&t.id).copied().flatten(),
            is_divider: t.is_divider,
            name: self
                .state
                .resolved_names
                .get(&t.id)
                .cloned()
                .unwrap_or_else(|| t.name.clone()),
            color: t.color.clone(),
            sort_order: t.sort_order,
        })
    }

    fn ensure_no_tag_collision(
        &self,
        parent_id: Option<TagId>,
        name: &str,
        exclude: &HashSet<TagId>,
    ) -> Result<()> {
        let lower = name.to_lowercase();
        let conflict = self.state.tags.values().any(|t| {
            !t.is_divider
                && !exclude.contains(&t.id)
                && self.state.effective_parent.get(&t.id).copied().flatten() == parent_id
                && self
                    .state
                    .resolved_names
                    .get(&t.id)
                    .unwrap_or(&t.name)
                    .to_lowercase()
                    == lower
        });
        if conflict {
            Err(TaggyError::DuplicateTagName(name.to_string()))
        } else {
            Ok(())
        }
    }

    fn siblings_of(&self, parent_id: Option<TagId>, exclude: Option<TagId>) -> Vec<(TagId, i64)> {
        let mut items: Vec<(i64, String, TagId)> = self
            .state
            .tags
            .values()
            .filter(|t| {
                exclude != Some(t.id)
                    && self.state.effective_parent.get(&t.id).copied().flatten() == parent_id
            })
            .map(|t| {
                let name = self
                    .state
                    .resolved_names
                    .get(&t.id)
                    .unwrap_or(&t.name)
                    .to_lowercase();
                (t.sort_order, name, t.id)
            })
            .collect();
        items.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        items
            .into_iter()
            .map(|(order, _, id)| (id, order))
            .collect()
    }

    fn next_sort_order(&self, parent_id: Option<TagId>) -> i64 {
        self.siblings_of(parent_id, None)
            .into_iter()
            .map(|(_, order)| order)
            .max()
            .unwrap_or(-1000)
            .saturating_add(1000)
    }

    fn compute_reorders(
        siblings: &[(TagId, i64)],
        moving_id: TagId,
        moving_old_order: i64,
        force_moving: bool,
        before: Option<TagId>,
        after: Option<TagId>,
    ) -> Vec<(TagId, i64)> {
        let insert_idx = if let Some(bid) = before {
            siblings
                .iter()
                .position(|(id, _)| *id == bid)
                .unwrap_or(siblings.len())
        } else if let Some(aid) = after {
            siblings
                .iter()
                .position(|(id, _)| *id == aid)
                .map(|i| i + 1)
                .unwrap_or(siblings.len())
        } else {
            siblings.len()
        };

        let computed: Option<i64> = if siblings.is_empty() {
            Some(0)
        } else if insert_idx == 0 {
            Some(siblings[0].1.saturating_sub(1000))
        } else if insert_idx == siblings.len() {
            Some(siblings[siblings.len() - 1].1.saturating_add(1000))
        } else {
            let prev = siblings[insert_idx - 1].1;
            let next = siblings[insert_idx].1;
            if next.saturating_sub(prev) >= 2 {
                Some(prev + (next - prev) / 2)
            } else {
                None
            }
        };

        let mut reorders = Vec::new();
        if let Some(new_order) = computed {
            if force_moving || moving_old_order != new_order {
                reorders.push((moving_id, new_order));
            }
        } else {
            let mut full: Vec<(TagId, i64)> = Vec::with_capacity(siblings.len() + 1);
            full.extend_from_slice(&siblings[..insert_idx]);
            full.push((moving_id, moving_old_order));
            full.extend_from_slice(&siblings[insert_idx..]);
            for (idx, (id, old_order)) in full.into_iter().enumerate() {
                let target_order = (idx as i64) * 1000;
                if id == moving_id || old_order != target_order {
                    reorders.push((id, target_order));
                }
            }
        }
        reorders
    }

    pub fn create_tag(
        &mut self,
        parent_id: Option<TagId>,
        name: &str,
        color: Option<String>,
    ) -> Result<TagId> {
        self.sync_if_externally_modified()?;
        let name = validate_tag_name(name)?;
        if let Some(pid) = parent_id
            && self.get_tag(pid)?.is_divider
        {
            return Err(TaggyError::CannotTagDivider(pid));
        }
        self.ensure_no_tag_collision(parent_id, &name, &HashSet::new())?;

        let sort_order = self.next_sort_order(parent_id);
        let tag_id = TagId::new_v7();
        let label = format!("Create tag '{name}'");
        let mut patch = DomainPatch::default();
        patch.record_tag(
            &self.state,
            tag_id,
            Some(TagState {
                id: tag_id,
                parent_id,
                is_divider: false,
                name,
                color,
                sort_order,
            }),
        );
        self.commit_patch(patch, label)?;
        Ok(tag_id)
    }

    /// Create a flat sibling divider (unnamed `""` or optionally labeled).
    /// Dividers cannot have children, cannot be applied to entries, and allow duplicate labels.
    pub fn create_divider(&mut self, parent_id: Option<TagId>, name: &str) -> Result<TagId> {
        self.sync_if_externally_modified()?;
        let name = validate_divider_name(name)?;
        if let Some(pid) = parent_id
            && self.get_tag(pid)?.is_divider
        {
            return Err(TaggyError::CannotTagDivider(pid));
        }

        let sort_order = self.next_sort_order(parent_id);
        let tag_id = TagId::new_v7();
        let label = if name.is_empty() {
            "Create divider".to_string()
        } else {
            format!("Create divider '{name}'")
        };
        let mut patch = DomainPatch::default();
        patch.record_tag(
            &self.state,
            tag_id,
            Some(TagState {
                id: tag_id,
                parent_id,
                is_divider: true,
                name,
                color: None,
                sort_order,
            }),
        );
        self.commit_patch(patch, label)?;
        Ok(tag_id)
    }

    pub fn resolve_tag_path(&self, path: &str) -> Result<Option<TagId>> {
        let segments = split_tag_path(path)?;
        let mut parent: Option<TagId> = None;
        for seg in segments {
            let lower = seg.to_lowercase();
            let found = self.state.tags.values().find(|t| {
                !t.is_divider
                    && self.state.effective_parent.get(&t.id).copied().flatten() == parent
                    && self
                        .state
                        .resolved_names
                        .get(&t.id)
                        .unwrap_or(&t.name)
                        .to_lowercase()
                        == lower
            });
            let Some(tag) = found else {
                return Ok(None);
            };
            parent = Some(tag.id);
        }
        Ok(parent)
    }

    pub fn find_tags_by_leaf_name(&self, name: &str) -> Vec<TagId> {
        let lower = name.to_lowercase();
        let mut out: Vec<TagId> = self
            .state
            .tags
            .values()
            .filter(|t| {
                !t.is_divider
                    && self
                        .state
                        .resolved_names
                        .get(&t.id)
                        .unwrap_or(&t.name)
                        .to_lowercase()
                        == lower
            })
            .map(|t| t.id)
            .collect();
        out.sort();
        out
    }

    pub fn find_tags_by_leaf_or_alias(&self, name: &str) -> Vec<TagId> {
        let mut out = self.find_tags_by_leaf_name(name);
        let lower = name.to_lowercase();
        if let Some(alias_ids) = self.state.alias_to_tags.get(&lower) {
            for &tid in alias_ids {
                if self.state.tags.get(&tid).is_some_and(|t| !t.is_divider) {
                    out.push(tid);
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }

    pub fn tag_aliases(&self, id: TagId) -> Vec<String> {
        self.state.tag_aliases.get(&id).cloned().unwrap_or_default()
    }

    pub fn all_tag_aliases(&self) -> HashMap<TagId, Vec<String>> {
        self.state.tag_aliases.clone()
    }

    pub fn set_tag_aliases(&mut self, id: TagId, aliases: &[String]) -> Result<Vec<String>> {
        self.sync_if_externally_modified()?;
        let current = self.get_tag(id)?;
        if current.is_divider {
            return Err(TaggyError::CannotTagDivider(id));
        }
        let own_lower = current.name.to_lowercase();
        let mut seen: HashSet<String> = HashSet::new();
        let mut cleaned: Vec<String> = Vec::new();
        for raw in aliases {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(TaggyError::InvalidTagName(
                    "tag alias cannot be empty".into(),
                ));
            }
            if trimmed.contains('/') || trimmed.chars().any(char::is_control) {
                return Err(TaggyError::InvalidTagName(trimmed.to_string()));
            }
            let lower = trimmed.to_lowercase();
            if lower == own_lower || !seen.insert(lower) {
                continue;
            }
            cleaned.push(trimmed.to_string());
        }
        let mut patch = DomainPatch::default();
        patch.record_tag_aliases(&self.state, id, cleaned.clone());
        self.commit_patch(patch, format!("Update aliases for '{}'", current.name))?;
        Ok(cleaned)
    }

    pub fn ensure_tag_path(&mut self, path: &str) -> Result<TagId> {
        self.ensure_tag_path_under(None, path)
    }

    /// Ensure a tag path relative to `parent_id`, creating any missing segments atomically.
    pub fn ensure_tag_path_under(&mut self, parent_id: Option<TagId>, path: &str) -> Result<TagId> {
        self.sync_if_externally_modified()?;
        if let Some(pid) = parent_id
            && self.get_tag(pid)?.is_divider
        {
            return Err(TaggyError::CannotTagDivider(pid));
        }
        let segments = split_tag_path(path)?;
        let mut cur_parent = parent_id;
        let mut patch = DomainPatch::default();
        let mut created_names = Vec::new();
        let mut next_orders: HashMap<Option<TagId>, i64> = HashMap::new();

        for seg in segments {
            let lower = seg.to_lowercase();
            let existing = self.state.tags.values().find(|t| {
                !t.is_divider
                    && self.state.effective_parent.get(&t.id).copied().flatten() == cur_parent
                    && self
                        .state
                        .resolved_names
                        .get(&t.id)
                        .unwrap_or(&t.name)
                        .to_lowercase()
                        == lower
            });
            let id = match existing {
                Some(t) => t.id,
                None => {
                    let order = *next_orders
                        .entry(cur_parent)
                        .and_modify(|o| *o = o.saturating_add(1000))
                        .or_insert_with(|| self.next_sort_order(cur_parent));
                    let new_id = TagId::new_v7();
                    created_names.push(seg.clone());
                    patch.record_tag(
                        &self.state,
                        new_id,
                        Some(TagState {
                            id: new_id,
                            parent_id: cur_parent,
                            is_divider: false,
                            name: seg,
                            color: None,
                            sort_order: order,
                        }),
                    );
                    new_id
                }
            };
            cur_parent = Some(id);
        }

        if !patch.is_empty() {
            let label = if created_names.len() == 1 {
                format!("Create tag '{}'", created_names[0])
            } else {
                format!("Create tag '{}'", created_names.join("/"))
            };
            self.commit_patch(patch, label)?;
        }
        Ok(cur_parent.unwrap())
    }

    pub fn tag_full_path(&self, tag_id: TagId) -> Result<String> {
        self.state
            .tag_paths
            .get(&tag_id)
            .cloned()
            .ok_or(TaggyError::TagNotFound(tag_id))
    }

    pub fn rename_tag(&mut self, tag_id: TagId, new_name: &str) -> Result<()> {
        self.sync_if_externally_modified()?;
        let current = self.get_tag(tag_id)?;
        let name = if current.is_divider {
            validate_divider_name(new_name)?
        } else {
            let validated = validate_tag_name(new_name)?;
            let mut excl = HashSet::new();
            excl.insert(tag_id);
            self.ensure_no_tag_collision(current.parent_id, &validated, &excl)?;
            validated
        };
        let mut updated = self.state.tags[&tag_id].clone();
        if updated.name == name {
            return Ok(());
        }
        let label = if current.is_divider {
            format!("Rename divider to '{name}'")
        } else {
            format!("Rename tag '{}' to '{name}'", current.name)
        };
        updated.name = name;
        let mut patch = DomainPatch::default();
        patch.record_tag(&self.state, tag_id, Some(updated));
        self.commit_patch(patch, label)
    }

    pub fn recolor_tag(&mut self, tag_id: TagId, color: Option<String>) -> Result<()> {
        self.sync_if_externally_modified()?;
        let current = self.get_tag(tag_id)?;
        let mut updated = self.state.tags[&tag_id].clone();
        if updated.color == color {
            return Ok(());
        }
        updated.color = color;
        let mut patch = DomainPatch::default();
        patch.record_tag(&self.state, tag_id, Some(updated));
        self.commit_patch(patch, format!("Recolor tag '{}'", current.name))
    }

    pub fn move_tag(&mut self, tag_id: TagId, new_parent_id: Option<TagId>) -> Result<()> {
        let current = self.get_tag(tag_id)?;
        if current.parent_id == new_parent_id {
            return Ok(());
        }
        self.reorder_tag(tag_id, new_parent_id, None, None)
    }

    /// Reorder (and optionally reparent) any tag or divider within the tree.
    pub fn reorder_tag(
        &mut self,
        tag_id: TagId,
        new_parent_id: Option<TagId>,
        before: Option<TagId>,
        after: Option<TagId>,
    ) -> Result<()> {
        self.sync_if_externally_modified()?;
        let current = self.get_tag(tag_id)?;
        let reparenting = current.parent_id != new_parent_id;
        if reparenting {
            if let Some(pid) = new_parent_id {
                if self.get_tag(pid)?.is_divider {
                    return Err(TaggyError::CannotTagDivider(pid));
                }
                if self.state.is_tree_ancestor_or_self(tag_id, pid) {
                    return Err(TaggyError::CycleDetected);
                }
            }
            if !current.is_divider {
                let mut excl = HashSet::new();
                excl.insert(tag_id);
                self.ensure_no_tag_collision(new_parent_id, &current.name, &excl)?;
            }
        }

        let siblings = self.siblings_of(new_parent_id, Some(tag_id));
        let reorders = Self::compute_reorders(
            &siblings,
            tag_id,
            current.sort_order,
            reparenting,
            before,
            after,
        );
        if !reparenting && reorders.is_empty() {
            return Ok(());
        }

        let mut patch = DomainPatch::default();
        let mut updated_map: HashMap<TagId, TagState> = HashMap::new();
        if reparenting {
            let mut t = self.state.tags[&tag_id].clone();
            t.parent_id = new_parent_id;
            updated_map.insert(tag_id, t);
        }
        for (id, sort_order) in reorders {
            let entry = updated_map
                .entry(id)
                .or_insert_with(|| self.state.tags[&id].clone());
            entry.sort_order = sort_order;
        }
        for (id, t) in updated_map {
            patch.record_tag(&self.state, id, Some(t));
        }
        // Keep raw entry_tags strictly equal to the canonical antichain:
        // drop any raw ancestor tags newly shadowed by moving `tag_id` (or its subtree).
        if reparenting && !current.is_divider {
            let mut new_strict_ancs = HashSet::new();
            let mut cur = new_parent_id;
            while let Some(pid) = cur {
                if !new_strict_ancs.insert(pid) {
                    break;
                }
                cur = self.state.effective_parent.get(&pid).copied().flatten();
            }
            if !new_strict_ancs.is_empty()
                && let Some(subtree) = self.state.descendants.get(&tag_id)
            {
                let affected_entries: HashSet<EntryId> = self
                    .state
                    .entry_tags
                    .iter()
                    .filter_map(|&(eid, tid)| subtree.contains(&tid).then_some(eid))
                    .collect();
                for &(eid, tid) in &self.state.entry_tags {
                    if affected_entries.contains(&eid) && new_strict_ancs.contains(&tid) {
                        patch.record_entry_tag(&self.state, eid, tid, false);
                    }
                }
            }
        }

        let label = if reparenting {
            format!("Move tag '{}'", current.name)
        } else {
            format!("Reorder tag '{}'", current.name)
        };
        self.commit_patch(patch, label)
    }

    /// Move a tag or group up (`delta < 0`) or down (`delta > 0`) among its direct siblings.
    pub fn nudge_tag_order(&mut self, tag_id: TagId, delta: isize) -> Result<()> {
        if delta == 0 {
            return Ok(());
        }
        let current = self.get_tag(tag_id)?;
        let siblings = self.siblings_of(current.parent_id, None);
        let Some(pos) = siblings.iter().position(|(id, _)| *id == tag_id) else {
            return Ok(());
        };
        let target = (pos as isize + delta).clamp(0, siblings.len() as isize - 1) as usize;
        if target == pos {
            return Ok(());
        }
        if target < pos {
            self.reorder_tag(tag_id, current.parent_id, Some(siblings[target].0), None)
        } else {
            self.reorder_tag(tag_id, current.parent_id, None, Some(siblings[target].0))
        }
    }

    pub fn delete_tag(&mut self, tag_id: TagId, mode: DeleteTagMode) -> Result<()> {
        self.sync_if_externally_modified()?;
        let current = self.get_tag(tag_id)?;
        let mut patch = DomainPatch::default();
        let mut removed_tag_ids: HashSet<TagId> = HashSet::new();
        let mut deleted_entries: Vec<EntryId> = Vec::new();

        match mode {
            DeleteTagMode::PromoteChildren => {
                let children: Vec<TagId> = self
                    .state
                    .tags
                    .values()
                    .filter(|t| {
                        self.state.effective_parent.get(&t.id).copied().flatten() == Some(tag_id)
                    })
                    .map(|t| t.id)
                    .collect();
                let child_set: HashSet<TagId> = children.iter().copied().collect();

                for &cid in &children {
                    let ct = &self.state.tags[&cid];
                    if !ct.is_divider {
                        let cname = self.state.resolved_names.get(&cid).unwrap_or(&ct.name);
                        self.ensure_no_tag_collision(current.parent_id, cname, &child_set)?;
                    }
                }

                for &cid in &children {
                    let mut child = self.state.tags[&cid].clone();
                    child.parent_id = current.parent_id;
                    patch.record_tag(&self.state, cid, Some(child));
                }
                removed_tag_ids.insert(tag_id);

                if !current.is_divider {
                    deleted_entries.extend(self.state.explicit_tags.iter().filter_map(
                        |(&eid, tags)| (tags.len() == 1 && tags[0] == tag_id).then_some(eid),
                    ));
                }
            }
            DeleteTagMode::Cascade => {
                let mut desc_non_dividers: HashSet<TagId> = HashSet::new();
                let mut stack = vec![tag_id];
                let mut seen = HashSet::new();
                while let Some(cur) = stack.pop() {
                    if !seen.insert(cur) {
                        continue;
                    }
                    removed_tag_ids.insert(cur);
                    if let Some(t) = self.state.tags.get(&cur)
                        && !t.is_divider
                    {
                        desc_non_dividers.insert(cur);
                    }
                    for t in self.state.tags.values() {
                        if self.state.effective_parent.get(&t.id).copied().flatten() == Some(cur) {
                            stack.push(t.id);
                        }
                    }
                }

                if !desc_non_dividers.is_empty() {
                    deleted_entries.extend(self.state.explicit_tags.iter().filter_map(
                        |(&eid, tags)| {
                            (!tags.is_empty() && tags.iter().all(|t| desc_non_dividers.contains(t)))
                                .then_some(eid)
                        },
                    ));
                }
            }
        }

        // Record all entry_tags involving deleted tags so Undo restores them accurately.
        for &(eid, tid) in &self.state.entry_tags {
            if removed_tag_ids.contains(&tid) {
                patch.record_entry_tag(&self.state, eid, tid, false);
            }
        }
        for tid in removed_tag_ids {
            if self.state.tag_aliases.contains_key(&tid) {
                patch.record_tag_aliases(&self.state, tid, Vec::new());
            }
            patch.record_tag(&self.state, tid, None);
        }
        for eid in deleted_entries {
            patch.record_entry(&self.state, eid, None);
            for &(e, t) in &self.state.entry_tags {
                if e == eid {
                    patch.record_entry_tag(&self.state, e, t, false);
                }
            }
            let old_fid = get_local_file_id_row(&self.conn, eid).ok().flatten();
            if old_fid.is_some() {
                patch.record_file_id(eid, old_fid, None);
            }
        }

        let label = if current.is_divider {
            if current.name.is_empty() {
                "Delete divider".to_string()
            } else {
                format!("Delete divider '{}'", current.name)
            }
        } else {
            format!("Delete tag '{}'", current.name)
        };
        self.commit_patch(patch, label)
    }

    pub fn merge_tags(&mut self, source: TagId, target: TagId) -> Result<()> {
        self.sync_if_externally_modified()?;
        if source == target {
            return Ok(());
        }
        let src = self.get_tag(source)?;
        let tgt = self.get_tag(target)?;
        if src.is_divider {
            return Err(TaggyError::CannotTagDivider(source));
        }
        if tgt.is_divider {
            return Err(TaggyError::CannotTagDivider(target));
        }
        if self.state.is_tree_ancestor_or_self(source, target) {
            return Err(TaggyError::CycleDetected);
        }

        let children: Vec<TagId> = self
            .state
            .tags
            .values()
            .filter(|t| self.state.effective_parent.get(&t.id).copied().flatten() == Some(source))
            .map(|t| t.id)
            .collect();
        let child_set: HashSet<TagId> = children.iter().copied().collect();
        for &cid in &children {
            let ct = &self.state.tags[&cid];
            if !ct.is_divider {
                let cname = self.state.resolved_names.get(&cid).unwrap_or(&ct.name);
                self.ensure_no_tag_collision(Some(target), cname, &child_set)?;
            }
        }

        let entries: Vec<EntryId> = self
            .state
            .explicit_tags
            .iter()
            .filter_map(|(&eid, tags)| tags.contains(&source).then_some(eid))
            .collect();

        let mut patch = DomainPatch::default();
        for cid in children {
            let mut child = self.state.tags[&cid].clone();
            child.parent_id = Some(target);
            patch.record_tag(&self.state, cid, Some(child));
        }
        for eid in entries {
            // Canonical antichain: only add target if no descendant of target is already on eid
            // (other than source itself, which is being removed).
            let already_covered = self.state.active_entry_tags(eid).iter().any(|&et| {
                et != source
                    && self
                        .state
                        .ancestors
                        .get(&et)
                        .is_some_and(|ancs| ancs.contains(&target))
            });
            if !already_covered {
                if let Some(target_ancs) = self.state.ancestors.get(&target) {
                    for &et in self.state.active_entry_tags(eid) {
                        if et != target && et != source && target_ancs.contains(&et) {
                            patch.record_entry_tag(&self.state, eid, et, false);
                        }
                    }
                }
                patch.record_entry_tag(&self.state, eid, target, true);
            }
            patch.record_entry_tag(&self.state, eid, source, false);
        }
        // Also clear any raw (non-explicit) entry_tags referencing source.
        for &(eid, tid) in &self.state.entry_tags {
            if tid == source {
                patch.record_entry_tag(&self.state, eid, tid, false);
            }
        }
        // Transfer source's aliases onto target (dedup case-insensitively, drop target's own name).
        if let Some(src_aliases) = self.state.tag_aliases.get(&source) {
            let tgt_name_lower = tgt.name.to_lowercase();
            let mut merged = self
                .state
                .tag_aliases
                .get(&target)
                .cloned()
                .unwrap_or_default();
            let mut seen: HashSet<String> = merged.iter().map(|a| a.to_lowercase()).collect();
            for alias in src_aliases {
                let lower = alias.to_lowercase();
                if lower != tgt_name_lower && seen.insert(lower) {
                    merged.push(alias.clone());
                }
            }
            patch.record_tag_aliases(&self.state, source, Vec::new());
            patch.record_tag_aliases(&self.state, target, merged);
        }
        patch.record_tag(&self.state, source, None);

        let inherited_ts = self.recent_tags.get(&source).copied();
        self.commit_patch(
            patch,
            format!("Merge tag '{}' into '{}'", src.name, tgt.name),
        )?;
        if let Some(ts) = inherited_ts {
            self.record_recent_tag_at(target, ts);
        }
        Ok(())
    }

    pub fn tag_counts(&self) -> &HashMap<TagId, TagCounts> {
        &self.state.tag_counts
    }

    pub fn tag_closure_ancestors(&self) -> &HashMap<TagId, HashSet<TagId>> {
        &self.state.ancestors
    }
}
