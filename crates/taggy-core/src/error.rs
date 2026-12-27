use std::path::PathBuf;

use thiserror::Error;

use crate::id::{EntryId, SavedViewId, TagId};

#[derive(Debug, Error)]
pub enum TaggyError {
    #[error("not a taggy workspace: {0}")]
    NotAWorkspace(PathBuf),

    #[error("workspace already initialized: {0}")]
    AlreadyInitialized(PathBuf),

    #[error("workspace is already open in another Taggy instance: {0}")]
    WorkspaceLocked(PathBuf),

    #[error("duplicate tag name: {0}")]
    DuplicateTagName(String),

    #[error("tag not found: {0}")]
    TagNotFound(TagId),

    #[error("cannot use divider as tag or parent: {0}")]
    CannotTagDivider(TagId),

    #[error("entry not found: {0}")]
    EntryNotFound(EntryId),

    #[error("entry path not found: {0}")]
    EntryPathNotFound(String),

    #[error("saved view not found: {0}")]
    SavedViewNotFound(SavedViewId),

    #[error("invalid saved view: {0}")]
    InvalidSavedView(String),

    #[error("invalid tag export: {0}")]
    InvalidTagExport(String),

    #[error("cycle detected when moving tag")]
    CycleDetected,

    #[error("invalid tag name: {0}")]
    InvalidTagName(String),

    #[error("invalid path: {0}")]
    InvalidPath(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("database integrity check failed: {0}")]
    DatabaseIntegrity(String),

    #[error(
        "workspace database schema v{db_version} is newer than this version of Taggy (supports v{app_version}); please upgrade Taggy"
    )]
    DatabaseTooNew { db_version: i32, app_version: i32 },

    #[error(
        "unsupported workspace database schema v{db_version} (this version of Taggy expects v{app_version})"
    )]
    UnsupportedDatabaseVersion { db_version: i32, app_version: i32 },

    #[error("json error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("toml serialize error: {0}")]
    TomlSer(#[from] toml::ser::Error),

    #[error("toml deserialize error: {0}")]
    TomlDe(#[from] toml::de::Error),

    #[error("watcher error: {0}")]
    Watcher(#[from] notify::Error),
}

pub type Result<T> = std::result::Result<T, TaggyError>;
