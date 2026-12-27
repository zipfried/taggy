#[cfg(not(any(windows, target_os = "macos")))]
use std::collections::HashSet;
use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};

use crate::config::WorkspaceConfig;
use crate::error::Result;
use crate::path::{TAGGY_DIR, strip_workspace_prefix};

#[cfg(not(any(windows, target_os = "macos")))]
const MAX_WATCHED_DIRS: usize = 512;

/// Maximum distinct changed paths buffered per debounce window before escalating to a full rescan.
const MAX_WATCH_BATCH_PATHS: usize = 2000;

enum WorkerMsg {
    Raw(notify::Result<Event>),
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    FsChanged(Vec<PathBuf>),
    RescanNeeded { reason: String },
}

/// Filesystem watcher with platform-appropriate watch strategy:
/// - On Windows and macOS, watches the workspace root recursively with a single handle
///   (`ReadDirectoryChangesW` / FSEvents) so subdirectories are never locked or capped.
/// - On Linux/other Unix, watches the workspace root and prioritized active/managed
///   directories non-recursively (capped at `MAX_WATCHED_DIRS`) so giant repositories
///   never exhaust OS `inotify` watch limits.
pub struct WorkspaceWatcher {
    #[allow(dead_code)]
    watcher: RecommendedWatcher,
    #[cfg(not(any(windows, target_os = "macos")))]
    fixed_dirs: HashSet<PathBuf>,
    #[cfg(not(any(windows, target_os = "macos")))]
    dynamic_dirs: HashSet<PathBuf>,
    watch_limit_reached: bool,
    stop_tx: Option<mpsc::Sender<WorkerMsg>>,
    worker: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct NestedWorkspaceCache {
    /// Cached `dir_path -> is_nested_workspace` (has `.taggy/` directory).
    cache: HashMap<PathBuf, bool>,
}

impl NestedWorkspaceCache {
    fn is_nested(&mut self, dir: &Path) -> bool {
        if let Some(&cached) = self.cache.get(dir) {
            return cached;
        }
        let nested = dir.join(TAGGY_DIR).is_dir();
        self.cache.insert(dir.to_path_buf(), nested);
        nested
    }

    fn invalidate(&mut self, dir: &Path) {
        self.cache.remove(dir);
    }
}

#[derive(Default)]
struct BatchAccumulator {
    pending_fs: BTreeSet<PathBuf>,
    pending_rescan: Option<String>,
    first_pending: Option<Instant>,
    nested_cache: NestedWorkspaceCache,
}

impl BatchAccumulator {
    fn has_pending(&self) -> bool {
        self.pending_rescan.is_some() || !self.pending_fs.is_empty()
    }

    fn ingest(&mut self, root: &Path, cfg: &WorkspaceConfig, msg: notify::Result<Event>) {
        match msg {
            Err(err) => {
                self.pending_fs.clear();
                self.pending_rescan = Some(format!("watcher error: {err}"));
                if self.first_pending.is_none() {
                    self.first_pending = Some(Instant::now());
                }
            }
            Ok(event) => {
                if event.need_rescan() {
                    self.pending_fs.clear();
                    self.pending_rescan = Some("watcher queue overflow (need_rescan)".to_string());
                    if self.first_pending.is_none() {
                        self.first_pending = Some(Instant::now());
                    }
                    return;
                }
                if self.pending_rescan.is_some() {
                    return;
                }
                for path in event.paths {
                    if is_workspace_fs_event(root, &path, cfg, &mut self.nested_cache) {
                        self.pending_fs.insert(path);
                        if self.first_pending.is_none() {
                            self.first_pending = Some(Instant::now());
                        }
                        if self.pending_fs.len() > MAX_WATCH_BATCH_PATHS {
                            self.pending_fs.clear();
                            self.pending_rescan = Some(format!(
                                "watcher event batch exceeded {MAX_WATCH_BATCH_PATHS} paths"
                            ));
                            return;
                        }
                    }
                }
            }
        }
    }

    fn take_event(&mut self) -> Option<WatchEvent> {
        self.first_pending = None;
        if let Some(reason) = self.pending_rescan.take() {
            self.pending_fs.clear();
            return Some(WatchEvent::RescanNeeded { reason });
        }
        if !self.pending_fs.is_empty() {
            let batch: Vec<PathBuf> = self.pending_fs.iter().cloned().collect();
            self.pending_fs.clear();
            return Some(WatchEvent::FsChanged(batch));
        }
        None
    }
}

impl WorkspaceWatcher {
    pub fn start(
        root: PathBuf,
        ignore_patterns: Vec<String>,
        initial_dirs: Vec<PathBuf>,
        debounce: Duration,
    ) -> Result<(Self, Receiver<WatchEvent>)> {
        let (msg_tx, msg_rx) = mpsc::channel::<WorkerMsg>();
        let stop_tx = msg_tx.clone();
        let (out_tx, out_rx) = mpsc::channel::<WatchEvent>();

        let mut watcher = notify::recommended_watcher(move |res| {
            let _ = msg_tx.send(WorkerMsg::Raw(res));
        })?;

        #[cfg(any(windows, target_os = "macos"))]
        let watch_limit_reached = {
            let _ = initial_dirs;
            if root.is_dir() {
                watcher.watch(&root, RecursiveMode::Recursive)?;
            }
            false
        };

        #[cfg(not(any(windows, target_os = "macos")))]
        let (fixed_dirs, dynamic_dirs, watch_limit_reached) = {
            let mut fixed_dirs = HashSet::new();
            let mut limit_reached = false;
            if root.is_dir() {
                if watcher.watch(&root, RecursiveMode::NonRecursive).is_ok() {
                    fixed_dirs.insert(root.clone());
                } else {
                    limit_reached = true;
                }
            }

            let mut dynamic_dirs = HashSet::new();
            let (selected, capped) =
                select_prioritized_dirs(initial_dirs, &fixed_dirs, MAX_WATCHED_DIRS);
            if capped {
                limit_reached = true;
            }
            for dir in selected {
                if watcher.watch(&dir, RecursiveMode::NonRecursive).is_ok() {
                    dynamic_dirs.insert(dir);
                } else {
                    limit_reached = true;
                }
            }
            (fixed_dirs, dynamic_dirs, limit_reached)
        };

        let cfg = WorkspaceConfig {
            ignore_patterns,
            ..WorkspaceConfig::default()
        };
        let worker_root = root.clone();

        let worker = thread::spawn(move || {
            let mut acc = BatchAccumulator::default();
            let max_wait = debounce.saturating_mul(3);

            loop {
                let received = if !acc.has_pending() {
                    match msg_rx.recv() {
                        Ok(msg) => Ok(msg),
                        Err(_) => break,
                    }
                } else {
                    let timeout = if let Some(start) = acc.first_pending {
                        max_wait.saturating_sub(start.elapsed()).min(debounce)
                    } else {
                        debounce
                    };
                    msg_rx.recv_timeout(timeout)
                };

                let flush = match received {
                    Ok(WorkerMsg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                    Ok(WorkerMsg::Raw(res)) => {
                        acc.ingest(&worker_root, &cfg, res);
                        acc.pending_rescan.is_some()
                            || acc
                                .first_pending
                                .is_some_and(|start| start.elapsed() >= max_wait)
                    }
                    Err(RecvTimeoutError::Timeout) => true,
                };
                if flush
                    && let Some(ev) = acc.take_event()
                    && out_tx.send(ev).is_err()
                {
                    break;
                }
            }
        });

        Ok((
            Self {
                watcher,
                #[cfg(not(any(windows, target_os = "macos")))]
                fixed_dirs,
                #[cfg(not(any(windows, target_os = "macos")))]
                dynamic_dirs,
                watch_limit_reached,
                stop_tx: Some(stop_tx),
                worker: Some(worker),
            },
            out_rx,
        ))
    }

    /// Returns true on platforms with non-recursive directory watch caps (Linux `inotify`)
    /// when requested directories exceeded `MAX_WATCHED_DIRS` or an OS watch call failed.
    pub fn watch_limit_reached(&self) -> bool {
        self.watch_limit_reached
    }

    /// Incrementally update the dynamic non-recursive watched directory set,
    /// preserving caller priority order (so active dir is never evicted by the cap).
    /// On Windows and macOS, the workspace root is already watched recursively, so this is a no-op.
    pub fn update_watched_dirs(&mut self, dirs: Vec<PathBuf>) {
        #[cfg(any(windows, target_os = "macos"))]
        {
            let _ = dirs;
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let (selected, capped) =
                select_prioritized_dirs(dirs, &self.fixed_dirs, MAX_WATCHED_DIRS);
            let desired: HashSet<PathBuf> = selected.into_iter().collect();
            let mut limit_reached = capped;

            let to_remove: Vec<PathBuf> = self.dynamic_dirs.difference(&desired).cloned().collect();
            for dir in to_remove {
                let _ = self.watcher.unwatch(&dir);
                self.dynamic_dirs.remove(&dir);
            }

            let to_add: Vec<PathBuf> = desired.difference(&self.dynamic_dirs).cloned().collect();
            for dir in to_add {
                if self
                    .watcher
                    .watch(&dir, RecursiveMode::NonRecursive)
                    .is_ok()
                {
                    self.dynamic_dirs.insert(dir);
                } else {
                    limit_reached = true;
                }
            }
            self.watch_limit_reached = limit_reached;
        }
    }
}

impl Drop for WorkspaceWatcher {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(WorkerMsg::Stop);
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn select_prioritized_dirs(
    dirs: Vec<PathBuf>,
    fixed: &HashSet<PathBuf>,
    cap: usize,
) -> (Vec<PathBuf>, bool) {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut capped = false;
    for dir in dirs {
        if dir.is_dir() && !fixed.contains(&dir) && seen.insert(dir.clone()) {
            if out.len() >= cap {
                capped = true;
                break;
            }
            out.push(dir);
        }
    }
    (out, capped)
}

fn is_workspace_fs_event(
    root: &Path,
    path: &Path,
    cfg: &WorkspaceConfig,
    nested_cache: &mut NestedWorkspaceCache,
) -> bool {
    let Some(rel) = strip_workspace_prefix(root, path) else {
        return false;
    };
    let comps: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if comps.is_empty() {
        return false;
    }

    if comps[0] == TAGGY_DIR {
        return false;
    }

    let rel_str = comps.join("/");
    if cfg.should_ignore_rel_path(&rel_str) {
        return false;
    }

    if let Some(taggy_idx) = comps.iter().skip(1).position(|c| c == TAGGY_DIR) {
        // Invalidate cached nested-workspace status for the parent dir of `.taggy`.
        let mut parent = root.to_path_buf();
        for seg in &comps[..=taggy_idx] {
            parent.push(seg);
        }
        nested_cache.invalidate(&parent);
        return false;
    }
    let mut prefix = root.to_path_buf();
    for seg in comps.iter().take(comps.len().saturating_sub(1)) {
        prefix.push(seg);
        if nested_cache.is_nested(&prefix) {
            return false;
        }
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace_fs::{init_workspace, local_dir, taggy_dir};
    use tempfile::tempdir;

    #[test]
    fn watcher_emits_fs_changes_and_ignores_dot_taggy() {
        let dir = tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let cfg = init_workspace(&root).unwrap();

        let (mut watcher, rx) = WorkspaceWatcher::start(
            root.clone(),
            cfg.ignore_patterns,
            Vec::new(),
            Duration::from_millis(80),
        )
        .unwrap();

        // 1. Writes inside .taggy/ (including local/ and sqlite WAL files) must be ignored.
        std::fs::write(local_dir(&root).join("scratch.tmp"), b"ignored").unwrap();
        std::fs::write(taggy_dir(&root).join("taggy.sqlite-wal"), b"ignored").unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(250)).is_err());

        // 2. Create workspace file -> must emit FsChanged.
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

        // 3. Add dynamic watched subdir -> fires FsChanged for file inside it.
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
        let root = dunce::canonicalize(dir.path()).unwrap();
        let deep = root.join("a/b/c");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("track.wav"), b"t").unwrap();

        let mut ws = crate::workspace::Workspace::init_and_open(&root).unwrap();
        let tag = ws.ensure_tag_path("music").unwrap();
        ws.tag_path("a/b/c/track.wav", crate::domain::EntryKind::File, tag)
            .unwrap();

        let watch_dirs = ws.managed_watch_dirs();
        assert!(watch_dirs.contains(&root.join("a")));
        assert!(watch_dirs.contains(&root.join("a/b")));
        assert!(watch_dirs.contains(&root.join("a/b/c")));

        let (_watcher, rx) = WorkspaceWatcher::start(
            root.clone(),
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

    #[test]
    fn watcher_drop_returns_without_blocking() {
        let dir = tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let cfg = init_workspace(&root).unwrap();

        let (watcher, _rx) = WorkspaceWatcher::start(
            root,
            cfg.ignore_patterns,
            Vec::new(),
            Duration::from_secs(2),
        )
        .unwrap();

        let start = Instant::now();
        drop(watcher);
        assert!(
            start.elapsed() < Duration::from_millis(250),
            "watcher drop blocked too long: {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn batch_accumulator_emits_rescan_on_error_overflow_and_batch_cap() {
        let dir = tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let cfg = init_workspace(&root).unwrap();

        // 1. Raw notify error -> RescanNeeded.
        let mut acc = BatchAccumulator::default();
        acc.ingest(&root, &cfg, Err(notify::Error::generic("queue overflow")));
        match acc.take_event() {
            Some(WatchEvent::RescanNeeded { reason }) => assert!(reason.contains("queue overflow")),
            other => panic!("expected RescanNeeded on error, got {other:?}"),
        }

        // 2. Event with Flag::Rescan (`need_rescan()`) -> RescanNeeded.
        let mut acc = BatchAccumulator::default();
        let mut ev = Event::new(notify::EventKind::Any).set_flag(notify::event::Flag::Rescan);
        ev.paths.push(root.join("a.png"));
        acc.ingest(&root, &cfg, Ok(ev));
        match acc.take_event() {
            Some(WatchEvent::RescanNeeded { reason }) => assert!(reason.contains("need_rescan")),
            other => panic!("expected RescanNeeded on Flag::Rescan, got {other:?}"),
        }

        // 3. Exceeding MAX_WATCH_BATCH_PATHS -> RescanNeeded instead of huge FsChanged batch.
        let mut acc = BatchAccumulator::default();
        let mut big = Event::new(notify::EventKind::Any);
        for i in 0..=(MAX_WATCH_BATCH_PATHS + 5) {
            big.paths.push(root.join(format!("file_{i}.png")));
        }
        acc.ingest(&root, &cfg, Ok(big));
        match acc.take_event() {
            Some(WatchEvent::RescanNeeded { reason }) => {
                assert!(reason.contains(&MAX_WATCH_BATCH_PATHS.to_string()));
            }
            other => panic!("expected RescanNeeded on batch cap, got {other:?}"),
        }

        // 4. Cached nested-workspace filtering suppresses nested files and invalidates on `.taggy`.
        let nested = root.join("child_ws");
        std::fs::create_dir_all(&nested).unwrap();
        let mut cache = NestedWorkspaceCache::default();
        assert!(is_workspace_fs_event(
            &root,
            &nested.join("a.wav"),
            &cfg,
            &mut cache
        ));
        init_workspace(&nested).unwrap();
        // Invalidate cache via `.taggy` event inside `child_ws`.
        assert!(!is_workspace_fs_event(
            &root,
            &nested.join(".taggy").join("config.toml"),
            &cfg,
            &mut cache
        ));
        assert!(!is_workspace_fs_event(
            &root,
            &nested.join("a.wav"),
            &cfg,
            &mut cache
        ));

        // 5. Multi-segment path globs filter matching events and descendants while keeping siblings.
        let glob_cfg = WorkspaceConfig {
            ignore_patterns: vec!["build/*.out".into(), "**/cache".into(), "logs/**".into()],
            ..WorkspaceConfig::default()
        };
        assert!(!is_workspace_fs_event(
            &root,
            &root.join("build/app.out"),
            &glob_cfg,
            &mut cache
        ));
        assert!(is_workspace_fs_event(
            &root,
            &root.join("build/sub/app.out"),
            &glob_cfg,
            &mut cache
        ));
        assert!(!is_workspace_fs_event(
            &root,
            &root.join("proj/cache/blob.bin"),
            &glob_cfg,
            &mut cache
        ));
        assert!(!is_workspace_fs_event(
            &root,
            &root.join("logs/2026/run.log"),
            &glob_cfg,
            &mut cache
        ));
        assert!(is_workspace_fs_event(
            &root,
            &root.join("proj/keep.wav"),
            &glob_cfg,
            &mut cache
        ));
    }
}
