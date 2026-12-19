use std::path::Path;

use file_id::FileId;

use crate::error::Result;

/// Cross-platform OS file identifier (Unix `(dev, ino)` / Windows `(volume, file_index)`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OsFileId {
    pub volume_id: String,
    pub file_id: String,
}

impl OsFileId {
    pub fn from_path(path: &Path) -> Result<Self> {
        let fid = file_id::get_file_id(path)?;
        Ok(match fid {
            FileId::Inode {
                device_id,
                inode_number,
            } => Self {
                volume_id: format!("dev:{device_id}"),
                file_id: format!("ino:{inode_number}"),
            },
            FileId::HighRes {
                volume_serial_number,
                file_id,
            } => Self {
                volume_id: format!("vol:{volume_serial_number}"),
                file_id: format!("hr:{file_id}"),
            },
            FileId::LowRes {
                volume_serial_number,
                file_index,
            } => Self {
                volume_id: format!("vol:{volume_serial_number}"),
                file_id: format!("lr:{file_index}"),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn os_file_id_stable_across_rename_for_file_and_dir() {
        let dir = tempdir().unwrap();
        let f1 = dir.path().join("a.txt");
        let f2 = dir.path().join("b.txt");
        std::fs::write(&f1, b"abc").unwrap();
        let id1 = OsFileId::from_path(&f1).unwrap();
        std::fs::rename(&f1, &f2).unwrap();
        let id2 = OsFileId::from_path(&f2).unwrap();
        assert_eq!(id1, id2);

        let d1 = dir.path().join("d1");
        let d2 = dir.path().join("d2");
        std::fs::create_dir(&d1).unwrap();
        let did1 = OsFileId::from_path(&d1).unwrap();
        std::fs::rename(&d1, &d2).unwrap();
        let did2 = OsFileId::from_path(&d2).unwrap();
        assert_eq!(did1, did2);
    }
}
