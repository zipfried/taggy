use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

const MAX_RECENT: usize = 12;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecentWorkspaces {
    #[serde(default)]
    pub recent: Vec<PathBuf>,
}

impl RecentWorkspaces {
    pub fn config_path() -> Option<PathBuf> {
        let dirs = ProjectDirs::from("dev", "taggy", "taggy")?;
        #[cfg(test)]
        {
            // Keep unit tests from polluting the user's real recent-workspace history.
            return Some(dirs.cache_dir().join("test-recent.toml"));
        }
        #[cfg(not(test))]
        {
            Some(dirs.config_dir().join("recent.toml"))
        }
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        let Ok(content) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        toml::from_str(&content).unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(content) = toml::to_string_pretty(self) {
            let _ = std::fs::write(path, content);
        }
    }

    pub fn push(&mut self, root: &Path) {
        let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        self.recent.retain(|p| p != &canonical);
        self.recent.insert(0, canonical);
        self.recent.truncate(MAX_RECENT);
        self.save();
    }

    pub fn remove(&mut self, root: &Path) {
        let before = self.recent.len();
        self.recent.retain(|p| p != root);
        if self.recent.len() != before {
            self.save();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_drops_only_matching_recent_entry() {
        let keep = PathBuf::from("keep-workspace");
        let drop = PathBuf::from("drop-workspace");
        let mut recent = RecentWorkspaces {
            recent: vec![keep.clone(), drop.clone()],
            ..Default::default()
        };

        recent.remove(&drop);
        assert_eq!(recent.recent, vec![keep.clone()]);

        recent.remove(&PathBuf::from("not-present"));
        assert_eq!(recent.recent, vec![keep]);
    }
}
