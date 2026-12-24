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
            Some(dirs.cache_dir().join("test-recent.toml"))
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
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(content) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        toml::from_str(&content).unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        self.save_to(&path);
    }

    pub fn save_to(&self, path: &Path) {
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
        };

        recent.remove(&drop);
        assert_eq!(recent.recent, vec![keep.clone()]);

        recent.remove(&PathBuf::from("not-present"));
        assert_eq!(recent.recent, vec![keep]);
    }
}

fn default_sidebar_visible() -> bool {
    true
}

fn default_sidebar_width() -> f32 {
    crate::theme::SIDEBAR_DEFAULT_W
}

fn default_sidebar_mode() -> String {
    "tags".to_string()
}

fn default_preview_width() -> f32 {
    crate::theme::DRAWER_DEFAULT_W
}

fn default_view_mode() -> String {
    "list".to_string()
}

fn default_sort_order() -> String {
    "name".to_string()
}

fn default_grid_cell_w() -> f32 {
    crate::theme::GRID_CELL_W
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    #[default]
    System,
    Dark,
    Light,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiPrefs {
    #[serde(default)]
    pub window_x: Option<f32>,
    #[serde(default)]
    pub window_y: Option<f32>,
    #[serde(default)]
    pub window_w: Option<f32>,
    #[serde(default)]
    pub window_h: Option<f32>,
    #[serde(default = "default_sidebar_visible")]
    pub sidebar_visible: bool,
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: f32,
    #[serde(default = "default_sidebar_mode")]
    pub sidebar_mode: String,
    #[serde(default)]
    pub preview_open: bool,
    #[serde(default = "default_preview_width")]
    pub preview_width: f32,
    #[serde(default = "default_view_mode")]
    pub view_mode: String,
    #[serde(default = "default_sort_order")]
    pub sort_order: String,
    #[serde(default)]
    pub auto_audition: bool,
    #[serde(default = "default_grid_cell_w")]
    pub grid_cell_w: f32,
    #[serde(default)]
    pub grid_cover: bool,
    #[serde(default)]
    pub theme: ThemePreference,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            window_x: None,
            window_y: None,
            window_w: None,
            window_h: None,
            sidebar_visible: default_sidebar_visible(),
            sidebar_width: default_sidebar_width(),
            sidebar_mode: default_sidebar_mode(),
            preview_open: false,
            preview_width: default_preview_width(),
            view_mode: default_view_mode(),
            sort_order: default_sort_order(),
            auto_audition: false,
            grid_cell_w: default_grid_cell_w(),
            grid_cover: false,
            theme: ThemePreference::default(),
        }
    }
}

impl UiPrefs {
    pub fn config_path() -> Option<PathBuf> {
        let dirs = ProjectDirs::from("dev", "taggy", "taggy")?;
        #[cfg(test)]
        {
            // Keep unit tests from polluting the user's real UI preferences.
            Some(dirs.cache_dir().join("test-ui.toml"))
        }
        #[cfg(not(test))]
        {
            Some(dirs.config_dir().join("ui.toml"))
        }
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(content) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        toml::from_str(&content).unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        self.save_to(&path);
    }

    pub fn save_to(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(content) = toml::to_string_pretty(self) {
            let _ = std::fs::write(path, content);
        }
    }
}

#[cfg(test)]
mod ui_prefs_tests {
    use super::*;

    #[test]
    fn ui_prefs_toml_round_trip() {
        let prefs = UiPrefs {
            window_x: Some(120.5),
            window_y: Some(80.0),
            window_w: Some(1440.0),
            window_h: Some(900.0),
            sidebar_visible: false,
            sidebar_width: 260.0,
            sidebar_mode: "dirs".to_string(),
            preview_open: true,
            preview_width: 340.0,
            view_mode: "grid".to_string(),
            sort_order: "date".to_string(),
            auto_audition: true,
            grid_cell_w: 208.0,
            grid_cover: true,
            theme: ThemePreference::Light,
        };

        let encoded = toml::to_string_pretty(&prefs).unwrap();
        let decoded: UiPrefs = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded, prefs);
    }

    #[test]
    fn ui_prefs_defaults_apply_for_missing_fields() {
        let decoded: UiPrefs = toml::from_str("").unwrap();
        assert_eq!(decoded, UiPrefs::default());
        assert!(decoded.sidebar_visible);
        assert_eq!(decoded.sidebar_width, 224.0);
        assert_eq!(decoded.sidebar_mode, "tags");
        assert!(!decoded.preview_open);
        assert_eq!(decoded.preview_width, 280.0);
        assert_eq!(decoded.view_mode, "list");
        assert_eq!(decoded.sort_order, "name");
        assert!(!decoded.auto_audition);
        assert!(!decoded.grid_cover);
        assert_eq!(decoded.theme, ThemePreference::System);
        assert_eq!(decoded.window_x, None);
    }

    #[test]
    fn ui_prefs_save_and_load_isolated_in_test() {
        let cfg_path = UiPrefs::config_path().unwrap();
        assert_eq!(
            cfg_path.file_name().and_then(|n| n.to_str()),
            Some("test-ui.toml")
        );

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui.toml");
        let prefs = UiPrefs {
            window_w: Some(1280.0),
            sidebar_mode: "dirs".to_string(),
            view_mode: "grid".to_string(),
            auto_audition: true,
            ..UiPrefs::default()
        };
        prefs.save_to(&path);
        let loaded = UiPrefs::load_from(&path);
        assert_eq!(loaded, prefs);
    }
}
