use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use rusqlite::Connection;

use crate::config::WorkspaceConfig;
use crate::db::{
    LoadDiagnostics, MAX_RECENT_TAGS, MediaMeta, MediaMetaCache, current_wall_ms,
    delete_media_meta, get_media_meta, is_domain_empty, load_domain_state_with_diagnostics,
    load_media_dims_cache, load_media_meta_cache, load_recent_tags, open_db,
    prune_orphan_media_meta, query_data_version, trim_recent_tags, upsert_media_dims,
    upsert_media_meta, upsert_recent_tag,
};
use crate::domain::{DomainState, EntryKind, EntryStatus, SavedViewState};
use crate::error::{Result, TaggyError};
use crate::id::{EntryId, SavedViewId, TagId};
use crate::migrate::{has_legacy_local_db, has_legacy_oplogs, migrate_legacy_workspace};
use crate::undo::{MAX_UNDO_STEPS, UndoStack};
use crate::workspace_fs::{db_path, init_workspace, load_workspace_config, local_dir, lock_path};

mod browse;
mod entries;
mod export;
mod folder_tags;
mod saved_views;
mod tags;
mod undo;

pub use browse::{RawDirEntry, list_child_dirs_with_children, read_dir_raw, sort_browse_items};
pub use export::{ExportTagNode, TAG_TREE_EXPORT_VERSION, TagImportSummary, TagTreeExport};
pub use folder_tags::{FolderToTagPreview, FolderToTagSummary};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedViewRecord {
    pub id: SavedViewId,
    pub name: String,
    pub query: String,
    pub sort_order: Option<String>,
    pub dir_scope: Option<String>,
    pub dir_recursive: bool,
    pub sort_idx: i64,
}

impl From<&SavedViewState> for SavedViewRecord {
    fn from(s: &SavedViewState) -> Self {
        Self {
            id: s.id,
            name: s.name.clone(),
            query: s.query.clone(),
            sort_order: s.sort_order.clone(),
            dir_scope: s.dir_scope.clone(),
            dir_recursive: s.dir_recursive,
            sort_idx: s.sort_idx,
        }
    }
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
    pub(crate) max_recent_tags: usize,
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
            max_recent_tags: MAX_RECENT_TAGS,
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

    pub fn max_recent_tags(&self) -> usize {
        self.max_recent_tags
    }

    /// Update the maximum number of saved recent tags and immediately trim
    /// both in-memory state and `local_recent_tags` in SQLite.
    pub fn set_max_recent_tags(&mut self, max_recent_tags: usize) -> Result<()> {
        self.max_recent_tags = max_recent_tags;
        self.trim_recent_tags_in_memory();
        trim_recent_tags(&mut self.conn, self.max_recent_tags)
    }

    fn trim_recent_tags_in_memory(&mut self) {
        if self.max_recent_tags == 0 {
            self.recent_tags.clear();
            return;
        }
        if self.recent_tags.len() > self.max_recent_tags {
            let mut entries: Vec<(TagId, i64)> =
                self.recent_tags.iter().map(|(&id, &t)| (id, t)).collect();
            entries
                .sort_by(|(a_id, a_ts), (b_id, b_ts)| b_ts.cmp(a_ts).then_with(|| a_id.cmp(b_id)));
            entries.truncate(self.max_recent_tags);
            self.recent_tags = entries.into_iter().collect();
        }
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
        self.trim_recent_tags_in_memory();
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

    pub(super) fn prune_stale_recent_tags(&mut self) {
        self.recent_tags
            .retain(|tid, _| self.state.tags.get(tid).is_some_and(|t| !t.is_divider));
    }

    pub(super) fn record_recent_tag_at(&mut self, tag_id: TagId, ts: i64) {
        if self.max_recent_tags == 0 {
            self.recent_tags.clear();
            return;
        }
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
        self.trim_recent_tags_in_memory();
        let _ = upsert_recent_tag(&mut self.conn, tag_id, effective_ts, self.max_recent_tags);
    }

    pub(super) fn record_recent_tag(&mut self, tag_id: TagId) {
        let ts = current_wall_ms().max(self.recent_tag_seq + 1);
        self.record_recent_tag_at(tag_id, ts);
    }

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
}

#[cfg(test)]
mod tests;
