use std::collections::{HashMap, HashSet};

use gpui_kit::{Context, IntoElement, ParentElement, Render, Styled, Window, div, px};
use taggy_core::{EntryId, EntryKind, TagCounts, TagId, TagRecord};

use crate::theme::{ACCENT, BORDER, TEXT_PRIMARY, c};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarMode {
    Tags,
    Dirs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    List,
    Grid,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ItemKey {
    Managed(EntryId),
    Disk(String),
}

impl ItemKey {
    pub fn from_browse(item: &taggy_core::BrowseItem) -> Self {
        match item.entry_id {
            Some(id) => Self::Managed(id),
            None => Self::Disk(item.rel_path.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalKind {
    None,
    QuickTag,
    CommandPalette,
    QuickJump,
    RenamePath(String),
    NewFolder,
    NewTag {
        parent_id: Option<TagId>,
        is_group: bool,
    },
    AssignTagGroup(TagId),
    RenameTag(TagId),
    RecolorTag(TagId),
    MergeTag(TagId),
    RelinkEntry(EntryId),
}

#[derive(Debug, Clone)]
pub enum ContextMenuTarget {
    Tag(TagId),
    TagSidebarEmpty,
    Entry(taggy_core::BrowseItem),
}

#[derive(Debug, Clone)]
pub struct ContextMenuState {
    pub pos: gpui_kit::Point<gpui_kit::Pixels>,
    pub target: ContextMenuTarget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagFilterChip {
    pub tag_id: TagId,
    pub full_path: String,
    pub direct_only: bool,
    pub negated: bool,
}

#[derive(Debug, Clone)]
pub struct TagTreeRow {
    pub tag_id: TagId,
    pub parent_id: Option<TagId>,
    pub name: String,
    pub has_children: bool,
    pub expanded: bool,
    pub color: Option<String>,
    pub counts: TagCounts,
}

#[derive(Debug, Clone)]
pub enum SidebarTagNode {
    Group {
        group_id: TagId,
        parent_id: Option<TagId>,
        name: String,
        tag_count: usize,
        expanded: bool,
        children: Vec<SidebarTagNode>,
    },
    Tag {
        row: TagTreeRow,
        children: Vec<SidebarTagNode>,
    },
}

#[derive(Debug, Clone)]
pub struct DirTreeRow {
    pub rel_path: String,
    pub name: String,
    pub depth: usize,
    pub has_children: bool,
    pub expanded: bool,
}

#[derive(Debug, Clone)]
pub struct DragEntries {
    pub items: Vec<(Option<EntryId>, String, EntryKind)>,
    pub label: String,
}

impl Render for DragEntries {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(4.0))
            .bg(c(0x262930))
            .border_1()
            .border_color(c(ACCENT))
            .text_xs()
            .text_color(c(TEXT_PRIMARY))
            .child(self.label.clone())
    }
}

#[derive(Debug, Clone)]
pub struct DragTag {
    pub tag_id: TagId,
    pub is_group: bool,
    pub label: String,
}

impl Render for DragTag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(4.0))
            .bg(c(0x262930))
            .border_1()
            .border_color(c(if self.is_group { ACCENT } else { BORDER }))
            .text_xs()
            .text_color(c(TEXT_PRIMARY))
            .child(self.label.clone())
    }
}

/// Build full canonical paths (`foo/bar/baz`) for every non-group tag, skipping group ancestors.
pub fn build_tag_paths(tags: &[TagRecord]) -> HashMap<TagId, String> {
    let by_id: HashMap<TagId, &TagRecord> = tags.iter().map(|t| (t.id, t)).collect();
    let mut paths = HashMap::new();
    for tag in tags {
        if tag.is_group {
            continue;
        }
        let mut parts = vec![tag.name.as_str()];
        let mut cur = tag.parent_id;
        let mut guard = 0;
        while let Some(pid) = cur {
            if guard > 64 {
                break;
            }
            guard += 1;
            if let Some(p) = by_id.get(&pid) {
                if !p.is_group {
                    parts.push(p.name.as_str());
                }
                cur = p.parent_id;
            } else {
                break;
            }
        }
        parts.reverse();
        paths.insert(tag.id, parts.join("/"));
    }
    paths
}

/// Show leaf name if unique across non-group tags; otherwise return full path for disambiguation.
pub fn shortest_display_tag_path(
    tag_id: TagId,
    tags: &[TagRecord],
    tag_paths: &HashMap<TagId, String>,
) -> String {
    let Some(full) = tag_paths.get(&tag_id) else {
        return String::new();
    };
    let Some(leaf) = tags
        .iter()
        .find(|t| t.id == tag_id && !t.is_group)
        .map(|t| &t.name)
    else {
        return full.clone();
    };
    let dup_count = tags
        .iter()
        .filter(|t| !t.is_group && t.name.eq_ignore_ascii_case(leaf))
        .count();
    if dup_count <= 1 {
        leaf.clone()
    } else {
        full.clone()
    }
}

/// Build display paths (`"Parent / Child"`) for groups scoped under their enclosing semantic tag.
pub fn build_group_paths(tags: &[TagRecord]) -> HashMap<TagId, String> {
    let by_id: HashMap<TagId, &TagRecord> = tags.iter().map(|t| (t.id, t)).collect();
    let mut paths = HashMap::new();
    for g in tags {
        if !g.is_group {
            continue;
        }
        let mut parts = vec![g.name.as_str()];
        let mut cur = g.parent_id;
        let mut guard = 0;
        while let Some(pid) = cur {
            if guard > 64 {
                break;
            }
            guard += 1;
            if let Some(p) = by_id.get(&pid)
                && p.is_group
            {
                parts.push(p.name.as_str());
                cur = p.parent_id;
            } else {
                break;
            }
        }
        parts.reverse();
        paths.insert(g.id, parts.join(" / "));
    }
    paths
}

/// Build the unified recursive sidebar tree from a single `TagRecord` slice.
pub fn build_sidebar_tag_tree(
    tags: &[TagRecord],
    counts: &HashMap<TagId, TagCounts>,
    expanded_tags: &HashSet<TagId>,
    collapsed_groups: &HashSet<TagId>,
) -> Vec<SidebarTagNode> {
    let active_ids: HashSet<TagId> = tags.iter().map(|t| t.id).collect();
    let mut children_by_parent: HashMap<Option<TagId>, Vec<&TagRecord>> = HashMap::new();
    for t in tags {
        let eff_parent = t.parent_id.filter(|pid| active_ids.contains(pid));
        children_by_parent.entry(eff_parent).or_default().push(t);
    }
    for list in children_by_parent.values_mut() {
        list.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });
    }

    fn count_group_tags(
        gid: TagId,
        children_by_parent: &HashMap<Option<TagId>, Vec<&TagRecord>>,
        visited: &mut HashSet<TagId>,
    ) -> usize {
        if !visited.insert(gid) {
            return 0;
        }
        let mut total = 0;
        if let Some(kids) = children_by_parent.get(&Some(gid)) {
            for kid in kids {
                if kid.is_group {
                    total += count_group_tags(kid.id, children_by_parent, visited);
                } else {
                    total += 1;
                }
            }
        }
        total
    }

    fn visit(
        parent_id: Option<TagId>,
        children_by_parent: &HashMap<Option<TagId>, Vec<&TagRecord>>,
        counts: &HashMap<TagId, TagCounts>,
        expanded_tags: &HashSet<TagId>,
        collapsed_groups: &HashSet<TagId>,
    ) -> Vec<SidebarTagNode> {
        let Some(entries) = children_by_parent.get(&parent_id) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(entries.len());
        for t in entries {
            if t.is_group {
                let expanded = !collapsed_groups.contains(&t.id);
                let mut visited = HashSet::new();
                let tag_count = count_group_tags(t.id, children_by_parent, &mut visited);
                let children = if expanded {
                    visit(
                        Some(t.id),
                        children_by_parent,
                        counts,
                        expanded_tags,
                        collapsed_groups,
                    )
                } else {
                    Vec::new()
                };
                out.push(SidebarTagNode::Group {
                    group_id: t.id,
                    parent_id,
                    name: t.name.clone(),
                    tag_count,
                    expanded,
                    children,
                });
            } else {
                let has_children = children_by_parent
                    .get(&Some(t.id))
                    .is_some_and(|v| !v.is_empty());
                let expanded = expanded_tags.contains(&t.id);
                let children = if has_children && expanded {
                    visit(
                        Some(t.id),
                        children_by_parent,
                        counts,
                        expanded_tags,
                        collapsed_groups,
                    )
                } else {
                    Vec::new()
                };
                out.push(SidebarTagNode::Tag {
                    row: TagTreeRow {
                        tag_id: t.id,
                        parent_id,
                        name: t.name.clone(),
                        has_children,
                        expanded,
                        color: t.color.clone(),
                        counts: counts.get(&t.id).copied().unwrap_or_default(),
                    },
                    children,
                });
            }
        }
        out
    }

    visit(
        None,
        &children_by_parent,
        counts,
        expanded_tags,
        collapsed_groups,
    )
}

/// Flatten lazily-loaded directory children (`""` = workspace root) according to `expanded`.
pub fn build_dir_tree_rows(
    loaded_children: &HashMap<String, Vec<String>>,
    expanded: &HashSet<String>,
) -> Vec<DirTreeRow> {
    let mut out = Vec::new();
    fn visit(
        parent: &str,
        depth: usize,
        loaded_children: &HashMap<String, Vec<String>>,
        expanded: &HashSet<String>,
        out: &mut Vec<DirTreeRow>,
    ) {
        let Some(list) = loaded_children.get(parent) else {
            return;
        };
        for rel_path in list {
            let name = rel_path
                .rsplit_once('/')
                .map(|(_, n)| n)
                .unwrap_or(rel_path)
                .to_string();
            let is_expanded = expanded.contains(rel_path);
            let has_children = loaded_children
                .get(rel_path)
                .map(|v| !v.is_empty())
                .unwrap_or(true);
            out.push(DirTreeRow {
                rel_path: rel_path.clone(),
                name,
                depth,
                has_children,
                expanded: is_expanded,
            });
            if is_expanded {
                visit(rel_path, depth + 1, loaded_children, expanded, out);
            }
        }
    }
    visit("", 0, loaded_children, expanded, &mut out);
    out
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1}G", b / GB)
    } else if b >= MB {
        format!("{:.1}M", b / MB)
    } else if b >= KB {
        format!("{:.0}K", b / KB)
    } else {
        format!("{bytes}B")
    }
}
