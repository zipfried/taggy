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
    pub full_path: String,
    pub depth: usize,
    pub has_children: bool,
    pub expanded: bool,
    pub color: Option<String>,
    pub counts: TagCounts,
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
    pub full_path: String,
}

impl Render for DragTag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(4.0))
            .bg(c(0x262930))
            .border_1()
            .border_color(c(BORDER))
            .text_xs()
            .text_color(c(TEXT_PRIMARY))
            .child(self.full_path.clone())
    }
}

/// Build full canonical paths (`foo/bar/baz`) for every tag in the list.
pub fn build_tag_paths(tags: &[TagRecord]) -> HashMap<TagId, String> {
    let by_id: HashMap<TagId, &TagRecord> = tags.iter().map(|t| (t.id, t)).collect();
    let mut paths = HashMap::with_capacity(tags.len());
    for tag in tags {
        let mut parts = vec![tag.name.as_str()];
        let mut cur = tag.parent_id;
        let mut guard = 0;
        while let Some(pid) = cur {
            if guard > 64 {
                break;
            }
            guard += 1;
            if let Some(p) = by_id.get(&pid) {
                parts.push(p.name.as_str());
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

/// Show leaf name if unique across the tag forest; otherwise return full path for disambiguation.
pub fn shortest_display_tag_path(
    tag_id: TagId,
    tags: &[TagRecord],
    tag_paths: &HashMap<TagId, String>,
) -> String {
    let Some(full) = tag_paths.get(&tag_id) else {
        return String::new();
    };
    let Some(leaf) = tags.iter().find(|t| t.id == tag_id).map(|t| &t.name) else {
        return full.clone();
    };
    let dup_count = tags
        .iter()
        .filter(|t| t.name.eq_ignore_ascii_case(leaf))
        .count();
    if dup_count <= 1 {
        leaf.clone()
    } else {
        full.clone()
    }
}

/// Flatten the tag forest into visible rows according to `expanded`.
pub fn build_tag_tree_rows(
    tags: &[TagRecord],
    paths: &HashMap<TagId, String>,
    counts: &HashMap<TagId, TagCounts>,
    expanded: &HashSet<TagId>,
) -> Vec<TagTreeRow> {
    let active_ids: HashSet<TagId> = tags.iter().map(|t| t.id).collect();
    let mut children: HashMap<Option<TagId>, Vec<&TagRecord>> = HashMap::new();
    for tag in tags {
        let effective_parent = tag.parent_id.filter(|pid| active_ids.contains(pid));
        children.entry(effective_parent).or_default().push(tag);
    }
    for list in children.values_mut() {
        list.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
    }

    let mut out = Vec::new();
    fn visit(
        parent: Option<TagId>,
        depth: usize,
        children: &HashMap<Option<TagId>, Vec<&TagRecord>>,
        paths: &HashMap<TagId, String>,
        counts: &HashMap<TagId, TagCounts>,
        expanded: &HashSet<TagId>,
        out: &mut Vec<TagTreeRow>,
    ) {
        let Some(list) = children.get(&parent) else {
            return;
        };
        for tag in list {
            let has_children = children.get(&Some(tag.id)).is_some_and(|v| !v.is_empty());
            let is_expanded = expanded.contains(&tag.id);
            out.push(TagTreeRow {
                tag_id: tag.id,
                parent_id: parent,
                name: tag.name.clone(),
                full_path: paths.get(&tag.id).cloned().unwrap_or_else(|| tag.name.clone()),
                depth,
                has_children,
                expanded: is_expanded,
                color: tag.color.clone(),
                counts: counts.get(&tag.id).copied().unwrap_or_default(),
            });
            if has_children && is_expanded {
                visit(Some(tag.id), depth + 1, children, paths, counts, expanded, out);
            }
        }
    }
    visit(None, 0, &children, paths, counts, expanded, &mut out);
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
