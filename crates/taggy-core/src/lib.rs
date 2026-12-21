//! Taggy core domain engine (UI-agnostic).

pub mod config;
pub mod db;
pub mod error;
pub mod hash;
pub mod hlc;
pub mod id;
pub mod oplog;
pub mod os_id;
pub mod path;
pub mod query;
pub mod reconciler;
pub mod scanner;
pub mod watcher;
pub mod workspace;
pub mod workspace_fs;

pub use config::{DeviceConfig, WorkspaceConfig};
pub use error::{Result, TaggyError};
pub use hash::{DirSignature, compute_full_hash, compute_quick_hash};
pub use hlc::{Hlc, HlcClock};
pub use id::{DeviceId, EntryId, OpId, TagId};
pub use oplog::{DeleteTagMode, DomainState, EntryKind, EntryStatus, Op, OpKind};
pub use os_id::OsFileId;
pub use query::{
    DirScope, ImageOrientation, MAX_QUERY_RESULTS, QueryOutput, QuerySpec, RangeFilter, SortOrder,
    Term, eval_groups_in_mem, matches_dir_scope,
};
pub use reconciler::{
    ComputedFingerprint, MissingReconcileInput, ReconcilePlan, ReconcileReport, VerifyReport,
    compute_entry_fingerprints, plan_reconcile_missing,
};
pub use scanner::{ScannedItem, scan_workspace_parallel};
pub use watcher::{WatchEvent, WorkspaceWatcher};
pub use workspace::{
    BrowseItem, EntryRecord, MediaDimsCache, MediaDimsRow, TagCounts, TagRecord, Workspace,
};
