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
        if name.is_empty() {
            return false;
        }
        let target = normalize_case(name);
        self.ignore_patterns.iter().any(|pattern| {
            let norm_pat = normalize_glob_str(pattern);
            !norm_pat.is_empty()
                && !norm_pat.contains('/')
                && matches_segment_glob_exact(&norm_pat, &target)
        })
    }

    /// Match a workspace-relative path against `ignore_patterns`.
    /// - Single-segment patterns (no `/` after normalizing) match any segment of `rel_path`.
    /// - Multi-segment patterns match from the workspace root with `*` (single segment),
    ///   `?` (single non-`/` char), and `**` (zero or more segments; trailing `/**` matches
    ///   entries inside the directory). Also matches ancestor prefixes so ignored directories
    ///   consistently suppress events for their descendants.
    pub fn should_ignore_rel_path(&self, rel_path: &str) -> bool {
        let norm_rel = normalize_glob_str(rel_path);
        let path_segs: Vec<&str> = split_path_segments(&norm_rel);
        if path_segs.is_empty() {
            return false;
        }
        self.ignore_patterns.iter().any(|pattern| {
            let norm_pat = normalize_glob_str(pattern);
            if norm_pat.is_empty() {
                return false;
            }
            if !norm_pat.contains('/') {
                path_segs
                    .iter()
                    .any(|seg| matches_segment_glob_exact(&norm_pat, seg))
            } else {
                let pat_segs = split_pattern_segments(&norm_pat);
                if pat_segs.is_empty() {
                    return false;
                }
                (1..=path_segs.len()).any(|end| matches_path_segments(&pat_segs, &path_segs[..end]))
            }
        })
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

fn normalize_case(s: &str) -> String {
    #[cfg(any(windows, target_os = "macos"))]
    {
        s.to_lowercase()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        s.to_string()
    }
}

fn normalize_glob_str(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    let mut s = replaced.as_str();
    loop {
        if let Some(rest) = s.strip_prefix("./") {
            s = rest;
        } else if let Some(rest) = s.strip_prefix('/') {
            s = rest;
        } else {
            break;
        }
    }
    normalize_case(s.trim_end_matches('/'))
}

fn split_path_segments(norm: &str) -> Vec<&str> {
    norm.split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect()
}

fn split_pattern_segments(norm: &str) -> Vec<&str> {
    let mut segs = Vec::new();
    for seg in norm.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == "**" && segs.last() == Some(&"**") {
            continue;
        }
        segs.push(seg);
    }
    segs
}

fn matches_path_segments(pattern: &[&str], path: &[&str]) -> bool {
    if pattern.is_empty() || path.is_empty() {
        return false;
    }
    if let Some(prefix) = pattern.strip_suffix(&["**"]) {
        if prefix.is_empty() {
            return true;
        }
        // Trailing `/**` matches everything *inside* the directory, not the directory itself.
        return (1..path.len()).any(|end| matches_path_segments_core(prefix, &path[..end]));
    }
    matches_path_segments_core(pattern, path)
}

fn matches_path_segments_core(pattern: &[&str], path: &[&str]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < path.len() {
        if pi < pattern.len() && pattern[pi] == "**" {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if pi < pattern.len() && matches_segment_glob_exact(pattern[pi], path[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < pattern.len() && pattern[pi] == "**" {
        pi += 1;
    }
    pi == pattern.len()
}

fn matches_segment_glob_exact(pattern: &str, text: &str) -> bool {
    if !pattern.contains(['*', '?']) {
        return pattern == text;
    }
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < text.len() {
        let pch = pattern[pi..].chars().next();
        let tch = text[ti..].chars().next().unwrap();
        match pch {
            Some('*') => {
                star_pi = Some(pi);
                pi += 1;
                star_ti = ti;
            }
            Some('?') => {
                pi += 1;
                ti += tch.len_utf8();
            }
            Some(c) if c == tch => {
                pi += c.len_utf8();
                ti += tch.len_utf8();
            }
            _ => {
                if let Some(sp) = star_pi {
                    pi = sp + 1;
                    let skipped = text[star_ti..].chars().next().unwrap();
                    star_ti += skipped.len_utf8();
                    ti = star_ti;
                } else {
                    return false;
                }
            }
        }
    }

    while pattern[pi..].starts_with('*') {
        pi += 1;
    }
    pi == pattern.len()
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
    fn rel_path_globs_match_single_and_multi_segment_patterns() {
        let cfg = WorkspaceConfig {
            ignore_patterns: vec![
                ".git".into(),
                "*.tmp".into(),
                "build/*.tmp".into(),
                "**/cache".into(),
                "logs/**".into(),
                "a/**/b/*.bak".into(),
                "track_?.wav".into(),
                "./exports\\draft_*".into(),
                "/renders/*.exr".into(),
                "".into(),
                "./".into(),
            ],
            ..WorkspaceConfig::default()
        };

        // Single-segment patterns still match any segment in rel_path and ignore multi-seg in should_ignore_name
        assert!(cfg.should_ignore_name(".git"));
        assert!(cfg.should_ignore_name("foo.tmp"));
        assert!(cfg.should_ignore_name("track_1.wav"));
        assert!(!cfg.should_ignore_name("track_10.wav"));
        assert!(!cfg.should_ignore_name("draft_1"));
        assert!(cfg.should_ignore_rel_path(".git"));
        assert!(cfg.should_ignore_rel_path("sub/.git"));
        assert!(cfg.should_ignore_rel_path("sub/.git/config"));
        assert!(cfg.should_ignore_rel_path("dir/foo.tmp"));

        // `build/*.tmp` (single-segment wildcard does not cross `/`)
        assert!(cfg.should_ignore_rel_path("build/out.tmp"));
        assert!(cfg.should_ignore_rel_path("build/dir.tmp/nested.wav"));
        assert!(!cfg.should_ignore_rel_path("build/out.wav"));
        assert!(!cfg.should_ignore_rel_path("other/build/out.wav"));
        // Use a dedicated pattern without `*.tmp` to verify `*` doesn't cross `/` or float
        let scoped = WorkspaceConfig {
            ignore_patterns: vec!["build/*.out".into()],
            ..WorkspaceConfig::default()
        };
        assert!(scoped.should_ignore_rel_path("build/app.out"));
        assert!(!scoped.should_ignore_rel_path("build/sub/app.out"));
        assert!(!scoped.should_ignore_rel_path("other/build/app.out"));
        assert!(!scoped.should_ignore_rel_path("build/app.wav"));

        // `**/cache` matches root, nested, and descendants inside cache
        assert!(cfg.should_ignore_rel_path("cache"));
        assert!(cfg.should_ignore_rel_path("cache/index.bin"));
        assert!(cfg.should_ignore_rel_path("a/b/cache"));
        assert!(cfg.should_ignore_rel_path("a/b/cache/data.bin"));
        assert!(!cfg.should_ignore_rel_path("a/b/mycache"));

        // `logs/**` matches entries inside logs/, not logs itself
        assert!(!cfg.should_ignore_rel_path("logs"));
        assert!(cfg.should_ignore_rel_path("logs/app.log"));
        assert!(cfg.should_ignore_rel_path("logs/2026/app.log"));
        assert!(!cfg.should_ignore_rel_path("sub/logs/app.log"));

        // `a/**/b/*.bak` matches zero or more middle segments
        assert!(cfg.should_ignore_rel_path("a/b/file.bak"));
        assert!(cfg.should_ignore_rel_path("a/x/b/file.bak"));
        assert!(cfg.should_ignore_rel_path("a/x/y/b/file.bak"));
        assert!(!cfg.should_ignore_rel_path("a/b/sub/file.bak"));
        assert!(!cfg.should_ignore_rel_path("z/a/b/file.bak"));
        assert!(!cfg.should_ignore_rel_path("a/b/file.wav"));

        // `?` matches exactly one char (including Unicode)
        assert!(cfg.should_ignore_rel_path("dir/track_a.wav"));
        assert!(cfg.should_ignore_rel_path("dir/track_é.wav"));
        assert!(!cfg.should_ignore_rel_path("dir/track_.wav"));
        assert!(!cfg.should_ignore_rel_path("dir/track_ab.wav"));

        // Leading `./`, `/`, and backslash normalization
        assert!(cfg.should_ignore_rel_path("exports/draft_01.wav"));
        assert!(cfg.should_ignore_rel_path("exports\\draft_02.wav"));
        assert!(cfg.should_ignore_rel_path("./exports/draft_03.wav"));
        assert!(cfg.should_ignore_rel_path("/renders/frame01.exr"));
        assert!(!cfg.should_ignore_rel_path("sub/exports/draft_01.wav"));
        assert!(!cfg.should_ignore_rel_path("renders/sub/frame01.exr"));
        assert!(!cfg.should_ignore_rel_path(""));
        assert!(!cfg.should_ignore_rel_path("./"));

        // Case-sensitivity matches platform semantics
        #[cfg(any(windows, target_os = "macos"))]
        {
            assert!(cfg.should_ignore_rel_path("LOGS/App.Log"));
            assert!(cfg.should_ignore_rel_path("A/X/B/FILE.BAK"));
            assert!(cfg.should_ignore_rel_path("EXPORTS/DRAFT_99.WAV"));
            assert!(cfg.should_ignore_rel_path("Sub/Cache/Item"));
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            assert!(!cfg.should_ignore_rel_path("LOGS/App.Log"));
            assert!(!cfg.should_ignore_rel_path("A/X/B/FILE.BAK"));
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
