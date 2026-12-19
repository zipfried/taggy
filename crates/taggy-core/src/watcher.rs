use std::collections::{BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};

use crate::config::WorkspaceConfig;
use crate::error::Result;
use crate::id::DeviceId;
use crate::path::TAGGY_DIR;
use crate::workspace_fs::{oplog_dir, taggy_dir};

const MAX_WATCHED_DIRS: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    FsChanged(Vec<PathBuf>),
    OplogChanged,
}

/// Scoped non-recursive filesystem watcher.
/// Watches only `.taggy`, `.taggy/oplog`, the workspace root,
/// and the active/managed directories (capped at `MAX_WATCHED_DIRS`) so giant repositories
/// never exhaust OS `inotify` watch limits or stall window startup.
pub struct WorkspaceWatcher {
    watcher: RecommendedWatcher,
    fixed_dirs: HashSet<PathBuf>,
    dynamic_dirs: HashSet<PathBuf>,
    stop_tx: Option<mpsc::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl WorkspaceWatcher {
    pub fn start(
        root: PathBuf,
        own_device_id: DeviceId,
        ignore_patterns: Vec<String>,
        initial_dirs: Vec<PathBuf>,
        debounce: Duration,
    ) -> Result<(Self, Receiver<WatchEvent>)> {
        let (raw_tx, raw_rx) = mpsc::channel::<notify::Result<Event>>();
        let (out_tx, out_rx) = mpsc::channel::<WatchEvent>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        let mut watcher = notify::recommended_watcher(move |res| {
            let _ = raw_tx.send(res);
        })?;

        let mut fixed_dirs = HashSet::new();
        for dir in [root.clone(), taggy_dir(&root), oplog_dir(&root)] {
            if dir.is_dir() && watcher.watch(&dir, RecursiveMode::NonRecursive).is_ok() {
                fixed_dirs.insert(dir);
            }
        }

        let mut dynamic_dirs = HashSet::new();
        for dir in select_prioritized_dirs(initial_dirs, &fixed_dirs, MAX_WATCHED_DIRS) {
            if dynamic_dirs.insert(dir.clone()) {
                let _ = watcher.watch(&dir, RecursiveMode::NonRecursive);
            }
        }

        let own_oplog_name = format!("{own_device_id}.jsonl");
        let cfg = WorkspaceConfig {
            ignore_patterns,
            ..WorkspaceConfig::default()
        };
        let worker_root = root.clone();

        let worker = thread::spawn(move || {
            let mut pending_fs: BTreeSet<PathBuf> = BTreeSet::new();
            let mut pending_oplog = false;
            let mut first_pending: Option<Instant> = None;
            let max_wait = debounce.saturating_mul(3);

            loop {
                if stop_rx.try_recv().is_ok() {
                    break;
                }
                let has_pending = !pending_fs.is_empty() || pending_oplog;
                let timeout = if !has_pending {
                    Duration::from_millis(100)
                } else if let Some(start) = first_pending {
                    max_wait.saturating_sub(start.elapsed()).min(debounce)
                } else {
                    debounce
                };
                let flush = match raw_rx.recv_timeout(timeout) {
                    Ok(Ok(event)) => {
                        for path in event.paths {
                            match classify_path(&worker_root, &path, &own_oplog_name, &cfg) {
                                PathClass::Ignore => {}
                                PathClass::ForeignOplog => {
                                    pending_oplog = true;
                                    if first_pending.is_none() {
                                        first_pending = Some(Instant::now());
                                    }
                                }
                                PathClass::WorkspaceFs => {
                                    pending_fs.insert(path);
                                    if first_pending.is_none() {
                                        first_pending = Some(Instant::now());
                                    }
                                }
                            }
                        }
                        first_pending.is_some_and(|start| start.elapsed() >= max_wait)
                    }
                    Ok(Err(_)) => false,
                    Err(RecvTimeoutError::Timeout) => true,
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                if flush {
                    first_pending = None;
                    if pending_oplog {
                        pending_oplog = false;
                        if out_tx.send(WatchEvent::OplogChanged).is_err() {
                            break;
                        }
                    }
                    if !pending_fs.is_empty() {
                        let batch: Vec<PathBuf> = pending_fs.iter().cloned().collect();
                        pending_fs.clear();
                        if out_tx.send(WatchEvent::FsChanged(batch)).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        Ok((
            Self {
                watcher,
                fixed_dirs,
                dynamic_dirs,
                stop_tx: Some(stop_tx),
                worker: Some(worker),
            },
            out_rx,
        ))
    }

    /// Incrementally update the dynamic non-recursive watched directory set,
    /// preserving caller priority order (so active dir is never evicted by the cap).
    pub fn update_watched_dirs(&mut self, dirs: Vec<PathBuf>) {
        let desired: HashSet<PathBuf> =
            select_prioritized_dirs(dirs, &self.fixed_dirs, MAX_WATCHED_DIRS)
                .into_iter()
                .collect();

        let to_remove: Vec<PathBuf> = self
            .dynamic_dirs
            .difference(&desired)
            .cloned()
            .collect();
        for dir in to_remove {
            let _ = self.watcher.unwatch(&dir);
            self.dynamic_dirs.remove(&dir);
        }

        let to_add: Vec<PathBuf> = desired
            .difference(&self.dynamic_dirs)
            .cloned()
            .collect();
        for dir in to_add {
            if self.watcher.watch(&dir, RecursiveMode::NonRecursive).is_ok() {
                self.dynamic_dirs.insert(dir);
            }
        }
    }
}

impl Drop for WorkspaceWatcher {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn select_prioritized_dirs(
    dirs: Vec<PathBuf>,
    fixed: &HashSet<PathBuf>,
    cap: usize,
) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for dir in dirs {
        if out.len() >= cap {
            break;
        }
        if dir.is_dir() && !fixed.contains(&dir) && seen.insert(dir.clone()) {
            out.push(dir);
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathClass {
    Ignore,
    ForeignOplog,
    WorkspaceFs,
}

fn classify_path(root: &Path, path: &Path, own_oplog_name: &str, cfg: &WorkspaceConfig) -> PathClass {
    let Ok(rel) = path.strip_prefix(root) else {
        return PathClass::Ignore;
    };
    let comps: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if comps.is_empty() {
        return PathClass::Ignore;
    }

    if comps[0] == TAGGY_DIR {
        if comps.len() == 3
            && comps[1] == "oplog"
            && comps[2].ends_with(".jsonl")
            && comps[2] != own_oplog_name
        {
            return PathClass::ForeignOplog;
        }
        return PathClass::Ignore;
    }

    if comps.iter().any(|name| cfg.should_ignore_name(name)) {
        return PathClass::Ignore;
    }

    if comps.iter().skip(1).any(|c| c == TAGGY_DIR) {
        return PathClass::Ignore;
    }
    let mut prefix = root.to_path_buf();
    for seg in comps.iter().take(comps.len().saturating_sub(1)) {
        prefix.push(seg);
        if prefix.join(TAGGY_DIR).is_dir() {
            return PathClass::Ignore;
        }
    }

    PathClass::WorkspaceFs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace_fs::{init_workspace, local_dir, oplog_dir};
    use tempfile::tempdir;

    #[test]
    fn watcher_distinguishes_fs_foreign_oplog_and_ignores_local() {
        let dir = tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let cfg = init_workspace(&root).unwrap();
        let own_dev = crate::workspace_fs::load_or_init_device_id(&root).unwrap();

        let (mut watcher, rx) = WorkspaceWatcher::start(
            root.clone(),
            own_dev,
            cfg.ignore_patterns,
            Vec::new(),
            Duration::from_millis(80),
        )
        .unwrap();

        // 1. Write inside .taggy/local/ -> must be ignored
        std::fs::write(local_dir(&root).join("scratch.tmp"), b"ignored").unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(250)).is_err());

        // 2. Write a foreign oplog -> must emit OplogChanged
        let foreign = DeviceId::new_v4();
        std::fs::write(oplog_dir(&root).join(format!("{foreign}.jsonl")), b"{}\n").unwrap();
        let mut saw_oplog = false;
        while let Ok(ev) = rx.recv_timeout(Duration::from_millis(400)) {
            if ev == WatchEvent::OplogChanged {
                saw_oplog = true;
                break;
            }
        }
        assert!(saw_oplog, "expected OplogChanged event");

        // 3. Create workspace file -> must emit FsChanged
        std::fs::write(root.join("sample.wav"), b"audio").unwrap();
        let mut saw_fs = false;
        while let Ok(ev) = rx.recv_timeout(Duration::from_millis(400)) {
            if let WatchEvent::FsChanged(paths) = ev
                && paths.iter().any(|p| p.ends_with("sample.wav"))
            {
                saw_fs = true;
                break;
            }
        }
        assert!(saw_fs, "expected FsChanged event for sample.wav");

        // 4. Add dynamic watched subdir -> fires FsChanged for file inside it
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        watcher.update_watched_dirs(vec![sub.clone()]);
        std::fs::write(sub.join("kick.wav"), b"kick").unwrap();
        let mut saw_sub = false;
        while let Ok(ev) = rx.recv_timeout(Duration::from_millis(400)) {
            if let WatchEvent::FsChanged(paths) = ev
                && paths.iter().any(|p| p.ends_with("kick.wav"))
            {
                saw_sub = true;
                break;
            }
        }
        assert!(saw_sub, "expected FsChanged event for sub/kick.wav");
    }

    #[test]
    fn watcher_detects_ancestor_dir_rename() {
        let dir = tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let deep = root.join("a/b/c");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("track.wav"), b"t").unwrap();

        let mut ws = crate::workspace::Workspace::init_and_open(&root).unwrap();
        let tag = ws.ensure_tag_path("music").unwrap();
        ws.tag_path("a/b/c/track.wav", crate::oplog::EntryKind::File, tag)
            .unwrap();

        let watch_dirs = ws.managed_watch_dirs();
        assert!(watch_dirs.contains(&root.join("a")));
        assert!(watch_dirs.contains(&root.join("a/b")));
        assert!(watch_dirs.contains(&root.join("a/b/c")));

        let (_watcher, rx) = WorkspaceWatcher::start(
            root.clone(),
            ws.device_id(),
            ws.config().ignore_patterns.clone(),
            watch_dirs,
            Duration::from_millis(80),
        )
        .unwrap();

        std::fs::rename(root.join("a/b"), root.join("a/b_renamed")).unwrap();
        let mut saw_rename = false;
        while let Ok(ev) = rx.recv_timeout(Duration::from_millis(500)) {
            if let WatchEvent::FsChanged(paths) = ev
                && paths
                    .iter()
                    .any(|p| p.ends_with("b") || p.ends_with("b_renamed"))
            {
                saw_rename = true;
                break;
            }
        }
        assert!(saw_rename, "expected FsChanged for ancestor rename");
    }
}
