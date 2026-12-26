use std::path::{Path, PathBuf};

use crate::config::WorkspaceConfig;
use crate::db::open_db;
use crate::error::{Result, TaggyError};
use crate::path::TAGGY_DIR;

pub fn taggy_dir(root: &Path) -> PathBuf {
    root.join(TAGGY_DIR)
}

pub fn config_path(root: &Path) -> PathBuf {
    taggy_dir(root).join("config.toml")
}

pub fn gitignore_path(root: &Path) -> PathBuf {
    taggy_dir(root).join(".gitignore")
}

pub fn db_path(root: &Path) -> PathBuf {
    taggy_dir(root).join("taggy.sqlite")
}

pub fn local_dir(root: &Path) -> PathBuf {
    taggy_dir(root).join("local")
}

pub fn lock_path(root: &Path) -> PathBuf {
    local_dir(root).join("workspace.lock")
}

pub fn thumbs_dir(root: &Path) -> PathBuf {
    local_dir(root).join("thumbs")
}

pub(crate) fn legacy_oplog_dir(root: &Path) -> PathBuf {
    taggy_dir(root).join("oplog")
}

pub(crate) fn legacy_index_db_path(root: &Path) -> PathBuf {
    local_dir(root).join("index.sqlite")
}

/// Returns true iff `dir` is a valid Taggy workspace root (contains `.taggy/config.toml`).
pub fn is_workspace_root(dir: &Path) -> bool {
    config_path(dir).is_file()
}

/// Returns true iff `dir` is a strict subdirectory of `root` that itself hosts a `.taggy/` dir.
pub fn is_nested_workspace_dir(root: &Path, dir: &Path) -> bool {
    dir != root && taggy_dir(dir).is_dir()
}

/// Initialize a new Taggy workspace in `dir` with SQLite WAL storage (`.taggy/taggy.sqlite`).
pub fn init_workspace(dir: &Path) -> Result<WorkspaceConfig> {
    if !dir.is_dir() {
        return Err(TaggyError::InvalidPath(format!(
            "directory does not exist: {}",
            dir.display()
        )));
    }
    if is_workspace_root(dir) {
        return Err(TaggyError::AlreadyInitialized(dir.to_path_buf()));
    }

    std::fs::create_dir_all(taggy_dir(dir))?;
    std::fs::create_dir_all(local_dir(dir))?;

    let gi = gitignore_path(dir);
    if !gi.exists() {
        std::fs::write(&gi, "local/\ntaggy.sqlite-wal\ntaggy.sqlite-shm\n")?;
    }

    let cfg = WorkspaceConfig::default();
    cfg.save(&config_path(dir))?;

    let _conn = open_db(&db_path(dir))?;
    Ok(cfg)
}

/// Ensure the directory is a valid Taggy workspace and load its config.
pub fn load_workspace_config(root: &Path) -> Result<WorkspaceConfig> {
    if !is_workspace_root(root) {
        return Err(TaggyError::NotAWorkspace(root.to_path_buf()));
    }
    WorkspaceConfig::load(&config_path(root))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn init_creates_expected_layout_and_rejects_duplicate() {
        let dir = tempdir().unwrap();
        assert!(!is_workspace_root(dir.path()));

        let cfg = init_workspace(dir.path()).unwrap();
        assert_eq!(cfg.schema_version, 1);
        assert!(is_workspace_root(dir.path()));
        assert!(db_path(dir.path()).is_file());
        assert!(local_dir(dir.path()).is_dir());
        assert!(!legacy_oplog_dir(dir.path()).exists());
        assert!(!local_dir(dir.path()).join("device.toml").exists());
        assert_eq!(
            std::fs::read_to_string(gitignore_path(dir.path())).unwrap(),
            "local/\ntaggy.sqlite-wal\ntaggy.sqlite-shm\n"
        );

        assert!(matches!(
            init_workspace(dir.path()),
            Err(TaggyError::AlreadyInitialized(_))
        ));
    }

    #[test]
    fn detects_nested_workspace_boundary() {
        let root = tempdir().unwrap();
        let sub = root.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        init_workspace(root.path()).unwrap();
        assert!(!is_nested_workspace_dir(root.path(), root.path()));
        assert!(!is_nested_workspace_dir(root.path(), &sub));

        init_workspace(&sub).unwrap();
        assert!(is_nested_workspace_dir(root.path(), &sub));
    }
}
