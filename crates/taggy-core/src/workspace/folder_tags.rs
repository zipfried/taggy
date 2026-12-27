use std::collections::{HashMap, HashSet};

use crate::domain::{DomainPatch, EntryKind, TagState};
use crate::error::Result;
use crate::id::TagId;
use crate::path::{normalize_rel_str, rel_parent, validate_tag_name};
use crate::scanner::ScannedItem;

use super::Workspace;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderToTagPreview {
    pub scope_dir: Option<String>,
    pub new_tag_paths: Vec<String>,
    pub reused_tag_count: usize,
    pub files_to_tag: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderToTagSummary {
    pub created_tags: usize,
    pub tagged_files: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PlannedTag {
    Existing(TagId),
    New(usize),
}

struct PlannedNewTag {
    parent: Option<PlannedTag>,
    name: String,
    full_path: String,
}

struct FolderToTagPlan {
    scope_dir: Option<String>,
    new_tags: Vec<PlannedNewTag>,
    reused_tag_count: usize,
    file_ops: Vec<(String, PlannedTag)>,
}

impl Workspace {
    /// Preview hierarchical tags derived from subfolder structure under `scope_dir`
    /// (or workspace root when `None`) without mutating state.
    pub fn preview_folder_to_tags(
        &self,
        scope_dir: Option<&str>,
        disk_items: &[ScannedItem],
    ) -> Result<FolderToTagPreview> {
        let plan = self.plan_folder_to_tags(scope_dir, disk_items)?;
        let mut new_tag_paths: Vec<String> =
            plan.new_tags.into_iter().map(|t| t.full_path).collect();
        new_tag_paths.sort_by_key(|p| p.to_lowercase());
        Ok(FolderToTagPreview {
            scope_dir: plan.scope_dir,
            new_tag_paths,
            reused_tag_count: plan.reused_tag_count,
            files_to_tag: plan.file_ops.len(),
        })
    }

    /// Create missing folder-derived tags and tag eligible files (stat-only, no hashing)
    /// in a single atomic, undoable `DomainPatch`.
    pub fn apply_folder_to_tags(
        &mut self,
        scope_dir: Option<&str>,
        disk_items: &[ScannedItem],
    ) -> Result<FolderToTagSummary> {
        self.sync_if_externally_modified()?;
        let plan = self.plan_folder_to_tags(scope_dir, disk_items)?;
        if plan.new_tags.is_empty() && plan.file_ops.is_empty() {
            return Ok(FolderToTagSummary::default());
        }

        let mut next_order: HashMap<Option<TagId>, i64> = HashMap::new();
        for t in self.state.tags.values() {
            let parent = t.parent_id.filter(|pid| self.state.tags.contains_key(pid));
            next_order
                .entry(parent)
                .and_modify(|o| *o = (*o).max(t.sort_order.saturating_add(1000)))
                .or_insert_with(|| t.sort_order.saturating_add(1000));
        }

        let mut patch = DomainPatch::default();
        let mut resolved_new_ids: Vec<TagId> = Vec::with_capacity(plan.new_tags.len());
        for node in &plan.new_tags {
            let parent_id = node.parent.map(|p| match p {
                PlannedTag::Existing(id) => id,
                PlannedTag::New(idx) => resolved_new_ids[idx],
            });
            let order = next_order.entry(parent_id).or_insert(0);
            let sort_order = *order;
            *order = order.saturating_add(1000);
            let id = TagId::new_v7();
            patch.record_tag(
                &self.state,
                id,
                Some(TagState {
                    id,
                    parent_id,
                    is_divider: false,
                    name: node.name.clone(),
                    color: None,
                    sort_order,
                }),
            );
            resolved_new_ids.push(id);
        }

        let mut tagged_files = 0_usize;
        for (norm_rel, target) in &plan.file_ops {
            let tag_id = match *target {
                PlannedTag::Existing(id) => id,
                PlannedTag::New(idx) => resolved_new_ids[idx],
            };
            if let Some(eid) = self.state.find_present_entry_by_path(norm_rel) {
                match *target {
                    PlannedTag::Existing(_) => {
                        self.record_antichain_tag_add(&mut patch, eid, tag_id);
                    }
                    PlannedTag::New(idx) => {
                        // Walk up planned new parents to the nearest existing ancestor so
                        // redundant ancestor links are dropped from SQLite `entry_tags`.
                        let mut cur = plan.new_tags[idx].parent;
                        let mut nearest_existing = None;
                        while let Some(p) = cur {
                            match p {
                                PlannedTag::Existing(anc_id) => {
                                    nearest_existing = Some(anc_id);
                                    break;
                                }
                                PlannedTag::New(pidx) => {
                                    cur = plan.new_tags[pidx].parent;
                                }
                            }
                        }
                        if let Some(anc_id) = nearest_existing
                            && let Some(ancs) = self.state.ancestors.get(&anc_id)
                        {
                            let to_remove: Vec<TagId> = self
                                .state
                                .active_entry_tags(eid)
                                .iter()
                                .copied()
                                .filter(|et| ancs.contains(et))
                                .collect();
                            for anc in to_remove {
                                patch.record_entry_tag(&self.state, eid, anc, false);
                            }
                        }
                        patch.record_entry_tag(&self.state, eid, tag_id, true);
                    }
                }
                tagged_files += 1;
            } else if let Ok(entry) = self.probe_new_entry(norm_rel, EntryKind::File) {
                let eid = entry.id;
                patch.record_entry(&self.state, eid, Some(entry));
                patch.record_entry_tag(&self.state, eid, tag_id, true);
                tagged_files += 1;
            }
        }

        let created_tags = plan.new_tags.len();
        if !patch.is_empty() {
            let label = format!("Apply folder tags ({tagged_files} files)");
            self.commit_patch(patch, label)?;
        }
        Ok(FolderToTagSummary {
            created_tags,
            tagged_files,
        })
    }

    fn plan_folder_to_tags(
        &self,
        scope_dir: Option<&str>,
        disk_items: &[ScannedItem],
    ) -> Result<FolderToTagPlan> {
        let scope = match scope_dir.map(str::trim) {
            Some(s) if !s.is_empty() => Some(normalize_rel_str(s)?),
            _ => None,
        };
        let scope_prefix = scope.as_ref().map(|s| format!("{s}/"));

        let mut existing_tags: HashMap<(Option<TagId>, String), TagId> = HashMap::new();
        for t in self.state.tags.values() {
            if t.is_divider {
                continue;
            }
            let eff_parent = self.state.effective_parent.get(&t.id).copied().flatten();
            let name = self.state.resolved_names.get(&t.id).unwrap_or(&t.name);
            existing_tags.insert((eff_parent, name.to_lowercase()), t.id);
        }

        let mut planned_new_map: HashMap<(Option<PlannedTag>, String), usize> = HashMap::new();
        let mut new_tags: Vec<PlannedNewTag> = Vec::new();
        let mut reused_tag_ids: HashSet<TagId> = HashSet::new();
        let mut seen_files: HashSet<String> = HashSet::new();
        let mut file_ops: Vec<(String, PlannedTag)> = Vec::new();

        for item in disk_items {
            if item.kind != EntryKind::File {
                continue;
            }
            let Ok(norm_rel) = normalize_rel_str(&item.rel_path) else {
                continue;
            };
            #[cfg(any(windows, target_os = "macos"))]
            let seen_key = norm_rel.to_lowercase();
            #[cfg(not(any(windows, target_os = "macos")))]
            let seen_key = norm_rel.clone();
            if !seen_files.insert(seen_key) {
                continue;
            }
            let Some(segs) = folder_segments_for_item(&norm_rel, scope_prefix.as_deref()) else {
                continue;
            };

            // Pre-check if the deepest folder tag already exists and covers this file.
            let mut probe_parent: Option<TagId> = None;
            let mut deepest_existing: Option<TagId> = None;
            for (idx, seg) in segs.iter().enumerate() {
                let Some(&tid) = existing_tags.get(&(probe_parent, seg.to_lowercase())) else {
                    deepest_existing = None;
                    break;
                };
                if idx == segs.len() - 1 {
                    deepest_existing = Some(tid);
                }
                probe_parent = Some(tid);
            }
            if let Some(tid) = deepest_existing
                && let Some(eid) = self.state.find_present_entry_by_path(&norm_rel)
                && self.is_covered_by_tag(eid, tid)
            {
                continue;
            }

            let mut cur_parent: Option<PlannedTag> = None;
            let mut cur_path = String::new();
            for seg in segs {
                if !cur_path.is_empty() {
                    cur_path.push('/');
                }
                cur_path.push_str(&seg);
                let lower = seg.to_lowercase();
                let next = match cur_parent {
                    None => {
                        if let Some(&tid) = existing_tags.get(&(None, lower.clone())) {
                            reused_tag_ids.insert(tid);
                            PlannedTag::Existing(tid)
                        } else if let Some(&idx) = planned_new_map.get(&(None, lower.clone())) {
                            PlannedTag::New(idx)
                        } else {
                            let idx = new_tags.len();
                            new_tags.push(PlannedNewTag {
                                parent: None,
                                name: seg,
                                full_path: cur_path.clone(),
                            });
                            planned_new_map.insert((None, lower), idx);
                            PlannedTag::New(idx)
                        }
                    }
                    Some(PlannedTag::Existing(pid)) => {
                        if let Some(&tid) = existing_tags.get(&(Some(pid), lower.clone())) {
                            reused_tag_ids.insert(tid);
                            PlannedTag::Existing(tid)
                        } else if let Some(&idx) =
                            planned_new_map.get(&(Some(PlannedTag::Existing(pid)), lower.clone()))
                        {
                            PlannedTag::New(idx)
                        } else {
                            let idx = new_tags.len();
                            new_tags.push(PlannedNewTag {
                                parent: Some(PlannedTag::Existing(pid)),
                                name: seg,
                                full_path: cur_path.clone(),
                            });
                            planned_new_map.insert((Some(PlannedTag::Existing(pid)), lower), idx);
                            PlannedTag::New(idx)
                        }
                    }
                    Some(PlannedTag::New(pidx)) => {
                        if let Some(&idx) =
                            planned_new_map.get(&(Some(PlannedTag::New(pidx)), lower.clone()))
                        {
                            PlannedTag::New(idx)
                        } else {
                            let idx = new_tags.len();
                            new_tags.push(PlannedNewTag {
                                parent: Some(PlannedTag::New(pidx)),
                                name: seg,
                                full_path: cur_path.clone(),
                            });
                            planned_new_map.insert((Some(PlannedTag::New(pidx)), lower), idx);
                            PlannedTag::New(idx)
                        }
                    }
                };
                cur_parent = Some(next);
            }

            if let Some(target) = cur_parent {
                file_ops.push((norm_rel, target));
            }
        }

        Ok(FolderToTagPlan {
            scope_dir: scope,
            new_tags,
            reused_tag_count: reused_tag_ids.len(),
            file_ops,
        })
    }
}

fn folder_segments_for_item(norm_rel: &str, scope_prefix: Option<&str>) -> Option<Vec<String>> {
    let parent = rel_parent(norm_rel)?;
    let rel_dir = match scope_prefix {
        Some(pfx) => parent.strip_prefix(pfx)?,
        None => parent,
    };
    if rel_dir.is_empty() {
        return None;
    }
    let mut segs = Vec::new();
    for raw in rel_dir.split('/') {
        let valid = validate_tag_name(raw).ok()?;
        segs.push(valid);
    }
    (!segs.is_empty()).then_some(segs)
}
