use std::path::Path;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::Result;
use crate::id::DeviceId;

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
        std::fs::write(path, content)?;
        Ok(())
    }

    pub fn should_ignore_name(&self, name: &str) -> bool {
        self.ignore_patterns
            .iter()
            .any(|pattern| matches_simple_glob(pattern, name))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceConfig {
    pub device_id: DeviceId,
}

impl DeviceConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)?;
        Ok(toml::from_str(&content)?)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let content = toml::to_string_pretty(self)?;
        std::fs::write(path, content)?;
        Ok(())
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
    }
}
