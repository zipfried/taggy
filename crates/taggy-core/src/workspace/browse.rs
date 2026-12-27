use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::config::WorkspaceConfig;
use crate::domain::{DomainPatch, EntryKind, EntryStatus, MediaMetaOp};
use crate::error::{Result, TaggyError};
use crate::id::EntryId;
use crate::path::{
    TAGGY_DIR, join_rel_path, normalize_rel_path, normalize_rel_str, rel_name, rel_parent,
    validate_fs_name,
};
use crate::query::SortOrder;
use crate::workspace_fs::is_nested_workspace_dir;

use super::{BrowseItem, Workspace};

impl Workspace {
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
            if !ft.is_dir() {
                continue;
            }
            let Ok(rel) = normalize_rel_path(&self.root, &path) else {
                continue;
            };
            if self.config.should_ignore_rel_path(&rel)
                || is_nested_workspace_dir(&self.root, &path)
            {
                continue;
            }
            out.push(rel);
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
                EntryKind::Dir
            } else if ft.is_file() {
                EntryKind::File
            } else {
                continue;
            };
            let Ok(rel_path) = normalize_rel_path(root, &path) else {
                continue;
            };
            if config.should_ignore_rel_path(&rel_path) {
                continue;
            }
            if kind == EntryKind::Dir && is_nested_workspace_dir(root, &path) {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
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
        let child_rel = format!("{norm}/{name}");
        if config.should_ignore_rel_path(&child_rel) {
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
        if !ft.is_dir() {
            continue;
        }
        let Ok(rel) = normalize_rel_path(root, &path) else {
            continue;
        };
        if config.should_ignore_rel_path(&rel) || is_nested_workspace_dir(root, &path) {
            continue;
        }
        kids.push(rel);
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
        SortOrder::SizeAsc => items.sort_by(|a, b| {
            a.size
                .cmp(&b.size)
                .then_with(|| cmp_str_case_insensitive(&a.rel_path, &b.rel_path))
                .then_with(|| {
                    (a.status == EntryStatus::Missing).cmp(&(b.status == EntryStatus::Missing))
                })
                .then_with(|| a.entry_id.cmp(&b.entry_id))
        }),
        SortOrder::SizeDesc => items.sort_by(|a, b| {
            b.size
                .cmp(&a.size)
                .then_with(|| cmp_str_case_insensitive(&a.rel_path, &b.rel_path))
                .then_with(|| {
                    (a.status == EntryStatus::Missing).cmp(&(b.status == EntryStatus::Missing))
                })
                .then_with(|| a.entry_id.cmp(&b.entry_id))
        }),
        SortOrder::ModifiedAsc => items.sort_by(|a, b| {
            a.mtime_ms
                .cmp(&b.mtime_ms)
                .then_with(|| cmp_str_case_insensitive(&a.rel_path, &b.rel_path))
                .then_with(|| {
                    (a.status == EntryStatus::Missing).cmp(&(b.status == EntryStatus::Missing))
                })
                .then_with(|| a.entry_id.cmp(&b.entry_id))
        }),
        SortOrder::ModifiedDesc => items.sort_by(|a, b| {
            b.mtime_ms
                .cmp(&a.mtime_ms)
                .then_with(|| cmp_str_case_insensitive(&a.rel_path, &b.rel_path))
                .then_with(|| {
                    (a.status == EntryStatus::Missing).cmp(&(b.status == EntryStatus::Missing))
                })
                .then_with(|| a.entry_id.cmp(&b.entry_id))
        }),
    }
}
