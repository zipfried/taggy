use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::Result;

static ATOMIC_WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Atomically write `bytes` to `path` via a unique sibling `.tmp.<pid>.<seq>` file,
/// `sync_all`, and `fs::rename`.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let pid = std::process::id();

    let (mut file, tmp_path) = loop {
        let seq = ATOMIC_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate: PathBuf = parent.join(format!("{file_name}.tmp.{pid}.{seq}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => break (f, candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    };

    let write_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(())
}

pub const SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_EAGER_HASH_MAX_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceConfig {
    pub schema_version: u32,
    pub workspace_id: Uuid,
    #[serde(default = "default_ignore_patterns")]
    pub ignore_patterns: Vec<String>,
    #[serde(default = "default_eager_hash_max_bytes")]
    pub eager_hash_max_bytes: u64,
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            workspace_id: Uuid::now_v7(),
            ignore_patterns: default_ignore_patterns(),
            eager_hash_max_bytes: DEFAULT_EAGER_HASH_MAX_BYTES,
        }
    }
}

impl WorkspaceConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)?;
        Ok(toml::from_str(&content)?)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let content = toml::to_string_pretty(self)?;
        atomic_write(path, content.as_bytes())
    }

    pub fn should_ignore_name(&self, name: &str) -> bool {
        self.ignore_patterns
            .iter()
            .any(|pattern| matches_simple_glob(pattern, name))
    }
}

fn default_eager_hash_max_bytes() -> u64 {
    DEFAULT_EAGER_HASH_MAX_BYTES
}

pub fn default_ignore_patterns() -> Vec<String> {
    vec![
        ".git".into(),
        "node_modules".into(),
        "target".into(),
        ".venv".into(),
        "venv".into(),
        "__pycache__".into(),
        ".direnv".into(),
        ".cache".into(),
        ".DS_Store".into(),
        "Thumbs.db".into(),
        "desktop.ini".into(),
        ".syncthing.*.tmp".into(),
        "~syncthing~*".into(),
        "~$*".into(),
    ]
}

fn matches_simple_glob(pattern: &str, name: &str) -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let pat_lower = pattern.to_lowercase();
        let name_lower = name.to_lowercase();
        matches_simple_glob_exact(&pat_lower, &name_lower)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        matches_simple_glob_exact(pattern, name)
    }
}

fn matches_simple_glob_exact(pattern: &str, name: &str) -> bool {
    if !pattern.contains('*') {
        return pattern == name;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let mut rest = name;
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if i == 0 {
            if let Some(after) = rest.strip_prefix(part) {
                rest = after;
            } else {
                return false;
            }
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else if let Some(pos) = rest.find(part) {
            rest = &rest[pos + part.len()..];
        } else {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_glob_matches_expected_ignore_files() {
        let cfg = WorkspaceConfig::default();
        assert!(cfg.should_ignore_name(".git"));
        assert!(cfg.should_ignore_name("node_modules"));
        assert!(cfg.should_ignore_name("target"));
        assert!(cfg.should_ignore_name(".DS_Store"));
        assert!(cfg.should_ignore_name(".syncthing.foo.wav.tmp"));
        assert!(cfg.should_ignore_name("~$doc.docx"));
        assert!(!cfg.should_ignore_name("kick_01.wav"));

        #[cfg(any(windows, target_os = "macos"))]
        {
            assert!(cfg.should_ignore_name("thumbs.db"));
            assert!(cfg.should_ignore_name("THUMBS.DB"));
            assert!(cfg.should_ignore_name("DESKTOP.INI"));
            assert!(cfg.should_ignore_name(".SYNCTHING.foo.TMP"));
        }
    }

    #[test]
    fn atomic_config_save_roundtrips_without_leftover_tmp_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        let mut cfg = WorkspaceConfig::default();
        cfg.ignore_patterns.push("*.bak".into());
        cfg.save(&path).unwrap();

        let loaded = WorkspaceConfig::load(&path).unwrap();
        assert_eq!(loaded.workspace_id, cfg.workspace_id);
        assert_eq!(loaded.ignore_patterns, cfg.ignore_patterns);

        // Overwrite existing file atomically.
        cfg.eager_hash_max_bytes = 123_456;
        cfg.save(&path).unwrap();
        let loaded2 = WorkspaceConfig::load(&path).unwrap();
        assert_eq!(loaded2.eager_hash_max_bytes, 123_456);

        let entries: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["config.toml".to_string()]);
    }
}
