use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::error::{Result, TaggyError};

pub const TAGGY_DIR: &str = ".taggy";

fn strip_verbatim_str(s: &str) -> Cow<'_, str> {
    if s.len() >= 8 && s[..8].eq_ignore_ascii_case(r"\\?\UNC\") {
        Cow::Owned(format!(r"\\{}", &s[8..]))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        Cow::Borrowed(rest)
    } else {
        Cow::Borrowed(s)
    }
}

fn strip_verbatim_path(p: &Path) -> PathBuf {
    let simplified = dunce::simplified(p);
    if let Some(s) = simplified.to_str() {
        PathBuf::from(strip_verbatim_str(s).as_ref())
    } else {
        simplified.to_path_buf()
    }
}

/// Strip `root` prefix from `abs`, symmetrically handling Windows verbatim (`\\?\`, `\\?\UNC\`)
/// prefixes and case-insensitive Windows drive/root matching.
pub(crate) fn strip_workspace_prefix(root: &Path, abs: &Path) -> Option<PathBuf> {
    let root_clean = strip_verbatim_path(root);
    let abs_clean = strip_verbatim_path(abs);

    if let Ok(rel) = abs_clean.strip_prefix(&root_clean) {
        return Some(rel.to_path_buf());
    }

    // Fallback for Windows drive-letter / root-casing differences (e.g. `\\?\C:\ws` vs `c:\ws\sub\a.png`),
    // as well as cross-platform unit tests exercising Windows-style paths.
    let root_comps: Vec<Component<'_>> = root_clean.components().collect();
    let abs_comps: Vec<Component<'_>> = abs_clean.components().collect();
    if abs_comps.len() < root_comps.len() {
        return None;
    }

    let is_win_style = cfg!(windows)
        || root_clean
            .to_str()
            .is_some_and(|s| s.len() >= 2 && s.as_bytes()[1] == b':' || s.starts_with(r"\\"));
    if !is_win_style {
        return None;
    }

    for (rc, ac) in root_comps.iter().zip(abs_comps.iter()) {
        if rc == ac {
            continue;
        }
        let rs = rc.as_os_str().to_str()?;
        let as_ = ac.as_os_str().to_str()?;
        if !rs.eq_ignore_ascii_case(as_) {
            return None;
        }
    }

    let mut rel = PathBuf::new();
    for comp in &abs_comps[root_comps.len()..] {
        rel.push(comp.as_os_str());
    }
    Some(rel)
}

/// Normalize an absolute path inside `root` into a portable POSIX-style,
/// Unicode NFC relative path. Rejects `.taggy` and anything beneath it.
pub fn normalize_rel_path(root: &Path, abs: &Path) -> Result<String> {
    let rel = strip_workspace_prefix(root, abs)
        .ok_or_else(|| TaggyError::InvalidPath(format!("outside workspace: {}", abs.display())))?;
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

/// Validate a single file or directory name for creation or rename across platforms.
/// Rejects empty names, path separators, `.`/`..`, NUL/control characters, Windows illegal
/// characters (`<>:"|?*`), trailing dots, and Windows reserved device names (`CON`, `PRN`,
/// `AUX`, `NUL`, `COM1..9`, `LPT1..9`).
pub fn validate_fs_name(name: &str) -> Result<&str> {
    let seg = name.trim();
    if seg.is_empty() || seg == "." || seg == ".." || seg.eq_ignore_ascii_case(TAGGY_DIR) {
        return Err(TaggyError::InvalidPath(format!("invalid name: {name}")));
    }
    if seg.ends_with('.') {
        return Err(TaggyError::InvalidPath(format!(
            "name cannot end with '.': {name}"
        )));
    }
    if seg.chars().any(|c| {
        c == '/'
            || c == '\\'
            || c == '\0'
            || c.is_control()
            || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*')
    }) {
        return Err(TaggyError::InvalidPath(format!(
            "illegal character in name: {name}"
        )));
    }
    let stem = seg.split('.').next().unwrap_or(seg);
    if is_windows_reserved_device_name(stem) {
        return Err(TaggyError::InvalidPath(format!(
            "reserved device name: {name}"
        )));
    }
    Ok(seg)
}

fn is_windows_reserved_device_name(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Validate and normalize a single tag path segment.
pub fn validate_tag_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(TaggyError::InvalidTagName(
            "tag name cannot be empty".into(),
        ));
    }
    if trimmed.contains('/')
        || trimmed.contains('\0')
        || trimmed.contains('\r')
        || trimmed.contains('\n')
    {
        return Err(TaggyError::InvalidTagName(trimmed.to_string()));
    }
    if trimmed.starts_with('=') || trimmed.starts_with('-') {
        return Err(TaggyError::InvalidTagName(trimmed.to_string()));
    }
    Ok(trimmed.nfc().collect())
}

/// Validate and normalize an optional divider label (empty allowed).
pub fn validate_divider_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.contains('\0') || trimmed.contains('\r') || trimmed.contains('\n') {
        return Err(TaggyError::InvalidTagName(trimmed.to_string()));
    }
    Ok(trimmed.nfc().collect())
}

/// Split a full tag path like `foo/bar/baz` into validated segments.
pub fn split_tag_path(path: &str) -> Result<Vec<String>> {
    let trimmed = path.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Err(TaggyError::InvalidTagName(
            "tag path cannot be empty".into(),
        ));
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

    #[test]
    fn normalize_rel_path_handles_mixed_verbatim_and_drive_casing() {
        let root_v = Path::new(r"\\?\C:\Users\Alice\Workspace");
        let abs_plain = Path::new(r"c:\users\alice\workspace\Sub\Photo.PNG");
        assert_eq!(
            normalize_rel_path(root_v, abs_plain).unwrap(),
            "Sub/Photo.PNG"
        );

        let root_plain = Path::new(r"C:\Workspace");
        let abs_v = Path::new(r"\\?\C:\Workspace\dir\file.wav");
        assert_eq!(
            normalize_rel_path(root_plain, abs_v).unwrap(),
            "dir/file.wav"
        );

        let root_unc_v = Path::new(r"\\?\UNC\fileserver\share\ws");
        let abs_unc = Path::new(r"\\fileserver\share\ws\clip.mp4");
        assert_eq!(normalize_rel_path(root_unc_v, abs_unc).unwrap(), "clip.mp4");

        let outside = Path::new(r"D:\Other\file.png");
        assert!(normalize_rel_path(root_plain, outside).is_err());
    }

    #[test]
    fn validate_fs_name_rejects_reserved_and_illegal_names() {
        assert_eq!(validate_fs_name("  kick_01.wav  ").unwrap(), "kick_01.wav");
        assert_eq!(validate_fs_name(".hidden").unwrap(), ".hidden");
        for bad in [
            "",
            ".",
            "..",
            ".taggy",
            "a/b",
            "a\\b",
            "bad\0name",
            "bad:name",
            "bad*name",
            "bad?name",
            "bad<name>",
            "bad|name",
            "bad\"name",
            "trailing.",
            "CON",
            "con.txt",
            "NUL",
            "nul.png",
            "PRN",
            "AUX",
            "COM1",
            "com9.wav",
            "LPT1",
            "lpt9.doc",
        ] {
            assert!(
                validate_fs_name(bad).is_err(),
                "expected invalid fs name: {bad:?}"
            );
        }
        assert!(validate_fs_name("console.txt").is_ok());
        assert!(validate_fs_name("COM10.txt").is_ok());
    }
}
