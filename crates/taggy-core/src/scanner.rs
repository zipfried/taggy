use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use rayon::prelude::*;

use crate::config::WorkspaceConfig;
use crate::domain::EntryKind;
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

/// Parallel work-stealing workspace traversal inspired by `tobi/disktree`.
/// Skips `.taggy`, configured heavy/ignored directories, and nested workspaces.
/// Respects `cancel` so workspace switches stop in-flight scans promptly.
pub fn scan_workspace_parallel(
    root: &Path,
    config: &WorkspaceConfig,
    cancel: &AtomicBool,
) -> Vec<ScannedItem> {
    scan_dir_rec(root, root, "", config, cancel)
}

fn scan_dir_rec(
    root: &Path,
    dir: &Path,
    rel_prefix: &str,
    config: &WorkspaceConfig,
    cancel: &AtomicBool,
) -> Vec<ScannedItem> {
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut local_items = Vec::new();
    let mut subdirs = Vec::new();

    for entry in rd {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(entry) = entry else { continue };
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if name == TAGGY_DIR || config.should_ignore_name(name) {
            continue;
        }
        let Ok(ft) = entry.file_type() else { continue };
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

        let raw_rel = if rel_prefix.is_empty() {
            name.to_string()
        } else {
            format!("{rel_prefix}/{name}")
        };
        let Ok(rel_path) = normalize_rel_str(&raw_rel) else {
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
        local_items.push(ScannedItem {
            rel_path,
            kind,
            ino,
        });
    }

    if cancel.load(Ordering::Relaxed) || subdirs.is_empty() {
        return local_items;
    }

    let child_items: Vec<Vec<ScannedItem>> = subdirs
        .into_par_iter()
        .map(|(abs, rel)| scan_dir_rec(root, &abs, &rel, config, cancel))
        .collect();

    let total_extra: usize = child_items.iter().map(Vec::len).sum();
    local_items.reserve(total_extra);
    for mut chunk in child_items {
        local_items.append(&mut chunk);
    }
    local_items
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
}
