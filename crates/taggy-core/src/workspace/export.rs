use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::domain::{DomainPatch, TagState};
use crate::error::{Result, TaggyError};
use crate::id::TagId;
use crate::path::{validate_divider_name, validate_tag_name};

use super::Workspace;

pub const TAG_TREE_EXPORT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportTagNode {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default)]
    pub is_divider: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<ExportTagNode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagTreeExport {
    pub version: u32,
    pub tags: Vec<ExportTagNode>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TagImportSummary {
    pub created_tags: usize,
    pub reused_tags: usize,
    pub added_aliases: usize,
    pub created_dividers: usize,
}

impl Workspace {
    /// Export the entire tag library (including colors, dividers, aliases, and nesting order)
    /// as a pretty-printed versioned JSON string.
    pub fn export_tag_tree_json(&self) -> Result<String> {
        let mut by_parent: HashMap<Option<TagId>, Vec<&TagState>> = HashMap::new();
        for tag in self.state.tags.values() {
            let parent = tag
                .parent_id
                .filter(|pid| self.state.tags.contains_key(pid));
            by_parent.entry(parent).or_default().push(tag);
        }
        for siblings in by_parent.values_mut() {
            siblings.sort_by(|a, b| {
                a.sort_order
                    .cmp(&b.sort_order)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                    .then_with(|| a.id.cmp(&b.id))
            });
        }

        let roots = build_export_nodes(None, &by_parent, self);
        let export = TagTreeExport {
            version: TAG_TREE_EXPORT_VERSION,
            tags: roots,
        };
        Ok(serde_json::to_string_pretty(&export)?)
    }

    /// Merge a versioned tag-tree JSON document into this workspace in a single undoable patch.
    /// Existing tags matching the same parent path (case-insensitively) are reused; missing
    /// colors and aliases are added without clobbering existing colors.
    pub fn import_tag_tree_json(&mut self, json: &str) -> Result<TagImportSummary> {
        self.sync_if_externally_modified()?;
        let export: TagTreeExport = serde_json::from_str(json)?;
        if export.version != TAG_TREE_EXPORT_VERSION {
            return Err(TaggyError::InvalidTagExport(format!(
                "unsupported tag tree export version {} (expected {TAG_TREE_EXPORT_VERSION})",
                export.version
            )));
        }

        let mut existing_tags: HashMap<(Option<TagId>, String), TagId> = HashMap::new();
        let mut existing_dividers: HashMap<(Option<TagId>, String), TagId> = HashMap::new();
        let mut max_order: HashMap<Option<TagId>, i64> = HashMap::new();
        for t in self.state.tags.values() {
            let raw_parent = t.parent_id.filter(|pid| self.state.tags.contains_key(pid));
            max_order
                .entry(raw_parent)
                .and_modify(|m| *m = (*m).max(t.sort_order))
                .or_insert(t.sort_order);
            if t.is_divider {
                existing_dividers.insert((raw_parent, t.name.to_lowercase()), t.id);
            } else {
                let eff_parent = self.state.effective_parent.get(&t.id).copied().flatten();
                let name = self.state.resolved_names.get(&t.id).unwrap_or(&t.name);
                existing_tags.insert((eff_parent, name.to_lowercase()), t.id);
            }
        }

        let mut next_order: HashMap<Option<TagId>, i64> = max_order
            .into_iter()
            .map(|(k, v)| (k, v.saturating_add(1000)))
            .collect();
        let mut aliases_by_tag: HashMap<TagId, Vec<String>> = self.state.tag_aliases.clone();
        let mut patch = DomainPatch::default();
        let mut summary = TagImportSummary::default();

        import_nodes(
            &export.tags,
            None,
            None,
            self,
            &mut existing_tags,
            &mut existing_dividers,
            &mut next_order,
            &mut aliases_by_tag,
            &mut patch,
            &mut summary,
        )?;

        self.commit_patch(patch, "Import tag tree")?;
        Ok(summary)
    }
}

fn build_export_nodes(
    parent_id: Option<TagId>,
    by_parent: &HashMap<Option<TagId>, Vec<&TagState>>,
    ws: &Workspace,
) -> Vec<ExportTagNode> {
    let Some(siblings) = by_parent.get(&parent_id) else {
        return Vec::new();
    };
    siblings
        .iter()
        .map(|t| {
            let name = if t.is_divider {
                t.name.clone()
            } else {
                ws.state
                    .resolved_names
                    .get(&t.id)
                    .cloned()
                    .unwrap_or_else(|| t.name.clone())
            };
            let aliases = if t.is_divider {
                Vec::new()
            } else {
                ws.state.tag_aliases.get(&t.id).cloned().unwrap_or_default()
            };
            ExportTagNode {
                name,
                color: t.color.clone(),
                is_divider: t.is_divider,
                aliases,
                children: build_export_nodes(Some(t.id), by_parent, ws),
            }
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn import_nodes(
    nodes: &[ExportTagNode],
    raw_parent: Option<TagId>,
    eff_parent: Option<TagId>,
    ws: &Workspace,
    existing_tags: &mut HashMap<(Option<TagId>, String), TagId>,
    existing_dividers: &mut HashMap<(Option<TagId>, String), TagId>,
    next_order: &mut HashMap<Option<TagId>, i64>,
    aliases_by_tag: &mut HashMap<TagId, Vec<String>>,
    patch: &mut DomainPatch,
    summary: &mut TagImportSummary,
) -> Result<()> {
    for node in nodes {
        if node.is_divider {
            if !node.children.is_empty() {
                return Err(TaggyError::InvalidTagExport(format!(
                    "divider '{}' cannot have child tags",
                    node.name
                )));
            }
            if !node.aliases.is_empty() {
                return Err(TaggyError::InvalidTagExport(format!(
                    "divider '{}' cannot have aliases",
                    node.name
                )));
            }
            let name = validate_divider_name(&node.name)?;
            let key = (raw_parent, name.to_lowercase());
            if let std::collections::hash_map::Entry::Vacant(e) = existing_dividers.entry(key) {
                let id = TagId::new_v7();
                let order = next_order.entry(raw_parent).or_insert(0);
                let sort_order = *order;
                *order = order.saturating_add(1000);
                patch.record_tag(
                    &ws.state,
                    id,
                    Some(TagState {
                        id,
                        parent_id: raw_parent,
                        is_divider: true,
                        name,
                        color: None,
                        sort_order,
                    }),
                );
                e.insert(id);
                summary.created_dividers += 1;
            }
            continue;
        }

        let name = validate_tag_name(&node.name)?;
        let name_lower = name.to_lowercase();
        let key = (eff_parent, name_lower.clone());
        let id = if let Some(&existing_id) = existing_tags.get(&key) {
            summary.reused_tags += 1;
            if let Some(new_color) = node.color.as_ref().filter(|c| !c.trim().is_empty()) {
                let cur = patch
                    .tags
                    .get(&existing_id)
                    .and_then(|(_, after)| after.clone())
                    .or_else(|| ws.state.tags.get(&existing_id).cloned());
                if let Some(mut tag_state) = cur
                    && tag_state.color.is_none()
                {
                    tag_state.color = Some(new_color.clone());
                    patch.record_tag(&ws.state, existing_id, Some(tag_state));
                }
            }
            existing_id
        } else {
            let id = TagId::new_v7();
            let order = next_order.entry(raw_parent).or_insert(0);
            let sort_order = *order;
            *order = order.saturating_add(1000);
            patch.record_tag(
                &ws.state,
                id,
                Some(TagState {
                    id,
                    parent_id: raw_parent,
                    is_divider: false,
                    name: name.clone(),
                    color: node.color.clone().filter(|c| !c.trim().is_empty()),
                    sort_order,
                }),
            );
            existing_tags.insert(key, id);
            summary.created_tags += 1;
            id
        };

        if !node.aliases.is_empty() {
            let merged = aliases_by_tag.entry(id).or_default();
            let mut seen: HashSet<String> = merged.iter().map(|a| a.to_lowercase()).collect();
            let mut added = false;
            for raw in &node.aliases {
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
                if lower == name_lower || !seen.insert(lower) {
                    continue;
                }
                merged.push(trimmed.to_string());
                summary.added_aliases += 1;
                added = true;
            }
            if added {
                patch.record_tag_aliases(&ws.state, id, merged.clone());
            }
        }

        import_nodes(
            &node.children,
            Some(id),
            Some(id),
            ws,
            existing_tags,
            existing_dividers,
            next_order,
            aliases_by_tag,
            patch,
            summary,
        )?;
    }
    Ok(())
}
