use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};

use crate::config::WorkspaceConfig;
use crate::error::Result;
use crate::id::DeviceId;
use crate::path::TAGGY_DIR;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    FsChanged(Vec<PathBuf>),
    OplogChanged,
}

pub struct WorkspaceWatcher {
    _watcher: RecommendedWatcher,
    stop_tx: Option<mpsc::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl WorkspaceWatcher {
    pub fn start(
        root: PathBuf,
        own_device_id: DeviceId,
        ignore_patterns: Vec<String>,
        debounce: Duration,
    ) -> Result<(Self, Receiver<WatchEvent>)> {
        let (raw_tx, raw_rx) = mpsc::channel::<notify::Result<Event>>();
        let (out_tx, out_rx) = mpsc::channel::<WatchEvent>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        let mut watcher = notify::recommended_watcher(move |res| {
            let _ = raw_tx.send(res);
        })?;
        watcher.watch(&root, RecursiveMode::Recursive)?;

        let own_oplog_name = format!("{own_device_id}.jsonl");
        let cfg = WorkspaceConfig {
            ignore_patterns,
            ..WorkspaceConfig::default()
        };

        let worker = thread::spawn(move || {
            let mut pending_fs: BTreeSet<PathBuf> = BTreeSet::new();
            let mut pending_oplog = false;

            loop {
                if stop_rx.try_recv().is_ok() {
                    break;
                }
                let timeout = if pending_fs.is_empty() && !pending_oplog {
                    Duration::from_millis(100)
                } else {
                    debounce
                };
                match raw_rx.recv_timeout(timeout) {
                    Ok(Ok(event)) => {
                        for path in event.paths {
                            match classify_path(&root, &path, &own_oplog_name, &cfg) {
                                PathClass::Ignore => {}
                                PathClass::ForeignOplog => {
                                    pending_oplog = true;
                                }
                                PathClass::WorkspaceFs => {
                                    pending_fs.insert(path);
                                }
                            }
                        }
                    }
                    Ok(Err(_)) => {}
                    Err(RecvTimeoutError::Timeout) => {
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
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        Ok((
            Self {
                _watcher: watcher,
                stop_tx: Some(stop_tx),
                worker: Some(worker),
            },
            out_rx,
        ))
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

    // Events inside root `.taggy/`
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

    // Ignore temp/OS junk anywhere in path
    if comps.iter().any(|name| cfg.should_ignore_name(name)) {
        return PathClass::Ignore;
    }

    // Ignore events inside nested `.taggy/` sub-workspaces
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

        let (_watcher, rx) = WorkspaceWatcher::start(
            root.clone(),
            own_dev,
            cfg.ignore_patterns,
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
    }
}
