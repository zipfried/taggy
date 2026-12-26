use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use rusqlite::Connection;

use crate::config::WorkspaceConfig;
use crate::db::{
    LoadDiagnostics, MAX_RECENT_TAGS, MediaMeta, MediaMetaCache, apply_domain_patch,
    current_wall_ms, delete_media_meta, get_local_file_id_row, get_media_meta, is_domain_empty,
    load_domain_state_with_diagnostics, load_media_dims_cache, load_media_meta_cache,
    load_recent_tags, open_db, prune_orphan_media_meta, query_data_version, upsert_media_dims,
    upsert_media_meta, upsert_recent_tag,
};
use crate::domain::{
    DeleteTagMode, DomainPatch, DomainState, EntryKind, EntryState, EntryStatus, MediaMetaOp,
    TagState,
};
use crate::error::{Result, TaggyError};
use crate::id::{EntryId, TagId};
use crate::migrate::{has_legacy_local_db, has_legacy_oplogs, migrate_legacy_workspace};
#[cfg(test)]
use crate::os_id::OsFileId;
use crate::path::{
    TAGGY_DIR, join_rel_path, normalize_rel_path, normalize_rel_str, rel_name, rel_parent,
    split_tag_path, validate_divider_name, validate_fs_name, validate_tag_name,
};
use crate::query::SortOrder;
use crate::undo::{MAX_UNDO_STEPS, UndoStack};
use crate::workspace_fs::{
    db_path, init_workspace, is_nested_workspace_dir, load_workspace_config, local_dir, lock_path,
};

pub type MediaDimsCache = HashMap<String, (u64, i64, Option<(u32, u32)>)>;
pub type MediaDimsRow = (String, u64, i64, Option<(u32, u32)>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagRecord {
    pub id: TagId,
    pub parent_id: Option<TagId>,
    pub is_divider: bool,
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
/// Plain disk files have `entry_id: None` and are never written to SQLite until tagged.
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
    pub(crate) conn: Connection,
    pub(crate) state: DomainState,
    pub(crate) undo: UndoStack,
    pub(crate) recent_tags: HashMap<TagId, i64>,
    pub(crate) recent_tag_seq: i64,
    pub(crate) load_diagnostics: LoadDiagnostics,
    pub(crate) last_data_version: i64,
    // Declared AFTER `conn` so SQLite closes before the advisory lock file is released.
    #[allow(dead_code)]
    lock_file: File,
}

impl Drop for Workspace {
    fn drop(&mut self) {
        // Best-effort WAL checkpoint on clean close so synced/git workspaces see a clean main DB.
        // `lock_file` is declared after `conn` so SQLite closes before the advisory lock releases.
        let _ = self.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }
}

impl Workspace {
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = dunce::canonicalize(root.as_ref())
            .map_err(|_| TaggyError::NotAWorkspace(root.as_ref().to_path_buf()))?;
        let config = load_workspace_config(&root)?;

        std::fs::create_dir_all(local_dir(&root))?;
        let lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path(&root))?;
        match lock_file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(TaggyError::WorkspaceLocked(root));
            }
            Err(TryLockError::Error(err)) => {
                return Err(TaggyError::Io(err));
            }
        }

        let sqlite_path = db_path(&root);
        let db_missing = !sqlite_path.exists();
        let mut conn = open_db(&sqlite_path)?;

        let legacy_oplogs = has_legacy_oplogs(&root);
        let import_oplogs = (db_missing || is_domain_empty(&conn)?) && legacy_oplogs;
        let import_local_db = (db_missing || import_oplogs) && has_legacy_local_db(&root);
        if import_oplogs || import_local_db {
            migrate_legacy_workspace(&root, &mut conn, import_oplogs, import_local_db)?;
        }

        let (state, load_diagnostics) = load_domain_state_with_diagnostics(&conn)?;
        if !load_diagnostics.is_clean() {
            eprintln!(
                "[taggy-core] load_domain_state encountered corrupt/coerced rows: {load_diagnostics:?}"
            );
        }
        let mut recent_tags = load_recent_tags(&conn)?;
        recent_tags.retain(|tid, _| state.tags.get(tid).is_some_and(|t| !t.is_divider));
        let recent_tag_seq = recent_tags.values().copied().max().unwrap_or(0);
        let last_data_version = query_data_version(&conn)?;
        Ok(Self {
            root,
            config,
            conn,
            state,
            undo: UndoStack::new(MAX_UNDO_STEPS),
            recent_tags,
            recent_tag_seq,
            load_diagnostics,
            last_data_version,
            lock_file,
        })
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

    pub fn update_config(&mut self, config: WorkspaceConfig) {
        self.config = config;
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    #[cfg(test)]
    pub(crate) fn conn_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    pub fn state(&self) -> &DomainState {
        &self.state
    }

    pub fn load_diagnostics(&self) -> LoadDiagnostics {
        self.load_diagnostics
    }

    pub fn recent_tags(&self) -> &HashMap<TagId, i64> {
        &self.recent_tags
    }

    /// Reload authoritative state from `.taggy/taggy.sqlite`.
    pub fn reload_state(&mut self) -> Result<()> {
        let (state, diag) = load_domain_state_with_diagnostics(&self.conn)?;
        if !diag.is_clean() {
            eprintln!("[taggy-core] load_domain_state encountered corrupt/coerced rows: {diag:?}");
        }
        self.state = state;
        self.load_diagnostics = diag;
        let mut recent_tags = load_recent_tags(&self.conn)?;
        recent_tags.retain(|tid, _| self.state.tags.get(tid).is_some_and(|t| !t.is_divider));
        let loaded_max = recent_tags.values().copied().max().unwrap_or(0);
        self.recent_tag_seq = self.recent_tag_seq.max(loaded_max);
        self.recent_tags = recent_tags;
        self.last_data_version = query_data_version(&self.conn)?;
        Ok(())
    }

    /// Check `PRAGMA data_version` and, if another connection modified SQLite externally
    /// (e.g. cloud sync), reload `DomainState` and clear the stale Undo/Redo stack.
    /// Returns `Ok(true)` if an external modification was detected and reloaded.
    pub fn sync_if_externally_modified(&mut self) -> Result<bool> {
        let cur = query_data_version(&self.conn)?;
        if cur != self.last_data_version {
            self.reload_state()?;
            self.undo.clear();
            return Ok(true);
        }
        Ok(false)
    }

    fn prune_stale_recent_tags(&mut self) {
        self.recent_tags
            .retain(|tid, _| self.state.tags.get(tid).is_some_and(|t| !t.is_divider));
    }

    fn record_recent_tag_at(&mut self, tag_id: TagId, ts: i64) {
        if !self.state.tags.get(&tag_id).is_some_and(|t| !t.is_divider) {
            return;
        }
        let effective_ts = self
            .recent_tags
            .get(&tag_id)
            .copied()
            .map_or(ts, |prev| prev.max(ts));
        self.recent_tag_seq = self.recent_tag_seq.max(effective_ts);
        self.recent_tags.insert(tag_id, effective_ts);
        if self.recent_tags.len() > MAX_RECENT_TAGS {
            let mut entries: Vec<(TagId, i64)> =
                self.recent_tags.iter().map(|(&id, &t)| (id, t)).collect();
            entries
                .sort_by(|(a_id, a_ts), (b_id, b_ts)| b_ts.cmp(a_ts).then_with(|| a_id.cmp(b_id)));
            entries.truncate(MAX_RECENT_TAGS);
            self.recent_tags = entries.into_iter().collect();
        }
        let _ = upsert_recent_tag(&mut self.conn, tag_id, effective_ts, MAX_RECENT_TAGS);
    }

    fn record_recent_tag(&mut self, tag_id: TagId) {
        let ts = current_wall_ms().max(self.recent_tag_seq + 1);
        self.record_recent_tag_at(tag_id, ts);
    }

    /// Atomically commit a user-initiated mutation to SQLite, update in-memory state,
    /// and push an entry onto the bounded Undo stack.
    pub(crate) fn commit_patch(
        &mut self,
        patch: DomainPatch,
        label: impl Into<String>,
    ) -> Result<()> {
        if patch.is_empty() {
            return Ok(());
        }
        self.sync_if_externally_modified()?;
        apply_domain_patch(&mut self.conn, &patch, true)?;
        self.state.apply_patch(&patch, true);
        self.prune_stale_recent_tags();
        self.undo.push(label, patch);
        Ok(())
    }

    /// Atomically commit a maintenance/system mutation (reconciler, fingerprint backfill,
    /// filesystem move/relink) without pushing to or clearing the Undo/Redo stack.
    pub(crate) fn commit_system_patch(&mut self, patch: DomainPatch) -> Result<()> {
        if patch.is_empty() {
            return Ok(());
        }
        self.sync_if_externally_modified()?;
        apply_domain_patch(&mut self.conn, &patch, true)?;
        self.state.apply_patch(&patch, true);
        self.prune_stale_recent_tags();
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Atomic Undo / Redo (bounded to MAX_UNDO_STEPS)
    // -------------------------------------------------------------------------

    pub fn can_undo(&self) -> bool {
        self.undo.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.undo.can_redo()
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.undo_label()
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.undo.redo_label()
    }

    pub fn undo(&mut self) -> Result<Option<String>> {
        if self.sync_if_externally_modified()? {
            return Ok(None);
        }
        let Some(entry) = self.undo.pop_undo() else {
            return Ok(None);
        };
        if let Err(err) = self.check_patch_entry_path_conflicts(&entry.patch, false) {
            self.undo.push_undo_without_clearing_redo(entry);
            return Err(err);
        }
        if let Err(err) = apply_domain_patch(&mut self.conn, &entry.patch, false) {
            self.undo.push_undo_without_clearing_redo(entry);
            return Err(err);
        }
        self.state.apply_patch(&entry.patch, false);
        self.prune_stale_recent_tags();
        let label = entry.label.clone();
        self.undo.push_redo(entry);
        Ok(Some(label))
    }

    pub fn redo(&mut self) -> Result<Option<String>> {
        if self.sync_if_externally_modified()? {
            return Ok(None);
        }
        let Some(entry) = self.undo.pop_redo() else {
            return Ok(None);
        };
        if let Err(err) = self.check_patch_entry_path_conflicts(&entry.patch, true) {
            self.undo.push_redo(entry);
            return Err(err);
        }
        if let Err(err) = apply_domain_patch(&mut self.conn, &entry.patch, true) {
            self.undo.push_redo(entry);
            return Err(err);
        }
        self.state.apply_patch(&entry.patch, true);
        self.prune_stale_recent_tags();
        let label = entry.label.clone();
        self.undo.push_undo_without_clearing_redo(entry);
        Ok(Some(label))
    }

    fn check_patch_entry_path_conflicts(&self, patch: &DomainPatch, forward: bool) -> Result<()> {
        fn rel_paths_collide(a: &str, b: &str) -> bool {
            #[cfg(any(windows, target_os = "macos"))]
            {
                a.eq_ignore_ascii_case(b)
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                a == b
            }
        }

        let effective_entry = |id: EntryId| -> Option<&EntryState> {
            if let Some((before, after)) = patch.entries.get(&id) {
                if forward {
                    after.as_ref()
                } else {
                    before.as_ref()
                }
            } else {
                self.state.entries.get(&id)
            }
        };

        let mut all_ids: HashSet<EntryId> = self.state.entries.keys().copied().collect();
        all_ids.extend(patch.entries.keys().copied());

        for (&eid, (before, after)) in &patch.entries {
            let to = if forward { after } else { before };
            let Some(target_e) = to else { continue };
            if target_e.status != EntryStatus::Present {
                continue;
            }
            for &other_id in &all_ids {
                if other_id == eid {
                    continue;
                }
                if let Some(other) = effective_entry(other_id)
                    && other.status == EntryStatus::Present
                    && rel_paths_collide(&other.rel_path, &target_e.rel_path)
                {
                    return Err(TaggyError::InvalidPath(format!(
                        "path already managed by another entry: {}",
                        other.rel_path
                    )));
                }
            }
        }
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Unified Local Media Metadata Cache (images + videos)
    // -------------------------------------------------------------------------

    pub fn load_media_meta_cache(&self) -> Result<MediaMetaCache> {
        load_media_meta_cache(&self.conn)
    }

    pub fn get_media_meta(&self, rel_path: &str) -> Result<Option<MediaMeta>> {
        get_media_meta(&self.conn, rel_path)
    }

    pub fn upsert_media_meta(&mut self, rows: &[(String, MediaMeta)]) -> Result<()> {
        upsert_media_meta(&mut self.conn, rows)
    }

    pub fn load_media_dims_cache(&self) -> Result<MediaDimsCache> {
        load_media_dims_cache(&self.conn)
    }

    pub fn upsert_media_dims(&mut self, rows: &[MediaDimsRow]) -> Result<()> {
        upsert_media_dims(&mut self.conn, rows)
    }

    pub fn delete_media_meta(&self, rel_path: &str) -> Result<()> {
        delete_media_meta(&self.conn, rel_path)
    }

    /// Remove cached `local_media_meta` rows whose `rel_path` is no longer present on disk.
    pub fn prune_orphan_media_meta(&mut self, live_paths: &HashSet<String>) -> Result<usize> {
        prune_orphan_media_meta(&mut self.conn, live_paths)
    }

    // -------------------------------------------------------------------------
    // Unified Tag & Group Tree CRUD
    // -------------------------------------------------------------------------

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

    // -------------------------------------------------------------------------
    // Entries & Canonical Antichain Tagging
    // -------------------------------------------------------------------------

    pub fn entry_needs_fingerprint(&self, entry_id: EntryId) -> bool {
        let Some(e) = self.state.entries.get(&entry_id) else {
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

    pub(crate) fn record_antichain_tag_add(
        &self,
        patch: &mut DomainPatch,
        entry_id: EntryId,
        tag_id: TagId,
    ) {
        if let Some(ancs) = self.state.ancestors.get(&tag_id) {
            let to_remove: Vec<TagId> = self
                .state
                .active_entry_tags(entry_id)
                .iter()
                .copied()
                .filter(|et| *et != tag_id && ancs.contains(et))
                .collect();
            for anc in to_remove {
                patch.record_entry_tag(&self.state, entry_id, anc, false);
            }
        }
        patch.record_entry_tag(&self.state, entry_id, tag_id, true);
    }

    pub(crate) fn is_covered_by_tag(&self, entry_id: EntryId, tag_id: TagId) -> bool {
        self.state.active_entry_tags(entry_id).iter().any(|et| {
            self.state
                .ancestors
                .get(et)
                .is_some_and(|ancs| ancs.contains(&tag_id))
        })
    }

    /// Tag an entry using Canonical Antichain semantics.
    pub fn tag_entry(&mut self, entry_id: EntryId, tag_id: TagId) -> Result<()> {
        self.sync_if_externally_modified()?;
        let tag = self.get_tag(tag_id)?;
        if tag.is_divider {
            return Err(TaggyError::CannotTagDivider(tag_id));
        }
        let Some(entry) = self.state.entries.get(&entry_id) else {
            return Err(TaggyError::EntryNotFound(entry_id));
        };
        if self.is_covered_by_tag(entry_id, tag_id) {
            self.record_recent_tag(tag_id);
            return Ok(());
        }
        let label = format!("Tag '{}' with '{}'", rel_name(&entry.rel_path), tag.name);
        let mut patch = DomainPatch::default();
        self.record_antichain_tag_add(&mut patch, entry_id, tag_id);
        self.commit_patch(patch, label)?;
        self.record_recent_tag(tag_id);
        Ok(())
    }

    /// Stat-only probe for newly tagged entries: reads `size` and `mtime_ms` via a single
    /// `symlink_metadata` call and rejects symlinks, deferring file hashing and OS file-ID
    /// probing to background fingerprinting so UI-thread tagging never blocks on disk I/O.
    fn probe_new_entry(&self, norm: &str, kind: EntryKind) -> Result<EntryState> {
        let abs = join_rel_path(&self.root, norm);
        let mut size = None;
        let mut mtime_ms = None;

        if let Ok(meta) = std::fs::symlink_metadata(&abs) {
            if meta.file_type().is_symlink() {
                return Err(TaggyError::InvalidPath(format!(
                    "symlinks are not supported: {norm}"
                )));
            }
            if kind == EntryKind::File {
                size = Some(meta.len());
            }
            mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64);
        }

        let entry_id = EntryId::new_v7();
        Ok(EntryState {
            id: entry_id,
            kind,
            rel_path: norm.to_string(),
            size,
            mtime_ms,
            quick_hash: None,
            content_hash: None,
            dir_sig: None,
            status: EntryStatus::Present,
        })
    }

    /// Tag a path on disk directly, creating an entry in SQLite only when tagged.
    pub fn tag_path(&mut self, rel_path: &str, kind: EntryKind, tag_id: TagId) -> Result<EntryId> {
        self.sync_if_externally_modified()?;
        let tag = self.get_tag(tag_id)?;
        if tag.is_divider {
            return Err(TaggyError::CannotTagDivider(tag_id));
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

        if let Some(existing_id) = self.state.find_present_entry_by_path(&norm) {
            self.tag_entry(existing_id, tag_id)?;
            return Ok(existing_id);
        }

        let entry = self.probe_new_entry(&norm, kind)?;
        let entry_id = entry.id;
        let label = format!("Tag '{}' with '{}'", rel_name(&norm), tag.name);

        let mut patch = DomainPatch::default();
        patch.record_entry(&self.state, entry_id, Some(entry));
        patch.record_entry_tag(&self.state, entry_id, tag_id, true);
        self.commit_patch(patch, label)?;
        self.record_recent_tag(tag_id);
        Ok(entry_id)
    }

    /// Atomically tag multiple paths with `tag_id` in a single SQLite transaction
    /// and a single Undo step.
    pub fn tag_paths(
        &mut self,
        items: &[(&str, EntryKind)],
        tag_id: TagId,
    ) -> Result<Vec<EntryId>> {
        self.tag_paths_multi(items, &[tag_id])
    }

    /// Atomically tag multiple paths with multiple tags in a single SQLite transaction
    /// and a single Undo step, maintaining canonical antichain semantics.
    pub fn tag_paths_multi(
        &mut self,
        items: &[(&str, EntryKind)],
        tag_ids: &[TagId],
    ) -> Result<Vec<EntryId>> {
        self.sync_if_externally_modified()?;
        let mut unique_tag_ids = Vec::with_capacity(tag_ids.len());
        let mut seen_tags = HashSet::new();
        for &tid in tag_ids {
            let tag = self.get_tag(tid)?;
            if tag.is_divider {
                return Err(TaggyError::CannotTagDivider(tid));
            }
            if seen_tags.insert(tid) {
                unique_tag_ids.push(tid);
            }
        }
        if unique_tag_ids.is_empty() || items.is_empty() {
            return Ok(Vec::new());
        }

        // Reduce `unique_tag_ids` to its canonical antichain so applying an ancestor and
        // descendant together never records the redundant ancestor.
        let minimal_tag_ids: Vec<TagId> = unique_tag_ids
            .iter()
            .copied()
            .filter(|&tid| {
                !unique_tag_ids.iter().any(|&other| {
                    other != tid
                        && self
                            .state
                            .ancestors
                            .get(&other)
                            .is_some_and(|ancs| ancs.contains(&tid))
                })
            })
            .collect();

        let mut patch = DomainPatch::default();
        let mut result_ids = Vec::with_capacity(items.len());
        let mut seen_new: HashMap<String, EntryId> = HashMap::new();
        let mut affected_entries: HashSet<EntryId> = HashSet::new();
        let mut last_affected_name = String::new();

        for &(rel_path, kind) in items {
            let norm = normalize_rel_str(rel_path)?;

            if let Some(existing_id) = self.state.find_present_entry_by_path(&norm) {
                let mut changed = false;
                for &tid in &minimal_tag_ids {
                    if !self.is_covered_by_tag(existing_id, tid) {
                        self.record_antichain_tag_add(&mut patch, existing_id, tid);
                        changed = true;
                    }
                }
                if changed {
                    affected_entries.insert(existing_id);
                    last_affected_name = rel_name(&norm).to_string();
                }
                result_ids.push(existing_id);
                continue;
            }
            #[cfg(any(windows, target_os = "macos"))]
            let seen_key = norm.to_lowercase();
            #[cfg(not(any(windows, target_os = "macos")))]
            let seen_key = norm.clone();
            if let Some(&new_id) = seen_new.get(&seen_key) {
                result_ids.push(new_id);
                continue;
            }

            let entry = self.probe_new_entry(&norm, kind)?;
            let entry_id = entry.id;
            seen_new.insert(seen_key, entry_id);
            affected_entries.insert(entry_id);
            last_affected_name = rel_name(&norm).to_string();
            patch.record_entry(&self.state, entry_id, Some(entry));
            for &tid in &minimal_tag_ids {
                patch.record_entry_tag(&self.state, entry_id, tid, true);
            }
            result_ids.push(entry_id);
        }

        if !patch.is_empty() {
            let item_count = affected_entries.len();
            let label = if minimal_tag_ids.len() == 1 {
                let tag_name = self
                    .state
                    .resolved_names
                    .get(&minimal_tag_ids[0])
                    .cloned()
                    .or_else(|| {
                        self.state
                            .tags
                            .get(&minimal_tag_ids[0])
                            .map(|t| t.name.clone())
                    })
                    .unwrap_or_else(|| "tag".to_string());
                if item_count == 1 {
                    format!("Tag '{last_affected_name}' with '{tag_name}'")
                } else {
                    format!("Tag {item_count} items with '{tag_name}'")
                }
            } else {
                let tag_count = minimal_tag_ids.len();
                if item_count == 1 {
                    format!("Tag '{last_affected_name}' with {tag_count} tags")
                } else {
                    format!("Tag {item_count} items with {tag_count} tags")
                }
            };
            self.commit_patch(patch, label)?;
        }
        for tid in unique_tag_ids {
            self.record_recent_tag(tid);
        }
        Ok(result_ids)
    }

    pub fn untag_entry(&mut self, entry_id: EntryId, tag_id: TagId) -> Result<()> {
        self.untag_entries_batch(&[entry_id], tag_id)?;
        Ok(())
    }

    /// Atomically remove `tag_id` from all given entries that directly hold it,
    /// deleting any managed entry that loses its last tag, in a single SQLite
    /// transaction and a single Undo step. Returns the number of modified entries.
    pub fn untag_entries_batch(&mut self, entry_ids: &[EntryId], tag_id: TagId) -> Result<usize> {
        self.sync_if_externally_modified()?;
        let tag_name = self
            .state
            .resolved_names
            .get(&tag_id)
            .cloned()
            .or_else(|| self.state.tags.get(&tag_id).map(|t| t.name.clone()))
            .unwrap_or_else(|| "tag".to_string());

        let mut patch = DomainPatch::default();
        let mut seen = HashSet::new();
        let mut modified = 0usize;

        for &entry_id in entry_ids {
            if !seen.insert(entry_id) || !self.state.entry_tags.contains(&(entry_id, tag_id)) {
                continue;
            }
            modified += 1;
            patch.record_entry_tag(&self.state, entry_id, tag_id, false);
            let remaining = self
                .state
                .active_entry_tags(entry_id)
                .iter()
                .filter(|&&t| t != tag_id)
                .count();
            if remaining == 0 {
                patch.record_entry(&self.state, entry_id, None);
                for &(e, t) in &self.state.entry_tags {
                    if e == entry_id {
                        patch.record_entry_tag(&self.state, e, t, false);
                    }
                }
                let old_fid = get_local_file_id_row(&self.conn, entry_id).ok().flatten();
                if old_fid.is_some() {
                    patch.record_file_id(entry_id, old_fid, None);
                }
            }
        }

        if modified == 0 {
            return Ok(0);
        }
        let label = if modified == 1 {
            format!("Untag '{tag_name}'")
        } else {
            format!("Untag '{tag_name}' from {modified} items")
        };
        self.commit_patch(patch, label)?;
        Ok(modified)
    }

    /// Replace an explicit child tag on an entry with its parent tag.
    /// If there is no parent tag and no other tags remain, deletes the entry.
    pub fn promote_entry_tag_to_parent(&mut self, entry_id: EntryId, tag_id: TagId) -> Result<()> {
        self.promote_entries_tag_batch(&[entry_id], tag_id)?;
        Ok(())
    }

    /// Atomically replace an explicit child tag with its parent tag across all
    /// given entries that directly hold it, maintaining canonical antichain semantics
    /// and deleting entries that lose their last tag, in a single SQLite transaction
    /// and a single Undo step. Returns the number of modified entries.
    pub fn promote_entries_tag_batch(
        &mut self,
        entry_ids: &[EntryId],
        tag_id: TagId,
    ) -> Result<usize> {
        self.sync_if_externally_modified()?;
        let tag = self.get_tag(tag_id)?;
        let parent_id = self.state.effective_parent.get(&tag_id).copied().flatten();
        let mut patch = DomainPatch::default();
        let mut seen = HashSet::new();
        let mut modified = 0usize;

        for &entry_id in entry_ids {
            if !seen.insert(entry_id) || !self.state.entry_tags.contains(&(entry_id, tag_id)) {
                continue;
            }
            modified += 1;
            patch.record_entry_tag(&self.state, entry_id, tag_id, false);

            if let Some(pid) = parent_id {
                let covered = self.state.active_entry_tags(entry_id).iter().any(|et| {
                    *et != tag_id
                        && self
                            .state
                            .ancestors
                            .get(et)
                            .is_some_and(|ancs| ancs.contains(&pid))
                });
                if !covered {
                    patch.record_entry_tag(&self.state, entry_id, pid, true);
                }
            } else {
                let remaining = self
                    .state
                    .active_entry_tags(entry_id)
                    .iter()
                    .filter(|&&t| t != tag_id)
                    .count();
                if remaining == 0 {
                    patch.record_entry(&self.state, entry_id, None);
                    for &(e, t) in &self.state.entry_tags {
                        if e == entry_id {
                            patch.record_entry_tag(&self.state, e, t, false);
                        }
                    }
                    let old_fid = get_local_file_id_row(&self.conn, entry_id).ok().flatten();
                    if old_fid.is_some() {
                        patch.record_file_id(entry_id, old_fid, None);
                    }
                }
            }
        }

        if modified == 0 {
            return Ok(0);
        }
        let label = match parent_id.and_then(|pid| self.state.resolved_names.get(&pid)) {
            Some(pname) if modified == 1 => format!("Promote '{}' to '{pname}'", tag.name),
            Some(pname) => format!("Promote '{}' to '{pname}' ({modified} items)", tag.name),
            None if modified == 1 => format!("Remove tag '{}'", tag.name),
            None => format!("Remove tag '{}' from {modified} items", tag.name),
        };
        self.commit_patch(patch, label)?;
        if let Some(pid) = parent_id {
            self.record_recent_tag(pid);
        }
        Ok(modified)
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

    /// Merge pre-scanned directory entries with in-memory `DomainState` tags & missing records.
    pub fn merge_dir_entries(
        &self,
        norm_dir: Option<&str>,
        raw_entries: Vec<RawDirEntry>,
        sort: SortOrder,
    ) -> Vec<BrowseItem> {
        let mut present_here: HashMap<String, BrowseItem> = HashMap::new();
        let mut missing_here: Vec<BrowseItem> = Vec::new();
        for e in self.state.entries.values() {
            if rel_parent(&e.rel_path) == norm_dir {
                let status = self
                    .state
                    .entry_status(e.id)
                    .unwrap_or(EntryStatus::Missing);
                let item = BrowseItem {
                    entry_id: Some(e.id),
                    kind: e.kind,
                    rel_path: e.rel_path.clone(),
                    size: e.size,
                    mtime_ms: e.mtime_ms,
                    status,
                    explicit_tags: self.state.active_entry_tags(e.id).to_vec(),
                };
                if status == EntryStatus::Missing {
                    missing_here.push(item);
                } else {
                    present_here.insert(e.rel_path.clone(), item);
                }
            }
        }

        let mut items = Vec::with_capacity(raw_entries.len() + missing_here.len());
        for raw in raw_entries {
            if let Some(mut bi) = present_here.remove(&raw.rel_path) {
                bi.kind = raw.kind;
                bi.size = raw.size;
                bi.mtime_ms = raw.mtime_ms;
                bi.status = EntryStatus::Present;
                items.push(bi);
            } else {
                items.push(BrowseItem {
                    entry_id: None,
                    kind: raw.kind,
                    rel_path: raw.rel_path,
                    size: raw.size,
                    mtime_ms: raw.mtime_ms,
                    status: EntryStatus::Present,
                    explicit_tags: Vec::new(),
                });
            }
        }

        items.extend(missing_here);
        sort_browse_items(&mut items, sort);
        items
    }

    /// Single-level `read_dir` on `dir_rel` (or workspace root when `None`),
    /// merged with tags for any managed entries directly inside that directory.
    pub fn read_dir_merged(
        &self,
        dir_rel: Option<&str>,
        sort: SortOrder,
    ) -> Result<Vec<BrowseItem>> {
        let (norm_dir, raw) = read_dir_raw(&self.root, &self.config, dir_rel)?;
        Ok(self.merge_dir_entries(norm_dir.as_deref(), raw, sort))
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

    /// Quickly check whether `rel_path` contains at least one visible subdirectory.
    pub fn dir_has_child_dirs(&self, rel_path: &str) -> bool {
        dir_has_child_dirs_on_disk(&self.root, &self.config, rel_path)
    }

    pub fn rename_path(&mut self, rel_path: &str, new_name: &str) -> Result<String> {
        let old_rel = normalize_rel_str(rel_path)?;
        let seg = validate_fs_name(new_name)?;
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
        self.sync_if_externally_modified()?;
        if old_rel == new_rel {
            return Ok(());
        }
        let is_descendant_self_move = {
            let prefix = format!("{old_rel}/");
            #[cfg(any(windows, target_os = "macos"))]
            {
                new_rel.len() >= prefix.len()
                    && new_rel[..prefix.len()].eq_ignore_ascii_case(&prefix)
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                new_rel.starts_with(&prefix)
            }
        };
        if is_descendant_self_move {
            return Err(TaggyError::InvalidPath(format!(
                "cannot move '{old_rel}' into its own descendant '{new_rel}'"
            )));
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

        let prefix = format!("{old_rel}/");
        let to_update: Vec<(EntryId, String, String)> = self
            .state
            .present_path_to_entry
            .iter()
            .filter_map(|(rel, &eid)| {
                if rel == old_rel {
                    Some((eid, rel.clone(), new_rel.to_string()))
                } else {
                    rel.strip_prefix(&prefix)
                        .map(|suffix| (eid, rel.clone(), format!("{new_rel}/{suffix}")))
                }
            })
            .collect();
        let mut patch = DomainPatch::default();
        patch.media_meta_ops.push(MediaMetaOp::Rename {
            old_rel: old_rel.to_string(),
            new_rel: new_rel.to_string(),
        });
        for (eid, _, rel_path) in &to_update {
            let mut updated = self.state.entries[eid].clone();
            updated.rel_path = rel_path.clone();
            updated.status = EntryStatus::Present;
            patch.record_entry(&self.state, *eid, Some(updated));
        }
        self.commit_system_patch(patch)?;
        for (eid, prev_rel, next_rel) in to_update {
            self.undo.rebase_entry_path(eid, &prev_rel, &next_rel);
        }
        Ok(())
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
            .map(|(rel, &eid)| {
                (
                    rel.clone(),
                    (eid, self.state.active_entry_tags(eid).to_vec()),
                )
            })
            .collect()
    }
}

/// Single-level filesystem entry scanned off-thread for merging into `BrowseItem`s.
#[derive(Debug, Clone)]
pub struct RawDirEntry {
    pub rel_path: String,
    pub kind: EntryKind,
    pub size: Option<u64>,
    pub mtime_ms: Option<i64>,
}

/// Read immediate non-ignored filesystem entries of `dir_rel` (or `root` when `None`)
/// off the UI thread so callers can merge them with in-memory `DomainState` without blocking.
pub fn read_dir_raw(
    root: &Path,
    config: &WorkspaceConfig,
    dir_rel: Option<&str>,
) -> Result<(Option<String>, Vec<RawDirEntry>)> {
    let norm_dir = match dir_rel.filter(|d| !d.trim().is_empty()) {
        Some(d) => Some(normalize_rel_str(d)?),
        None => None,
    };
    let abs_dir = match &norm_dir {
        Some(d) => join_rel_path(root, d),
        None => root.to_path_buf(),
    };
    let mut entries = Vec::new();
    if abs_dir.is_dir() {
        for entry in std::fs::read_dir(&abs_dir)? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == TAGGY_DIR || config.should_ignore_name(&name) {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let kind = if ft.is_dir() {
                if is_nested_workspace_dir(root, &path) {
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
            let Ok(rel_path) = normalize_rel_path(root, &path) else {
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
            entries.push(RawDirEntry {
                rel_path,
                kind,
                size,
                mtime_ms,
            });
        }
    }
    Ok((norm_dir, entries))
}

fn dir_has_child_dirs_on_disk(root: &Path, config: &WorkspaceConfig, rel_path: &str) -> bool {
    let Ok(norm) = normalize_rel_str(rel_path) else {
        return false;
    };
    let abs = join_rel_path(root, &norm);
    let Ok(rd) = std::fs::read_dir(&abs) else {
        return false;
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == TAGGY_DIR || config.should_ignore_name(&name) {
            continue;
        }
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() && !is_nested_workspace_dir(root, &entry.path()) {
            return true;
        }
    }
    false
}

/// Off-thread helper returning sorted `(child_rel_path, has_grandchild_dirs)` pairs.
pub fn list_child_dirs_with_children(
    root: &Path,
    config: &WorkspaceConfig,
    parent_rel: Option<&str>,
) -> Result<Vec<(String, bool)>> {
    let norm_parent = match parent_rel.filter(|d| !d.trim().is_empty()) {
        Some(d) => Some(normalize_rel_str(d)?),
        None => None,
    };
    let abs = match &norm_parent {
        Some(d) => join_rel_path(root, d),
        None => root.to_path_buf(),
    };
    let mut kids: Vec<String> = Vec::new();
    if !abs.is_dir() {
        return Ok(Vec::new());
    }
    for entry in std::fs::read_dir(&abs)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == TAGGY_DIR || config.should_ignore_name(&name) {
            continue;
        }
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_dir() || is_nested_workspace_dir(root, &path) {
            continue;
        }
        if let Ok(rel) = normalize_rel_path(root, &path) {
            kids.push(rel);
        }
    }
    kids.sort_by_key(|a| a.to_lowercase());
    Ok(kids
        .into_iter()
        .map(|rel| {
            let has = dir_has_child_dirs_on_disk(root, config, &rel);
            (rel, has)
        })
        .collect())
}

/// Zero-allocation case-insensitive string comparator matching `a.to_lowercase().cmp(&b.to_lowercase())`.
fn cmp_str_case_insensitive(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        return a
            .bytes()
            .map(|c| c.to_ascii_lowercase())
            .cmp(b.bytes().map(|c| c.to_ascii_lowercase()));
    }
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
}

pub fn sort_browse_items(items: &mut [BrowseItem], sort: SortOrder) {
    match sort {
        SortOrder::NameAsc => items.sort_by(|a, b| {
            (a.kind == EntryKind::File)
                .cmp(&(b.kind == EntryKind::File))
                .then_with(|| cmp_str_case_insensitive(&a.rel_path, &b.rel_path))
                .then_with(|| {
                    (a.status == EntryStatus::Missing).cmp(&(b.status == EntryStatus::Missing))
                })
                .then_with(|| a.entry_id.cmp(&b.entry_id))
        }),
        SortOrder::NameDesc => items.sort_by(|a, b| {
            (a.kind == EntryKind::File)
                .cmp(&(b.kind == EntryKind::File))
                .then_with(|| cmp_str_case_insensitive(&b.rel_path, &a.rel_path))
                .then_with(|| {
                    (a.status == EntryStatus::Missing).cmp(&(b.status == EntryStatus::Missing))
                })
                .then_with(|| a.entry_id.cmp(&b.entry_id))
        }),
        SortOrder::SizeDesc => items.sort_by(|a, b| {
            b.size
                .unwrap_or(0)
                .cmp(&a.size.unwrap_or(0))
                .then_with(|| cmp_str_case_insensitive(&a.rel_path, &b.rel_path))
                .then_with(|| {
                    (a.status == EntryStatus::Missing).cmp(&(b.status == EntryStatus::Missing))
                })
                .then_with(|| a.entry_id.cmp(&b.entry_id))
        }),
        SortOrder::ModifiedDesc => items.sort_by(|a, b| {
            b.mtime_ms
                .unwrap_or(0)
                .cmp(&a.mtime_ms.unwrap_or(0))
                .then_with(|| cmp_str_case_insensitive(&a.rel_path, &b.rel_path))
                .then_with(|| {
                    (a.status == EntryStatus::Missing).cmp(&(b.status == EntryStatus::Missing))
                })
                .then_with(|| a.entry_id.cmp(&b.entry_id))
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace_fs::{legacy_index_db_path, legacy_oplog_dir, local_dir};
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

        ws.tag_entry(e, bar).unwrap();
        assert_eq!(ws.entry_explicit_tags(e), vec![bar]);
        assert!(ws.entry_effective_tags(e).contains(&foo));
        assert!(ws.entry_effective_tags(e).contains(&bar));

        // Tag foo again -> no-op (never downgrades)
        ws.tag_entry(e, foo).unwrap();
        assert_eq!(ws.entry_explicit_tags(e), vec![bar]);

        assert_eq!(
            ws.tag_counts()[&foo],
            TagCounts {
                subtree: 1,
                direct: 0
            }
        );
        assert_eq!(
            ws.tag_counts()[&bar],
            TagCounts {
                subtree: 1,
                direct: 1
            }
        );

        ws.promote_entry_tag_to_parent(e, bar).unwrap();
        assert_eq!(ws.entry_explicit_tags(e), vec![foo]);
        assert_eq!(
            ws.tag_counts()[&foo],
            TagCounts {
                subtree: 1,
                direct: 1
            }
        );
        assert_eq!(
            ws.tag_counts()[&bar],
            TagCounts {
                subtree: 0,
                direct: 0
            }
        );

        ws.promote_entry_tag_to_parent(e, foo).unwrap();
        assert!(ws.state().present_path_to_entry.is_empty());
        assert!(ws.state().entries.is_empty());
    }

    #[test]
    fn move_tag_rejects_cycles_and_recanonicalizes() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("track.wav"), b"audio").unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let a = ws.ensure_tag_path("a").unwrap();
        let a1 = ws.ensure_tag_path("a/1").unwrap();
        let b = ws.ensure_tag_path("b").unwrap();

        assert!(matches!(
            ws.move_tag(a, Some(a1)),
            Err(TaggyError::CycleDetected)
        ));

        let e = ws.tag_path("track.wav", EntryKind::File, a).unwrap();
        ws.tag_entry(e, b).unwrap();
        assert_eq!(ws.entry_explicit_tags(e).len(), 2);

        ws.move_tag(b, Some(a)).unwrap();
        assert_eq!(ws.entry_explicit_tags(e), vec![b]);
        assert_eq!(ws.tag_full_path(b).unwrap(), "a/b");
    }

    #[test]
    fn dividers_unnamed_named_reordering_and_parent_constraints() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("track.wav"), b"audio").unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();

        let d1 = ws.create_divider(None, "").unwrap();
        let d2 = ws.create_divider(None, "   ").unwrap();
        let d3 = ws.create_divider(None, "Misc").unwrap();
        let d4 = ws.create_divider(None, "Misc").unwrap();
        assert_eq!(ws.get_tag(d1).unwrap().name, "");
        assert_eq!(ws.get_tag(d2).unwrap().name, "");
        assert_eq!(ws.get_tag(d3).unwrap().name, "Misc");
        assert_eq!(ws.get_tag(d4).unwrap().name, "Misc");

        ws.rename_tag(d1, "Mood").unwrap();
        assert_eq!(ws.get_tag(d1).unwrap().name, "Mood");
        ws.rename_tag(d1, "").unwrap();
        assert_eq!(ws.get_tag(d1).unwrap().name, "");

        assert!(matches!(
            ws.tag_path("track.wav", EntryKind::File, d3),
            Err(TaggyError::CannotTagDivider(_))
        ));
        assert!(matches!(
            ws.create_tag(Some(d3), "warm", None),
            Err(TaggyError::CannotTagDivider(_))
        ));
        assert!(matches!(
            ws.create_divider(Some(d3), "inner"),
            Err(TaggyError::CannotTagDivider(_))
        ));

        let music = ws.create_tag(None, "music", None).unwrap();
        let warm = ws.create_tag(Some(music), "warm", None).unwrap();
        assert!(matches!(
            ws.move_tag(warm, Some(d3)),
            Err(TaggyError::CannotTagDivider(_))
        ));
        let eid = ws.tag_path("track.wav", EntryKind::File, warm).unwrap();

        let d_child = ws.create_divider(Some(music), "Vibe").unwrap();
        ws.reorder_tag(d_child, Some(music), Some(warm), None)
            .unwrap();
        let child_order = |w: &Workspace| -> Vec<(bool, String)> {
            w.list_tags()
                .into_iter()
                .filter(|t| t.parent_id == Some(music))
                .map(|t| (t.is_divider, t.name))
                .collect()
        };
        assert_eq!(
            child_order(&ws),
            vec![(true, "Vibe".into()), (false, "warm".into())]
        );
        ws.nudge_tag_order(d_child, 1).unwrap();
        assert_eq!(
            child_order(&ws),
            vec![(false, "warm".into()), (true, "Vibe".into())]
        );

        ws.delete_tag(music, DeleteTagMode::PromoteChildren)
            .unwrap();
        assert!(ws.get_tag(d_child).unwrap().is_divider);
        assert_eq!(ws.get_tag(d_child).unwrap().parent_id, None);
        assert_eq!(ws.get_tag(warm).unwrap().parent_id, None);
        assert_eq!(ws.entry_explicit_tags(eid), vec![warm]);

        ws.delete_tag(d_child, DeleteTagMode::PromoteChildren)
            .unwrap();
        assert!(ws.get_tag(d_child).is_err());
        assert_eq!(ws.entry_explicit_tags(eid), vec![warm]);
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
    fn sqlite_wal_persists_across_reopen() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.wav"), b"audio").unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let div = ws.create_divider(None, "Mood").unwrap();
        let warm = ws.create_tag(None, "warm", Some("#ff8800".into())).unwrap();
        let eid = ws.tag_path("a.wav", EntryKind::File, warm).unwrap();
        ws.upsert_media_meta(&[(
            "a.wav".into(),
            MediaMeta {
                size: 5,
                mtime_ms: 123,
                width: Some(100),
                height: Some(200),
                duration_ms: Some(4567),
            },
        )])
        .unwrap();
        drop(ws);

        let ws2 = Workspace::open(dir.path()).unwrap();
        assert!(ws2.get_tag(div).unwrap().is_divider);
        assert_eq!(ws2.get_tag(div).unwrap().name, "Mood");
        assert_eq!(ws2.get_tag(warm).unwrap().color.as_deref(), Some("#ff8800"));
        assert_eq!(ws2.entry_explicit_tags(eid), vec![warm]);
        assert_eq!(
            ws2.get_media_meta("a.wav").unwrap(),
            Some(MediaMeta {
                size: 5,
                mtime_ms: 123,
                width: Some(100),
                height: Some(200),
                duration_ms: Some(4567),
            })
        );
    }

    #[test]
    fn migrates_legacy_oplog_and_local_index_sqlite_once() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("track.wav"), b"legacy-audio").unwrap();

        // Construct a legacy workspace layout without taggy.sqlite.
        std::fs::create_dir_all(legacy_oplog_dir(root)).unwrap();
        std::fs::create_dir_all(local_dir(root)).unwrap();
        WorkspaceConfig::default()
            .save(&crate::workspace_fs::config_path(root))
            .unwrap();

        let t_music = TagId::new_v7();
        let t_div = TagId::new_v7();
        let t_old = TagId::new_v7();
        let e_id = EntryId::new_v7();
        let oplog_lines = [
            serde_json::json!({
                "hlc": "0000000000000100-00000000-dev-a",
                "op_id": "op-1",
                "kind": "create_tag",
                "tag_id": t_music,
                "parent_id": null,
                "name": "music",
                "color": "#336699",
                "sort_order": 1000
            }),
            serde_json::json!({
                "hlc": "0000000000000101-00000000-dev-a",
                "op_id": "op-2",
                "kind": "create_tag",
                "tag_id": t_div,
                "parent_id": null,
                "is_divider": true,
                "name": "Group",
                "sort_order": 2000
            }),
            serde_json::json!({
                "hlc": "0000000000000102-00000000-dev-a",
                "op_id": "op-3",
                "kind": "create_tag",
                "tag_id": t_old,
                "parent_id": null,
                "name": "deleted_tag",
                "sort_order": 3000
            }),
            serde_json::json!({
                "hlc": "0000000000000103-00000000-dev-a",
                "op_id": "op-4",
                "kind": "delete_tag",
                "tag_id": t_old,
                "mode": "promote_children"
            }),
            serde_json::json!({
                "hlc": "0000000000000104-00000000-dev-a",
                "op_id": "op-5",
                "kind": "upsert_entry",
                "entry_id": e_id,
                "entry_kind": "file",
                "rel_path": "track.wav",
                "size": 12,
                "mtime_ms": 999,
                "quick_hash": "legacy-qh",
                "content_hash": "legacy-ch"
            }),
            serde_json::json!({
                "hlc": "0000000000000105-00000000-dev-a",
                "op_id": "op-6",
                "kind": "tag_entry",
                "entry_id": e_id,
                "tag_id": t_music
            }),
        ];
        let mut content = oplog_lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        content.push_str("\n{truncated garbage line");
        std::fs::write(legacy_oplog_dir(root).join("dev-a.jsonl"), content).unwrap();

        // Create legacy .taggy/local/index.sqlite with local_file_ids + local_media_meta.
        let legacy_conn = Connection::open(legacy_index_db_path(root)).unwrap();
        legacy_conn
            .execute_batch(
                "CREATE TABLE local_file_ids (entry_id TEXT PRIMARY KEY, volume_id TEXT NOT NULL, file_id TEXT NOT NULL, updated_at INTEGER NOT NULL);
                 CREATE TABLE local_media_meta (rel_path TEXT PRIMARY KEY, size INTEGER NOT NULL, mtime_ms INTEGER NOT NULL, width INTEGER, height INTEGER);",
            )
            .unwrap();
        legacy_conn
            .execute(
                "INSERT INTO local_file_ids VALUES (?1, 'vol:1', 'hr:42', 777)",
                rusqlite::params![e_id.to_string()],
            )
            .unwrap();
        legacy_conn
            .execute(
                "INSERT INTO local_media_meta VALUES ('photo.png', 2048, 555, 800, 600)",
                [],
            )
            .unwrap();
        drop(legacy_conn);

        assert!(!db_path(root).exists());
        let mut ws = Workspace::open(root).unwrap();
        assert!(db_path(root).is_file());
        assert_eq!(ws.resolve_tag_path("music").unwrap(), Some(t_music));
        assert!(ws.get_tag(t_div).unwrap().is_divider);
        assert!(ws.get_tag(t_old).is_err());
        assert_eq!(ws.entry_explicit_tags(e_id), vec![t_music]);
        assert_eq!(
            ws.state().entries[&e_id].quick_hash.as_deref(),
            Some("legacy-qh")
        );
        assert_eq!(
            ws.get_media_meta("photo.png").unwrap(),
            Some(MediaMeta {
                size: 2048,
                mtime_ms: 555,
                width: Some(800),
                height: Some(600),
                duration_ms: None,
            })
        );
        assert_eq!(
            crate::db::load_local_file_ids(ws.conn())
                .unwrap()
                .get(&e_id),
            Some(&OsFileId {
                volume_id: "vol:1".into(),
                file_id: "hr:42".into(),
            })
        );

        // Mutations after migration persist in taggy.sqlite and are NOT overwritten by old oplog.
        ws.rename_tag(t_music, "audio").unwrap();
        drop(ws);

        let ws2 = Workspace::open(root).unwrap();
        assert_eq!(ws2.resolve_tag_path("audio").unwrap(), Some(t_music));
        assert_eq!(ws2.resolve_tag_path("music").unwrap(), None);
    }

    #[test]
    fn undo_redo_covers_all_tag_and_tagging_mutations() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.wav"), b"aaa").unwrap();
        std::fs::write(root.join("b.wav"), b"bbb").unwrap();

        let mut ws = Workspace::init_and_open(root).unwrap();
        assert!(!ws.can_undo());
        assert!(!ws.can_redo());

        // create_tag & create_divider
        let root_tag = ws.create_tag(None, "drums", None).unwrap();
        let child_tag = ws.create_tag(Some(root_tag), "kick", None).unwrap();
        let div = ws.create_divider(None, "Section").unwrap();
        assert!(ws.can_undo());

        // rename, recolor, reorder, move
        ws.rename_tag(child_tag, "bd").unwrap();
        ws.recolor_tag(child_tag, Some("#ff0000".into())).unwrap();
        ws.reorder_tag(div, None, Some(root_tag), None).unwrap();
        ws.move_tag(child_tag, None).unwrap();

        // tag_path & tag_paths (batch = single undo step)
        let e1 = ws.tag_path("a.wav", EntryKind::File, root_tag).unwrap();
        let ids = ws
            .tag_paths(
                &[("a.wav", EntryKind::File), ("b.wav", EntryKind::File)],
                child_tag,
            )
            .unwrap();
        assert_eq!(ids.len(), 2);
        let e2 = ids[1];

        // undo batch tag_paths restores both entries atomically
        assert!(ws.undo().unwrap().unwrap().contains("Tag 2 items"));
        assert_eq!(ws.entry_explicit_tags(e1), vec![root_tag]);
        assert!(!ws.state().entries.contains_key(&e2));

        // redo batch tag_paths restores both
        assert!(ws.redo().unwrap().unwrap().contains("Tag 2 items"));
        assert_eq!(ws.entry_explicit_tags(e1), vec![child_tag, root_tag]);
        assert_eq!(ws.entry_explicit_tags(e2), vec![child_tag]);

        // untag_entry (removes last tag -> deletes entry; undo restores entry + tag)
        ws.untag_entry(e2, child_tag).unwrap();
        assert!(!ws.state().entries.contains_key(&e2));
        ws.undo().unwrap();
        assert_eq!(ws.entry_explicit_tags(e2), vec![child_tag]);

        // move child back under root_tag to test promote_entry_tag_to_parent
        ws.move_tag(child_tag, Some(root_tag)).unwrap();
        assert_eq!(ws.entry_explicit_tags(e1), vec![child_tag]);
        ws.promote_entry_tag_to_parent(e1, child_tag).unwrap();
        assert_eq!(ws.entry_explicit_tags(e1), vec![root_tag]);
        ws.undo().unwrap();
        assert_eq!(ws.entry_explicit_tags(e1), vec![child_tag]);

        // merge_tags & undo/redo
        let other = ws.create_tag(None, "perc", None).unwrap();
        ws.merge_tags(child_tag, other).unwrap();
        assert!(ws.get_tag(child_tag).is_err());
        assert_eq!(ws.entry_explicit_tags(e1), vec![other]);
        ws.undo().unwrap();
        assert!(ws.get_tag(child_tag).is_ok());
        assert_eq!(ws.entry_explicit_tags(e1), vec![child_tag]);
        ws.redo().unwrap();
        assert!(ws.get_tag(child_tag).is_err());

        // delete_tag (Cascade) & undo
        ws.delete_tag(other, DeleteTagMode::Cascade).unwrap();
        assert!(ws.get_tag(other).is_err());
        assert!(!ws.state().entries.contains_key(&e1));
        ws.undo().unwrap();
        assert!(ws.get_tag(other).is_ok());
        assert_eq!(ws.entry_explicit_tags(e1), vec![other]);

        // purge_missing & undo
        std::fs::remove_file(root.join("a.wav")).unwrap();
        let vr = ws.reconcile().unwrap();
        assert_eq!(vr.marked_missing, 1);
        // reconcile MUST NOT clear redo or push onto undo stack
        assert!(ws.undo_label().unwrap().contains("Merge tag"));
        assert!(ws.redo_label().unwrap().contains("Delete tag"));
        ws.purge_missing(e1).unwrap();
        assert_eq!(ws.missing_count(), 0);
        ws.undo().unwrap();
        assert_eq!(ws.missing_count(), 1);
        assert_eq!(ws.entry_explicit_tags(e1), vec![other]);

        // Verify SQLite matches in-memory state after reopening.
        drop(ws);
        let ws2 = Workspace::open(root).unwrap();
        assert_eq!(ws2.missing_count(), 1);
        assert_eq!(ws2.entry_explicit_tags(e1), vec![other]);
    }

    #[test]
    fn undo_after_external_rename_preserves_reconciled_path() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("orig.wav"), b"hello").unwrap();

        let mut ws = Workspace::init_and_open(root).unwrap();
        let t1 = ws.create_tag(None, "alpha", None).unwrap();
        let t2 = ws.create_tag(None, "beta", None).unwrap();
        let eid = ws.tag_path("orig.wav", EntryKind::File, t1).unwrap();
        ws.tag_entry(eid, t2).unwrap();
        ws.reconcile().unwrap();

        std::fs::rename(root.join("orig.wav"), root.join("moved.wav")).unwrap();
        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l2, 1);
        assert_eq!(ws.state().entries[&eid].rel_path, "moved.wav");

        // Undoing tag_entry for t2 must remove t2 WITHOUT reverting rel_path back to orig.wav.
        ws.undo().unwrap();
        assert_eq!(ws.entry_explicit_tags(eid), vec![t1]);
        assert_eq!(ws.state().entries[&eid].rel_path, "moved.wav");
    }

    #[test]
    fn undo_stack_is_bounded_to_max_steps() {
        let dir = tempdir().unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        for i in 0..(MAX_UNDO_STEPS + 15) {
            ws.create_tag(None, &format!("t{i}"), None).unwrap();
        }
        let mut count = 0;
        while ws.undo().unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, MAX_UNDO_STEPS);
    }

    #[test]
    fn recent_tags_track_tagging_promote_rename_delete_merge_and_persist() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.wav"), b"a").unwrap();
        std::fs::write(root.join("b.wav"), b"b").unwrap();

        let mut ws = Workspace::init_and_open(root).unwrap();
        let drums = ws.ensure_tag_path("drums").unwrap();
        let kick = ws.ensure_tag_path("drums/kick").unwrap();
        let synth = ws.ensure_tag_path("synth").unwrap();
        let pad = ws.ensure_tag_path("pad").unwrap();
        assert!(ws.recent_tags().is_empty());

        // tag_path, tag_paths, and tag_entry record monotonic recency timestamps.
        let e_a = ws.tag_path("a.wav", EntryKind::File, synth).unwrap();
        ws.tag_paths(&[("b.wav", EntryKind::File)], kick).unwrap();
        ws.tag_entry(e_a, pad).unwrap();
        let ts_synth = ws.recent_tags()[&synth];
        let ts_kick = ws.recent_tags()[&kick];
        let ts_pad = ws.recent_tags()[&pad];
        assert!(ts_synth < ts_kick && ts_kick < ts_pad);

        // Promoting child tag to parent records parent tag as most recent.
        let e_b = ws.state().present_path_to_entry["b.wav"];
        ws.promote_entry_tag_to_parent(e_b, kick).unwrap();
        let ts_drums = ws.recent_tags()[&drums];
        assert!(ts_drums > ts_pad);

        // Renaming preserves recency by TagId.
        ws.rename_tag(synth, "analog_synth").unwrap();
        assert_eq!(ws.recent_tags().get(&synth), Some(&ts_synth));

        // Merging source into target transfers recency timestamp to target.
        ws.merge_tags(pad, synth).unwrap();
        assert!(!ws.recent_tags().contains_key(&pad));
        assert_eq!(ws.recent_tags().get(&synth), Some(&ts_pad));

        // Deleting a tag removes it from recent_tags.
        ws.delete_tag(kick, DeleteTagMode::PromoteChildren).unwrap();
        assert!(!ws.recent_tags().contains_key(&kick));

        // Persists across Workspace::open.
        drop(ws);
        let ws2 = Workspace::open(root).unwrap();
        assert_eq!(ws2.recent_tags().get(&drums), Some(&ts_drums));
        assert_eq!(ws2.recent_tags().get(&synth), Some(&ts_pad));
        assert!(!ws2.recent_tags().contains_key(&kick));
        assert!(!ws2.recent_tags().contains_key(&pad));
    }

    #[test]
    fn batch_tag_ops_are_single_undo_steps_and_preserve_invariants() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.wav"), b"aaa").unwrap();
        std::fs::write(root.join("b.wav"), b"bbb").unwrap();
        std::fs::write(root.join("c.wav"), b"ccc").unwrap();

        let mut ws = Workspace::init_and_open(root).unwrap();
        let drums = ws.ensure_tag_path("drums").unwrap();
        let kick = ws.ensure_tag_path("drums/kick").unwrap();
        let snare = ws.ensure_tag_path("drums/snare").unwrap();
        let synth = ws.ensure_tag_path("synth").unwrap();
        let div = ws.create_divider(None, "Section").unwrap();

        // Divider rejection is enforced before mutating anything.
        assert!(matches!(
            ws.tag_paths_multi(&[("a.wav", EntryKind::File)], &[synth, div]),
            Err(TaggyError::CannotTagDivider(_))
        ));
        assert!(ws.state().entries.is_empty());

        // tag_paths_multi canonicalizes antichain within tag_ids (drums + kick -> kick only)
        // and applies multiple tags to multiple paths as ONE undo step.
        let ids = ws
            .tag_paths_multi(
                &[
                    ("a.wav", EntryKind::File),
                    ("b.wav", EntryKind::File),
                    ("a.wav", EntryKind::File),
                ],
                &[drums, kick, synth, kick],
            )
            .unwrap();
        assert_eq!(ids.len(), 3);
        assert_eq!(ids[0], ids[2]);
        let (e_a, e_b) = (ids[0], ids[1]);
        assert_eq!(ws.entry_explicit_tags(e_a), vec![kick, synth]);
        assert_eq!(ws.entry_explicit_tags(e_b), vec![kick, synth]);
        assert!(ws.recent_tags().contains_key(&drums));
        assert!(ws.recent_tags().contains_key(&kick));
        assert!(ws.recent_tags().contains_key(&synth));

        // Single undo reverts ALL tags & newly created entries.
        let label = ws.undo().unwrap().unwrap();
        assert_eq!(label, "Tag 2 items with 2 tags");
        assert!(ws.state().entries.is_empty());

        // Single redo reapplies everything cleanly.
        assert_eq!(ws.redo().unwrap().unwrap(), "Tag 2 items with 2 tags");
        assert_eq!(ws.entry_explicit_tags(e_a), vec![kick, synth]);
        assert_eq!(ws.entry_explicit_tags(e_b), vec![kick, synth]);

        // Tag c.wav with kick only, and add snare to b.wav (so b has kick+snare+synth).
        let e_c = ws.tag_path("c.wav", EntryKind::File, kick).unwrap();
        ws.tag_entry(e_b, snare).unwrap();

        // promote_entries_tag_batch promotes kick -> drums across a, b, c in ONE undo step,
        // respecting antichain on b (snare already covers drums!).
        let promoted = ws
            .promote_entries_tag_batch(&[e_a, e_b, e_c, e_a], kick)
            .unwrap();
        assert_eq!(promoted, 3);
        assert_eq!(ws.entry_explicit_tags(e_a), vec![drums, synth]);
        assert_eq!(ws.entry_explicit_tags(e_b), vec![snare, synth]);
        assert_eq!(ws.entry_explicit_tags(e_c), vec![drums]);

        // Single undo restores kick on all three entries.
        let p_label = ws.undo().unwrap().unwrap();
        assert_eq!(p_label, "Promote 'kick' to 'drums' (3 items)");
        assert_eq!(ws.entry_explicit_tags(e_a), vec![kick, synth]);
        assert_eq!(ws.entry_explicit_tags(e_b), vec![kick, snare, synth]);
        assert_eq!(ws.entry_explicit_tags(e_c), vec![kick]);

        // Single redo reapplies promotion.
        assert_eq!(ws.redo().unwrap().unwrap(), p_label);
        assert_eq!(ws.entry_explicit_tags(e_a), vec![drums, synth]);
        assert_eq!(ws.entry_explicit_tags(e_b), vec![snare, synth]);
        assert_eq!(ws.entry_explicit_tags(e_c), vec![drums]);

        // No-op when no entry holds the tag.
        assert_eq!(ws.promote_entries_tag_batch(&[e_a, e_b], kick).unwrap(), 0);
        assert_eq!(ws.undo_label().unwrap(), p_label);

        // untag_entries_batch removes drums from a and c (c loses last tag -> entry deleted)
        // and skips b (which does not directly hold drums) in ONE undo step.
        let untagged = ws
            .untag_entries_batch(&[e_a, e_b, e_c, e_c], drums)
            .unwrap();
        assert_eq!(untagged, 2);
        assert_eq!(ws.entry_explicit_tags(e_a), vec![synth]);
        assert_eq!(ws.entry_explicit_tags(e_b), vec![snare, synth]);
        assert!(!ws.state().entries.contains_key(&e_c));

        // Single undo restores drums on a and recreates c with drums.
        let u_label = ws.undo().unwrap().unwrap();
        assert_eq!(u_label, "Untag 'drums' from 2 items");
        assert_eq!(ws.entry_explicit_tags(e_a), vec![drums, synth]);
        assert_eq!(ws.entry_explicit_tags(e_c), vec![drums]);

        // Single redo deletes c again and removes drums from a.
        assert_eq!(ws.redo().unwrap().unwrap(), u_label);
        assert_eq!(ws.entry_explicit_tags(e_a), vec![synth]);
        assert!(!ws.state().entries.contains_key(&e_c));

        // Promoting a root tag (synth) removes it and deletes entries that lose their last tag.
        let root_promoted = ws.promote_entries_tag_batch(&[e_a, e_b], synth).unwrap();
        assert_eq!(root_promoted, 2);
        assert!(!ws.state().entries.contains_key(&e_a));
        assert_eq!(ws.entry_explicit_tags(e_b), vec![snare]);

        ws.undo().unwrap();
        assert_eq!(ws.entry_explicit_tags(e_a), vec![synth]);
        assert_eq!(ws.entry_explicit_tags(e_b), vec![snare, synth]);

        // Verify persistence after reopening.
        drop(ws);
        let ws2 = Workspace::open(root).unwrap();
        assert_eq!(ws2.entry_explicit_tags(e_a), vec![synth]);
        assert_eq!(ws2.entry_explicit_tags(e_b), vec![snare, synth]);
        assert!(!ws2.state().entries.contains_key(&e_c));
    }

    #[test]
    fn workspace_advisory_lock_blocks_second_handle_until_dropped() {
        let dir = tempdir().unwrap();
        let ws1 = Workspace::init_and_open(dir.path()).unwrap();

        let err = Workspace::open(dir.path())
            .err()
            .expect("expected lock error");
        assert!(matches!(err, TaggyError::WorkspaceLocked(_)));

        drop(ws1);
        let ws2 = Workspace::open(dir.path()).unwrap();
        drop(ws2);
    }

    #[test]
    fn external_db_write_triggers_data_version_reload_and_clears_undo() {
        let dir = tempdir().unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t_local = ws.create_tag(None, "local", None).unwrap();
        assert!(ws.can_undo());

        // Simulate an external writer (e.g. cloud sync) inserting a tag directly into SQLite.
        let ext_tid = TagId::new_v7();
        {
            let ext_conn = open_db(&db_path(dir.path())).unwrap();
            ext_conn
                .execute(
                    "INSERT INTO tags (id, name, is_divider, sort_order) VALUES (?1, 'synced', 0, 1000)",
                    rusqlite::params![ext_tid.to_string()],
                )
                .unwrap();
        }

        // Next write detects PRAGMA data_version change, reloads external state, clears stale undo,
        // and preserves the external row alongside the new local mutation.
        let t_after = ws.create_tag(None, "after_sync", None).unwrap();
        assert!(ws.get_tag(t_local).is_ok());
        assert_eq!(ws.get_tag(ext_tid).unwrap().name, "synced");
        assert_eq!(ws.get_tag(t_after).unwrap().name, "after_sync");
        // Only the post-sync mutation is undoable (pre-sync undo step was cleared).
        assert!(ws.undo().unwrap().is_some());
        assert!(ws.undo().unwrap().is_none());

        // Attempting to create a tag colliding with an externally inserted tag fails cleanly.
        let ext_dup = TagId::new_v7();
        {
            let ext_conn = open_db(&db_path(dir.path())).unwrap();
            ext_conn
                .execute(
                    "INSERT INTO tags (id, name, is_divider, sort_order) VALUES (?1, 'remote_only', 0, 2000)",
                    rusqlite::params![ext_dup.to_string()],
                )
                .unwrap();
        }
        assert!(matches!(
            ws.create_tag(None, "remote_only", None),
            Err(TaggyError::DuplicateTagName(_))
        ));
        assert!(!ws.can_undo());
    }

    #[test]
    fn workspace_drop_checkpoints_and_truncates_wal() {
        let dir = tempdir().unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        for i in 0..20 {
            ws.create_tag(None, &format!("wal_tag_{i}"), None).unwrap();
        }
        let sqlite_file = db_path(dir.path());
        let wal_file = sqlite_file.with_file_name("taggy.sqlite-wal");
        drop(ws);

        // After clean drop + TRUNCATE checkpoint, WAL file is either absent or 0 bytes,
        // and all rows are readable directly from the main DB file.
        if wal_file.exists() {
            assert_eq!(std::fs::metadata(&wal_file).unwrap().len(), 0);
        }
        let ro = Connection::open(&sqlite_file).unwrap();
        let count: i64 = ro
            .query_row("SELECT COUNT(*) FROM tags", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 20);
    }

    #[test]
    fn undo_redo_after_external_rename_and_reconcile_rebases_path() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("orig.wav"), b"hello-rebase").unwrap();

        let mut ws = Workspace::init_and_open(root).unwrap();
        let t1 = ws.create_tag(None, "alpha", None).unwrap();
        let eid = ws.tag_path("orig.wav", EntryKind::File, t1).unwrap();
        ws.reconcile().unwrap();

        // Externally rename orig.wav -> moved.wav and reconcile.
        std::fs::rename(root.join("orig.wav"), root.join("moved.wav")).unwrap();
        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l2, 1);
        assert_eq!(ws.state().entries[&eid].rel_path, "moved.wav");

        // Undo removes the entry cleanly.
        ws.undo().unwrap();
        assert!(!ws.state().entries.contains_key(&eid));

        // Redo restores the entry at the REBASED path `moved.wav`, NOT stale `orig.wav`.
        ws.redo().unwrap();
        assert_eq!(ws.state().entries.len(), 1);
        assert_eq!(ws.state().entries[&eid].rel_path, "moved.wav");
        assert_eq!(ws.entry_explicit_tags(eid), vec![t1]);

        // Also test in-app rename_path rebasing undo stack.
        ws.rename_path("moved.wav", "in_app.wav").unwrap();
        assert_eq!(ws.state().entries[&eid].rel_path, "in_app.wav");
        ws.undo().unwrap();
        assert!(!ws.state().entries.contains_key(&eid));
        ws.redo().unwrap();
        assert_eq!(ws.state().entries[&eid].rel_path, "in_app.wav");
    }

    #[test]
    fn patch_conflict_check_catches_update_and_case_collisions() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.wav"), b"aaa").unwrap();
        std::fs::write(root.join("b.wav"), b"bbb").unwrap();

        let mut ws = Workspace::init_and_open(root).unwrap();
        let t1 = ws.create_tag(None, "tag", None).unwrap();
        let ea = ws.tag_path("a.wav", EntryKind::File, t1).unwrap();
        let _eb = ws.tag_path("b.wav", EntryKind::File, t1).unwrap();

        // Build a (Some, Some) patch moving ea onto b.wav (or B.WAV on Win/macOS).
        let mut patch = DomainPatch::default();
        let mut collided = ws.state().entries[&ea].clone();
        collided.rel_path = if cfg!(any(windows, target_os = "macos")) {
            "B.WAV".into()
        } else {
            "b.wav".into()
        };
        patch.record_entry(ws.state(), ea, Some(collided));
        assert!(matches!(
            ws.check_patch_entry_path_conflicts(&patch, true),
            Err(TaggyError::InvalidPath(_))
        ));
    }

    #[test]
    fn descendant_self_move_errors_without_creating_stray_dirs_and_reserved_names_rejected() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("folder")).unwrap();
        std::fs::write(root.join("folder/a.txt"), b"hi").unwrap();

        let mut ws = Workspace::init_and_open(root).unwrap();

        // Moving folder into folder/sub must fail BEFORE create_dir_all creates folder/sub.
        let err = ws.move_path("folder", Some("folder/sub")).unwrap_err();
        assert!(matches!(err, TaggyError::InvalidPath(_)));
        assert!(
            !root.join("folder/sub").exists(),
            "stray directory should not be created on rejected self-move"
        );

        let err2 = ws.move_path("folder", Some("folder")).unwrap_err();
        assert!(matches!(err2, TaggyError::InvalidPath(_)));

        // Reserved names and illegal characters rejected in create_dir and rename_path.
        assert!(matches!(
            ws.create_dir(None, "CON"),
            Err(TaggyError::InvalidPath(_))
        ));
        assert!(matches!(
            ws.create_dir(None, "bad\0dir"),
            Err(TaggyError::InvalidPath(_))
        ));
        assert!(matches!(
            ws.rename_path("folder/a.txt", "NUL.txt"),
            Err(TaggyError::InvalidPath(_))
        ));
        assert!(matches!(
            ws.rename_path("folder/a.txt", "bad:file.txt"),
            Err(TaggyError::InvalidPath(_))
        ));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn case_variant_tag_calls_reuse_existing_present_entry() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("Foo.png"), b"img").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t1 = ws.ensure_tag_path("alpha").unwrap();
        let t2 = ws.ensure_tag_path("beta").unwrap();

        let e1 = ws.tag_path("Foo.png", EntryKind::File, t1).unwrap();
        let e2 = ws.tag_path("foo.png", EntryKind::File, t2).unwrap();
        assert_eq!(e1, e2);
        assert_eq!(ws.state().entries.len(), 1);
        assert_eq!(ws.entry_explicit_tags(e1), vec![t1, t2]);

        let batch = ws
            .tag_paths(
                &[("FOO.PNG", EntryKind::File), ("foo.png", EntryKind::File)],
                t1,
            )
            .unwrap();
        assert_eq!(batch, vec![e1, e1]);
        assert_eq!(ws.state().entries.len(), 1);
    }

    #[test]
    fn tag_probe_is_stat_only_and_deferred_to_background_fingerprinting() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("track.wav"), b"audio-bytes").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let tag = ws.ensure_tag_path("music").unwrap();
        let eid = ws.tag_path("track.wav", EntryKind::File, tag).unwrap();

        // Stat-only probe records size & mtime, leaving hashes and OS file IDs deferred.
        let e = &ws.state().entries[&eid];
        assert_eq!(e.size, Some(11));
        assert!(e.mtime_ms.is_some());
        assert!(e.quick_hash.is_none());
        assert!(e.content_hash.is_none());
        assert!(ws.entry_needs_fingerprint(eid));
        assert!(
            crate::db::load_local_file_ids(ws.conn())
                .unwrap()
                .is_empty()
        );

        // Background fingerprinting fills hashes and OS file IDs.
        let fps = crate::reconciler::compute_entry_fingerprints(
            ws.root(),
            ws.config(),
            &[(eid, EntryKind::File, "track.wav".into())],
        );
        assert_eq!(ws.apply_computed_fingerprints(&fps).unwrap(), 1);
        let e_after = &ws.state().entries[&eid];
        assert!(e_after.quick_hash.is_some());
        assert!(e_after.content_hash.is_some());
        assert!(!ws.entry_needs_fingerprint(eid));
        assert!(
            crate::db::load_local_file_ids(ws.conn())
                .unwrap()
                .contains_key(&eid)
        );
    }

    #[test]
    fn sort_browse_items_orders_folders_mixed_case_unicode_size_and_mtime() {
        let make = |rel: &str, kind: EntryKind, size: Option<u64>, mtime: Option<i64>| BrowseItem {
            entry_id: None,
            kind,
            rel_path: rel.into(),
            size,
            mtime_ms: mtime,
            status: EntryStatus::Present,
            explicit_tags: Vec::new(),
        };
        let mut items = vec![
            make("beta.wav", EntryKind::File, Some(200), Some(10)),
            make("Alpha.wav", EntryKind::File, Some(100), Some(30)),
            make("Éclair.wav", EntryKind::File, Some(300), Some(20)),
            make("zebra_dir", EntryKind::Dir, None, Some(5)),
            make("Audio_dir", EntryKind::Dir, None, Some(40)),
        ];

        sort_browse_items(&mut items, SortOrder::NameAsc);
        let asc: Vec<&str> = items.iter().map(|i| i.rel_path.as_str()).collect();
        assert_eq!(
            asc,
            vec![
                "Audio_dir",
                "zebra_dir",
                "Alpha.wav",
                "beta.wav",
                "Éclair.wav"
            ]
        );

        sort_browse_items(&mut items, SortOrder::NameDesc);
        let desc: Vec<&str> = items.iter().map(|i| i.rel_path.as_str()).collect();
        assert_eq!(
            desc,
            vec![
                "zebra_dir",
                "Audio_dir",
                "Éclair.wav",
                "beta.wav",
                "Alpha.wav"
            ]
        );

        sort_browse_items(&mut items, SortOrder::SizeDesc);
        let by_size: Vec<&str> = items.iter().map(|i| i.rel_path.as_str()).collect();
        assert_eq!(
            by_size,
            vec![
                "Éclair.wav",
                "beta.wav",
                "Alpha.wav",
                "Audio_dir",
                "zebra_dir"
            ]
        );

        sort_browse_items(&mut items, SortOrder::ModifiedDesc);
        let by_mod: Vec<&str> = items.iter().map(|i| i.rel_path.as_str()).collect();
        assert_eq!(
            by_mod,
            vec![
                "Audio_dir",
                "Alpha.wav",
                "Éclair.wav",
                "beta.wav",
                "zebra_dir"
            ]
        );
    }
}
