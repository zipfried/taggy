use std::collections::{HashMap, HashSet};

use gpui_kit::{Context, IntoElement, ParentElement, Render, Styled, Window, div, px};
use taggy_core::{EntryId, EntryKind, TagCounts, TagGroupId, TagGroupRecord, TagId, TagRecord};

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
    NewTagGroup {
        parent_tag_id: Option<TagId>,
        parent_group_id: Option<TagGroupId>,
    },
    RenameTagGroup(TagGroupId),
    NewTagInGroup(TagGroupId),
    AssignTagGroup(TagId),
    RenameTag(TagId),
    RecolorTag(TagId),
    MergeTag(TagId),
    RelinkEntry(EntryId),
}

#[derive(Debug, Clone)]
pub enum ContextMenuTarget {
    Tag(TagId),
    TagGroup(TagGroupId),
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
    pub group_id: Option<TagGroupId>,
    pub name: String,
    pub full_path: String,
    #[cfg_attr(not(test), allow(dead_code))]
    pub depth: usize,
    #[cfg_attr(not(test), allow(dead_code))]
    pub display_depth: usize,
    pub has_children: bool,
    pub expanded: bool,
    pub color: Option<String>,
    pub counts: TagCounts,
}

#[derive(Debug, Clone)]
pub enum SidebarTagNode {
    Group {
        group_id: TagGroupId,
        parent_tag_id: Option<TagId>,
        parent_group_id: Option<TagGroupId>,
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
pub enum SidebarTagRow {
    #[allow(dead_code)]
    GroupHeader {
        group_id: TagGroupId,
        parent_tag_id: Option<TagId>,
        parent_group_id: Option<TagGroupId>,
        name: String,
        display_depth: usize,
        tag_count: usize,
        expanded: bool,
    },
    Tag(TagTreeRow),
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

#[derive(Debug, Clone)]
pub struct DragTagGroup {
    pub group_id: TagGroupId,
    pub parent_tag_id: Option<TagId>,
    pub name: String,
}

impl Render for DragTagGroup {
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
            .child(self.name.clone())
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

#[cfg_attr(not(test), allow(dead_code))]
fn sort_tag_siblings(list: &mut [&TagRecord]) {
    list.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
fn visit_tag_subtree(
    tag: &TagRecord,
    parent: Option<TagId>,
    group_id: Option<TagGroupId>,
    depth: usize,
    display_depth: usize,
    children: &HashMap<Option<TagId>, Vec<&TagRecord>>,
    paths: &HashMap<TagId, String>,
    counts: &HashMap<TagId, TagCounts>,
    expanded: &HashSet<TagId>,
    out: &mut Vec<TagTreeRow>,
) {
    let has_children = children.get(&Some(tag.id)).is_some_and(|v| !v.is_empty());
    let is_expanded = expanded.contains(&tag.id);
    out.push(TagTreeRow {
        tag_id: tag.id,
        parent_id: parent,
        group_id,
        name: tag.name.clone(),
        full_path: paths.get(&tag.id).cloned().unwrap_or_else(|| tag.name.clone()),
        depth,
        display_depth,
        has_children,
        expanded: is_expanded,
        color: tag.color.clone(),
        counts: counts.get(&tag.id).copied().unwrap_or_default(),
    });
    if has_children
        && is_expanded
        && let Some(kids) = children.get(&Some(tag.id))
    {
        for kid in kids {
            visit_tag_subtree(
                kid,
                Some(tag.id),
                None,
                depth + 1,
                display_depth + 1,
                children,
                paths,
                counts,
                expanded,
                out,
            );
        }
    }
}

/// Flatten the tag forest into visible rows according to `expanded`.
#[cfg_attr(not(test), allow(dead_code))]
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
        sort_tag_siblings(list);
    }

    let mut out = Vec::new();
    if let Some(roots) = children.get(&None) {
        for tag in roots {
            visit_tag_subtree(
                tag, None, tag.group_id, 0, 0, &children, paths, counts, expanded, &mut out,
            );
        }
    }
    out
}

/// Build display paths (`"Parent / Child"`) for tag groups scoped under the same parent tag.
pub fn build_group_paths(groups: &[TagGroupRecord]) -> HashMap<TagGroupId, String> {
    let by_id: HashMap<TagGroupId, &TagGroupRecord> = groups.iter().map(|g| (g.id, g)).collect();
    let mut paths = HashMap::with_capacity(groups.len());
    for g in groups {
        let mut parts = vec![g.name.as_str()];
        let mut cur = g.parent_group_id;
        let mut guard = 0;
        while let Some(pgid) = cur {
            if guard > 64 {
                break;
            }
            guard += 1;
            if let Some(pg) = by_id.get(&pgid)
                && pg.parent_tag_id == g.parent_tag_id
            {
                parts.push(pg.name.as_str());
                cur = pg.parent_group_id;
            } else {
                break;
            }
        }
        parts.reverse();
        paths.insert(g.id, parts.join(" / "));
    }
    paths
}

/// Build the recursive sidebar tree for the Tags tab.
/// Groups and ungrouped tags share a single unified sort order inside every
/// container `(parent_tag_id, parent_group_id)`. Groups never prefix tag names.
pub fn build_sidebar_tag_tree(
    groups: &[TagGroupRecord],
    tags: &[TagRecord],
    paths: &HashMap<TagId, String>,
    counts: &HashMap<TagId, TagCounts>,
    expanded_tags: &HashSet<TagId>,
    collapsed_groups: &HashSet<TagGroupId>,
) -> Vec<SidebarTagNode> {
    let active_tag_ids: HashSet<TagId> = tags.iter().map(|t| t.id).collect();
    let active_groups: HashMap<TagGroupId, &TagGroupRecord> = groups
        .iter()
        .filter(|g| g.parent_tag_id.is_none_or(|pid| active_tag_ids.contains(&pid)))
        .map(|g| (g.id, g))
        .collect();

    let mut groups_by_container: HashMap<(Option<TagId>, Option<TagGroupId>), Vec<&TagGroupRecord>> =
        HashMap::new();
    let mut tags_by_container: HashMap<(Option<TagId>, Option<TagGroupId>), Vec<&TagRecord>> =
        HashMap::new();
    let mut tag_has_direct_children: HashSet<TagId> = HashSet::new();
    let mut direct_tags_in_group: HashMap<TagGroupId, usize> = HashMap::new();
    let mut child_groups_of_group: HashMap<TagGroupId, Vec<TagGroupId>> = HashMap::new();

    for g in active_groups.values().copied() {
        let eff_pg = g.parent_group_id.filter(|pgid| {
            active_groups
                .get(pgid)
                .is_some_and(|pg| pg.parent_tag_id == g.parent_tag_id)
        });
        groups_by_container
            .entry((g.parent_tag_id, eff_pg))
            .or_default()
            .push(g);
        if let Some(pid) = g.parent_tag_id {
            tag_has_direct_children.insert(pid);
        }
        if let Some(pgid) = eff_pg {
            child_groups_of_group.entry(pgid).or_default().push(g.id);
        }
    }

    for t in tags {
        let eff_parent = t.parent_id.filter(|pid| active_tag_ids.contains(pid));
        let eff_group = t.group_id.filter(|gid| {
            active_groups
                .get(gid)
                .is_some_and(|g| g.parent_tag_id == eff_parent)
        });
        tags_by_container
            .entry((eff_parent, eff_group))
            .or_default()
            .push(t);
        if let Some(pid) = eff_parent {
            tag_has_direct_children.insert(pid);
        }
        if let Some(gid) = eff_group {
            *direct_tags_in_group.entry(gid).or_insert(0) += 1;
        }
    }

    fn count_group_tags(
        gid: TagGroupId,
        direct: &HashMap<TagGroupId, usize>,
        children: &HashMap<TagGroupId, Vec<TagGroupId>>,
        visited: &mut HashSet<TagGroupId>,
    ) -> usize {
        if !visited.insert(gid) {
            return 0;
        }
        let mut total = direct.get(&gid).copied().unwrap_or(0);
        if let Some(kids) = children.get(&gid) {
            for &kid in kids {
                total += count_group_tags(kid, direct, children, visited);
            }
        }
        total
    }

    enum ContainerEntry<'a> {
        Group(&'a TagGroupRecord),
        Tag(&'a TagRecord),
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_container(
        parent_tag_id: Option<TagId>,
        parent_group_id: Option<TagGroupId>,
        depth: usize,
        display_depth: usize,
        groups_by_container: &HashMap<(Option<TagId>, Option<TagGroupId>), Vec<&TagGroupRecord>>,
        tags_by_container: &HashMap<(Option<TagId>, Option<TagGroupId>), Vec<&TagRecord>>,
        tag_has_direct_children: &HashSet<TagId>,
        direct_tags_in_group: &HashMap<TagGroupId, usize>,
        child_groups_of_group: &HashMap<TagGroupId, Vec<TagGroupId>>,
        paths: &HashMap<TagId, String>,
        counts: &HashMap<TagId, TagCounts>,
        expanded_tags: &HashSet<TagId>,
        collapsed_groups: &HashSet<TagGroupId>,
    ) -> Vec<SidebarTagNode> {
        let key = (parent_tag_id, parent_group_id);
        let mut entries: Vec<ContainerEntry<'_>> = Vec::new();
        if let Some(gs) = groups_by_container.get(&key) {
            for g in gs {
                entries.push(ContainerEntry::Group(g));
            }
        }
        if let Some(ts) = tags_by_container.get(&key) {
            for t in ts {
                entries.push(ContainerEntry::Tag(t));
            }
        }
        entries.sort_by(|a, b| {
            let ka = match a {
                ContainerEntry::Group(g) => (g.sort_order, g.name.to_lowercase(), 0u8, g.id.to_string()),
                ContainerEntry::Tag(t) => (t.sort_order, t.name.to_lowercase(), 1u8, t.id.to_string()),
            };
            let kb = match b {
                ContainerEntry::Group(g) => (g.sort_order, g.name.to_lowercase(), 0u8, g.id.to_string()),
                ContainerEntry::Tag(t) => (t.sort_order, t.name.to_lowercase(), 1u8, t.id.to_string()),
            };
            ka.cmp(&kb)
        });

        let mut out = Vec::with_capacity(entries.len());
        for entry in entries {
            match entry {
                ContainerEntry::Group(g) => {
                    let expanded = !collapsed_groups.contains(&g.id);
                    let mut visited = HashSet::new();
                    let tag_count = count_group_tags(
                        g.id,
                        direct_tags_in_group,
                        child_groups_of_group,
                        &mut visited,
                    );
                    let children = if expanded {
                        visit_container(
                            parent_tag_id,
                            Some(g.id),
                            depth,
                            display_depth + 1,
                            groups_by_container,
                            tags_by_container,
                            tag_has_direct_children,
                            direct_tags_in_group,
                            child_groups_of_group,
                            paths,
                            counts,
                            expanded_tags,
                            collapsed_groups,
                        )
                    } else {
                        Vec::new()
                    };
                    out.push(SidebarTagNode::Group {
                        group_id: g.id,
                        parent_tag_id,
                        parent_group_id,
                        name: g.name.clone(),
                        tag_count,
                        expanded,
                        children,
                    });
                }
                ContainerEntry::Tag(t) => {
                    let has_children = tag_has_direct_children.contains(&t.id);
                    let expanded = expanded_tags.contains(&t.id);
                    let children = if has_children && expanded {
                        visit_container(
                            Some(t.id),
                            None,
                            depth + 1,
                            display_depth + 1,
                            groups_by_container,
                            tags_by_container,
                            tag_has_direct_children,
                            direct_tags_in_group,
                            child_groups_of_group,
                            paths,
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
                            parent_id: parent_tag_id,
                            group_id: parent_group_id,
                            name: t.name.clone(),
                            full_path: paths
                                .get(&t.id)
                                .cloned()
                                .unwrap_or_else(|| t.name.clone()),
                            depth,
                            display_depth,
                            has_children,
                            expanded,
                            color: t.color.clone(),
                            counts: counts.get(&t.id).copied().unwrap_or_default(),
                        },
                        children,
                    });
                }
            }
        }
        out
    }

    visit_container(
        None,
        None,
        0,
        0,
        &groups_by_container,
        &tags_by_container,
        &tag_has_direct_children,
        &direct_tags_in_group,
        &child_groups_of_group,
        paths,
        counts,
        expanded_tags,
        collapsed_groups,
    )
}

pub fn flatten_sidebar_tag_tree(tree: &[SidebarTagNode]) -> Vec<SidebarTagRow> {
    let mut out = Vec::new();
    fn visit(nodes: &[SidebarTagNode], display_depth: usize, out: &mut Vec<SidebarTagRow>) {
        for node in nodes {
            match node {
                SidebarTagNode::Group {
                    group_id,
                    parent_tag_id,
                    parent_group_id,
                    name,
                    tag_count,
                    expanded,
                    children,
                } => {
                    out.push(SidebarTagRow::GroupHeader {
                        group_id: *group_id,
                        parent_tag_id: *parent_tag_id,
                        parent_group_id: *parent_group_id,
                        name: name.clone(),
                        display_depth,
                        tag_count: *tag_count,
                        expanded: *expanded,
                    });
                    visit(children, display_depth + 1, out);
                }
                SidebarTagNode::Tag { row, children } => {
                    out.push(SidebarTagRow::Tag(row.clone()));
                    visit(children, display_depth + 1, out);
                }
            }
        }
    }
    visit(tree, 0, &mut out);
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
