use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::logging;

const MAX_RECENT: usize = 12;

static CONFIG_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Atomically write `content` to `path` via a unique sibling temp file, `sync_all`, and rename.
fn write_atomic(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml");
    let pid = std::process::id();
    let seq = CONFIG_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!("{file_name}.tmp.{pid}.{seq}"));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(content)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }

    Ok(())
}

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
        let content = match std::fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) => {
                if err.kind() != std::io::ErrorKind::NotFound {
                    logging::warn(format!(
                        "failed to read recent workspaces from {}: {err}",
                        path.display()
                    ));
                }
                return Self::default();
            }
        };
        match toml::from_str(&content) {
            Ok(parsed) => parsed,
            Err(err) => {
                logging::warn(format!(
                    "failed to parse recent workspaces from {}: {err}",
                    path.display()
                ));
                Self::default()
            }
        }
    }

    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        self.save_to(&path);
    }

    pub fn save_to(&self, path: &Path) {
        match toml::to_string_pretty(self) {
            Ok(content) => {
                if let Err(err) = write_atomic(path, content.as_bytes()) {
                    logging::warn(format!(
                        "failed to save recent workspaces to {}: {err}",
                        path.display()
                    ));
                }
            }
            Err(err) => {
                logging::warn(format!("failed to serialize recent workspaces: {err}"));
            }
        }
    }

    #[cfg(test)]
    pub fn push(&mut self, root: &Path) {
        self.push_with_save(root, true);
    }

    pub fn push_with_save(&mut self, root: &Path, persist: bool) {
        let canonical =
            dunce::canonicalize(root).unwrap_or_else(|_| dunce::simplified(root).to_path_buf());
        self.recent.retain(|p| p != &canonical);
        self.recent.insert(0, canonical);
        self.recent.truncate(MAX_RECENT);
        if persist {
            self.save();
        }
    }

    #[cfg(test)]
    pub fn remove(&mut self, root: &Path) {
        self.remove_with_save(root, true);
    }

    pub fn remove_with_save(&mut self, root: &Path, persist: bool) {
        let before = self.recent.len();
        self.recent.retain(|p| p != root);
        if persist && self.recent.len() != before {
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

    #[test]
    fn push_normalizes_verbatim_paths_and_deduplicates() {
        let dir = tempfile::tempdir().unwrap();
        let mut recent = RecentWorkspaces::default();

        recent.push(dir.path());
        assert_eq!(recent.recent.len(), 1);
        let stored = &recent.recent[0];
        let stored_str = stored.to_string_lossy();
        assert!(
            !stored_str.starts_with(r"\\?\"),
            "RecentWorkspaces::push must strip verbatim prefix: {stored_str}"
        );

        // Pushing the same path again (or via Windows verbatim prefix) must deduplicate.
        #[cfg(windows)]
        {
            let verbatim = PathBuf::from(format!(r"\\?\{}", stored.display()));
            recent.push(&verbatim);
            assert_eq!(recent.recent.len(), 1);
            assert!(!recent.recent[0].to_string_lossy().starts_with(r"\\?\"));
        }
        #[cfg(not(windows))]
        {
            recent.push(dir.path());
            assert_eq!(recent.recent.len(), 1);
        }
    }

    #[test]
    fn atomic_config_save_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recent.toml");

        let first = RecentWorkspaces {
            recent: vec![PathBuf::from("ws-one")],
        };
        first.save_to(&path);
        assert_eq!(RecentWorkspaces::load_from(&path).recent, first.recent);

        // Overwrite existing file atomically.
        let second = RecentWorkspaces {
            recent: vec![PathBuf::from("ws-two"), PathBuf::from("ws-one")],
        };
        second.save_to(&path);
        assert_eq!(RecentWorkspaces::load_from(&path).recent, second.recent);

        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(
            leftovers.is_empty(),
            "atomic save left temp files behind: {leftovers:?}"
        );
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

pub const DEFAULT_RECENT_TAGS_LIMIT: usize = taggy_core::MAX_RECENT_TAGS;
pub const MIN_RECENT_TAGS_LIMIT: usize = 0;
pub const MAX_RECENT_TAGS_LIMIT: usize = 200;

pub fn clamp_recent_tags_limit(limit: usize) -> usize {
    limit.clamp(MIN_RECENT_TAGS_LIMIT, MAX_RECENT_TAGS_LIMIT)
}

fn default_recent_tags_limit() -> usize {
    DEFAULT_RECENT_TAGS_LIMIT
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
    #[serde(default = "default_grid_cell_w")]
    pub grid_cell_w: f32,
    #[serde(default)]
    pub grid_cover: bool,
    #[serde(default)]
    pub theme: ThemePreference,
    #[serde(default)]
    pub language: crate::i18n::LanguagePreference,
    #[serde(default = "default_recent_tags_limit")]
    pub recent_tags_limit: usize,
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
            grid_cell_w: default_grid_cell_w(),
            grid_cover: false,
            theme: ThemePreference::default(),
            language: crate::i18n::LanguagePreference::default(),
            recent_tags_limit: default_recent_tags_limit(),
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
        let content = match std::fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) => {
                if err.kind() != std::io::ErrorKind::NotFound {
                    logging::warn(format!(
                        "failed to read UI prefs from {}: {err}",
                        path.display()
                    ));
                }
                return Self::default();
            }
        };
        match toml::from_str(&content) {
            Ok(parsed) => parsed,
            Err(err) => {
                logging::warn(format!(
                    "failed to parse UI prefs from {}: {err}",
                    path.display()
                ));
                Self::default()
            }
        }
    }

    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        self.save_to(&path);
    }

    pub fn save_to(&self, path: &Path) {
        match toml::to_string_pretty(self) {
            Ok(content) => {
                if let Err(err) = write_atomic(path, content.as_bytes()) {
                    logging::warn(format!(
                        "failed to save UI prefs to {}: {err}",
                        path.display()
                    ));
                }
            }
            Err(err) => {
                logging::warn(format!("failed to serialize UI prefs: {err}"));
            }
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
            grid_cell_w: 208.0,
            grid_cover: true,
            theme: ThemePreference::Light,
            language: crate::i18n::LanguagePreference::ZhCn,
            recent_tags_limit: 24,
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
        assert_eq!(decoded.sidebar_width, 216.0);
        assert_eq!(decoded.sidebar_mode, "tags");
        assert!(!decoded.preview_open);
        assert_eq!(decoded.preview_width, 296.0);
        assert_eq!(decoded.view_mode, "list");
        assert_eq!(decoded.sort_order, "name");
        assert!(!decoded.grid_cover);
        assert_eq!(decoded.theme, ThemePreference::System);
        assert_eq!(decoded.recent_tags_limit, DEFAULT_RECENT_TAGS_LIMIT);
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
            ..UiPrefs::default()
        };
        prefs.save_to(&path);
        let loaded = UiPrefs::load_from(&path);
        assert_eq!(loaded, prefs);
    }
}

fn default_dir_recursive() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceUiState {
    #[serde(default = "default_dir_recursive")]
    pub dir_recursive: bool,
    #[serde(default)]
    pub expanded_tags: Vec<String>,
    #[serde(default)]
    pub expanded_dirs: Vec<String>,
    #[serde(default)]
    pub collapsed_dividers: Vec<String>,
}

impl Default for WorkspaceUiState {
    fn default() -> Self {
        Self {
            dir_recursive: true,
            expanded_tags: Vec::new(),
            expanded_dirs: Vec::new(),
            collapsed_dividers: Vec::new(),
        }
    }
}

impl WorkspaceUiState {
    pub fn path_for(ws_root: &Path) -> PathBuf {
        taggy_core::workspace_fs::local_dir(ws_root).join("ui_state.toml")
    }

    pub fn load_from(path: &Path) -> Self {
        let content = match std::fs::read_to_string(path) {
            Ok(c) => c,
            Err(err) => {
                if err.kind() != std::io::ErrorKind::NotFound {
                    logging::warn(format!(
                        "failed to read workspace UI state from {}: {err}",
                        path.display()
                    ));
                }
                return Self::default();
            }
        };
        match toml::from_str(&content) {
            Ok(parsed) => parsed,
            Err(err) => {
                logging::warn(format!(
                    "failed to parse workspace UI state from {}: {err}",
                    path.display()
                ));
                Self::default()
            }
        }
    }

    pub fn save_to(&self, path: &Path) {
        if let Some(parent) = path.parent()
            && let Err(err) = std::fs::create_dir_all(parent)
        {
            logging::warn(format!(
                "failed to create dir for workspace UI state {}: {err}",
                path.display()
            ));
            return;
        }
        match toml::to_string_pretty(self) {
            Ok(content) => {
                if let Err(err) = taggy_core::config::atomic_write(path, content.as_bytes()) {
                    logging::warn(format!(
                        "failed to save workspace UI state to {}: {err}",
                        path.display()
                    ));
                }
            }
            Err(err) => {
                logging::warn(format!("failed to serialize workspace UI state: {err}"));
            }
        }
    }
}
