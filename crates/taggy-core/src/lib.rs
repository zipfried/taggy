//! Taggy core domain engine (UI-agnostic).

pub mod config;
pub mod db;
pub mod error;
pub mod hlc;
pub mod id;
pub mod oplog;
pub mod path;
pub mod workspace_fs;

pub use config::{DeviceConfig, WorkspaceConfig};
pub use error::{Result, TaggyError};
pub use hlc::{Hlc, HlcClock};
pub use id::{DeviceId, EntryId, OpId, TagId};
pub use oplog::{DeleteTagMode, EntryKind, EntryStatus, Op, OpKind};
