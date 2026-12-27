//! Taggy core domain engine (UI-agnostic).

pub mod config;
pub mod db;
pub mod domain;
pub mod error;
pub mod hash;
pub mod id;
pub mod migrate;
pub mod os_id;
pub mod path;
pub mod query;
pub mod reconciler;
pub mod scanner;
pub mod undo;
pub mod watcher;
pub mod workspace;
pub mod workspace_fs;

pub use config::{WorkspaceConfig, atomic_write};
pub use db::{LoadDiagnostics, MAX_RECENT_TAGS, MediaMeta, MediaMetaCache};
pub use domain::{
    DeleteTagMode, DomainState, EntryKind, EntryState, EntryStatus, SavedViewState, TagState,
};
pub use error::{Result, TaggyError};
pub use hash::{DirSignature, compute_full_hash, compute_quick_hash};
pub use id::{EntryId, SavedViewId, TagId};
pub use os_id::OsFileId;
pub use query::{
    DirScope, ImageOrientation, MAX_QUERY_RESULTS, MediaDimsEntry, MediaDimsLookup,
    MediaDurationEntry, QueryExpr, QueryOutput, QuerySpec, RangeFilter, SortOrder, Term,
    eval_expr_in_mem, eval_groups_in_mem, matches_dir_scope,
};
pub use reconciler::{
    ComputedFingerprint, MissingReconcileInput, ReconcilePlan, ReconcileReport, VerifyInput,
    VerifyPlan, VerifyReport, compute_entry_fingerprints, plan_reconcile_missing,
    plan_verify_managed,
};
pub use scanner::{
    ScanReport, ScanStats, ScannedItem, scan_workspace_parallel,
    scan_workspace_parallel_with_controls, scan_workspace_parallel_with_progress,
    scan_workspace_parallel_with_stats,
};
pub use undo::MAX_UNDO_STEPS;
pub use watcher::{WatchEvent, WorkspaceWatcher};
pub use workspace::{
    BrowseItem, EntryRecord, ExportTagNode, FolderToTagPreview, FolderToTagSummary, MediaDimsCache,
    MediaDimsRow, RawDirEntry, SavedViewRecord, TAG_TREE_EXPORT_VERSION, TagCounts,
    TagImportSummary, TagRecord, TagTreeExport, Workspace, list_child_dirs_with_children,
    read_dir_raw,
};
