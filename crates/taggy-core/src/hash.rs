use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::WorkspaceConfig;
use crate::domain::EntryKind;
use crate::error::Result;

const SAMPLE_CHUNK_BYTES: usize = 16 * 1024;
const FULL_QUICK_THRESHOLD: u64 = (SAMPLE_CHUNK_BYTES * 3) as u64;

/// Fast BLAKE3 sample hash for rename/move candidate filtering.
/// Files `<= 48 KiB` are hashed in full; larger files hash `len_le` + head/mid/tail 16 KiB chunks.
pub fn compute_quick_hash(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut hasher = blake3::Hasher::new();
    hasher.update(&len.to_le_bytes());

    if len <= FULL_QUICK_THRESHOLD {
        let mut buf = Vec::with_capacity(len as usize);
        file.read_to_end(&mut buf)?;
        hasher.update(&buf);
    } else {
        let mut chunk = vec![0_u8; SAMPLE_CHUNK_BYTES];
        // Head
        file.read_exact(&mut chunk)?;
        hasher.update(&chunk);
        // Middle
        let mid_pos = (len / 2).saturating_sub((SAMPLE_CHUNK_BYTES / 2) as u64);
        file.seek(SeekFrom::Start(mid_pos))?;
        file.read_exact(&mut chunk)?;
        hasher.update(&chunk);
        // Tail
        file.seek(SeekFrom::End(-(SAMPLE_CHUNK_BYTES as i64)))?;
        file.read_exact(&mut chunk)?;
        hasher.update(&chunk);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Streaming full-file BLAKE3 hash.
pub fn compute_full_hash(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0_u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Structural signature of a directory's immediate children, used for L3
/// cross-volume/sync directory move detection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirSignature {
    pub children: Vec<(String, EntryKind, Option<u64>)>,
}

impl DirSignature {
    pub fn from_dir(dir: &Path, config: &WorkspaceConfig) -> Result<Self> {
        let mut children = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == crate::path::TAGGY_DIR || config.should_ignore_name(&name) {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                children.push((name, EntryKind::Dir, None));
            } else if meta.is_file() {
                children.push((name, EntryKind::File, Some(meta.len())));
            }
        }
        children.sort();
        Ok(Self { children })
    }

    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string(self)?)
    }

    pub fn from_json(s: &str) -> Result<Self> {
        Ok(serde_json::from_str(s)?)
    }

    /// Returns `(jaccard_similarity, intersection_count)`.
    pub fn similarity(&self, other: &Self) -> (f64, usize) {
        if self.children.is_empty() && other.children.is_empty() {
            return (0.0, 0);
        }
        let a: HashSet<_> = self.children.iter().collect();
        let b: HashSet<_> = other.children.iter().collect();
        let inter = a.intersection(&b).count();
        let union = a.union(&b).count();
        if union == 0 {
            (0.0, 0)
        } else {
            (inter as f64 / union as f64, inter)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;

    #[test]
    fn quick_and_full_hash_small_and_large_files() {
        let dir = tempdir().unwrap();
        let small = dir.path().join("small.bin");
        std::fs::write(&small, b"hello taggy").unwrap();
        let q1 = compute_quick_hash(&small).unwrap();
        let f1 = compute_full_hash(&small).unwrap();
        assert_eq!(q1.len(), 64);
        assert_eq!(f1.len(), 64);

        let large = dir.path().join("large.bin");
        let mut lf = File::create(&large).unwrap();
        for i in 0..100_u8 {
            lf.write_all(&vec![i; 1024]).unwrap();
        }
        lf.flush().unwrap();
        let q2 = compute_quick_hash(&large).unwrap();
        assert_eq!(q2.len(), 64);

        // Mutating a byte in the tail must change quick_hash.
        let mut lf = std::fs::OpenOptions::new()
            .write(true)
            .open(&large)
            .unwrap();
        lf.seek(SeekFrom::End(-1)).unwrap();
        lf.write_all(&[255]).unwrap();
        lf.flush().unwrap();
        let q3 = compute_quick_hash(&large).unwrap();
        assert_ne!(q2, q3);
    }

    #[test]
    fn dir_signature_jaccard_similarity() {
        let dir = tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        for name in ["1.wav", "2.wav", "3.wav", "4.wav", "5.wav"] {
            std::fs::write(a.join(name), name.as_bytes()).unwrap();
            std::fs::write(b.join(name), name.as_bytes()).unwrap();
        }
        let cfg = WorkspaceConfig::default();
        std::fs::write(b.join(".DS_Store"), b"junk").unwrap();
        let sa = DirSignature::from_dir(&a, &cfg).unwrap();
        let sb = DirSignature::from_dir(&b, &cfg).unwrap();
        let (sim, inter) = sa.similarity(&sb);
        assert_eq!(inter, 5);
        assert!((sim - 1.0).abs() < f64::EPSILON);

        let json = sa.to_json().unwrap();
        let roundtrip = DirSignature::from_json(&json).unwrap();
        assert_eq!(sa, roundtrip);
    }

    #[test]
    fn dir_signature_skips_symlinks_including_broken_links() {
        let dir = tempdir().unwrap();
        let sub = dir.path().join("folder");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("real.wav"), b"audio").unwrap();

        let broken_link = sub.join("broken_link.wav");
        let missing_target = dir.path().join("does_not_exist.wav");
        #[cfg(unix)]
        let link_res = std::os::unix::fs::symlink(&missing_target, &broken_link);
        #[cfg(windows)]
        let link_res = std::os::windows::fs::symlink_file(&missing_target, &broken_link);

        let cfg = WorkspaceConfig::default();
        let sig = DirSignature::from_dir(&sub, &cfg).unwrap();
        assert_eq!(
            sig.children,
            vec![("real.wav".to_string(), EntryKind::File, Some(5))]
        );
        // Clean up if symlink creation succeeded on this host.
        if link_res.is_ok() {
            assert!(std::fs::symlink_metadata(&broken_link).is_ok());
        }
    }
}
