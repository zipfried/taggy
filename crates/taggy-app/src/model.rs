use std::collections::{HashMap, HashSet};

use gpui_kit::{Context, IntoElement, ParentElement, Render, Styled, Window, div, px};
use taggy_core::{EntryId, EntryKind, TagCounts, TagId, TagRecord};

use crate::theme::palette;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlashSeverity {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusFlash {
    pub message: String,
    pub severity: FlashSeverity,
    pub seq: u64,
    pub can_undo: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmAction {
    DeleteTagSubtree(TagId),
    PurgeMissing(EntryId),
    TrashAndPurge {
        trash_paths: Vec<String>,
        purge_ids: Vec<EntryId>,
    },
    ApplyFolderToTags {
        scope_dir: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherMode {
    Commands,
    QuickJump,
    Workspaces,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineEditState {
    RenameTag(TagId),
    NewTag { parent_id: Option<TagId> },
    RenamePath(String),
    NewFolder { parent_dir: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivePopover {
    None,
    TagChip(TagId),
    TagColor(TagId),
    WorkspaceMenu,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalKind {
    None,
    QuickTag,
    Launcher(LauncherMode),
    MergeTag(TagId),
    RelinkEntry(EntryId),
    SaveView,
    RenameSavedView(taggy_core::SavedViewId),
    EditTagAliases(TagId),
    Confirm {
        title: String,
        detail: String,
        confirm_label: String,
        action: ConfirmAction,
    },
}

#[derive(Debug, Clone)]
pub enum ContextMenuTarget {
    Tag(TagId),
    TagSidebarEmpty,
    Dir(String),
    Entry(taggy_core::BrowseItem),
    CanvasEmpty,
    SavedView(taggy_core::SavedViewId),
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        div()
            .px_2()
            .py_1()
            .rounded(px(4.0))
            .bg(p.overlay)
            .border_1()
            .border_color(p.accent)
            .text_xs()
            .text_color(p.text_primary)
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        div()
            .px_2()
            .py_1()
            .rounded(px(4.0))
            .bg(p.overlay)
            .border_1()
            .border_color(if self.is_divider {
                p.accent
            } else {
                p.border_control
            })
            .text_xs()
            .text_color(p.text_primary)
            .child(self.label.clone())
    }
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

fn sorted_tag_children(tags: &[TagRecord]) -> HashMap<Option<TagId>, Vec<&TagRecord>> {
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
    children_by_parent
}

/// Map every non-divider tag to its position in the tag library tree, using
/// the same sibling order as the sidebar (ignoring expand/collapse state).
pub fn build_tag_library_order(tags: &[TagRecord]) -> HashMap<TagId, usize> {
    fn visit(
        parent_id: Option<TagId>,
        children_by_parent: &HashMap<Option<TagId>, Vec<&TagRecord>>,
        order: &mut HashMap<TagId, usize>,
    ) {
        let Some(siblings) = children_by_parent.get(&parent_id) else {
            return;
        };
        for tag in siblings {
            if tag.is_divider {
                continue;
            }
            let pos = order.len();
            order.insert(tag.id, pos);
            visit(Some(tag.id), children_by_parent, order);
        }
    }

    let children_by_parent = sorted_tag_children(tags);
    let mut order = HashMap::new();
    visit(None, &children_by_parent, &mut order);
    order
}

/// Flatten tags and flat sibling dividers into virtualizable sidebar rows.
/// Collapsing a divider hides following sibling tags under the same parent until the next divider.
pub fn build_sidebar_tag_rows(
    tags: &[TagRecord],
    counts: &HashMap<TagId, TagCounts>,
    expanded_tags: &HashSet<TagId>,
    collapsed_dividers: &HashSet<TagId>,
) -> Vec<SidebarTagRow> {
    let children_by_parent = sorted_tag_children(tags);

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
    known_has_children: &HashMap<String, bool>,
    expanded: &HashSet<String>,
) -> Vec<DirTreeRow> {
    let mut out = Vec::new();
    fn visit(
        parent: &str,
        depth: usize,
        loaded_children: &HashMap<String, Vec<String>>,
        known_has_children: &HashMap<String, bool>,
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
                .or_else(|| known_has_children.get(rel_path).copied())
                .unwrap_or(false);
            out.push(DirTreeRow {
                rel_path: rel_path.clone(),
                name,
                depth,
                has_children,
                expanded: is_expanded,
            });
            if is_expanded {
                visit(
                    rel_path,
                    depth + 1,
                    loaded_children,
                    known_has_children,
                    expanded,
                    out,
                );
            }
        }
    }
    visit(
        "",
        0,
        loaded_children,
        known_has_children,
        expanded,
        &mut out,
    );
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

/// Format Unix epoch milliseconds in the system's local timezone as `YYYY-MM-DD HH:MM`.
pub fn format_mtime_local(mtime_ms: i64) -> String {
    let Ok(ts) = jiff::Timestamp::from_millisecond(mtime_ms) else {
        return "—".to_string();
    };
    let zoned = ts.to_zoned_datetime(jiff::tz::TimeZone::system());
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        zoned.year(),
        zoned.month(),
        zoned.day(),
        zoned.hour(),
        zoned.minute()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(
        id: TagId,
        parent_id: Option<TagId>,
        name: &str,
        sort_order: i64,
        is_divider: bool,
    ) -> TagRecord {
        TagRecord {
            id,
            parent_id,
            is_divider,
            name: name.to_string(),
            color: None,
            sort_order,
        }
    }

    #[test]
    fn library_order_matches_sidebar_preorder() {
        let parent = TagId::new_v7();
        let child_late = TagId::new_v7();
        let child_early = TagId::new_v7();
        let grandchild = TagId::new_v7();
        let sibling = TagId::new_v7();
        let divider = TagId::new_v7();
        let orphan = TagId::new_v7();
        let missing_parent = TagId::new_v7();
        let tags = vec![
            tag(sibling, None, "sibling", 3000, false),
            tag(parent, None, "parent", 1000, false),
            tag(divider, None, "section", 2000, true),
            tag(child_late, Some(parent), "late", 1000, false),
            tag(child_early, Some(parent), "early", 0, false),
            tag(grandchild, Some(child_early), "grandchild", 0, false),
            tag(orphan, Some(missing_parent), "orphan", 0, false),
        ];

        let expected = vec![orphan, parent, child_early, grandchild, child_late, sibling];
        let order = build_tag_library_order(&tags);
        for (pos, tag_id) in expected.iter().enumerate() {
            assert_eq!(order.get(tag_id), Some(&pos));
        }
        assert!(!order.contains_key(&divider));

        let visible_ids = |expanded: &HashSet<TagId>, collapsed: &HashSet<TagId>| -> Vec<TagId> {
            build_sidebar_tag_rows(&tags, &HashMap::new(), expanded, collapsed)
                .into_iter()
                .filter_map(|row| match row {
                    SidebarTagRow::Tag(row) => Some(row.tag_id),
                    SidebarTagRow::Divider { .. } => None,
                })
                .collect()
        };

        let all_expanded: HashSet<TagId> = [parent, child_early].into_iter().collect();
        assert_eq!(visible_ids(&all_expanded, &HashSet::new()), expected);

        // Collapsing a parent or divider only hides rows; the remaining rows
        // keep the same relative order as the full library order.
        let parent_collapsed = visible_ids(&HashSet::new(), &HashSet::new());
        assert_eq!(parent_collapsed, vec![orphan, parent, sibling]);

        let divider_collapsed: HashSet<TagId> = [divider].into_iter().collect();
        assert_eq!(
            visible_ids(&all_expanded, &divider_collapsed),
            vec![orphan, parent, child_early, grandchild, child_late]
        );
    }
}
