use std::path::{Path, PathBuf};

use crate::config::{DeviceConfig, WorkspaceConfig};
use crate::error::{Result, TaggyError};
use crate::id::DeviceId;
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

pub fn oplog_dir(root: &Path) -> PathBuf {
    taggy_dir(root).join("oplog")
}

pub fn snapshots_dir(root: &Path) -> PathBuf {
    taggy_dir(root).join("snapshots")
}

pub fn local_dir(root: &Path) -> PathBuf {
    taggy_dir(root).join("local")
}

pub fn device_config_path(root: &Path) -> PathBuf {
    local_dir(root).join("device.toml")
}

pub fn index_db_path(root: &Path) -> PathBuf {
    local_dir(root).join("index.sqlite")
}

pub fn thumbs_dir(root: &Path) -> PathBuf {
    local_dir(root).join("thumbs")
}

pub fn oplog_file_path(root: &Path, device_id: DeviceId) -> PathBuf {
    oplog_dir(root).join(format!("{device_id}.jsonl"))
}

/// Returns true iff `dir` is a valid Taggy workspace root (contains `.taggy/config.toml`).
pub fn is_workspace_root(dir: &Path) -> bool {
    config_path(dir).is_file()
}

/// Returns true iff `dir` is a strict subdirectory of `root` that itself hosts a `.taggy/` dir.
pub fn is_nested_workspace_dir(root: &Path, dir: &Path) -> bool {
    dir != root && taggy_dir(dir).is_dir()
}

/// Initialize a new Taggy workspace in `dir`.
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

    std::fs::create_dir_all(oplog_dir(dir))?;
    std::fs::create_dir_all(snapshots_dir(dir))?;
    std::fs::create_dir_all(local_dir(dir))?;

    let gi = gitignore_path(dir);
    if !gi.exists() {
        std::fs::write(&gi, "local/\n")?;
    }

    let cfg = WorkspaceConfig::default();
    cfg.save(&config_path(dir))?;

    let _ = load_or_init_device_id(dir)?;
    Ok(cfg)
}

/// Load the local device ID, creating `.taggy/local/device.toml` if absent.
pub fn load_or_init_device_id(root: &Path) -> Result<DeviceId> {
    let path = device_config_path(root);
    if path.is_file() {
        return Ok(DeviceConfig::load(&path)?.device_id);
    }
    std::fs::create_dir_all(local_dir(root))?;
    let cfg = DeviceConfig {
        device_id: DeviceId::new_v4(),
    };
    cfg.save(&path)?;
    Ok(cfg.device_id)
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
        assert!(oplog_dir(dir.path()).is_dir());
        assert!(local_dir(dir.path()).is_dir());
        assert_eq!(
            std::fs::read_to_string(gitignore_path(dir.path())).unwrap(),
            "local/\n"
        );

        let dev1 = load_or_init_device_id(dir.path()).unwrap();
        let dev2 = load_or_init_device_id(dir.path()).unwrap();
        assert_eq!(dev1, dev2);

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
