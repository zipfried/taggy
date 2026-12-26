use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

pub(super) const STALE_TEMP_MAX_AGE: Duration = Duration::from_secs(60 * 60);
pub const DEFAULT_THUMBS_MAX_BYTES: u64 = 256 * 1024 * 1024;
pub const DEFAULT_THUMBS_MAX_FILES: usize = 2_000;
pub const THUMBS_EVICT_INTERVAL: usize = 200;
static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) fn next_temp_suffix() -> String {
    let pid = std::process::id();
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("tmp.{pid}.{seq}")
}

pub(super) struct TempFileGuard(PathBuf);

impl TempFileGuard {
    pub(super) fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Tracks generated thumbnails so callers (e.g. `state.rs`) can schedule periodic
/// cache eviction every `THUMBS_EVICT_INTERVAL` (~200) thumbnails.
#[derive(Debug, Default)]
pub struct ThumbEvictionCounter(AtomicUsize);

impl ThumbEvictionCounter {
    pub const fn new() -> Self {
        Self(AtomicUsize::new(0))
    }

    /// Increment the counter and return `true` whenever a periodic eviction should run.
    pub fn record_and_should_evict(&self) -> bool {
        self.record_and_should_evict_every(THUMBS_EVICT_INTERVAL)
    }

    pub fn record_and_should_evict_every(&self, interval: usize) -> bool {
        let interval = interval.max(1);
        let n = self.0.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        n.is_multiple_of(interval)
    }

    /// Increment the counter and run `evict_thumbs_cache_if_needed` when due.
    #[allow(dead_code)]
    pub fn record_and_maybe_evict(
        &self,
        thumbs_dir: &Path,
        max_bytes: u64,
        max_files: usize,
    ) -> bool {
        if self.record_and_should_evict() {
            evict_thumbs_cache_if_needed(thumbs_dir, max_bytes, max_files);
            true
        } else {
            false
        }
    }
}

/// Lazily evict the oldest cached thumbnails (by modification time) until the cache directory
/// fits within both `max_bytes` and `max_files`, and clean up stale temp files older than 1 hour.
/// Safe to call from a background thread.
pub fn evict_thumbs_cache_if_needed(thumbs_dir: &Path, max_bytes: u64, max_files: usize) {
    let Ok(read_dir) = std::fs::read_dir(thumbs_dir) else {
        return;
    };

    struct EntryInfo {
        path: PathBuf,
        size: u64,
        mtime: SystemTime,
    }

    let now = SystemTime::now();
    let mut entries: Vec<EntryInfo> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in read_dir.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let path = entry.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if name.contains(".tmp.") || name.contains(".cli_dec.") || name.contains(".ql_tmp") {
            let is_stale = now
                .duration_since(mtime)
                .is_ok_and(|age| age >= STALE_TEMP_MAX_AGE);
            if is_stale {
                if meta.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let size = meta.len();
        total_bytes = total_bytes.saturating_add(size);
        entries.push(EntryInfo { path, size, mtime });
    }

    let mut file_count = entries.len();
    if total_bytes <= max_bytes && file_count <= max_files {
        return;
    }

    entries.sort_by(|a, b| a.mtime.cmp(&b.mtime).then_with(|| a.path.cmp(&b.path)));

    for entry in entries {
        if total_bytes <= max_bytes && file_count <= max_files {
            break;
        }
        if std::fs::remove_file(&entry.path).is_ok() {
            total_bytes = total_bytes.saturating_sub(entry.size);
            file_count = file_count.saturating_sub(1);
        }
    }
}

/// Summary of `.taggy/local/thumbs/` disk usage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ThumbCacheUsage {
    pub file_count: usize,
    pub total_bytes: u64,
}

/// Count regular files and total bytes inside `thumbs_dir`.
/// Safe to call from a background thread.
pub fn measure_thumbs_cache(thumbs_dir: &Path) -> ThumbCacheUsage {
    let Ok(read_dir) = std::fs::read_dir(thumbs_dir) else {
        return ThumbCacheUsage::default();
    };
    let mut usage = ThumbCacheUsage::default();
    for entry in read_dir.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_file() {
            usage.file_count = usage.file_count.saturating_add(1);
            usage.total_bytes = usage.total_bytes.saturating_add(meta.len());
        }
    }
    usage
}

/// Delete all cached files under `.taggy/local/thumbs/` and return remaining usage.
/// Refuses to operate unless `thumbs_dir` ends with the 3-component suffix `.taggy/local/thumbs`,
/// and unlinks symlinks directly instead of recursing into them.
pub fn clear_thumbs_cache(thumbs_dir: &Path) -> ThumbCacheUsage {
    if !is_workspace_thumbs_dir(thumbs_dir) {
        return measure_thumbs_cache(thumbs_dir);
    }
    let Ok(read_dir) = std::fs::read_dir(thumbs_dir) else {
        return ThumbCacheUsage::default();
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() || !file_type.is_dir() {
            let _ = std::fs::remove_file(&path);
        } else {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
    measure_thumbs_cache(thumbs_dir)
}

fn is_workspace_thumbs_dir(path: &Path) -> bool {
    let mut comps = path.components().rev();
    let c0 = comps.next().and_then(|c| c.as_os_str().to_str());
    let c1 = comps.next().and_then(|c| c.as_os_str().to_str());
    let c2 = comps.next().and_then(|c| c.as_os_str().to_str());
    c0 == Some("thumbs") && c1 == Some("local") && c2 == Some(".taggy")
}

pub(super) fn finalize_temp_file(tmp: &Path, out: &Path) -> Option<PathBuf> {
    match std::fs::rename(tmp, out) {
        Ok(()) => Some(out.to_path_buf()),
        Err(_) => {
            let _ = std::fs::remove_file(tmp);
            // Another worker racing on the same cache key may have already placed `out`.
            if out.is_file() {
                Some(out.to_path_buf())
            } else {
                None
            }
        }
    }
}
