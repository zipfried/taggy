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
    NewTag(Option<TagId>),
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
    pub depth: usize,
    pub has_children: bool,
    pub expanded: bool,
    pub color: Option<String>,
    pub counts: TagCounts,
}

#[derive(Debug, Clone)]
pub enum SidebarTagRow {
    Tag(TagTreeRow),
    Divider {
        divider_id: TagId,
        parent_id: Option<TagId>,
        name: String,
        depth: usize,
        collapsed: bool,
        section_count: usize,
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
    pub is_divider: bool,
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
            .border_color(c(if self.is_divider { ACCENT } else { BORDER }))
            .text_xs()
            .text_color(c(TEXT_PRIMARY))
            .child(self.label.clone())
    }
}

/// Build full canonical paths (`foo/bar/baz`) for every non-divider tag.
pub fn build_tag_paths(tags: &[TagRecord]) -> HashMap<TagId, String> {
    let by_id: HashMap<TagId, &TagRecord> = tags.iter().map(|t| (t.id, t)).collect();
    let mut paths = HashMap::new();
    for tag in tags {
        if tag.is_divider {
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
                if !p.is_divider {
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

/// Show leaf name if unique across non-divider tags; otherwise return full path for disambiguation.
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
        .find(|t| t.id == tag_id && !t.is_divider)
        .map(|t| &t.name)
    else {
        return full.clone();
    };
    let dup_count = tags
        .iter()
        .filter(|t| !t.is_divider && t.name.eq_ignore_ascii_case(leaf))
        .count();
    if dup_count <= 1 {
        leaf.clone()
    } else {
        full.clone()
    }
}

/// Flatten tags and flat sibling dividers into virtualizable sidebar rows.
/// Collapsing a divider hides following sibling tags under the same parent until the next divider.
pub fn build_sidebar_tag_rows(
    tags: &[TagRecord],
    counts: &HashMap<TagId, TagCounts>,
    expanded_tags: &HashSet<TagId>,
    collapsed_dividers: &HashSet<TagId>,
) -> Vec<SidebarTagRow> {
    let active_tag_ids: HashSet<TagId> = tags
        .iter()
        .filter(|t| !t.is_divider)
        .map(|t| t.id)
        .collect();
    let mut children_by_parent: HashMap<Option<TagId>, Vec<&TagRecord>> = HashMap::new();
    for t in tags {
        let eff_parent = t.parent_id.filter(|pid| active_tag_ids.contains(pid));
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

    fn visit(
        parent_id: Option<TagId>,
        depth: usize,
        children_by_parent: &HashMap<Option<TagId>, Vec<&TagRecord>>,
        counts: &HashMap<TagId, TagCounts>,
        expanded_tags: &HashSet<TagId>,
        collapsed_dividers: &HashSet<TagId>,
        out: &mut Vec<SidebarTagRow>,
    ) {
        let Some(siblings) = children_by_parent.get(&parent_id) else {
            return;
        };
        let mut hidden_by_divider = false;
        for (idx, t) in siblings.iter().enumerate() {
            if t.is_divider {
                let section_count = siblings[idx + 1..]
                    .iter()
                    .take_while(|next| !next.is_divider)
                    .count();
                let collapsed = collapsed_dividers.contains(&t.id);
                out.push(SidebarTagRow::Divider {
                    divider_id: t.id,
                    parent_id,
                    name: t.name.clone(),
                    depth,
                    collapsed,
                    section_count,
                });
                hidden_by_divider = collapsed;
            } else {
                if hidden_by_divider {
                    continue;
                }
                let has_children = children_by_parent
                    .get(&Some(t.id))
                    .is_some_and(|v| !v.is_empty());
                let expanded = expanded_tags.contains(&t.id);
                out.push(SidebarTagRow::Tag(TagTreeRow {
                    tag_id: t.id,
                    parent_id,
                    name: t.name.clone(),
                    depth,
                    has_children,
                    expanded,
                    color: t.color.clone(),
                    counts: counts.get(&t.id).copied().unwrap_or_default(),
                }));
                if has_children && expanded {
                    visit(
                        Some(t.id),
                        depth + 1,
                        children_by_parent,
                        counts,
                        expanded_tags,
                        collapsed_dividers,
                        out,
                    );
                }
            }
        }
    }

    let mut out = Vec::new();
    visit(
        None,
        0,
        &children_by_parent,
        counts,
        expanded_tags,
        collapsed_dividers,
        &mut out,
    );
    out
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
