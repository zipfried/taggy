use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::Connection;

use crate::config::WorkspaceConfig;
use crate::db::{
    delete_local_file_id, delete_media_meta, load_media_dims_cache, max_sync_hlc, open_db,
    rename_media_meta, set_local_file_id, upsert_media_dims, upsert_sync_cursor,
};
use crate::error::{Result, TaggyError};
use crate::hash::{DirSignature, compute_full_hash, compute_quick_hash};
use crate::hlc::{HlcClock, current_wall_ms};
use crate::id::{DeviceId, EntryId, OpId, TagId};
use crate::oplog::{
    DeleteTagMode, DomainState, EntryKind, EntryStatus, Op, OpKind, append_ops,
    has_pending_oplog_changes, read_all_ops,
};
use crate::os_id::OsFileId;
use crate::path::{
    TAGGY_DIR, join_rel_path, normalize_rel_path, normalize_rel_str, rel_name, rel_parent,
    split_tag_path, validate_tag_group_name, validate_tag_name,
};
use crate::query::SortOrder;
use crate::workspace_fs::{
    index_db_path, init_workspace, is_nested_workspace_dir, load_or_init_device_id,
    load_workspace_config, oplog_file_path,
};

pub type MediaDimsCache = HashMap<String, (u64, i64, Option<(u32, u32)>)>;
pub type MediaDimsRow = (String, u64, i64, Option<(u32, u32)>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagRecord {
    pub id: TagId,
    pub parent_id: Option<TagId>,
    pub is_group: bool,
    pub name: String,
    pub color: Option<String>,
    pub sort_order: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TagCounts {
    /// Total entries tagged with this tag OR any descendant tag.
    pub subtree: usize,
    /// Entries whose explicit antichain tag set directly contains this tag (unrefined).
    pub direct: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryRecord {
    pub id: EntryId,
    pub kind: EntryKind,
    pub rel_path: String,
    pub size: Option<u64>,
    pub mtime_ms: Option<i64>,
    pub status: EntryStatus,
    pub explicit_tags: Vec<TagId>,
}

/// Unified item for lazy directory browsing, tag filtering, and search results.
/// Plain disk files have `entry_id: None` and are never written to oplog until tagged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseItem {
    pub entry_id: Option<EntryId>,
    pub kind: EntryKind,
    pub rel_path: String,
    pub size: Option<u64>,
    pub mtime_ms: Option<i64>,
    pub status: EntryStatus,
    pub explicit_tags: Vec<TagId>,
}

impl From<EntryRecord> for BrowseItem {
    fn from(r: EntryRecord) -> Self {
        Self {
            entry_id: Some(r.id),
            kind: r.kind,
            rel_path: r.rel_path,
            size: r.size,
            mtime_ms: r.mtime_ms,
            status: r.status,
            explicit_tags: r.explicit_tags,
        }
    }
}

pub struct Workspace {
    pub(crate) root: PathBuf,
    pub(crate) config: WorkspaceConfig,
    pub(crate) device_id: DeviceId,
    pub(crate) clock: HlcClock,
    pub(crate) conn: Connection,
    pub(crate) state: DomainState,
}

impl Workspace {
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root
            .as_ref()
            .canonicalize()
            .map_err(|_| TaggyError::NotAWorkspace(root.as_ref().to_path_buf()))?;
        let config = load_workspace_config(&root)?;
        let device_id = load_or_init_device_id(&root)?;
        let conn = open_db(&index_db_path(&root))?;
        let clock = HlcClock::new(device_id);
        let mut ws = Self {
            root,
            config,
            device_id,
            clock,
            conn,
            state: DomainState::default(),
        };
        if let Some(h) = max_sync_hlc(&ws.conn)? {
            ws.clock.observe(&h);
        }
        ws.replay_oplogs()?;
        Ok(ws)
    }

    pub fn init_and_open(root: impl AsRef<Path>) -> Result<Self> {
        init_workspace(root.as_ref())?;
        Self::open(root)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config(&self) -> &WorkspaceConfig {
        &self.config
    }

    pub fn device_id(&self) -> DeviceId {
        self.device_id
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn state(&self) -> &DomainState {
        &self.state
    }

    pub fn sync_oplogs_if_needed(&mut self) -> Result<bool> {
        if !has_pending_oplog_changes(&self.root, &self.conn)? {
            return Ok(false);
        }
        self.replay_oplogs()?;
        Ok(true)
    }

    pub fn replay_oplogs(&mut self) -> Result<()> {
        let (ops, file_sizes) = read_all_ops(&self.root)?;
        let (state, last_hlc_per_device) = DomainState::from_ops(&ops, &mut self.clock);
        self.state = state;
        for (dev, size) in file_sizes {
            let last_hlc = last_hlc_per_device
                .get(&dev)
                .map(ToString::to_string)
                .unwrap_or_default();
            upsert_sync_cursor(&self.conn, &dev, size, &last_hlc)?;
        }
        Ok(())
    }

    pub(crate) fn make_op(&mut self, kind: OpKind) -> Op {
        Op {
            hlc: self.clock.now(),
            op_id: OpId::new_v7(),
            kind,
        }
    }

    pub(crate) fn commit_ops(&mut self, ops: &[Op]) -> Result<()> {
        if ops.is_empty() {
            return Ok(());
        }
        append_ops(&self.root, self.device_id, ops)?;
        let path = oplog_file_path(&self.root, self.device_id);
        let size = std::fs::metadata(&path)?.len();
        let last_hlc = ops.last().map(|o| o.hlc.to_string()).unwrap_or_default();
        upsert_sync_cursor(&self.conn, &self.device_id.to_string(), size, &last_hlc)?;
        self.state.apply_ops(ops);
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Local Media Metadata Cache
    // -------------------------------------------------------------------------

    pub fn load_media_dims_cache(&self) -> Result<MediaDimsCache> {
        load_media_dims_cache(&self.conn)
    }

    pub fn upsert_media_dims(&mut self, rows: &[MediaDimsRow]) -> Result<()> {
        upsert_media_dims(&mut self.conn, rows)
    }

    pub fn delete_media_meta(&self, rel_path: &str) -> Result<()> {
        delete_media_meta(&self.conn, rel_path)
    }

    // -------------------------------------------------------------------------
    // Unified Tag & Group Tree CRUD
    // -------------------------------------------------------------------------

    pub fn list_tags(&self) -> Vec<TagRecord> {
        let mut out: Vec<TagRecord> = self
            .state
            .tags
            .values()
            .filter(|t| !t.deleted)
            .map(|t| TagRecord {
                id: t.id,
                parent_id: self.state.effective_parent.get(&t.id).copied().flatten(),
                is_group: t.is_group,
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
            .filter(|t| !t.deleted)
            .ok_or(TaggyError::TagNotFound(tag_id))?;
        Ok(TagRecord {
            id: t.id,
            parent_id: self.state.effective_parent.get(&t.id).copied().flatten(),
            is_group: t.is_group,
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

    pub fn semantic_parent_tag(&self, tag_id: TagId) -> Option<TagId> {
        let t = self.state.tags.get(&tag_id).filter(|t| !t.deleted)?;
        if t.is_group {
            let eff = self.state.effective_parent.get(&tag_id).copied().flatten();
            self.state.semantic_parent_for_parent(eff)
        } else {
            self.state.semantic_parent.get(&tag_id).copied().flatten()
        }
    }

    fn ensure_no_tag_collision(
        &self,
        semantic_parent: Option<TagId>,
        name: &str,
        exclude: &HashSet<TagId>,
    ) -> Result<()> {
        let lower = name.to_lowercase();
        let conflict = self.state.tags.values().any(|t| {
            !t.deleted
                && !t.is_group
                && !exclude.contains(&t.id)
                && self.state.semantic_parent.get(&t.id).copied().flatten() == semantic_parent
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

    fn ensure_no_group_collision(
        &self,
        parent_id: Option<TagId>,
        name: &str,
        exclude: &HashSet<TagId>,
    ) -> Result<()> {
        let lower = name.to_lowercase();
        let conflict = self.state.tags.values().any(|t| {
            !t.deleted
                && t.is_group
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

    /// Collect active non-group tags whose semantic parent is immediately determined by
    /// `root_group_id` (descends only through child groups, stops at non-group tags).
    fn direct_semantic_tags_in_group(&self, root_group_id: TagId) -> Vec<TagId> {
        let mut out = Vec::new();
        let mut stack = vec![root_group_id];
        let mut seen = HashSet::new();
        while let Some(gid) = stack.pop() {
            if !seen.insert(gid) {
                continue;
            }
            for t in self.state.tags.values() {
                if t.deleted {
                    continue;
                }
                if self.state.effective_parent.get(&t.id).copied().flatten() == Some(gid) {
                    if t.is_group {
                        stack.push(t.id);
                    } else {
                        out.push(t.id);
                    }
                }
            }
        }
        out
    }

    fn siblings_of(&self, parent_id: Option<TagId>, exclude: Option<TagId>) -> Vec<(TagId, i64)> {
        let mut items: Vec<(i64, String, TagId)> = self
            .state
            .tags
            .values()
            .filter(|t| {
                !t.deleted
                    && exclude != Some(t.id)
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
        items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
        items.into_iter().map(|(order, _, id)| (id, order)).collect()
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
        let name = validate_tag_name(name)?;
        if let Some(pid) = parent_id {
            self.get_tag(pid)?;
        }
        let sem_parent = self.state.semantic_parent_for_parent(parent_id);
        self.ensure_no_tag_collision(sem_parent, &name, &HashSet::new())?;

        let sort_order = self.next_sort_order(parent_id);
        let tag_id = TagId::new_v7();
        let op = self.make_op(OpKind::CreateTag {
            tag_id,
            parent_id,
            is_group: false,
            name,
            color,
            sort_order,
        });
        self.commit_ops(&[op])?;
        Ok(tag_id)
    }

    pub fn create_group(&mut self, parent_id: Option<TagId>, name: &str) -> Result<TagId> {
        let name = validate_tag_group_name(name)?;
        if let Some(pid) = parent_id {
            self.get_tag(pid)?;
        }
        self.ensure_no_group_collision(parent_id, &name, &HashSet::new())?;

        let sort_order = self.next_sort_order(parent_id);
        let tag_id = TagId::new_v7();
        let op = self.make_op(OpKind::CreateTag {
            tag_id,
            parent_id,
            is_group: true,
            name,
            color: None,
            sort_order,
        });
        self.commit_ops(&[op])?;
        Ok(tag_id)
    }

    pub fn resolve_tag_path(&self, path: &str) -> Result<Option<TagId>> {
        let segments = split_tag_path(path)?;
        let mut sem_parent: Option<TagId> = None;
        for seg in segments {
            let lower = seg.to_lowercase();
            let found = self.state.tags.values().find(|t| {
                !t.deleted
                    && !t.is_group
                    && self.state.semantic_parent.get(&t.id).copied().flatten() == sem_parent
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
            sem_parent = Some(tag.id);
        }
        Ok(sem_parent)
    }

    pub fn find_tags_by_leaf_name(&self, name: &str) -> Vec<TagId> {
        let lower = name.to_lowercase();
        let mut out: Vec<TagId> = self
            .state
            .tags
            .values()
            .filter(|t| {
                !t.deleted
                    && !t.is_group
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

    pub fn ensure_tag_path(&mut self, path: &str) -> Result<TagId> {
        self.ensure_tag_path_under(None, path)
    }

    /// Ensure a tag path relative to `parent_id` (which may be a tag or a group).
    /// Missing first segment is created directly under `parent_id`; subsequent segments
    /// are created under the preceding tag.
    pub fn ensure_tag_path_under(&mut self, parent_id: Option<TagId>, path: &str) -> Result<TagId> {
        if let Some(pid) = parent_id {
            self.get_tag(pid)?;
        }
        let segments = split_tag_path(path)?;
        let mut sem_parent = self.state.semantic_parent_for_parent(parent_id);
        let mut create_parent = parent_id;

        for seg in segments {
            let lower = seg.to_lowercase();
            let existing = self.state.tags.values().find(|t| {
                !t.deleted
                    && !t.is_group
                    && self.state.semantic_parent.get(&t.id).copied().flatten() == sem_parent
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
                None => self.create_tag(create_parent, &seg, None)?,
            };
            sem_parent = Some(id);
            create_parent = Some(id);
        }
        Ok(sem_parent.unwrap())
    }

    pub fn tag_full_path(&self, tag_id: TagId) -> Result<String> {
        self.state
            .tag_paths
            .get(&tag_id)
            .cloned()
            .ok_or(TaggyError::TagNotFound(tag_id))
    }

    pub fn rename_tag(&mut self, tag_id: TagId, new_name: &str) -> Result<()> {
        let current = self.get_tag(tag_id)?;
        let name = if current.is_group {
            validate_tag_group_name(new_name)?
        } else {
            validate_tag_name(new_name)?
        };
        let mut excl = HashSet::new();
        excl.insert(tag_id);
        if current.is_group {
            self.ensure_no_group_collision(current.parent_id, &name, &excl)?;
        } else {
            let sem_parent = self.state.semantic_parent.get(&tag_id).copied().flatten();
            self.ensure_no_tag_collision(sem_parent, &name, &excl)?;
        }
        let op = self.make_op(OpKind::RenameTag { tag_id, name });
        self.commit_ops(&[op])
    }

    pub fn recolor_tag(&mut self, tag_id: TagId, color: Option<String>) -> Result<()> {
        self.get_tag(tag_id)?;
        let op = self.make_op(OpKind::RecolorTag { tag_id, color });
        self.commit_ops(&[op])
    }

    pub fn move_tag(&mut self, tag_id: TagId, new_parent_id: Option<TagId>) -> Result<()> {
        let current = self.get_tag(tag_id)?;
        if current.parent_id == new_parent_id {
            return Ok(());
        }
        self.reorder_tag(tag_id, new_parent_id, None, None)
    }

    /// Reorder (and optionally reparent) any tag or group within the unified tree.
    pub fn reorder_tag(
        &mut self,
        tag_id: TagId,
        new_parent_id: Option<TagId>,
        before: Option<TagId>,
        after: Option<TagId>,
    ) -> Result<()> {
        let current = self.get_tag(tag_id)?;
        let reparenting = current.parent_id != new_parent_id;
        if reparenting {
            if let Some(pid) = new_parent_id {
                self.get_tag(pid)?;
                if self.state.is_tree_ancestor_or_self(tag_id, pid) {
                    return Err(TaggyError::CycleDetected);
                }
            }
            if current.is_group {
                let mut excl = HashSet::new();
                excl.insert(tag_id);
                self.ensure_no_group_collision(new_parent_id, &current.name, &excl)?;

                let old_sem = self.state.semantic_parent_for_parent(current.parent_id);
                let new_sem = self.state.semantic_parent_for_parent(new_parent_id);
                if old_sem != new_sem {
                    let moved_tags = self.direct_semantic_tags_in_group(tag_id);
                    let moved_set: HashSet<TagId> = moved_tags.iter().copied().collect();
                    for mt in moved_tags {
                        let mt_name = self
                            .state
                            .resolved_names
                            .get(&mt)
                            .cloned()
                            .unwrap_or_default();
                        self.ensure_no_tag_collision(new_sem, &mt_name, &moved_set)?;
                    }
                }
            } else {
                let new_sem = self.state.semantic_parent_for_parent(new_parent_id);
                let mut excl = HashSet::new();
                excl.insert(tag_id);
                self.ensure_no_tag_collision(new_sem, &current.name, &excl)?;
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

        let mut ops = Vec::new();
        if reparenting {
            ops.push(self.make_op(OpKind::MoveTag {
                tag_id,
                new_parent_id,
            }));
        }
        for (id, sort_order) in reorders {
            ops.push(self.make_op(OpKind::ReorderTag {
                tag_id: id,
                sort_order,
            }));
        }
        self.commit_ops(&ops)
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
        let current = self.get_tag(tag_id)?;
        let mut ops = Vec::new();
        let mut deleted_entries = Vec::new();

        match mode {
            DeleteTagMode::PromoteChildren => {
                let children: Vec<TagId> = self
                    .state
                    .tags
                    .values()
                    .filter(|t| {
                        !t.deleted
                            && self.state.effective_parent.get(&t.id).copied().flatten()
                                == Some(tag_id)
                    })
                    .map(|t| t.id)
                    .collect();
                let child_set: HashSet<TagId> = children.iter().copied().collect();
                let promoted_sem = self.state.semantic_parent_for_parent(current.parent_id);

                for &cid in &children {
                    let ct = &self.state.tags[&cid];
                    let cname = self.state.resolved_names.get(&cid).unwrap_or(&ct.name);
                    if ct.is_group {
                        self.ensure_no_group_collision(current.parent_id, cname, &child_set)?;
                    } else {
                        self.ensure_no_tag_collision(promoted_sem, cname, &child_set)?;
                    }
                }

                ops.push(self.make_op(OpKind::DeleteTag { tag_id, mode }));

                if !current.is_group {
                    deleted_entries.extend(
                        self.state
                            .explicit_tags
                            .iter()
                            .filter_map(|(&eid, tags)| {
                                (tags.len() == 1 && tags[0] == tag_id).then_some(eid)
                            }),
                    );
                }
            }
            DeleteTagMode::Cascade => {
                let mut desc_tags: HashSet<TagId> = HashSet::new();
                let mut stack = vec![tag_id];
                let mut seen = HashSet::new();
                while let Some(cur) = stack.pop() {
                    if !seen.insert(cur) {
                        continue;
                    }
                    if let Some(t) = self.state.tags.get(&cur)
                        && !t.deleted
                        && !t.is_group
                    {
                        desc_tags.insert(cur);
                    }
                    for t in self.state.tags.values() {
                        if !t.deleted
                            && self.state.effective_parent.get(&t.id).copied().flatten()
                                == Some(cur)
                        {
                            stack.push(t.id);
                        }
                    }
                }

                ops.push(self.make_op(OpKind::DeleteTag { tag_id, mode }));

                if !desc_tags.is_empty() {
                    deleted_entries.extend(
                        self.state
                            .explicit_tags
                            .iter()
                            .filter_map(|(&eid, tags)| {
                                (!tags.is_empty() && tags.iter().all(|t| desc_tags.contains(t)))
                                    .then_some(eid)
                            }),
                    );
                }
            }
        }

        for &eid in &deleted_entries {
            ops.push(self.make_op(OpKind::DeleteEntry { entry_id: eid }));
            let _ = delete_local_file_id(&self.conn, eid);
        }
        self.commit_ops(&ops)
    }

    pub fn merge_tags(&mut self, source: TagId, target: TagId) -> Result<()> {
        if source == target {
            return Ok(());
        }
        let src = self.get_tag(source)?;
        let tgt = self.get_tag(target)?;
        if src.is_group {
            return Err(TaggyError::CannotTagGroup(source));
        }
        if tgt.is_group {
            return Err(TaggyError::CannotTagGroup(target));
        }
        if self.state.is_tree_ancestor_or_self(source, target) {
            return Err(TaggyError::CycleDetected);
        }

        let children: Vec<TagId> = self
            .state
            .tags
            .values()
            .filter(|t| {
                !t.deleted
                    && self.state.effective_parent.get(&t.id).copied().flatten() == Some(source)
            })
            .map(|t| t.id)
            .collect();
        let child_set: HashSet<TagId> = children.iter().copied().collect();
        for &cid in &children {
            let ct = &self.state.tags[&cid];
            let cname = self.state.resolved_names.get(&cid).unwrap_or(&ct.name);
            if ct.is_group {
                self.ensure_no_group_collision(Some(target), cname, &child_set)?;
                let moved_tags = self.direct_semantic_tags_in_group(cid);
                let moved_set: HashSet<TagId> = moved_tags.iter().copied().collect();
                for mt in moved_tags {
                    let mt_name = self
                        .state
                        .resolved_names
                        .get(&mt)
                        .cloned()
                        .unwrap_or_default();
                    self.ensure_no_tag_collision(Some(target), &mt_name, &moved_set)?;
                }
            } else {
                self.ensure_no_tag_collision(Some(target), cname, &child_set)?;
            }
        }

        let entries: Vec<EntryId> = self
            .state
            .explicit_tags
            .iter()
            .filter_map(|(&eid, tags)| tags.contains(&source).then_some(eid))
            .collect();

        let mut ops = Vec::new();
        for cid in children {
            ops.push(self.make_op(OpKind::MoveTag {
                tag_id: cid,
                new_parent_id: Some(target),
            }));
        }
        for eid in entries {
            ops.push(self.make_op(OpKind::TagEntry {
                entry_id: eid,
                tag_id: target,
            }));
            ops.push(self.make_op(OpKind::UntagEntry {
                entry_id: eid,
                tag_id: source,
            }));
        }
        ops.push(self.make_op(OpKind::DeleteTag {
            tag_id: source,
            mode: DeleteTagMode::PromoteChildren,
        }));
        self.commit_ops(&ops)
    }

    pub fn tag_counts(&self) -> &HashMap<TagId, TagCounts> {
        &self.state.tag_counts
    }

    pub fn tag_closure_ancestors(&self) -> &HashMap<TagId, HashSet<TagId>> {
        &self.state.ancestors
    }

    // -------------------------------------------------------------------------
    // Entries & Canonical Antichain Tagging
    // -------------------------------------------------------------------------

    pub fn entry_needs_fingerprint(&self, entry_id: EntryId) -> bool {
        let Some(e) = self.state.entries.get(&entry_id).filter(|e| !e.deleted) else {
            return false;
        };
        match e.kind {
            EntryKind::File => {
                e.quick_hash.is_none()
                    || (e
                        .size
                        .is_some_and(|s| s <= self.config.eager_hash_max_bytes)
                        && e.content_hash.is_none())
            }
            EntryKind::Dir => e.dir_sig.is_none(),
        }
    }

    /// Tag an entry using Canonical Antichain semantics.
    pub fn tag_entry(&mut self, entry_id: EntryId, tag_id: TagId) -> Result<()> {
        let tag = self.get_tag(tag_id)?;
        if tag.is_group {
            return Err(TaggyError::CannotTagGroup(tag_id));
        }
        if !self
            .state
            .entries
            .get(&entry_id)
            .is_some_and(|e| !e.deleted)
        {
            return Err(TaggyError::EntryNotFound(entry_id));
        }

        // Check if entry already holds tag_id or any descendant (no-op to avoid downgrading).
        let covered = self.state.active_entry_tags(entry_id).iter().any(|et| {
            self.state
                .ancestors
                .get(et)
                .is_some_and(|ancs| ancs.contains(&tag_id))
        });
        if covered {
            return Ok(());
        }

        let mut ops = Vec::new();
        if let Some(ancs) = self.state.ancestors.get(&tag_id) {
            let to_remove: Vec<TagId> = self
                .state
                .active_entry_tags(entry_id)
                .iter()
                .copied()
                .filter(|et| *et != tag_id && ancs.contains(et))
                .collect();
            for anc in to_remove {
                ops.push(self.make_op(OpKind::UntagEntry {
                    entry_id,
                    tag_id: anc,
                }));
            }
        }
        ops.push(self.make_op(OpKind::TagEntry { entry_id, tag_id }));
        self.commit_ops(&ops)
    }

    /// Tag a path on disk directly, creating an entry in oplog only when tagged.
    pub fn tag_path(&mut self, rel_path: &str, kind: EntryKind, tag_id: TagId) -> Result<EntryId> {
        let tag = self.get_tag(tag_id)?;
        if tag.is_group {
            return Err(TaggyError::CannotTagGroup(tag_id));
        }
        let norm = normalize_rel_str(rel_path)?;
        let abs = join_rel_path(&self.root, &norm);
        if let Ok(meta) = std::fs::symlink_metadata(&abs)
            && meta.file_type().is_symlink()
        {
            return Err(TaggyError::InvalidPath(format!(
                "symlinks are not supported: {norm}"
            )));
        }

        if let Some(&existing_id) = self.state.present_path_to_entry.get(&norm) {
            self.tag_entry(existing_id, tag_id)?;
            return Ok(existing_id);
        }

        const SYNC_FULL_HASH_MAX_BYTES: u64 = 1024 * 1024;
        let mut size = None;
        let mut mtime_ms = None;
        let mut quick_hash = None;
        let mut content_hash = None;
        let mut dir_sig = None;
        let mut os_file_id = None;

        if let Ok(meta) = std::fs::symlink_metadata(&abs)
            && !meta.file_type().is_symlink()
        {
            if kind == EntryKind::File {
                size = Some(meta.len());
            }
            mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64);
            os_file_id = OsFileId::from_path(&abs).ok();
            match kind {
                EntryKind::File => {
                    let actual_size = meta.len();
                    quick_hash = compute_quick_hash(&abs).ok();
                    if actual_size <= self.config.eager_hash_max_bytes
                        && actual_size <= SYNC_FULL_HASH_MAX_BYTES
                    {
                        content_hash = compute_full_hash(&abs).ok();
                    }
                }
                EntryKind::Dir => {
                    dir_sig = DirSignature::from_dir(&abs, &self.config)
                        .ok()
                        .and_then(|s| s.to_json().ok());
                }
            }
        }

        let entry_id = EntryId::new_v7();
        let ops = vec![
            self.make_op(OpKind::UpsertEntry {
                entry_id,
                entry_kind: kind,
                rel_path: norm,
                size,
                mtime_ms,
                quick_hash,
                content_hash,
                dir_sig,
            }),
            self.make_op(OpKind::TagEntry { entry_id, tag_id }),
        ];
        self.commit_ops(&ops)?;
        if let Some(fid) = os_file_id {
            let _ = set_local_file_id(&self.conn, entry_id, &fid, current_wall_ms() as i64);
        }
        Ok(entry_id)
    }

    pub fn untag_entry(&mut self, entry_id: EntryId, tag_id: TagId) -> Result<()> {
        let mut ops = vec![self.make_op(OpKind::UntagEntry { entry_id, tag_id })];
        let remaining = self
            .state
            .active_entry_tags(entry_id)
            .iter()
            .filter(|&&t| t != tag_id)
            .count();
        if remaining == 0 {
            ops.push(self.make_op(OpKind::DeleteEntry { entry_id }));
            let _ = delete_local_file_id(&self.conn, entry_id);
        }
        self.commit_ops(&ops)
    }

    /// Replace an explicit child tag on an entry with its semantic parent tag (skipping groups).
    /// If there is no semantic parent tag and no other tags remain, deletes the entry.
    pub fn promote_entry_tag_to_parent(&mut self, entry_id: EntryId, tag_id: TagId) -> Result<()> {
        self.get_tag(tag_id)?;
        let parent_id = self.state.semantic_parent.get(&tag_id).copied().flatten();
        let mut ops = vec![self.make_op(OpKind::UntagEntry { entry_id, tag_id })];

        if let Some(pid) = parent_id {
            let covered = self
                .state
                .active_entry_tags(entry_id)
                .iter()
                .any(|et| {
                    *et != tag_id
                        && self
                            .state
                            .ancestors
                            .get(et)
                            .is_some_and(|ancs| ancs.contains(&pid))
                });
            if !covered {
                ops.push(self.make_op(OpKind::TagEntry {
                    entry_id,
                    tag_id: pid,
                }));
            }
        } else {
            let remaining = self
                .state
                .active_entry_tags(entry_id)
                .iter()
                .filter(|&&t| t != tag_id)
                .count();
            if remaining == 0 {
                ops.push(self.make_op(OpKind::DeleteEntry { entry_id }));
                let _ = delete_local_file_id(&self.conn, entry_id);
            }
        }
        self.commit_ops(&ops)
    }

    pub fn entry_explicit_tags(&self, entry_id: EntryId) -> Vec<TagId> {
        self.state.active_entry_tags(entry_id).to_vec()
    }

    pub fn entry_effective_tags(&self, entry_id: EntryId) -> HashSet<TagId> {
        let mut out = HashSet::new();
        for tid in self.state.active_entry_tags(entry_id) {
            if let Some(ancs) = self.state.ancestors.get(tid) {
                out.extend(ancs.iter().copied());
            }
        }
        out
    }

    // -------------------------------------------------------------------------
    // Lazy Directory Browsing & Path-Based Operations
    // -------------------------------------------------------------------------

    /// Single-level `read_dir` on `dir_rel` (or workspace root when `None`),
    /// merged with tags for any managed entries directly inside that directory.
    pub fn read_dir_merged(
        &self,
        dir_rel: Option<&str>,
        sort: SortOrder,
    ) -> Result<Vec<BrowseItem>> {
        let norm_dir = match dir_rel.filter(|d| !d.trim().is_empty()) {
            Some(d) => Some(normalize_rel_str(d)?),
            None => None,
        };
        let abs_dir = match &norm_dir {
            Some(d) => join_rel_path(&self.root, d),
            None => self.root.clone(),
        };

        let mut managed_here: HashMap<String, BrowseItem> = HashMap::new();
        for e in self.state.entries.values() {
            if e.deleted {
                continue;
            }
            if rel_parent(&e.rel_path) == norm_dir.as_deref() {
                let status = self
                    .state
                    .entry_status(e.id)
                    .unwrap_or(EntryStatus::Missing);
                managed_here.insert(
                    e.rel_path.clone(),
                    BrowseItem {
                        entry_id: Some(e.id),
                        kind: e.kind,
                        rel_path: e.rel_path.clone(),
                        size: e.size,
                        mtime_ms: e.mtime_ms,
                        status,
                        explicit_tags: self.state.active_entry_tags(e.id).to_vec(),
                    },
                );
            }
        }

        let mut items = Vec::new();
        if abs_dir.is_dir() {
            for entry in std::fs::read_dir(&abs_dir)? {
                let Ok(entry) = entry else { continue };
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if name == TAGGY_DIR || self.config.should_ignore_name(&name) {
                    continue;
                }
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if ft.is_symlink() {
                    continue;
                }
                let kind = if ft.is_dir() {
                    if is_nested_workspace_dir(&self.root, &path) {
                        continue;
                    }
                    EntryKind::Dir
                } else if ft.is_file() {
                    EntryKind::File
                } else {
                    continue;
                };
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                let Ok(rel_path) = normalize_rel_path(&self.root, &path) else {
                    continue;
                };
                let size = if kind == EntryKind::File {
                    Some(meta.len())
                } else {
                    None
                };
                let mtime_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64);

                if let Some(mut bi) = managed_here.remove(&rel_path) {
                    bi.kind = kind;
                    bi.size = size;
                    bi.mtime_ms = mtime_ms;
                    bi.status = EntryStatus::Present;
                    items.push(bi);
                } else {
                    items.push(BrowseItem {
                        entry_id: None,
                        kind,
                        rel_path,
                        size,
                        mtime_ms,
                        status: EntryStatus::Present,
                        explicit_tags: Vec::new(),
                    });
                }
            }
        }

        for (_, bi) in managed_here {
            if bi.status == EntryStatus::Missing {
                items.push(bi);
            }
        }

        sort_browse_items(&mut items, sort);
        Ok(items)
    }

    pub fn list_child_dirs(&self, parent_rel: Option<&str>) -> Result<Vec<String>> {
        let norm_parent = match parent_rel.filter(|d| !d.trim().is_empty()) {
            Some(d) => Some(normalize_rel_str(d)?),
            None => None,
        };
        let abs = match &norm_parent {
            Some(d) => join_rel_path(&self.root, d),
            None => self.root.clone(),
        };
        let mut out = Vec::new();
        if !abs.is_dir() {
            return Ok(out);
        }
        for entry in std::fs::read_dir(&abs)? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == TAGGY_DIR || self.config.should_ignore_name(&name) {
                continue;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if !ft.is_dir() || is_nested_workspace_dir(&self.root, &path) {
                continue;
            }
            if let Ok(rel) = normalize_rel_path(&self.root, &path) {
                out.push(rel);
            }
        }
        out.sort_by_key(|a| a.to_lowercase());
        Ok(out)
    }

    pub fn rename_path(&mut self, rel_path: &str, new_name: &str) -> Result<String> {
        let old_rel = normalize_rel_str(rel_path)?;
        let seg = new_name.trim();
        if seg.is_empty() || seg.contains('/') || seg.contains('\\') || seg == "." || seg == ".." {
            return Err(TaggyError::InvalidPath(format!("invalid name: {new_name}")));
        }
        let new_rel = match rel_parent(&old_rel) {
            Some(parent) => normalize_rel_str(&format!("{parent}/{seg}"))?,
            None => normalize_rel_str(seg)?,
        };
        self.move_path_internal(&old_rel, &new_rel)?;
        Ok(new_rel)
    }

    pub fn move_path(&mut self, rel_path: &str, dest_dir_rel: Option<&str>) -> Result<String> {
        let old_rel = normalize_rel_str(rel_path)?;
        let name = rel_name(&old_rel);
        let new_rel = match dest_dir_rel.filter(|p| !p.trim().is_empty()) {
            Some(dest) => normalize_rel_str(&format!("{dest}/{name}"))?,
            None => normalize_rel_str(name)?,
        };
        self.move_path_internal(&old_rel, &new_rel)?;
        Ok(new_rel)
    }

    fn move_path_internal(&mut self, old_rel: &str, new_rel: &str) -> Result<()> {
        if old_rel == new_rel {
            return Ok(());
        }
        let old_abs = join_rel_path(&self.root, old_rel);
        let new_abs = join_rel_path(&self.root, new_rel);
        let is_case_only_rename = old_rel.eq_ignore_ascii_case(new_rel);
        if !is_case_only_rename && std::fs::symlink_metadata(&new_abs).is_ok() {
            return Err(TaggyError::InvalidPath(format!("target exists: {new_rel}")));
        }
        if let Some(parent) = new_abs.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(&old_abs, &new_abs)?;
        let _ = rename_media_meta(&self.conn, old_rel, new_rel);

        let prefix = format!("{old_rel}/");
        let to_update: Vec<(EntryId, String)> = self
            .state
            .present_path_to_entry
            .iter()
            .filter_map(|(rel, &eid)| {
                if rel == old_rel {
                    Some((eid, new_rel.to_string()))
                } else {
                    rel.strip_prefix(&prefix)
                        .map(|suffix| (eid, format!("{new_rel}/{suffix}")))
                }
            })
            .collect();
        if to_update.is_empty() {
            return Ok(());
        }
        let ops: Vec<Op> = to_update
            .into_iter()
            .map(|(entry_id, rel_path)| self.make_op(OpKind::MoveEntry { entry_id, rel_path }))
            .collect();
        self.commit_ops(&ops)
    }

    /// Return deduplicated parent AND ancestor directories (up to workspace root) for all
    /// present managed entries, sorted shallow-first so external ancestor renames are caught.
    pub fn managed_watch_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: HashSet<PathBuf> = HashSet::new();
        for rel in self.state.present_path_to_entry.keys() {
            let mut cur = rel_parent(rel);
            while let Some(p) = cur {
                let abs = join_rel_path(&self.root, p);
                if abs.is_dir() && !dirs.insert(abs) {
                    break;
                }
                cur = rel_parent(p);
            }
        }
        let mut out: Vec<PathBuf> = dirs.into_iter().collect();
        out.sort_by_key(|p| (p.components().count(), p.as_os_str().len()));
        out
    }

    /// Lookup map of `rel_path -> (EntryId, explicit_tags)` for all managed present entries.
    pub fn explicit_tags_by_path(&self) -> HashMap<String, (EntryId, Vec<TagId>)> {
        self.state
            .present_path_to_entry
            .iter()
            .map(|(rel, &eid)| (rel.clone(), (eid, self.state.active_entry_tags(eid).to_vec())))
            .collect()
    }
}

pub fn sort_browse_items(items: &mut [BrowseItem], sort: SortOrder) {
    match sort {
        SortOrder::NameAsc => items.sort_by(|a, b| {
            (a.kind == EntryKind::File, a.rel_path.to_lowercase())
                .cmp(&(b.kind == EntryKind::File, b.rel_path.to_lowercase()))
        }),
        SortOrder::NameDesc => items.sort_by(|a, b| {
            (
                a.kind == EntryKind::File,
                std::cmp::Reverse(a.rel_path.to_lowercase()),
            )
                .cmp(&(
                    b.kind == EntryKind::File,
                    std::cmp::Reverse(b.rel_path.to_lowercase()),
                ))
        }),
        SortOrder::SizeDesc => items.sort_by(|a, b| {
            (
                std::cmp::Reverse(a.size.unwrap_or(0)),
                a.rel_path.to_lowercase(),
            )
                .cmp(&(
                    std::cmp::Reverse(b.size.unwrap_or(0)),
                    b.rel_path.to_lowercase(),
                ))
        }),
        SortOrder::ModifiedDesc => items.sort_by(|a, b| {
            (
                std::cmp::Reverse(a.mtime_ms.unwrap_or(0)),
                a.rel_path.to_lowercase(),
            )
                .cmp(&(
                    std::cmp::Reverse(b.mtime_ms.unwrap_or(0)),
                    b.rel_path.to_lowercase(),
                ))
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn multi_root_and_cross_level_duplicate_names() {
        let dir = tempdir().unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let foo = ws.create_tag(None, "foo", None).unwrap();
        let bar = ws.create_tag(None, "bar", None).unwrap();
        let foo_bar = ws.create_tag(Some(foo), "bar", None).unwrap();
        let bar_foo = ws.create_tag(Some(bar), "foo", None).unwrap();

        assert_ne!(foo_bar, bar_foo);
        assert_eq!(ws.tag_full_path(foo_bar).unwrap(), "foo/bar");
        assert_eq!(ws.tag_full_path(bar_foo).unwrap(), "bar/foo");
        assert_eq!(ws.resolve_tag_path("foo/bar").unwrap(), Some(foo_bar));
        assert_eq!(ws.resolve_tag_path("bar/foo").unwrap(), Some(bar_foo));
        assert!(matches!(
            ws.create_tag(None, "FOO", None),
            Err(TaggyError::DuplicateTagName(_))
        ));
    }

    #[test]
    fn antichain_semantics_and_promote_to_parent() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.wav"), b"audio").unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let foo = ws.ensure_tag_path("foo").unwrap();
        let bar = ws.ensure_tag_path("foo/bar").unwrap();
        let e = ws.tag_path("a.wav", EntryKind::File, foo).unwrap();
        assert_eq!(ws.entry_explicit_tags(e), vec![foo]);

        // Tag foo/bar -> replaces foo with foo/bar
        ws.tag_entry(e, bar).unwrap();
        assert_eq!(ws.entry_explicit_tags(e), vec![bar]);
        assert!(ws.entry_effective_tags(e).contains(&foo));
        assert!(ws.entry_effective_tags(e).contains(&bar));

        // Tag foo again -> no-op (never downgrades)
        ws.tag_entry(e, foo).unwrap();
        assert_eq!(ws.entry_explicit_tags(e), vec![bar]);

        // Counts: foo has subtree=1, direct=0; bar has subtree=1, direct=1
        assert_eq!(ws.tag_counts()[&foo], TagCounts { subtree: 1, direct: 0 });
        assert_eq!(ws.tag_counts()[&bar], TagCounts { subtree: 1, direct: 1 });

        // Promote back to parent -> [foo]
        ws.promote_entry_tag_to_parent(e, bar).unwrap();
        assert_eq!(ws.entry_explicit_tags(e), vec![foo]);
        assert_eq!(ws.tag_counts()[&foo], TagCounts { subtree: 1, direct: 1 });
        assert_eq!(ws.tag_counts()[&bar], TagCounts { subtree: 0, direct: 0 });

        // Promoting root tag when it's the last tag removes entry (no zombie!)
        ws.promote_entry_tag_to_parent(e, foo).unwrap();
        assert!(ws.state().present_path_to_entry.is_empty());
        assert!(ws.state().entries.values().all(|en| en.deleted));
    }

    #[test]
    fn move_tag_rejects_cycles_and_recanonicalizes() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("track.wav"), b"audio").unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let a = ws.ensure_tag_path("a").unwrap();
        let a1 = ws.ensure_tag_path("a/1").unwrap();
        let b = ws.ensure_tag_path("b").unwrap();

        assert!(matches!(ws.move_tag(a, Some(a1)), Err(TaggyError::CycleDetected)));

        let e = ws.tag_path("track.wav", EntryKind::File, a).unwrap();
        ws.tag_entry(e, b).unwrap();
        assert_eq!(ws.entry_explicit_tags(e).len(), 2);

        // Moving b under a must drop explicit a from e
        ws.move_tag(b, Some(a)).unwrap();
        assert_eq!(ws.entry_explicit_tags(e), vec![b]);
        assert_eq!(ws.tag_full_path(b).unwrap(), "a/b");
    }

    #[test]
    fn unified_groups_nested_reparent_and_delete_preserves_children() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("track.wav"), b"audio").unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();

        // Validation and duplicate rejection
        assert!(matches!(
            ws.create_group(None, "   "),
            Err(TaggyError::InvalidTagName(_))
        ));
        let g1 = ws.create_group(None, "Mood").unwrap();
        assert!(matches!(
            ws.create_group(None, "mood"),
            Err(TaggyError::DuplicateTagName(_))
        ));
        let g2 = ws.create_group(None, "Era").unwrap();
        ws.rename_tag(g2, "Decade").unwrap();

        let t_warm = ws.create_tag(Some(g1), "warm", None).unwrap();
        let t_sub = ws.ensure_tag_path_under(Some(g1), "dark/heavy").unwrap();
        let t_dark = ws.get_tag(t_sub).unwrap().parent_id.unwrap();
        assert_eq!(ws.get_tag(t_dark).unwrap().parent_id, Some(g1));
        assert_eq!(ws.tag_full_path(t_sub).unwrap(), "dark/heavy");

        // Cannot tag entry with a group
        assert!(matches!(
            ws.tag_path("track.wav", EntryKind::File, g1),
            Err(TaggyError::CannotTagGroup(_))
        ));

        let eid = ws.tag_path("track.wav", EntryKind::File, t_warm).unwrap();

        // Move group g1 UNDER a parent tag `music` -> updates semantic tag paths & antichains!
        let music = ws.create_tag(None, "music", None).unwrap();
        ws.tag_entry(eid, music).unwrap();
        assert_eq!(ws.entry_explicit_tags(eid).len(), 2);

        ws.move_tag(g1, Some(music)).unwrap();
        assert_eq!(ws.tag_full_path(t_warm).unwrap(), "music/warm");
        assert_eq!(ws.tag_full_path(t_sub).unwrap(), "music/dark/heavy");
        assert_eq!(ws.entry_explicit_tags(eid), vec![t_warm]);

        // Reorder and nudge within shared sibling list
        let root_names = |w: &Workspace| -> Vec<String> {
            w.list_tags()
                .into_iter()
                .filter(|t| t.parent_id.is_none())
                .map(|t| t.name)
                .collect()
        };
        assert_eq!(root_names(&ws), vec!["Decade", "music"]);
        ws.nudge_tag_order(music, -1).unwrap();
        assert_eq!(root_names(&ws), vec!["music", "Decade"]);

        // Delete group g1 with PromoteChildren -> warm & dark remain under music
        ws.delete_tag(g1, DeleteTagMode::PromoteChildren).unwrap();
        assert_eq!(ws.get_tag(t_warm).unwrap().parent_id, Some(music));
        assert_eq!(ws.tag_full_path(t_warm).unwrap(), "music/warm");
        assert_eq!(ws.entry_explicit_tags(eid), vec![t_warm]);

        // Delete music with Cascade -> removes warm, dark, heavy, and entry (no zombie!)
        ws.delete_tag(music, DeleteTagMode::Cascade).unwrap();
        assert!(ws.state().present_path_to_entry.is_empty());
        assert!(ws.state().entries.values().all(|en| en.deleted));
    }

    #[test]
    fn merge_tags_transfers_entries_children_and_enforces_antichain() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("hit.wav"), b"hit").unwrap();
        std::fs::write(dir.path().join("both.wav"), b"both").unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let sfx = ws.ensure_tag_path("sfx").unwrap();
        let sfx_dup = ws.ensure_tag_path("sfx_dup").unwrap();
        let boom = ws.create_tag(Some(sfx_dup), "boom", None).unwrap();

        let e1 = ws.tag_path("hit.wav", EntryKind::File, sfx_dup).unwrap();
        let e2 = ws.tag_path("both.wav", EntryKind::File, sfx).unwrap();
        ws.tag_entry(e2, sfx_dup).unwrap();

        ws.merge_tags(sfx_dup, sfx).unwrap();

        assert!(ws.get_tag(sfx_dup).is_err());
        assert_eq!(ws.tag_full_path(boom).unwrap(), "sfx/boom");
        assert_eq!(ws.entry_explicit_tags(e1), vec![sfx]);
        assert_eq!(ws.entry_explicit_tags(e2), vec![sfx]);
    }

    #[test]
    fn delete_local_db_rebuilds_fully_from_oplog() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.wav"), b"audio").unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let grp = ws.create_group(None, "Mood").unwrap();
        let warm = ws.create_tag(Some(grp), "warm", None).unwrap();
        let eid = ws.tag_path("a.wav", EntryKind::File, warm).unwrap();
        drop(ws);

        std::fs::remove_file(index_db_path(dir.path())).unwrap();
        let ws2 = Workspace::open(dir.path()).unwrap();
        assert!(ws2.get_tag(grp).unwrap().is_group);
        assert_eq!(ws2.get_tag(warm).unwrap().parent_id, Some(grp));
        assert_eq!(ws2.entry_explicit_tags(eid), vec![warm]);
    }
}
