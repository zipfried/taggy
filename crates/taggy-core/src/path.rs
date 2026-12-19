use std::path::{Component, Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::error::{Result, TaggyError};

pub const TAGGY_DIR: &str = ".taggy";

/// Normalize an absolute path inside `root` into a portable POSIX-style,
/// Unicode NFC relative path. Rejects `.taggy` and anything beneath it.
pub fn normalize_rel_path(root: &Path, abs: &Path) -> Result<String> {
    let rel = abs
        .strip_prefix(root)
        .map_err(|_| TaggyError::InvalidPath(format!("outside workspace: {}", abs.display())))?;
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(os) => {
                let s = os.to_str().ok_or_else(|| {
                    TaggyError::InvalidPath(format!("non-utf8 path: {}", abs.display()))
                })?;
                if parts.is_empty() && s == TAGGY_DIR {
                    return Err(TaggyError::InvalidPath("cannot manage .taggy".into()));
                }
                parts.push(s.nfc().collect::<String>());
            }
            Component::CurDir => {}
            _ => {
                return Err(TaggyError::InvalidPath(format!(
                    "disallowed path component in {}",
                    abs.display()
                )));
            }
        }
    }
    if parts.is_empty() {
        return Err(TaggyError::InvalidPath("empty relative path".into()));
    }
    Ok(parts.join("/"))
}

/// Normalize a relative path string (`\` -> `/`, trims slashes, rejects `..`/`.`/empty/`.taggy`, NFC).
pub fn normalize_rel_str(rel: &str) -> Result<String> {
    let unified = rel.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in unified.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." {
            return Err(TaggyError::InvalidPath(format!("invalid segment in {rel}")));
        }
        if parts.is_empty() && seg == TAGGY_DIR {
            return Err(TaggyError::InvalidPath("cannot manage .taggy".into()));
        }
        parts.push(seg.nfc().collect::<String>());
    }
    if parts.is_empty() {
        return Err(TaggyError::InvalidPath("empty relative path".into()));
    }
    Ok(parts.join("/"))
}

/// Join a normalized relative path onto the workspace root.
pub fn join_rel_path(root: &Path, rel_path: &str) -> PathBuf {
    let mut out = root.to_path_buf();
    for seg in rel_path.split('/') {
        out.push(seg);
    }
    out
}

/// Return the parent relative path, or `None` for root-level entries.
pub fn rel_parent(rel_path: &str) -> Option<&str> {
    rel_path.rsplit_once('/').map(|(parent, _)| parent)
}

/// Return the final file or directory name of a relative path.
pub fn rel_name(rel_path: &str) -> &str {
    rel_path
        .rsplit_once('/')
        .map(|(_, name)| name)
        .unwrap_or(rel_path)
}

/// Validate and normalize a single tag path segment.
pub fn validate_tag_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(TaggyError::InvalidTagName("tag name cannot be empty".into()));
    }
    if trimmed.contains('/') || trimmed.contains('\0') || trimmed.contains('\r') || trimmed.contains('\n') {
        return Err(TaggyError::InvalidTagName(trimmed.to_string()));
    }
    if trimmed.starts_with('=') || trimmed.starts_with('-') {
        return Err(TaggyError::InvalidTagName(trimmed.to_string()));
    }
    Ok(trimmed.nfc().collect())
}

/// Validate and normalize a tag group name.
pub fn validate_tag_group_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(TaggyError::InvalidTagGroupName(
            "tag group name cannot be empty".into(),
        ));
    }
    if trimmed.contains('\0') || trimmed.contains('\r') || trimmed.contains('\n') {
        return Err(TaggyError::InvalidTagGroupName(trimmed.to_string()));
    }
    Ok(trimmed.nfc().collect())
}

/// Split a full tag path like `foo/bar/baz` into validated segments.
pub fn split_tag_path(path: &str) -> Result<Vec<String>> {
    let trimmed = path.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Err(TaggyError::InvalidTagName("tag path cannot be empty".into()));
    }
    trimmed.split('/').map(validate_tag_name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_nfd_to_nfc_and_separators() {
        // "e\u{0301}" (NFD) -> "\u{00e9}" (NFC)
        let nfd = "dir\\cafe\u{0301}.wav";
        let norm = normalize_rel_str(nfd).unwrap();
        assert_eq!(norm, "dir/caf\u{00e9}.wav");
    }

    #[test]
    fn rejects_dot_taggy_and_parent_traversal() {
        assert!(normalize_rel_str(".taggy/config.toml").is_err());
        assert!(normalize_rel_str("a/../b").is_err());
        assert!(normalize_rel_str("").is_err());
    }

    #[test]
    fn validates_tag_names() {
        assert_eq!(validate_tag_name("  drums  ").unwrap(), "drums");
        assert!(validate_tag_name("").is_err());
        assert!(validate_tag_name("a/b").is_err());
        assert!(validate_tag_name("=drums").is_err());
        assert!(validate_tag_name("-drums").is_err());
        assert_eq!(
            split_tag_path("foo/bar/baz").unwrap(),
            vec!["foo", "bar", "baz"]
        );
    }
}
