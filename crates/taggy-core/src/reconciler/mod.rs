use std::collections::HashSet;

use crate::config::WorkspaceConfig;
use crate::domain::{EntryKind, EntryStatus};
use crate::id::EntryId;
use crate::os_id::OsFileId;

mod apply;
mod matching;
mod relink;

pub use matching::{
    ComputedFingerprint, compute_entry_fingerprints, plan_reconcile_missing, plan_verify_managed,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerifyReport {
    /// Managed entries previously `present` that are now absent on disk.
    pub newly_missing_ids: Vec<EntryId>,
    /// Managed entries already marked `missing` that remain absent or unmatched on disk.
    pub known_missing_ids: Vec<EntryId>,
    /// Managed entries previously `present` whose path still exists on disk but whose
    /// OS file ID or content/structure fingerprint no longer matches.
    pub identity_mismatch_ids: Vec<EntryId>,
    /// Managed entries whose quick/full hash or directory signature needs background refresh.
    pub stale_hashes: Vec<(EntryId, EntryKind, String)>,
    pub restored_present: usize,
    pub case_updated: usize,
    /// Managed entries whose `size` or `mtime_ms` changed and was persisted to SQLite.
    pub metadata_updated: usize,
}

impl VerifyReport {
    pub fn needs_reconcile(&self, include_known: bool) -> bool {
        !self.newly_missing_ids.is_empty()
            || !self.identity_mismatch_ids.is_empty()
            || (include_known && !self.known_missing_ids.is_empty())
    }
}

/// Snapshot of missing/present managed entries passed to background `plan_reconcile_missing`.
#[derive(Debug, Clone)]
pub struct MissingReconcileInput {
    pub(super) missing: Vec<DbEntry>,
    pub(super) present_paths: HashSet<String>,
    /// Entry IDs that had an identity mismatch at their own path while previously `present`.
    /// Only these entries may fall back to an in-place update after L2/L3 matching if their
    /// original path remains unmatched on disk (preserving atomic-save tag continuity).
    pub(super) in_place_fallback_ids: HashSet<EntryId>,
    pub(super) config: WorkspaceConfig,
}

impl MissingReconcileInput {
    pub fn is_empty(&self) -> bool {
        self.missing.is_empty()
    }
}

#[derive(Debug, Clone)]
pub(super) struct PlannedMove {
    pub(super) entry_id: EntryId,
    pub(super) old_rel_path: String,
    pub(super) new_rel_path: String,
    pub(super) size: Option<u64>,
    pub(super) mtime_ms: Option<i64>,
    pub(super) os_id: Option<OsFileId>,
    pub(super) is_l3: bool,
}

#[derive(Debug, Clone)]
pub(super) struct PlannedInPlaceUpdate {
    pub(super) entry_id: EntryId,
    pub(super) kind: EntryKind,
    pub(super) rel_path: String,
    pub(super) size: Option<u64>,
    pub(super) mtime_ms: Option<i64>,
    pub(super) os_id: Option<OsFileId>,
}

/// Precomputed L2/L3 reconciliation plan safe to produce off the UI thread.
#[derive(Debug, Clone, Default)]
pub struct ReconcilePlan {
    pub(super) moves: Vec<PlannedMove>,
    pub(super) in_place_updates: Vec<PlannedInPlaceUpdate>,
    pub(super) unmatched_missing_ids: Vec<(EntryId, EntryStatus)>,
}

impl ReconcilePlan {
    pub fn is_empty(&self) -> bool {
        self.moves.is_empty()
            && self.in_place_updates.is_empty()
            && self
                .unmatched_missing_ids
                .iter()
                .all(|(_, s)| *s == EntryStatus::Missing)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub moved_l2: usize,
    pub moved_l3: usize,
    pub marked_missing: usize,
    pub refreshed_hashes: usize,
    pub stale_hashes: Vec<(EntryId, EntryKind, String)>,
    pub moved_paths: Vec<(String, String)>,
    pub in_place_paths: Vec<String>,
}

#[derive(Debug, Clone)]
pub(super) struct DbEntry {
    pub(super) id: EntryId,
    pub(super) kind: EntryKind,
    pub(super) rel_path: String,
    pub(super) size: Option<u64>,
    pub(super) mtime_ms: Option<i64>,
    pub(super) quick_hash: Option<String>,
    pub(super) content_hash: Option<String>,
    pub(super) dir_sig: Option<String>,
    pub(super) status: EntryStatus,
    pub(super) os_id: Option<OsFileId>,
}

/// Snapshot of managed entries prepared on the UI/owning thread so disk verification
/// (`symlink_metadata`, `OsFileId`, hashing, canonicalize) can run off-thread.
#[derive(Debug, Clone)]
pub struct VerifyInput {
    pub(super) root: std::path::PathBuf,
    pub(super) config: WorkspaceConfig,
    pub(super) managed: Vec<DbEntry>,
}

impl VerifyInput {
    pub fn is_empty(&self) -> bool {
        self.managed.is_empty()
    }
}

#[derive(Debug, Clone)]
pub(super) enum PlannedVerifyEntry {
    Absent {
        id: EntryId,
        old_rel: String,
        was_missing: bool,
    },
    IdentityMismatch {
        id: EntryId,
        old_rel: String,
        was_missing: bool,
    },
    ConfirmedIntact {
        id: EntryId,
        kind: EntryKind,
        old_rel: String,
        effective_rel: String,
        was_missing: bool,
        case_changed: bool,
        size: Option<u64>,
        mtime_ms: Option<i64>,
        changed_meta: bool,
        new_os_id: Option<OsFileId>,
        needs_hash: bool,
    },
}

/// Pure disk-verification outcome produced off-thread by `plan_verify_managed`.
#[derive(Debug, Default, Clone)]
pub struct VerifyPlan {
    pub(super) entries: Vec<PlannedVerifyEntry>,
}

#[cfg(test)]
mod tests;
