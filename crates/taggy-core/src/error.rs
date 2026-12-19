use std::path::PathBuf;

use thiserror::Error;

use crate::id::{EntryId, TagGroupId, TagId};

#[derive(Debug, Error)]
pub enum TaggyError {
    #[error("not a taggy workspace: {0}")]
    NotAWorkspace(PathBuf),

    #[error("workspace already initialized: {0}")]
    AlreadyInitialized(PathBuf),

    #[error("duplicate tag name: {0}")]
    DuplicateTagName(String),

    #[error("duplicate tag group name: {0}")]
    DuplicateTagGroupName(String),

    #[error("tag not found: {0}")]
    TagNotFound(TagId),

    #[error("tag group not found: {0}")]
    TagGroupNotFound(TagGroupId),

    #[error("tag path not found: {0}")]
    TagPathNotFound(String),

    #[error("entry not found: {0}")]
    EntryNotFound(EntryId),

    #[error("entry path not found: {0}")]
    EntryPathNotFound(String),

    #[error("cycle detected when moving tag")]
    CycleDetected,

    #[error("invalid tag name: {0}")]
    InvalidTagName(String),

    #[error("invalid tag group name: {0}")]
    InvalidTagGroupName(String),

    #[error("invalid path: {0}")]
    InvalidPath(String),

    #[error("query parse error: {0}")]
    QueryParse(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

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
