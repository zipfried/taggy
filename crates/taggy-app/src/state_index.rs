use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use taggy_core::{
    EntryKind, MediaDimsEntry, MediaDimsRow, MediaMeta, MediaMetaCache, ScannedItem,
    WorkspaceConfig,
    path::{normalize_rel_path, rel_parent},
    workspace_fs::is_nested_workspace_dir,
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

fn parent_key(rel: &str) -> &str {
    rel_parent(rel).unwrap_or("")
}

fn inc_parent_count(counts: &mut HashMap<String, usize>, rel: &str) {
    let parent = parent_key(rel);
    if let Some(count) = counts.get_mut(parent) {
        *count += 1;
    } else {
        counts.insert(parent.to_string(), 1);
    }
}

fn dec_parent_count(counts: &mut HashMap<String, usize>, rel: &str) {
    let parent = parent_key(rel);
    if let Some(count) = counts.get_mut(parent) {
        if *count <= 1 {
            counts.remove(parent);
        } else {
            *count -= 1;
        }
    }
}

/// Encapsulates the background-scanned path index and cached file metadata/dimensions.
///
/// `path_index` is stored behind `Arc` so background tasks (reconcile, media probe, etc.)
/// can borrow a snapshot cheaply without cloning the full `Vec<ScannedItem>`.
/// Incoming watcher patches are buffered while `Arc::strong_count(&path_index) > 1` so the
/// UI thread never triggers an expensive `Arc::make_mut` full clone.
#[derive(Debug, Default)]
pub struct IndexStore {
    pub path_index: Arc<Vec<ScannedItem>>,
    pos: HashMap<String, usize>,
    direct_child_counts: HashMap<String, usize>,
    pending_patches: Vec<FsPatch>,
    pub meta_cache: HashMap<String, (u64, i64)>,
    pub media_meta_cache: MediaMetaCache,
}

impl IndexStore {
    pub fn clear(&mut self) {
        self.path_index = Arc::new(Vec::new());
        self.pos.clear();
        self.direct_child_counts.clear();
        self.pending_patches.clear();
        self.meta_cache.clear();
        self.media_meta_cache.clear();
    }

    pub fn invalidate_media_caches(&mut self, rel: &str) {
        let prefix = format!("{rel}/");
        self.meta_cache
            .retain(|k, _| k != rel && !k.starts_with(&prefix));
        self.media_meta_cache
            .retain(|k, _| k != rel && !k.starts_with(&prefix));
    }

    pub fn set_media_meta_cache(&mut self, cache: MediaMetaCache) {
        self.media_meta_cache = cache;
    }

    pub fn upsert_media_meta_entry(&mut self, rel: String, meta: MediaMeta) {
        self.meta_cache
            .insert(rel.clone(), (meta.size, meta.mtime_ms));
        self.media_meta_cache.insert(rel, meta);
    }

    /// Read `(size, mtime_ms, dims)` directly from `media_meta_cache` without a duplicate map.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn media_dims(&self, rel: &str) -> Option<MediaDimsEntry> {
        let m = self.media_meta_cache.get(rel)?;
        let dims = match (m.width, m.height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => Some((w, h)),
            _ => None,
        };
        Some((m.size, m.mtime_ms, dims))
    }

    /// Return the precomputed direct child count for `dir_rel` in `O(1)`.
    pub fn direct_child_count(&self, dir_rel: &str) -> usize {
        let key = dir_rel.trim_end_matches('/');
        self.direct_child_counts.get(key).copied().unwrap_or(0)
    }

    #[cfg(test)]
    pub fn pending_patch_count(&self) -> usize {
        self.pending_patches.len()
    }

    pub fn items(&self) -> &[ScannedItem] {
        self.path_index.as_slice()
    }

    pub fn arc(&self) -> Arc<Vec<ScannedItem>> {
        Arc::clone(&self.path_index)
    }

    pub fn replace_scanned(&mut self, scanned: Vec<ScannedItem>, pos: HashMap<String, usize>) {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for item in &scanned {
            let parent = parent_key(&item.rel_path);
            if let Some(c) = counts.get_mut(parent) {
                *c += 1;
            } else {
                counts.insert(parent.to_string(), 1);
            }
        }
        self.path_index = Arc::new(scanned);
        self.pos = pos;
        self.direct_child_counts = counts;
        self.pending_patches.clear();
    }

    pub fn add(&mut self, rel: String, kind: EntryKind, ino: Option<u64>) {
        if self.path_index.is_empty() || self.pos.contains_key(&rel) {
            return;
        }
        if Arc::strong_count(&self.path_index) > 1 {
            self.pending_patches.push(FsPatch::Upsert {
                rel_path: rel,
                kind,
                ino,
                meta: None,
            });
            return;
        }
        let items = Arc::make_mut(&mut self.path_index);
        let idx = items.len();
        self.pos.insert(rel.clone(), idx);
        inc_parent_count(&mut self.direct_child_counts, &rel);
        items.push(ScannedItem {
            rel_path: rel,
            kind,
            ino,
        });
    }

    pub fn rename(&mut self, old_rel: &str, new_rel: &str) {
        if self.path_index.is_empty() || old_rel == new_rel {
            return;
        }
        let _ = Arc::make_mut(&mut self.path_index);
        self.flush_pending_patches();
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
            dec_parent_count(&mut self.direct_child_counts, &prev);
            items[idx].rel_path = next.clone();
            inc_parent_count(&mut self.direct_child_counts, &next);
            self.pos.insert(next, idx);
        }
    }

    pub fn remove(&mut self, rel: &str) {
        if self.path_index.is_empty() {
            return;
        }
        let _ = Arc::make_mut(&mut self.path_index);
        self.flush_pending_patches();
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
        dec_parent_count(&mut self.direct_child_counts, &removed.rel_path);
        if let Some(moved) = items.get(idx) {
            self.pos.insert(moved.rel_path.clone(), idx);
        }
    }

    fn apply_index_patches_now(&mut self, patches: Vec<FsPatch>) {
        if self.path_index.is_empty() || patches.is_empty() {
            return;
        }
        for patch in patches {
            match patch {
                FsPatch::Upsert {
                    rel_path,
                    kind,
                    ino,
                    ..
                } => {
                    if let Some(&idx) = self.pos.get(&rel_path) {
                        let items = Arc::make_mut(&mut self.path_index);
                        if let Some(existing) = items.get_mut(idx) {
                            existing.kind = kind;
                            existing.ino = ino;
                        }
                    } else {
                        let items = Arc::make_mut(&mut self.path_index);
                        let idx = items.len();
                        self.pos.insert(rel_path.clone(), idx);
                        inc_parent_count(&mut self.direct_child_counts, &rel_path);
                        items.push(ScannedItem {
                            rel_path,
                            kind,
                            ino,
                        });
                    }
                }
                FsPatch::Remove { rel_path } => {
                    if let Some(&idx) = self.pos.get(&rel_path) {
                        self.swap_remove(idx);
                    }
                }
            }
        }
    }

    /// Flush buffered `FsPatch`es once no background task holds a shared snapshot of `path_index`.
    /// Returns `true` if any buffered patches were applied.
    pub fn flush_pending_patches(&mut self) -> bool {
        if self.pending_patches.is_empty() || Arc::strong_count(&self.path_index) > 1 {
            return false;
        }
        let pending = std::mem::take(&mut self.pending_patches);
        self.apply_index_patches_now(pending);
        true
    }

    /// Apply pre-statted filesystem patches to `path_index` and caches.
    ///
    /// When a background snapshot holds an `Arc` clone (`Arc::strong_count > 1`), index
    /// mutations are buffered in `pending_patches` until `flush_pending_patches()` runs so
    /// the UI thread never triggers an `Arc::make_mut` full clone.
    ///
    /// Returns the list of relative paths whose `local_media_meta` DB entry should be
    /// invalidated (only when removed or when `(size, mtime_ms)` actually changed).
    pub fn apply_fs_patches(&mut self, patches: Vec<FsPatch>) -> Vec<String> {
        let mut to_invalidate = Vec::new();
        let has_index = !self.path_index.is_empty();
        let mut index_patches = Vec::with_capacity(patches.len());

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
                                .media_meta_cache
                                .get(&rel_path)
                                .is_some_and(|m| (m.size, m.mtime_ms) != (sz, mt));
                        if changed {
                            self.media_meta_cache.remove(&rel_path);
                            to_invalidate.push(rel_path.clone());
                        }
                    }
                    if has_index {
                        index_patches.push(FsPatch::Upsert {
                            rel_path,
                            kind,
                            ino,
                            meta: None,
                        });
                    }
                }
                FsPatch::Remove { rel_path } => {
                    let removed_meta = self.meta_cache.remove(&rel_path).is_some();
                    let removed_media = self.media_meta_cache.remove(&rel_path).is_some();
                    if removed_meta || removed_media {
                        to_invalidate.push(rel_path.clone());
                    }
                    if has_index {
                        index_patches.push(FsPatch::Remove { rel_path });
                    }
                }
            }
        }

        if has_index && !index_patches.is_empty() {
            if Arc::strong_count(&self.path_index) > 1 {
                self.pending_patches.extend(index_patches);
            } else {
                let mut combined = std::mem::take(&mut self.pending_patches);
                combined.extend(index_patches);
                self.apply_index_patches_now(combined);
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

    /// Apply probed image/video metadata rows to RAM caches and return rows to persist
    /// in SQLite `local_media_meta`.
    pub fn apply_probed_media_meta(
        &mut self,
        rows: Vec<(String, MediaMeta)>,
    ) -> Vec<(String, MediaMeta)> {
        for (rel, meta) in &rows {
            self.meta_cache
                .insert(rel.clone(), (meta.size, meta.mtime_ms));
            self.media_meta_cache.insert(rel.clone(), *meta);
        }
        rows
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

#[cfg(test)]
mod tests {
    use super::*;

    fn scanned(items: &[(&str, EntryKind)]) -> (Vec<ScannedItem>, HashMap<String, usize>) {
        let vec: Vec<ScannedItem> = items
            .iter()
            .map(|&(rel, kind)| ScannedItem {
                rel_path: rel.to_string(),
                kind,
                ino: None,
            })
            .collect();
        let pos = vec
            .iter()
            .enumerate()
            .map(|(i, it)| (it.rel_path.clone(), i))
            .collect();
        (vec, pos)
    }

    #[test]
    fn direct_child_counts_maintained_across_replace_add_rename_remove_and_nested() {
        let mut store = IndexStore::default();
        let (items, pos) = scanned(&[
            ("root.png", EntryKind::File),
            ("a", EntryKind::Dir),
            ("a/one.png", EntryKind::File),
            ("a/sub", EntryKind::Dir),
            ("a/sub/deep.png", EntryKind::File),
            ("b", EntryKind::Dir),
        ]);
        store.replace_scanned(items, pos);

        assert_eq!(store.direct_child_count(""), 3);
        assert_eq!(store.direct_child_count("a"), 2);
        assert_eq!(store.direct_child_count("a/"), 2);
        assert_eq!(store.direct_child_count("a/sub"), 1);
        assert_eq!(store.direct_child_count("b"), 0);
        assert_eq!(store.direct_child_count("missing"), 0);

        // Add direct child and duplicate add (idempotent).
        store.add("a/two.png".into(), EntryKind::File, None);
        store.add("a/two.png".into(), EntryKind::File, None);
        assert_eq!(store.direct_child_count("a"), 3);

        // Rename nested directory subtree `a` -> `renamed`.
        store.rename("a", "renamed");
        assert_eq!(store.direct_child_count("a"), 0);
        assert_eq!(store.direct_child_count("a/sub"), 0);
        assert_eq!(store.direct_child_count("renamed"), 3);
        assert_eq!(store.direct_child_count("renamed/sub"), 1);
        assert_eq!(store.direct_child_count(""), 3);

        // Remove single nested file.
        store.remove("renamed/sub/deep.png");
        assert_eq!(store.direct_child_count("renamed/sub"), 0);
        assert_eq!(store.direct_child_count("renamed"), 3);

        // Remove whole directory subtree.
        store.remove("renamed");
        assert_eq!(store.direct_child_count("renamed"), 0);
        assert_eq!(store.direct_child_count(""), 2);

        // Clear resets everything.
        store.clear();
        assert_eq!(store.direct_child_count(""), 0);
        assert_eq!(store.direct_child_count("b"), 0);
    }

    #[test]
    fn media_meta_cache_serves_dims_directly_and_invalidates_on_change() {
        let mut store = IndexStore::default();
        let meta = MediaMeta {
            size: 1024,
            mtime_ms: 5000,
            width: Some(1920),
            height: Some(1080),
            duration_ms: Some(9000),
        };
        store.upsert_media_meta_entry("clip.mp4".into(), meta);
        assert_eq!(
            store.media_dims("clip.mp4"),
            Some((1024, 5000, Some((1920, 1080))))
        );
        assert_eq!(store.meta_cache.get("clip.mp4"), Some(&(1024, 5000)));

        // Zero dimensions yield None dims while retaining (size, mtime_ms).
        let zero_meta = MediaMeta {
            size: 512,
            mtime_ms: 6000,
            width: Some(0),
            height: Some(100),
            duration_ms: None,
        };
        store.upsert_media_meta_entry("broken.png".into(), zero_meta);
        assert_eq!(store.media_dims("broken.png"), Some((512, 6000, None)));

        // Probing image dimensions preserves existing duration_ms when (size, mtime) match.
        let mut initial = MediaMetaCache::new();
        initial.insert(
            "photo.png".into(),
            MediaMeta {
                size: 2048,
                mtime_ms: 7000,
                width: None,
                height: None,
                duration_ms: Some(42),
            },
        );
        store.set_media_meta_cache(initial);
        let persisted = store.apply_probed_rows(
            vec![("photo.png".into(), 2048, 7000, Some((800, 600)))],
            true,
        );
        assert_eq!(persisted.len(), 1);
        assert_eq!(
            store.media_dims("photo.png"),
            Some((2048, 7000, Some((800, 600))))
        );
        assert_eq!(
            store.media_meta_cache.get("photo.png").unwrap().duration_ms,
            Some(42)
        );

        // Watcher patch with updated size invalidates media_meta_cache entry.
        let inv = store.apply_fs_patches(vec![FsPatch::Upsert {
            rel_path: "photo.png".into(),
            kind: EntryKind::File,
            ino: None,
            meta: Some((9999, 8000)),
        }]);
        assert_eq!(inv, vec!["photo.png".to_string()]);
        assert!(store.media_dims("photo.png").is_none());
    }

    #[test]
    fn fs_patches_buffer_while_arc_shared_and_flush_without_cloning() {
        let mut store = IndexStore::default();
        let (items, pos) = scanned(&[
            ("dir", EntryKind::Dir),
            ("dir/a.png", EntryKind::File),
            ("dir/b.png", EntryKind::File),
        ]);
        store.replace_scanned(items, pos);

        // Hold an external snapshot Arc (simulating background reconcile).
        let snapshot = store.arc();
        let original_ptr = Arc::as_ptr(&store.path_index);
        assert_eq!(Arc::strong_count(&store.path_index), 2);

        // Apply upsert + remove patches while snapshot is alive.
        let inv = store.apply_fs_patches(vec![
            FsPatch::Upsert {
                rel_path: "dir/c.png".into(),
                kind: EntryKind::File,
                ino: None,
                meta: Some((100, 200)),
            },
            FsPatch::Remove {
                rel_path: "dir/a.png".into(),
            },
        ]);
        assert!(inv.is_empty());
        // No Arc::make_mut clone occurred; pointer is identical and patches are buffered!
        assert_eq!(Arc::as_ptr(&store.path_index), original_ptr);
        assert_eq!(Arc::strong_count(&store.path_index), 2);
        assert_eq!(store.pending_patch_count(), 2);
        assert_eq!(store.items().len(), 3);
        assert_eq!(store.direct_child_count("dir"), 2);
        // Flushing while snapshot is still alive is a no-op.
        assert!(!store.flush_pending_patches());
        assert_eq!(store.pending_patch_count(), 2);

        // Release snapshot; flushing now mutates the same Arc allocation in-place without cloning.
        drop(snapshot);
        assert_eq!(Arc::strong_count(&store.path_index), 1);
        assert!(store.flush_pending_patches());
        assert_eq!(store.pending_patch_count(), 0);
        assert_eq!(Arc::as_ptr(&store.path_index), original_ptr);

        let mut rels: Vec<&str> = store.items().iter().map(|i| i.rel_path.as_str()).collect();
        rels.sort_unstable();
        assert_eq!(rels, vec!["dir", "dir/b.png", "dir/c.png"]);
        assert_eq!(store.direct_child_count("dir"), 2);
    }

    #[test]
    fn fs_patches_upsert_then_remove_in_same_batch_and_direct_child_count() {
        let mut store = IndexStore::default();
        let (items, pos) = scanned(&[("dir", EntryKind::Dir), ("dir/a.png", EntryKind::File)]);
        store.replace_scanned(items, pos);
        assert_eq!(store.direct_child_count("dir"), 1);

        store.apply_fs_patches(vec![
            FsPatch::Upsert {
                rel_path: "dir/b.png".into(),
                kind: EntryKind::File,
                ino: None,
                meta: None,
            },
            FsPatch::Upsert {
                rel_path: "dir/c.png".into(),
                kind: EntryKind::File,
                ino: None,
                meta: None,
            },
            FsPatch::Remove {
                rel_path: "dir/b.png".into(),
            },
        ]);
        assert_eq!(store.direct_child_count("dir"), 2);
        let mut rels: Vec<&str> = store.items().iter().map(|i| i.rel_path.as_str()).collect();
        rels.sort_unstable();
        assert_eq!(rels, vec!["dir", "dir/a.png", "dir/c.png"]);
    }

    #[test]
    fn rename_and_remove_flush_pending_patches_before_mutating() {
        let mut store = IndexStore::default();
        let (items, pos) = scanned(&[
            ("old", EntryKind::Dir),
            ("old/existing.png", EntryKind::File),
            ("temp", EntryKind::Dir),
        ]);
        store.replace_scanned(items, pos);

        // Hold snapshot so incoming watcher patch buffers in pending_patches.
        let snapshot = store.arc();
        store.apply_fs_patches(vec![FsPatch::Upsert {
            rel_path: "old/buffered.png".into(),
            kind: EntryKind::File,
            ino: None,
            meta: None,
        }]);
        assert_eq!(store.pending_patch_count(), 1);

        // Rename flushes buffered patch first so `old/buffered.png` becomes `new/buffered.png`.
        store.rename("old", "new");
        assert_eq!(store.pending_patch_count(), 0);
        assert_eq!(store.direct_child_count("old"), 0);
        assert_eq!(store.direct_child_count("new"), 2);
        assert_eq!(snapshot.len(), 3);
        let mut rels: Vec<&str> = store.items().iter().map(|i| i.rel_path.as_str()).collect();
        rels.sort_unstable();
        assert_eq!(
            rels,
            vec!["new", "new/buffered.png", "new/existing.png", "temp"]
        );
        drop(snapshot);
        assert!(!store.flush_pending_patches());

        // Hold snapshot again, buffer an upsert under `temp/`, then remove `temp`.
        let snapshot2 = store.arc();
        store.apply_fs_patches(vec![FsPatch::Upsert {
            rel_path: "temp/ephemeral.png".into(),
            kind: EntryKind::File,
            ino: None,
            meta: None,
        }]);
        assert_eq!(store.pending_patch_count(), 1);

        store.remove("temp");
        assert_eq!(store.pending_patch_count(), 0);
        assert_eq!(store.direct_child_count("temp"), 0);
        let mut rels: Vec<&str> = store.items().iter().map(|i| i.rel_path.as_str()).collect();
        rels.sort_unstable();
        assert_eq!(rels, vec!["new", "new/buffered.png", "new/existing.png"]);
        drop(snapshot2);
        assert!(!store.flush_pending_patches());
    }
}
