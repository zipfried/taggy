use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rayon::prelude::*;

use crate::config::WorkspaceConfig;
use crate::domain::EntryKind;
use crate::error::{Result, TaggyError};
use crate::path::{TAGGY_DIR, normalize_rel_str};
use crate::workspace_fs::is_nested_workspace_dir;

/// Lightweight directory entry returned by the parallel scanner.
/// On Unix, `ino` and `kind` are read straight from `readdir`/`getdents64`
/// with ZERO extra `stat()` syscalls per file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedItem {
    pub rel_path: String,
    pub kind: EntryKind,
    pub ino: Option<u64>,
}

/// Diagnostic counters for skipped entries during a workspace scan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanStats {
    pub skipped_non_utf8: usize,
    pub skipped_errors: usize,
}

impl ScanStats {
    fn merge(&mut self, other: Self) {
        self.skipped_non_utf8 += other.skipped_non_utf8;
        self.skipped_errors += other.skipped_errors;
    }
}

/// Full output of a parallel workspace scan including skipped-entry diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanReport {
    pub items: Vec<ScannedItem>,
    pub stats: ScanStats,
}

/// Parallel work-stealing workspace traversal inspired by `tobi/disktree`.
/// Skips `.taggy`, configured heavy/ignored directories, and nested workspaces.
/// Respects `cancel` so workspace switches stop in-flight scans promptly.
pub fn scan_workspace_parallel(
    root: &Path,
    config: &WorkspaceConfig,
    cancel: &AtomicBool,
) -> Vec<ScannedItem> {
    scan_workspace_parallel_with_stats(root, config, cancel).items
}

/// Same as [`scan_workspace_parallel`], also returning diagnostic counts for
/// non-UTF-8 filenames and per-entry I/O errors skipped during traversal.
pub fn scan_workspace_parallel_with_stats(
    root: &Path,
    config: &WorkspaceConfig,
    cancel: &AtomicBool,
) -> ScanReport {
    scan_dir_rec(root, root, "", config, cancel, None)
}

/// Same as [`scan_workspace_parallel`], optionally incrementing `progress` (relaxed) as each
/// discovered item is recorded so callers can render live scan counts.
pub fn scan_workspace_parallel_with_progress(
    root: &Path,
    config: &WorkspaceConfig,
    progress: Option<&AtomicUsize>,
) -> Result<Vec<ScannedItem>> {
    scan_workspace_parallel_with_controls(root, config, progress, None)
}

/// Same as [`scan_workspace_parallel`], optionally reporting live discovered item counts via
/// `progress` and supporting cooperative cancellation via `cancel`.
pub fn scan_workspace_parallel_with_controls(
    root: &Path,
    config: &WorkspaceConfig,
    progress: Option<&AtomicUsize>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<ScannedItem>> {
    if !root.is_dir() {
        return Err(TaggyError::InvalidPath(format!(
            "workspace root is not a directory: {}",
            root.display()
        )));
    }
    let fallback_cancel = AtomicBool::new(false);
    let cancel_flag = cancel.unwrap_or(&fallback_cancel);
    Ok(scan_dir_rec(root, root, "", config, cancel_flag, progress).items)
}

fn scan_dir_rec(
    root: &Path,
    dir: &Path,
    rel_prefix: &str,
    config: &WorkspaceConfig,
    cancel: &AtomicBool,
    progress: Option<&AtomicUsize>,
) -> ScanReport {
    let mut report = ScanReport::default();
    if cancel.load(Ordering::Relaxed) {
        return report;
    }
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(_) => {
            report.stats.skipped_errors += 1;
            return report;
        }
    };

    let mut subdirs = Vec::new();

    for entry in rd {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(entry) = entry else {
            report.stats.skipped_errors += 1;
            continue;
        };
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            report.stats.skipped_non_utf8 += 1;
            continue;
        };
        if name == TAGGY_DIR || config.should_ignore_name(name) {
            continue;
        }
        let raw_rel = if rel_prefix.is_empty() {
            name.to_string()
        } else {
            format!("{rel_prefix}/{name}")
        };
        let Ok(rel_path) = normalize_rel_str(&raw_rel) else {
            report.stats.skipped_errors += 1;
            continue;
        };
        if config.should_ignore_rel_path(&rel_path) {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            report.stats.skipped_errors += 1;
            continue;
        };
        let abs = entry.path();
        let kind = if ft.is_dir() {
            if is_nested_workspace_dir(root, &abs) {
                continue;
            }
            EntryKind::Dir
        } else if ft.is_file() {
            EntryKind::File
        } else {
            continue;
        };

        #[cfg(unix)]
        let ino = {
            use std::os::unix::fs::DirEntryExt;
            Some(entry.ino())
        };
        #[cfg(not(unix))]
        let ino = None;

        if kind == EntryKind::Dir {
            subdirs.push((abs, rel_path.clone()));
        }
        report.items.push(ScannedItem {
            rel_path,
            kind,
            ino,
        });
        if let Some(counter) = progress {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    }

    if cancel.load(Ordering::Relaxed) || subdirs.is_empty() {
        return report;
    }

    let child_reports: Vec<ScanReport> = subdirs
        .into_par_iter()
        .map(|(abs, rel)| scan_dir_rec(root, &abs, &rel, config, cancel, progress))
        .collect();

    let total_extra: usize = child_reports.iter().map(|r| r.items.len()).sum();
    report.items.reserve(total_extra);
    for mut child in child_reports {
        report.items.append(&mut child.items);
        report.stats.merge(child.stats);
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace_fs::init_workspace;
    use tempfile::tempdir;

    #[test]
    fn parallel_scanner_prunes_heavy_dirs_and_nested_workspaces() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let cfg = init_workspace(root).unwrap();

        std::fs::write(root.join("keep.wav"), b"1").unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/a.wav"), b"2").unwrap();

        // Heavy dirs that must be pruned
        for heavy in [".git", "node_modules", "target"] {
            let p = root.join(heavy);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("junk.txt"), b"x").unwrap();
        }

        // Nested workspace that must be pruned
        let nested = root.join("nested_ws");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("inside.wav"), b"y").unwrap();
        init_workspace(&nested).unwrap();

        let items = scan_workspace_parallel(root, &cfg, &AtomicBool::new(false));
        let mut paths: Vec<&str> = items.iter().map(|i| i.rel_path.as_str()).collect();
        paths.sort();
        assert_eq!(paths, vec!["keep.wav", "sub", "sub/a.wav"]);
        #[cfg(unix)]
        assert!(items.iter().all(|i| i.ino.is_some()));

        // Cancellation returns empty quickly
        let cancelled = AtomicBool::new(true);
        assert!(scan_workspace_parallel(root, &cfg, &cancelled).is_empty());
    }

    #[test]
    fn parallel_scanner_applies_nested_path_globs() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let mut cfg = init_workspace(root).unwrap();
        cfg.ignore_patterns
            .extend(["build/*.out".into(), "**/cache".into(), "logs/**".into()]);

        std::fs::create_dir_all(root.join("build/sub")).unwrap();
        std::fs::write(root.join("build/app.out"), b"ignored").unwrap();
        std::fs::write(root.join("build/keep.wav"), b"keep").unwrap();
        std::fs::write(root.join("build/sub/app.out"), b"keep").unwrap();

        std::fs::create_dir_all(root.join("proj/cache")).unwrap();
        std::fs::write(root.join("proj/cache/blob.bin"), b"ignored").unwrap();
        std::fs::write(root.join("proj/source.wav"), b"keep").unwrap();

        std::fs::create_dir_all(root.join("logs/2026")).unwrap();
        std::fs::write(root.join("logs/2026/run.log"), b"ignored").unwrap();

        let items = scan_workspace_parallel(root, &cfg, &AtomicBool::new(false));
        let mut paths: Vec<&str> = items.iter().map(|i| i.rel_path.as_str()).collect();
        paths.sort();
        assert_eq!(
            paths,
            vec![
                "build",
                "build/keep.wav",
                "build/sub",
                "build/sub/app.out",
                "logs",
                "proj",
                "proj/source.wav",
            ]
        );
    }

    #[test]
    fn parallel_scanner_reports_live_progress_count() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let cfg = init_workspace(root).unwrap();

        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::write(root.join("one.wav"), b"1").unwrap();
        std::fs::write(root.join("a/two.wav"), b"2").unwrap();
        std::fs::write(root.join("a/b/three.wav"), b"3").unwrap();

        let progress = AtomicUsize::new(0);
        let items = scan_workspace_parallel_with_progress(root, &cfg, Some(&progress)).unwrap();
        assert_eq!(items.len(), 5);
        assert_eq!(progress.load(Ordering::Relaxed), items.len());

        let missing = root.join("does_not_exist");
        assert!(scan_workspace_parallel_with_progress(&missing, &cfg, None).is_err());

        let progress_cancelled = AtomicUsize::new(0);
        let cancelled = AtomicBool::new(true);
        let aborted = scan_workspace_parallel_with_controls(
            root,
            &cfg,
            Some(&progress_cancelled),
            Some(&cancelled),
        )
        .unwrap();
        assert!(aborted.is_empty());
        assert_eq!(progress_cancelled.load(Ordering::Relaxed), 0);
    }
}
