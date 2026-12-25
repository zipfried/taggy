use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use taggy_core::{
    EntryKind, MediaDimsCache, MediaDimsRow, MediaMeta, MediaMetaCache, ScannedItem,
    WorkspaceConfig, path::normalize_rel_path, workspace_fs::is_nested_workspace_dir,
};

use crate::preview::PreviewKind;

/// Outcome of statting a single filesystem event path on a background thread.
#[derive(Debug, Clone)]
pub enum FsPatch {
    Upsert {
        rel_path: String,
        kind: EntryKind,
        ino: Option<u64>,
        meta: Option<(u64, i64)>,
    },
    Remove {
        rel_path: String,
    },
}

/// Encapsulates the background-scanned path index and cached file metadata/dimensions.
///
/// `path_index` is stored behind `Arc` so background tasks (reconcile, media probe, etc.)
/// can borrow a snapshot cheaply without cloning the full `Vec<ScannedItem>`.
#[derive(Debug, Default)]
pub struct IndexStore {
    pub path_index: Arc<Vec<ScannedItem>>,
    pos: HashMap<String, usize>,
    pub meta_cache: HashMap<String, (u64, i64)>,
    pub media_dims_cache: MediaDimsCache,
    pub media_meta_cache: MediaMetaCache,
}

impl IndexStore {
    pub fn clear(&mut self) {
        self.path_index = Arc::new(Vec::new());
        self.pos.clear();
        self.meta_cache.clear();
        self.media_dims_cache.clear();
        self.media_meta_cache.clear();
    }

    pub fn invalidate_media_caches(&mut self, rel: &str) {
        let prefix = format!("{rel}/");
        self.meta_cache
            .retain(|k, _| k != rel && !k.starts_with(&prefix));
        self.media_dims_cache
            .retain(|k, _| k != rel && !k.starts_with(&prefix));
        self.media_meta_cache
            .retain(|k, _| k != rel && !k.starts_with(&prefix));
    }

    pub fn set_media_meta_cache(&mut self, cache: MediaMetaCache) {
        self.media_dims_cache = cache
            .iter()
            .map(|(rel, m)| {
                let dims = match (m.width, m.height) {
                    (Some(w), Some(h)) if w > 0 && h > 0 => Some((w, h)),
                    _ => None,
                };
                (rel.clone(), (m.size, m.mtime_ms, dims))
            })
            .collect();
        self.media_meta_cache = cache;
    }

    pub fn upsert_media_meta_entry(&mut self, rel: String, meta: MediaMeta) {
        let dims = match (meta.width, meta.height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => Some((w, h)),
            _ => None,
        };
        self.meta_cache
            .insert(rel.clone(), (meta.size, meta.mtime_ms));
        self.media_dims_cache
            .insert(rel.clone(), (meta.size, meta.mtime_ms, dims));
        self.media_meta_cache.insert(rel, meta);
    }

    pub fn items(&self) -> &[ScannedItem] {
        self.path_index.as_slice()
    }

    pub fn arc(&self) -> Arc<Vec<ScannedItem>> {
        Arc::clone(&self.path_index)
    }

    pub fn replace_scanned(&mut self, scanned: Vec<ScannedItem>, pos: HashMap<String, usize>) {
        self.path_index = Arc::new(scanned);
        self.pos = pos;
    }

    pub fn add(&mut self, rel: String, kind: EntryKind, ino: Option<u64>) {
        if self.path_index.is_empty() || self.pos.contains_key(&rel) {
            return;
        }
        let items = Arc::make_mut(&mut self.path_index);
        let idx = items.len();
        self.pos.insert(rel.clone(), idx);
        items.push(ScannedItem {
            rel_path: rel,
            kind,
            ino,
        });
    }

    pub fn rename(&mut self, old_rel: &str, new_rel: &str) {
        if self.path_index.is_empty() {
            return;
        }
        let old_prefix = format!("{old_rel}/");
        let items = Arc::make_mut(&mut self.path_index);
        let mut updates: Vec<(usize, String, String)> = Vec::new();
        for (idx, it) in items.iter().enumerate() {
            if it.rel_path == old_rel {
                updates.push((idx, it.rel_path.clone(), new_rel.to_string()));
            } else if let Some(suffix) = it.rel_path.strip_prefix(&old_prefix) {
                updates.push((idx, it.rel_path.clone(), format!("{new_rel}/{suffix}")));
            }
        }
        for (idx, prev, next) in updates {
            self.pos.remove(&prev);
            items[idx].rel_path = next.clone();
            self.pos.insert(next, idx);
        }
    }

    pub fn remove(&mut self, rel: &str) {
        if self.path_index.is_empty() {
            return;
        }
        let prefix = format!("{rel}/");
        let mut to_remove: Vec<usize> = self
            .path_index
            .iter()
            .enumerate()
            .filter_map(|(i, it)| {
                (it.rel_path == rel || it.rel_path.starts_with(&prefix)).then_some(i)
            })
            .collect();
        to_remove.sort_unstable_by(|a, b| b.cmp(a));
        for idx in to_remove {
            self.swap_remove(idx);
        }
    }

    fn swap_remove(&mut self, idx: usize) {
        let items = Arc::make_mut(&mut self.path_index);
        let removed = items.swap_remove(idx);
        self.pos.remove(&removed.rel_path);
        if let Some(moved) = items.get(idx) {
            self.pos.insert(moved.rel_path.clone(), idx);
        }
    }

    /// Apply pre-statted filesystem patches to `path_index` and caches.
    ///
    /// Returns the list of relative paths whose `local_media_meta` DB entry should be
    /// invalidated (only when removed or when `(size, mtime_ms)` actually changed).
    pub fn apply_fs_patches(&mut self, patches: Vec<FsPatch>) -> Vec<String> {
        let mut to_invalidate = Vec::new();
        let mut to_remove = Vec::new();
        let has_index = !self.path_index.is_empty();

        for patch in patches {
            match patch {
                FsPatch::Upsert {
                    rel_path,
                    kind,
                    ino,
                    meta,
                } => {
                    if let Some((sz, mt)) = meta {
                        let prev = self.meta_cache.insert(rel_path.clone(), (sz, mt));
                        let changed = prev.is_some_and(|p| p != (sz, mt))
                            || self
                                .media_dims_cache
                                .get(&rel_path)
                                .is_some_and(|&(dsz, dmt, _)| (dsz, dmt) != (sz, mt))
                            || self
                                .media_meta_cache
                                .get(&rel_path)
                                .is_some_and(|m| (m.size, m.mtime_ms) != (sz, mt));
                        if changed {
                            self.media_dims_cache.remove(&rel_path);
                            self.media_meta_cache.remove(&rel_path);
                            to_invalidate.push(rel_path.clone());
                        }
                    }
                    if has_index && !self.pos.contains_key(&rel_path) {
                        let items = Arc::make_mut(&mut self.path_index);
                        let idx = items.len();
                        self.pos.insert(rel_path.clone(), idx);
                        items.push(ScannedItem {
                            rel_path,
                            kind,
                            ino,
                        });
                    }
                }
                FsPatch::Remove { rel_path } => {
                    let removed_meta = self.meta_cache.remove(&rel_path).is_some();
                    let removed_dims = self.media_dims_cache.remove(&rel_path).is_some();
                    let removed_media = self.media_meta_cache.remove(&rel_path).is_some();
                    if removed_meta || removed_dims || removed_media {
                        to_invalidate.push(rel_path.clone());
                    }
                    if has_index && let Some(&idx) = self.pos.get(&rel_path) {
                        to_remove.push(idx);
                    }
                }
            }
        }

        if !to_remove.is_empty() {
            to_remove.sort_unstable_by(|a, b| b.cmp(a));
            to_remove.dedup();
            for idx in to_remove {
                self.swap_remove(idx);
            }
        }

        to_invalidate
    }

    /// Record probed media metadata and dimensions; returns rows that should be persisted to SQLite.
    pub fn apply_probed_rows(
        &mut self,
        rows: Vec<MediaDimsRow>,
        need_dims: bool,
    ) -> Vec<MediaDimsRow> {
        let mut to_persist = Vec::new();
        for (rel, sz, mt, dims) in rows {
            self.meta_cache.insert(rel.clone(), (sz, mt));
            if need_dims && PreviewKind::classify(&rel, false) == PreviewKind::Image {
                self.media_dims_cache.insert(rel.clone(), (sz, mt, dims));
                let existing_dur = self
                    .media_meta_cache
                    .get(&rel)
                    .filter(|m| m.size == sz && m.mtime_ms == mt)
                    .and_then(|m| m.duration_ms);
                self.media_meta_cache.insert(
                    rel.clone(),
                    MediaMeta {
                        size: sz,
                        mtime_ms: mt,
                        width: dims.map(|(w, _)| w),
                        height: dims.map(|(_, h)| h),
                        duration_ms: existing_dur,
                    },
                );
                to_persist.push((rel, sz, mt, dims));
            }
        }
        to_persist
    }
}

/// Stat changed paths off the UI thread so `FsChanged` handling never blocks rendering.
pub fn compute_fs_patches(
    root: &Path,
    cfg: &WorkspaceConfig,
    abs_paths: &[PathBuf],
) -> Vec<FsPatch> {
    let mut patches = Vec::with_capacity(abs_paths.len());
    for abs in abs_paths {
        let Ok(rel) = normalize_rel_path(root, abs) else {
            continue;
        };
        if rel
            .split('/')
            .any(|seg| seg == taggy_core::path::TAGGY_DIR || cfg.should_ignore_name(seg))
        {
            continue;
        }
        let meta = std::fs::symlink_metadata(abs).ok();
        let valid_kind = meta.as_ref().and_then(|m| {
            if m.file_type().is_symlink() {
                None
            } else if m.is_dir() {
                if is_nested_workspace_dir(root, abs) {
                    None
                } else {
                    Some(EntryKind::Dir)
                }
            } else if m.is_file() {
                Some(EntryKind::File)
            } else {
                None
            }
        });
        match valid_kind {
            Some(kind) => {
                #[cfg(unix)]
                let ino = meta.as_ref().map(|m| {
                    use std::os::unix::fs::MetadataExt;
                    m.ino()
                });
                #[cfg(not(unix))]
                let ino = None;
                let file_meta = meta.as_ref().map(|m| {
                    let sz = if kind == EntryKind::File { m.len() } else { 0 };
                    let mt = m
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    (sz, mt)
                });
                patches.push(FsPatch::Upsert {
                    rel_path: rel,
                    kind,
                    ino,
                    meta: file_meta,
                });
            }
            None => {
                patches.push(FsPatch::Remove { rel_path: rel });
            }
        }
    }
    patches
}
