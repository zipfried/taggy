use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::UNIX_EPOCH;

use rayon::prelude::*;

use crate::config::WorkspaceConfig;
use crate::db::{current_wall_ms, get_local_file_id_row, load_local_file_ids};
use crate::domain::{DomainPatch, EntryKind, EntryStatus, MediaMetaOp};
use crate::error::{Result, TaggyError};
use crate::hash::{DirSignature, compute_full_hash, compute_quick_hash};
use crate::id::{EntryId, TagId};
use crate::os_id::OsFileId;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use crate::path::normalize_rel_path;
use crate::path::{join_rel_path, normalize_rel_str, rel_name, rel_parent, validate_fs_name};
use crate::scanner::{ScannedItem, scan_workspace_parallel};
use crate::workspace::Workspace;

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

#[derive(Debug, Clone)]
pub struct ComputedFingerprint {
    pub entry_id: EntryId,
    pub quick_hash: Option<String>,
    pub content_hash: Option<String>,
    pub dir_sig: Option<String>,
    pub os_id: Option<OsFileId>,
}

/// Pure background-safe I/O computation of file hashes, directory signatures, and OS file IDs.
pub fn compute_entry_fingerprints(
    root: &Path,
    config: &WorkspaceConfig,
    items: &[(EntryId, EntryKind, String)],
) -> Vec<ComputedFingerprint> {
    items
        .par_iter()
        .filter_map(|(entry_id, kind, rel_path)| {
            let abs = join_rel_path(root, rel_path);
            let meta = std::fs::symlink_metadata(&abs).ok()?;
            if meta.file_type().is_symlink() {
                return None;
            }
            let os_id = os_id_from_meta(&abs, &meta);
            match kind {
                EntryKind::File => {
                    if !meta.is_file() {
                        return None;
                    }
                    let quick_hash = compute_quick_hash(&abs).ok();
                    let content_hash = if meta.len() <= config.eager_hash_max_bytes {
                        compute_full_hash(&abs).ok()
                    } else {
                        None
                    };
                    Some(ComputedFingerprint {
                        entry_id: *entry_id,
                        quick_hash,
                        content_hash,
                        dir_sig: None,
                        os_id,
                    })
                }
                EntryKind::Dir => {
                    if !meta.is_dir() {
                        return None;
                    }
                    let dir_sig = DirSignature::from_dir(&abs, config)
                        .ok()
                        .and_then(|s| s.to_json().ok());
                    Some(ComputedFingerprint {
                        entry_id: *entry_id,
                        quick_hash: None,
                        content_hash: None,
                        dir_sig,
                        os_id,
                    })
                }
            }
        })
        .collect()
}

/// Snapshot of missing/present managed entries passed to background `plan_reconcile_missing`.
#[derive(Debug, Clone)]
pub struct MissingReconcileInput {
    missing: Vec<DbEntry>,
    present_paths: HashSet<String>,
    /// Entry IDs that had an identity mismatch at their own path while previously `present`.
    /// Only these entries may fall back to an in-place update after L2/L3 matching if their
    /// original path remains unmatched on disk (preserving atomic-save tag continuity).
    in_place_fallback_ids: HashSet<EntryId>,
    config: WorkspaceConfig,
}

impl MissingReconcileInput {
    pub fn is_empty(&self) -> bool {
        self.missing.is_empty()
    }
}

#[derive(Debug, Clone)]
struct PlannedMove {
    entry_id: EntryId,
    old_rel_path: String,
    new_rel_path: String,
    size: Option<u64>,
    mtime_ms: Option<i64>,
    os_id: Option<OsFileId>,
    is_l3: bool,
}

#[derive(Debug, Clone)]
struct PlannedInPlaceUpdate {
    entry_id: EntryId,
    kind: EntryKind,
    rel_path: String,
    size: Option<u64>,
    mtime_ms: Option<i64>,
    os_id: Option<OsFileId>,
}

/// Precomputed L2/L3 reconciliation plan safe to produce off the UI thread.
#[derive(Debug, Clone, Default)]
pub struct ReconcilePlan {
    moves: Vec<PlannedMove>,
    in_place_updates: Vec<PlannedInPlaceUpdate>,
    unmatched_missing_ids: Vec<(EntryId, EntryStatus)>,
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
struct DbEntry {
    id: EntryId,
    kind: EntryKind,
    rel_path: String,
    size: Option<u64>,
    mtime_ms: Option<i64>,
    quick_hash: Option<String>,
    content_hash: Option<String>,
    dir_sig: Option<String>,
    status: EntryStatus,
    os_id: Option<OsFileId>,
}

fn meta_mtime_ms(meta: &std::fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
}

fn os_id_from_meta(abs: &Path, meta: &std::fs::Metadata) -> Option<OsFileId> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = abs;
        Some(OsFileId {
            volume_id: format!("dev:{}", meta.dev()),
            file_id: format!("ino:{}", meta.ino()),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        OsFileId::from_path(abs).ok()
    }
}

fn load_managed_entries(ws: &Workspace) -> Result<Vec<DbEntry>> {
    let file_ids = load_local_file_ids(&ws.conn)?;
    let entries = ws
        .state
        .entries
        .values()
        .map(|e| {
            let status = ws.state.entry_status(e.id).unwrap_or(EntryStatus::Missing);
            DbEntry {
                id: e.id,
                kind: e.kind,
                rel_path: e.rel_path.clone(),
                size: e.size,
                mtime_ms: e.mtime_ms,
                quick_hash: e.quick_hash.clone(),
                content_hash: e.content_hash.clone(),
                dir_sig: e.dir_sig.clone(),
                status,
                os_id: file_ids.get(&e.id).cloned(),
            }
        })
        .collect();
    Ok(entries)
}

/// Similarity score tuple for disambiguating identical-content file copies:
/// (same parent dir, same filename, common prefix length).
fn path_affinity_score(old_rel: &str, new_rel: &str) -> (u8, u8, usize) {
    let same_parent = u8::from(rel_parent(old_rel) == rel_parent(new_rel));
    let same_name = u8::from(rel_name(old_rel).eq_ignore_ascii_case(rel_name(new_rel)));
    let common_prefix = old_rel
        .chars()
        .zip(new_rel.chars())
        .take_while(|(a, b)| a == b)
        .count();
    (same_parent, same_name, common_prefix)
}

enum EntryDiskCheck {
    Absent,
    ConfirmedIntact {
        size: Option<u64>,
        mtime_ms: Option<i64>,
        os_id: Option<OsFileId>,
        changed_meta: bool,
    },
    IdentityMismatch,
}

fn dir_signatures_match(db_sig: &DirSignature, disk_sig: &DirSignature) -> bool {
    let (sim, inter) = db_sig.similarity(disk_sig);
    sim >= 0.8
        && (inter >= 2
            || (inter == 1 && db_sig.children.len() == 1 && disk_sig.children.len() == 1))
}

fn build_os_id_owner_map(managed: &[DbEntry]) -> HashMap<OsFileId, EntryId> {
    let mut map = HashMap::new();
    for db in managed {
        if let Some(ref oid) = db.os_id {
            map.insert(oid.clone(), db.id);
        }
    }
    map
}

fn file_matches_entry_fingerprint(abs: &Path, size: u64, db: &DbEntry) -> bool {
    if db.size != Some(size) {
        return false;
    }
    let Some(ref db_qh) = db.quick_hash else {
        return false;
    };
    let Ok(disk_qh) = compute_quick_hash(abs) else {
        return false;
    };
    if &disk_qh != db_qh {
        return false;
    }
    if let Some(ref db_ch) = db.content_hash {
        let Ok(disk_ch) = compute_full_hash(abs) else {
            return false;
        };
        if &disk_ch != db_ch {
            return false;
        }
    }
    true
}

fn matches_another_managed_file(
    abs: &Path,
    size: u64,
    self_id: EntryId,
    managed: &[DbEntry],
) -> bool {
    let candidates: Vec<&DbEntry> = managed
        .iter()
        .filter(|other| {
            other.id != self_id
                && other.kind == EntryKind::File
                && other.size == Some(size)
                && other.quick_hash.is_some()
        })
        .collect();
    if candidates.is_empty() {
        return false;
    }
    let Ok(disk_qh) = compute_quick_hash(abs) else {
        return false;
    };
    let mut disk_ch: Option<Option<String>> = None;
    for other in candidates {
        if other.quick_hash.as_deref() != Some(disk_qh.as_str()) {
            continue;
        }
        if let Some(ref other_ch) = other.content_hash {
            let actual_ch = disk_ch.get_or_insert_with(|| compute_full_hash(abs).ok());
            if actual_ch.as_deref() != Some(other_ch.as_str()) {
                continue;
            }
        }
        return true;
    }
    false
}

/// Check whether `new_rel` corroborates a genuine rename/move (possibly with edits)
/// of `old_rel` rather than an unrelated file reusing the same OS inode:
/// matching basename (case-insensitive) or same parent directory with matching extension.
fn path_corroborates_rename_or_edit(old_rel: &str, new_rel: &str) -> bool {
    if rel_name(old_rel).eq_ignore_ascii_case(rel_name(new_rel)) {
        return true;
    }
    if rel_parent(old_rel) == rel_parent(new_rel) {
        let old_ext = rel_ext_lower(old_rel);
        let new_ext = rel_ext_lower(new_rel);
        if old_ext.is_some() && old_ext == new_ext {
            return true;
        }
    }
    false
}

/// Positively validate an L2 OS File ID move candidate to guard against OS inode reuse
/// (e.g., Linux `ext4`/`tmpfs` immediately reassigning a deleted file's inode to a brand-new
/// unrelated file, or matching a large file solely on a 48 KiB `quick_hash`).
fn is_valid_l2_move_candidate(
    root: &Path,
    db: &DbEntry,
    si: usize,
    scanned: &[ScannedItem],
    input: &MissingReconcileInput,
) -> bool {
    let cand_rel = scanned[si].rel_path.as_str();
    if input.in_place_fallback_ids.contains(&db.id) && cand_rel == db.rel_path {
        return false;
    }
    let abs = join_rel_path(root, cand_rel);
    match db.kind {
        EntryKind::File => {
            let Ok(meta) = std::fs::symlink_metadata(&abs) else {
                return false;
            };
            let sz = meta.len();
            let cand_mtime_ms = meta_mtime_ms(&meta);
            let fp_matches = file_matches_entry_fingerprint(&abs, sz, db);
            if !fp_matches && matches_another_managed_file(&abs, sz, db.id, &input.missing) {
                return false;
            }
            if db.status == EntryStatus::Missing {
                return fp_matches
                    && (db.content_hash.is_some()
                        || large_file_quick_match_corroborated(db, cand_rel, cand_mtime_ms));
            }
            if db.quick_hash.is_some() {
                if fp_matches {
                    db.content_hash.is_some()
                        || large_file_quick_match_corroborated(db, cand_rel, cand_mtime_ms)
                } else {
                    cand_rel != db.rel_path
                        && path_corroborates_rename_or_edit(&db.rel_path, cand_rel)
                }
            } else {
                db.size == Some(sz) || path_corroborates_rename_or_edit(&db.rel_path, cand_rel)
            }
        }
        EntryKind::Dir => {
            if let Some(ref sig_json) = db.dir_sig
                && let Ok(db_sig) = DirSignature::from_json(sig_json)
                && !db_sig.children.is_empty()
            {
                let sig_matches = DirSignature::from_dir(&abs, &input.config)
                    .ok()
                    .is_some_and(|ds| dir_signatures_match(&db_sig, &ds));
                if db.status == EntryStatus::Missing {
                    sig_matches
                } else {
                    sig_matches
                        || rel_name(&db.rel_path).eq_ignore_ascii_case(rel_name(cand_rel))
                        || rel_parent(&db.rel_path) == rel_parent(cand_rel)
                }
            } else {
                true
            }
        }
    }
}

fn check_entry_on_disk(
    root: &Path,
    config: &WorkspaceConfig,
    db: &DbEntry,
    managed: &[DbEntry],
    known_os_id_owner: &HashMap<OsFileId, EntryId>,
) -> EntryDiskCheck {
    let abs = join_rel_path(root, &db.rel_path);
    let meta = std::fs::symlink_metadata(&abs).ok();
    let matches_kind = meta.as_ref().is_some_and(|m| {
        !m.file_type().is_symlink()
            && match db.kind {
                EntryKind::Dir => m.is_dir(),
                EntryKind::File => m.is_file(),
            }
    });
    if !matches_kind {
        return EntryDiskCheck::Absent;
    }

    let meta = meta.unwrap();
    let size = if db.kind == EntryKind::File {
        Some(meta.len())
    } else {
        None
    };
    let mtime_ms = meta_mtime_ms(&meta);
    let fid = os_id_from_meta(&abs, &meta);

    if let Some(ref f) = fid
        && let Some(&owner) = known_os_id_owner.get(f)
        && owner != db.id
    {
        return EntryDiskCheck::IdentityMismatch;
    }

    let changed_meta = db.size != size || db.mtime_ms != mtime_ms;

    // Exact OS file ID match confirms this is the same physical file/directory,
    // guarding against Linux/POSIX inode reuse when metadata changed and the
    // disk file actually matches another managed entry's content fingerprint.
    if db.os_id.is_some() && fid.as_ref() == db.os_id.as_ref() && db.status == EntryStatus::Present
    {
        if changed_meta
            && db.kind == EntryKind::File
            && let Some(sz) = size
            && !file_matches_entry_fingerprint(&abs, sz, db)
            && matches_another_managed_file(&abs, sz, db.id, managed)
        {
            return EntryDiskCheck::IdentityMismatch;
        }
        return EntryDiskCheck::ConfirmedIntact {
            size,
            mtime_ms,
            os_id: fid,
            changed_meta,
        };
    }

    // O(1) fast path for already-present entries lacking an OS file ID match when size & mtime match.
    if db.status == EntryStatus::Present && (db.os_id.is_none() || fid.is_none()) && !changed_meta {
        return EntryDiskCheck::ConfirmedIntact {
            size,
            mtime_ms,
            os_id: fid,
            changed_meta: false,
        };
    }

    // Verify content/structure fingerprint when OS file ID changed, entry was missing,
    // or metadata changed without an OS file ID.
    match db.kind {
        EntryKind::File => {
            if let Some(sz) = size
                && file_matches_entry_fingerprint(&abs, sz, db)
            {
                return EntryDiskCheck::ConfirmedIntact {
                    size,
                    mtime_ms,
                    os_id: fid,
                    changed_meta,
                };
            }
            EntryDiskCheck::IdentityMismatch
        }
        EntryKind::Dir => {
            if let Some(ref sig_json) = db.dir_sig
                && let Ok(db_sig) = DirSignature::from_json(sig_json)
                && !db_sig.children.is_empty()
            {
                let Ok(disk_sig) = DirSignature::from_dir(&abs, config) else {
                    return EntryDiskCheck::IdentityMismatch;
                };
                if dir_signatures_match(&db_sig, &disk_sig) {
                    return EntryDiskCheck::ConfirmedIntact {
                        size,
                        mtime_ms,
                        os_id: fid,
                        changed_meta,
                    };
                }
                return EntryDiskCheck::IdentityMismatch;
            }
            if db.status == EntryStatus::Missing {
                return EntryDiskCheck::IdentityMismatch;
            }
            if db.os_id.is_some() && fid.is_some() && db.os_id.as_ref() != fid.as_ref() {
                return EntryDiskCheck::IdentityMismatch;
            }
            EntryDiskCheck::ConfirmedIntact {
                size,
                mtime_ms,
                os_id: fid,
                changed_meta,
            }
        }
    }
}

/// Snapshot of managed entries prepared on the UI/owning thread so disk verification
/// (`symlink_metadata`, `OsFileId`, hashing, canonicalize) can run off-thread.
#[derive(Debug, Clone)]
pub struct VerifyInput {
    root: std::path::PathBuf,
    config: WorkspaceConfig,
    managed: Vec<DbEntry>,
}

impl VerifyInput {
    pub fn is_empty(&self) -> bool {
        self.managed.is_empty()
    }
}

#[derive(Debug, Clone)]
enum PlannedVerifyEntry {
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
    entries: Vec<PlannedVerifyEntry>,
}

/// Run the filesystem-I/O phase of `verify_managed` off the UI thread.
pub fn plan_verify_managed(input: &VerifyInput) -> VerifyPlan {
    if input.managed.is_empty() {
        return VerifyPlan::default();
    }
    let known_os_id_owner = build_os_id_owner_map(&input.managed);
    let mut entries = Vec::with_capacity(input.managed.len());

    for db in &input.managed {
        match check_entry_on_disk(
            &input.root,
            &input.config,
            db,
            &input.managed,
            &known_os_id_owner,
        ) {
            EntryDiskCheck::Absent => {
                entries.push(PlannedVerifyEntry::Absent {
                    id: db.id,
                    old_rel: db.rel_path.clone(),
                    was_missing: db.status == EntryStatus::Missing,
                });
            }
            EntryDiskCheck::IdentityMismatch => {
                entries.push(PlannedVerifyEntry::IdentityMismatch {
                    id: db.id,
                    old_rel: db.rel_path.clone(),
                    was_missing: db.status == EntryStatus::Missing,
                });
            }
            EntryDiskCheck::ConfirmedIntact {
                size,
                mtime_ms,
                os_id,
                changed_meta,
            } => {
                let abs = join_rel_path(&input.root, &db.rel_path);
                #[cfg_attr(
                    not(any(target_os = "macos", target_os = "windows")),
                    allow(unused_mut)
                )]
                let mut effective_rel = db.rel_path.clone();
                #[cfg_attr(
                    not(any(target_os = "macos", target_os = "windows")),
                    allow(unused_mut)
                )]
                let mut case_changed = false;

                #[cfg(any(target_os = "macos", target_os = "windows"))]
                if let Ok(canon) = dunce::canonicalize(&abs)
                    && let Ok(disk_rel) = normalize_rel_path(&input.root, &canon)
                    && disk_rel != db.rel_path
                    && disk_rel.eq_ignore_ascii_case(&db.rel_path)
                {
                    effective_rel = disk_rel;
                    case_changed = true;
                }
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                let _ = abs;

                let new_os_id = os_id.filter(|f| {
                    db.os_id.as_ref() != Some(f)
                        && !known_os_id_owner
                            .get(f)
                            .is_some_and(|&owner| owner != db.id)
                });
                let needs_hash = match db.kind {
                    EntryKind::File => changed_meta || db.quick_hash.is_none(),
                    EntryKind::Dir => changed_meta || db.dir_sig.is_none(),
                };
                entries.push(PlannedVerifyEntry::ConfirmedIntact {
                    id: db.id,
                    kind: db.kind,
                    old_rel: db.rel_path.clone(),
                    effective_rel,
                    was_missing: db.status == EntryStatus::Missing,
                    case_changed,
                    size,
                    mtime_ms,
                    changed_meta,
                    new_os_id,
                    needs_hash,
                });
            }
        }
    }

    VerifyPlan { entries }
}

impl Workspace {
    /// Stage 1 (O(managed), zero full-disk scan):
    /// Verify managed entries at their recorded paths by OS file ID and (when needed)
    /// content/structure fingerprint, persisting intact metadata/case/restored updates.
    /// Prepare a `Send` snapshot of managed entries so disk verification can run off-thread.
    pub fn prepare_verify_managed(&mut self) -> Result<VerifyInput> {
        self.sync_if_externally_modified()?;
        let managed = load_managed_entries(self)?;
        Ok(VerifyInput {
            root: self.root.clone(),
            config: self.config.clone(),
            managed,
        })
    }

    /// Commit the results of `plan_verify_managed` back into SQLite and `DomainState`.
    /// Does not push to or clear the Undo/Redo stack.
    pub fn apply_verify_plan(&mut self, plan: VerifyPlan) -> Result<VerifyReport> {
        self.sync_if_externally_modified()?;
        let mut report = VerifyReport::default();
        if plan.entries.is_empty() {
            return Ok(report);
        }

        let now_ms = current_wall_ms();
        let mut patch = DomainPatch::default();
        let mut rebased_paths: Vec<(EntryId, String, String)> = Vec::new();

        for item in plan.entries {
            match item {
                PlannedVerifyEntry::Absent {
                    id,
                    old_rel,
                    was_missing,
                } => {
                    let Some(current) = self.state.entries.get(&id) else {
                        continue;
                    };
                    if current.rel_path != old_rel
                        || (current.status == EntryStatus::Missing) != was_missing
                    {
                        continue;
                    }
                    if was_missing {
                        report.known_missing_ids.push(id);
                    } else {
                        report.newly_missing_ids.push(id);
                    }
                }
                PlannedVerifyEntry::IdentityMismatch {
                    id,
                    old_rel,
                    was_missing,
                } => {
                    let Some(current) = self.state.entries.get(&id) else {
                        continue;
                    };
                    if current.rel_path != old_rel
                        || (current.status == EntryStatus::Missing) != was_missing
                    {
                        continue;
                    }
                    if was_missing {
                        report.known_missing_ids.push(id);
                    } else {
                        report.identity_mismatch_ids.push(id);
                    }
                }
                PlannedVerifyEntry::ConfirmedIntact {
                    id,
                    kind,
                    old_rel,
                    effective_rel,
                    was_missing,
                    case_changed,
                    size,
                    mtime_ms,
                    changed_meta,
                    new_os_id,
                    needs_hash,
                } => {
                    let Some(current) = self.state.entries.get(&id) else {
                        continue;
                    };
                    if current.rel_path != old_rel {
                        continue;
                    }
                    let mut rel_or_status_changed = false;
                    if case_changed {
                        patch.media_meta_ops.push(MediaMetaOp::Rename {
                            old_rel: old_rel.clone(),
                            new_rel: effective_rel.clone(),
                        });
                        rebased_paths.push((id, old_rel, effective_rel.clone()));
                        rel_or_status_changed = true;
                        report.case_updated += 1;
                    }
                    if was_missing {
                        rel_or_status_changed = true;
                        report.restored_present += 1;
                    }
                    if changed_meta || rel_or_status_changed {
                        let mut updated = current.clone();
                        updated.rel_path = effective_rel.clone();
                        updated.status = EntryStatus::Present;
                        if changed_meta {
                            updated.size = size;
                            updated.mtime_ms = mtime_ms;
                            report.metadata_updated += 1;
                        }
                        patch.record_entry(&self.state, id, Some(updated));
                    }
                    if let Some(fid) = new_os_id {
                        patch.record_file_id(id, None, Some((fid, now_ms)));
                    }
                    if needs_hash {
                        report.stale_hashes.push((id, kind, effective_rel));
                    }
                }
            }
        }

        self.commit_system_patch(patch)?;
        for (eid, old_rel, new_rel) in rebased_paths {
            self.undo.rebase_entry_path(eid, &old_rel, &new_rel);
        }
        Ok(report)
    }

    /// Does not push to or clear the Undo/Redo stack.
    pub fn verify_managed(&mut self) -> Result<VerifyReport> {
        let input = self.prepare_verify_managed()?;
        if input.is_empty() {
            return Ok(VerifyReport::default());
        }
        let plan = plan_verify_managed(&input);
        self.apply_verify_plan(plan)
    }

    /// Persist background-computed fingerprints (and OS file IDs) to SQLite and `DomainState`.
    /// Does not push to or clear the Undo/Redo stack.
    pub fn apply_computed_fingerprints(&mut self, fps: &[ComputedFingerprint]) -> Result<usize> {
        self.sync_if_externally_modified()?;
        if fps.is_empty() {
            return Ok(0);
        }
        let existing_fids = load_local_file_ids(&self.conn)?;
        let now_ms = current_wall_ms();
        let mut patch = DomainPatch::default();
        let mut updated_count = 0;
        for fp in fps {
            let Some(e) = self.state.entries.get(&fp.entry_id) else {
                continue;
            };
            let qh_changed = fp.quick_hash.is_some() && fp.quick_hash != e.quick_hash;
            let ch_changed = fp.content_hash.is_some() && fp.content_hash != e.content_hash;
            let ds_changed = fp.dir_sig.is_some() && fp.dir_sig != e.dir_sig;
            let fid_changed = fp.os_id.is_some() && existing_fids.get(&e.id) != fp.os_id.as_ref();
            if !qh_changed && !ch_changed && !ds_changed && !fid_changed {
                continue;
            }
            if qh_changed || ch_changed || ds_changed {
                let mut next = e.clone();
                if fp.quick_hash.is_some() {
                    next.quick_hash = fp.quick_hash.clone();
                }
                if fp.content_hash.is_some() {
                    next.content_hash = fp.content_hash.clone();
                }
                if fp.dir_sig.is_some() {
                    next.dir_sig = fp.dir_sig.clone();
                }
                patch.record_entry(&self.state, e.id, Some(next));
            }
            if let Some(ref fid) = fp.os_id
                && fid_changed
            {
                patch.record_file_id(e.id, None, Some((fid.clone(), now_ms)));
            }
            updated_count += 1;
        }
        self.commit_system_patch(patch)?;
        Ok(updated_count)
    }

    /// Prepare a snapshot of missing/mismatched managed entries by reusing the IDs
    /// returned by `verify_managed`, avoiding a second full `symlink_metadata` pass.
    pub fn prepare_reconcile_missing_from_verify(
        &self,
        verify: &VerifyReport,
        include_known_missing: bool,
    ) -> Result<MissingReconcileInput> {
        let managed = load_managed_entries(self)?;
        let newly_missing: HashSet<EntryId> = verify.newly_missing_ids.iter().copied().collect();
        let known_missing: HashSet<EntryId> = verify.known_missing_ids.iter().copied().collect();
        let identity_mismatch: HashSet<EntryId> =
            verify.identity_mismatch_ids.iter().copied().collect();
        let mut present_paths: HashSet<String> = HashSet::new();
        let mut missing: Vec<DbEntry> = Vec::new();
        let mut in_place_fallback_ids: HashSet<EntryId> = HashSet::new();

        for m in managed {
            let is_newly_missing = newly_missing.contains(&m.id);
            let is_known_missing = known_missing.contains(&m.id);
            let is_mismatch = identity_mismatch.contains(&m.id);
            if is_mismatch {
                in_place_fallback_ids.insert(m.id);
                missing.push(m);
            } else if is_newly_missing || (include_known_missing && is_known_missing) {
                missing.push(m);
            } else if !is_known_missing && m.status == EntryStatus::Present {
                present_paths.insert(m.rel_path);
            }
        }

        Ok(MissingReconcileInput {
            missing,
            present_paths,
            in_place_fallback_ids,
            config: self.config.clone(),
        })
    }

    /// Prepare a snapshot of missing/mismatched managed entries for off-thread L2/L3 planning.
    /// Prefer `prepare_reconcile_missing_from_verify` when a fresh `VerifyReport` is available.
    pub fn prepare_reconcile_missing(
        &self,
        include_known_missing: bool,
    ) -> Result<MissingReconcileInput> {
        let managed = load_managed_entries(self)?;
        let known_os_id_owner = build_os_id_owner_map(&managed);
        let mut present_paths: HashSet<String> = HashSet::new();
        let mut missing: Vec<DbEntry> = Vec::new();
        let mut in_place_fallback_ids: HashSet<EntryId> = HashSet::new();

        for m in &managed {
            match check_entry_on_disk(&self.root, &self.config, m, &managed, &known_os_id_owner) {
                EntryDiskCheck::ConfirmedIntact { .. } => {
                    if m.status == EntryStatus::Present {
                        present_paths.insert(m.rel_path.clone());
                    } else if include_known_missing {
                        missing.push(m.clone());
                    }
                }
                EntryDiskCheck::IdentityMismatch => {
                    if m.status == EntryStatus::Present {
                        in_place_fallback_ids.insert(m.id);
                        missing.push(m.clone());
                    } else if include_known_missing {
                        missing.push(m.clone());
                    }
                }
                EntryDiskCheck::Absent => {
                    if include_known_missing || m.status == EntryStatus::Present {
                        missing.push(m.clone());
                    }
                }
            }
        }

        Ok(MissingReconcileInput {
            missing,
            present_paths,
            in_place_fallback_ids,
            config: self.config.clone(),
        })
    }

    /// Apply a precomputed `ReconcilePlan` into `DomainState`, SQLite, and local caches.
    /// Does not push to or clear the Undo/Redo stack.
    pub fn apply_reconcile_plan(&mut self, plan: ReconcilePlan) -> Result<ReconcileReport> {
        self.sync_if_externally_modified()?;
        let mut report = ReconcileReport::default();
        if plan.is_empty() {
            return Ok(report);
        }

        let mut patch = DomainPatch::default();
        let now_ms = current_wall_ms();
        let mut rebased_paths: Vec<(EntryId, String, String)> = Vec::new();

        // Execute media-meta renames (with two-phase sentinels for swaps) inside the
        // same BEGIN IMMEDIATE transaction as `entries` and `local_file_ids`.
        let rename_pairs: Vec<(String, String)> = plan
            .moves
            .iter()
            .filter(|mv| mv.old_rel_path != mv.new_rel_path)
            .map(|mv| (mv.old_rel_path.clone(), mv.new_rel_path.clone()))
            .collect();
        if !rename_pairs.is_empty() {
            patch
                .media_meta_ops
                .push(MediaMetaOp::RenameBatch(rename_pairs));
        }

        for mv in plan.moves {
            if let Some(ref f) = mv.os_id {
                patch.record_file_id(mv.entry_id, None, Some((f.clone(), now_ms)));
            }
            if mv.old_rel_path != mv.new_rel_path {
                rebased_paths.push((
                    mv.entry_id,
                    mv.old_rel_path.clone(),
                    mv.new_rel_path.clone(),
                ));
                report
                    .moved_paths
                    .push((mv.old_rel_path, mv.new_rel_path.clone()));
            }
            if let Some(entry_state) = self.state.entries.get(&mv.entry_id) {
                let mut next = entry_state.clone();
                next.size = mv.size;
                next.mtime_ms = mv.mtime_ms;
                next.rel_path = mv.new_rel_path;
                next.status = EntryStatus::Present;
                patch.record_entry(&self.state, mv.entry_id, Some(next));
            }
            if mv.is_l3 {
                report.moved_l3 += 1;
            } else {
                report.moved_l2 += 1;
            }
        }

        for upd in plan.in_place_updates {
            if let Some(ref f) = upd.os_id {
                patch.record_file_id(upd.entry_id, None, Some((f.clone(), now_ms)));
            }
            patch.media_meta_ops.push(MediaMetaOp::Delete {
                rel_path: upd.rel_path.clone(),
            });
            if let Some(entry_state) = self.state.entries.get(&upd.entry_id) {
                let mut next = entry_state.clone();
                next.size = upd.size;
                next.mtime_ms = upd.mtime_ms;
                next.status = EntryStatus::Present;
                patch.record_entry(&self.state, upd.entry_id, Some(next));
            }
            report.in_place_paths.push(upd.rel_path.clone());
            report
                .stale_hashes
                .push((upd.entry_id, upd.kind, upd.rel_path));
        }

        for (eid, status) in plan.unmatched_missing_ids {
            if status == EntryStatus::Present
                && let Some(entry_state) = self.state.entries.get(&eid)
            {
                let old_fid = get_local_file_id_row(&self.conn, eid)?;
                if old_fid.is_some() {
                    patch.record_file_id(eid, old_fid, None);
                }
                let mut next = entry_state.clone();
                next.status = EntryStatus::Missing;
                patch.record_entry(&self.state, eid, Some(next));
                report.marked_missing += 1;
            }
        }

        self.commit_system_patch(patch)?;
        for (eid, old_rel, new_rel) in rebased_paths {
            self.undo.rebase_entry_path(eid, &old_rel, &new_rel);
        }
        Ok(report)
    }

    /// Stage 2: given a parallel `ScannedItem` list from disk, run L2/L3 tracking
    /// ONLY for missing managed entries.
    pub fn reconcile_missing_with_scan(
        &mut self,
        scanned: &[ScannedItem],
    ) -> Result<ReconcileReport> {
        let input = self.prepare_reconcile_missing(true)?;
        if input.is_empty() {
            return Ok(ReconcileReport::default());
        }
        let plan = plan_reconcile_missing(&self.root, &input, scanned);
        self.apply_reconcile_plan(plan)
    }

    /// Synchronous two-stage reconcile: fast-paths when all managed entries are intact,
    /// falling back to the parallel `rayon` scan only if any managed entry is missing
    /// or has an identity mismatch.
    pub fn reconcile(&mut self) -> Result<ReconcileReport> {
        let vr = self.verify_managed()?;
        let mut refreshed_hashes = if !vr.stale_hashes.is_empty() {
            let fps = compute_entry_fingerprints(&self.root, &self.config, &vr.stale_hashes);
            self.apply_computed_fingerprints(&fps)?
        } else {
            0
        };
        if !vr.needs_reconcile(true) {
            return Ok(ReconcileReport {
                refreshed_hashes,
                ..Default::default()
            });
        }
        let scanned = scan_workspace_parallel(&self.root, &self.config, &AtomicBool::new(false));
        let input = self.prepare_reconcile_missing_from_verify(&vr, true)?;
        let mut rep = if input.is_empty() {
            ReconcileReport::default()
        } else {
            let plan = plan_reconcile_missing(&self.root, &input, &scanned);
            self.apply_reconcile_plan(plan)?
        };
        if !rep.stale_hashes.is_empty() {
            let fps = compute_entry_fingerprints(&self.root, &self.config, &rep.stale_hashes);
            refreshed_hashes += self.apply_computed_fingerprints(&fps)?;
        }
        rep.refreshed_hashes = refreshed_hashes;
        Ok(rep)
    }

    // -------------------------------------------------------------------------
    // L1 In-App Filesystem Operations
    // -------------------------------------------------------------------------

    pub fn create_dir(&mut self, parent_rel: Option<&str>, name: &str) -> Result<String> {
        let seg = validate_fs_name(name)?;
        let rel = match parent_rel.filter(|p| !p.trim().is_empty()) {
            Some(p) => normalize_rel_str(&format!("{p}/{seg}"))?,
            None => normalize_rel_str(seg)?,
        };
        let abs = join_rel_path(&self.root, &rel);
        std::fs::create_dir_all(&abs)?;
        Ok(rel)
    }

    pub fn rename_entry(&mut self, entry_id: EntryId, new_name: &str) -> Result<String> {
        let old_rel = self
            .state
            .entries
            .get(&entry_id)
            .map(|e| e.rel_path.clone())
            .ok_or(TaggyError::EntryNotFound(entry_id))?;
        self.rename_path(&old_rel, new_name)
    }

    pub fn move_entry(&mut self, entry_id: EntryId, dest_dir_rel: Option<&str>) -> Result<String> {
        let old_rel = self
            .state
            .entries
            .get(&entry_id)
            .map(|e| e.rel_path.clone())
            .ok_or(TaggyError::EntryNotFound(entry_id))?;
        self.move_path(&old_rel, dest_dir_rel)
    }

    /// Manually relink a `missing` managed entry to an existing relative path on disk.
    /// If `target_rel_path` is already a present managed entry, merges tags into it and
    /// deletes the missing entry.
    pub fn relink_missing(
        &mut self,
        missing_entry_id: EntryId,
        target_rel_path: &str,
    ) -> Result<()> {
        self.sync_if_externally_modified()?;
        // Validate `missing_entry_id` exists BEFORE touching disk or DB.
        let Some(entry_state) = self.state.entries.get(&missing_entry_id).cloned() else {
            return Err(TaggyError::EntryNotFound(missing_entry_id));
        };
        let target_rel = normalize_rel_str(target_rel_path)?;
        let abs = join_rel_path(&self.root, &target_rel);
        if !abs.exists() {
            return Err(TaggyError::EntryPathNotFound(target_rel));
        }
        let meta = std::fs::symlink_metadata(&abs)?;
        if meta.file_type().is_symlink() {
            return Err(TaggyError::InvalidPath(format!(
                "symlinks are not supported: {target_rel}"
            )));
        }

        if let Some(target_id) = self
            .state
            .find_present_entry_by_path(&target_rel)
            .filter(|&id| id != missing_entry_id)
        {
            let tag_ids: Vec<TagId> = self.state.active_entry_tags(missing_entry_id).to_vec();
            let mut patch = DomainPatch::default();
            for tid in tag_ids {
                if !self.is_covered_by_tag(target_id, tid) {
                    self.record_antichain_tag_add(&mut patch, target_id, tid);
                }
            }
            patch.record_entry(&self.state, missing_entry_id, None);
            for &(e, t) in &self.state.entry_tags {
                if e == missing_entry_id {
                    patch.record_entry_tag(&self.state, e, t, false);
                }
            }
            let old_fid = get_local_file_id_row(&self.conn, missing_entry_id)?;
            if old_fid.is_some() {
                patch.record_file_id(missing_entry_id, old_fid, None);
            }
            return self.commit_system_patch(patch);
        }

        let size = if meta.is_file() {
            Some(meta.len())
        } else {
            None
        };
        let mtime_ms = meta_mtime_ms(&meta);
        let os_id = os_id_from_meta(&abs, &meta);
        const SYNC_FULL_HASH_MAX_BYTES: u64 = 1024 * 1024;
        let (quick_hash, content_hash, dir_sig) = if meta.is_file() {
            let qh = compute_quick_hash(&abs).ok();
            let ch = if meta.len() <= self.config.eager_hash_max_bytes
                && meta.len() <= SYNC_FULL_HASH_MAX_BYTES
            {
                compute_full_hash(&abs).ok()
            } else {
                None
            };
            (qh, ch, None)
        } else {
            let ds = DirSignature::from_dir(&abs, &self.config)
                .ok()
                .and_then(|s| s.to_json().ok());
            (None, None, ds)
        };
        let old_rel = entry_state.rel_path.clone();
        let mut next = entry_state;
        next.kind = if meta.is_dir() {
            EntryKind::Dir
        } else {
            EntryKind::File
        };
        next.rel_path = target_rel.clone();
        next.size = size;
        next.mtime_ms = mtime_ms;
        next.quick_hash = quick_hash;
        next.content_hash = content_hash;
        next.dir_sig = dir_sig;
        next.status = EntryStatus::Present;
        let mut patch = DomainPatch::default();
        patch.record_entry(&self.state, missing_entry_id, Some(next));
        if let Some(fid) = os_id {
            patch.record_file_id(missing_entry_id, None, Some((fid, current_wall_ms())));
        }
        self.commit_system_patch(patch)?;
        if old_rel != target_rel {
            self.undo
                .rebase_entry_path(missing_entry_id, &old_rel, &target_rel);
        }
        Ok(())
    }

    /// Permanently delete a missing entry and its tag associations (undoable).
    pub fn purge_missing(&mut self, missing_entry_id: EntryId) -> Result<()> {
        self.sync_if_externally_modified()?;
        let Some(entry) = self.state.entries.get(&missing_entry_id) else {
            return Ok(());
        };
        let name = rel_name(&entry.rel_path).to_string();
        let mut patch = DomainPatch::default();
        patch.record_entry(&self.state, missing_entry_id, None);
        for &(e, t) in &self.state.entry_tags {
            if e == missing_entry_id {
                patch.record_entry_tag(&self.state, e, t, false);
            }
        }
        let old_fid = get_local_file_id_row(&self.conn, missing_entry_id)
            .ok()
            .flatten();
        if old_fid.is_some() {
            patch.record_file_id(missing_entry_id, old_fid, None);
        }
        self.commit_patch(patch, format!("Purge missing '{name}'"))
    }

    pub fn missing_count(&self) -> usize {
        self.state
            .effective_status
            .values()
            .filter(|&&s| s == EntryStatus::Missing)
            .count()
    }
}

/// Maximum unmanaged candidates eagerly opened via `OsFileId::from_path` per tier on Windows
/// (where `readdir` does not provide `ino`), preventing 100k+ handle opens when a file is missing.
const MAX_WINDOWS_L2_TIER_PROBES: usize = 4096;

fn probe_os_file_ids_map(
    root: &Path,
    scanned: &[ScannedItem],
    indices: &[usize],
) -> HashMap<OsFileId, Vec<usize>> {
    let pairs: Vec<(OsFileId, usize)> = indices
        .par_iter()
        .filter_map(|&si| {
            let abs = join_rel_path(root, &scanned[si].rel_path);
            OsFileId::from_path(&abs).ok().map(|fid| (fid, si))
        })
        .collect();
    let mut map: HashMap<OsFileId, Vec<usize>> = HashMap::new();
    for (fid, si) in pairs {
        map.entry(fid).or_default().push(si);
    }
    map
}

fn match_l2_windows_tier(
    root: &Path,
    input: &MissingReconcileInput,
    scanned: &[ScannedItem],
    tier_indices: &[usize],
    matched_scan: &mut HashSet<usize>,
    matched_db: &mut HashSet<EntryId>,
    l2_moves: &mut Vec<(DbEntry, usize)>,
) {
    if tier_indices.is_empty() {
        return;
    }
    let by_full_os_id = probe_os_file_ids_map(root, scanned, tier_indices);
    for db in &input.missing {
        if matched_db.contains(&db.id) {
            continue;
        }
        let Some(ref oid) = db.os_id else { continue };
        if let Some(cands) = by_full_os_id.get(oid) {
            for &si in cands {
                if matched_scan.contains(&si)
                    || scanned[si].kind != db.kind
                    || !is_valid_l2_move_candidate(root, db, si, scanned, input)
                {
                    continue;
                }
                matched_scan.insert(si);
                matched_db.insert(db.id);
                l2_moves.push((db.clone(), si));
                break;
            }
        }
    }
}

/// Pure background-safe L2/L3 planner operating on a `MissingReconcileInput` snapshot
/// and parallel `ScannedItem` list. Never touches SQLite.
pub fn plan_reconcile_missing(
    root: &Path,
    input: &MissingReconcileInput,
    scanned: &[ScannedItem],
) -> ReconcilePlan {
    if input.missing.is_empty() {
        return ReconcilePlan::default();
    }

    let candidate_indices: Vec<usize> = scanned
        .iter()
        .enumerate()
        .filter(|(_, s)| !input.present_paths.contains(s.rel_path.as_str()))
        .map(|(i, _)| i)
        .collect();

    let mut by_ino: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut has_any_ino = false;
    for &si in &candidate_indices {
        if let Some(ino) = scanned[si].ino {
            by_ino.entry(ino).or_default().push(si);
            has_any_ino = true;
        }
    }

    let has_missing_os_ids = input.missing.iter().any(|m| m.os_id.is_some());

    let by_path: HashMap<&str, usize> = candidate_indices
        .iter()
        .map(|&si| (scanned[si].rel_path.as_str(), si))
        .collect();

    let mut matched_scan: HashSet<usize> = HashSet::new();
    let mut matched_db: HashSet<EntryId> = HashSet::new();
    let mut l2_moves: Vec<(DbEntry, usize)> = Vec::new();

    // Pass 2: L2 OS File ID match.
    // Never blindly match by rel_path alone, otherwise a renamed/replaced file at the
    // same path steals the missing/mismatched entry's identity and tags.
    if has_any_ino && has_missing_os_ids {
        for db in &input.missing {
            let Some(ref oid) = db.os_id else { continue };
            let target_ino = oid
                .file_id
                .strip_prefix("ino:")
                .and_then(|s| s.parse::<u64>().ok());
            if let Some(ino) = target_ino
                && let Some(cands) = by_ino.get(&ino)
            {
                for &si in cands {
                    if matched_scan.contains(&si) || scanned[si].kind != db.kind {
                        continue;
                    }
                    let abs = join_rel_path(root, &scanned[si].rel_path);
                    if let Ok(actual) = OsFileId::from_path(&abs)
                        && &actual == oid
                        && is_valid_l2_move_candidate(root, db, si, scanned, input)
                    {
                        matched_scan.insert(si);
                        matched_db.insert(db.id);
                        l2_moves.push((db.clone(), si));
                        break;
                    }
                }
            }
        }
    } else if !has_any_ino && has_missing_os_ids {
        // On Windows (where `readdir` has no `ino`), prioritize narrow candidate tiers
        // instead of opening `CreateFileW` on all 100k+ unmanaged workspace files.
        let mut probed: HashSet<usize> = HashSet::new();

        // Tier 1: same parent directory OR matching lowercased basename (zero extra stat syscalls).
        let missing_parents: HashSet<Option<&str>> = input
            .missing
            .iter()
            .filter(|m| m.os_id.is_some())
            .map(|m| rel_parent(&m.rel_path))
            .collect();
        let missing_names: HashSet<String> = input
            .missing
            .iter()
            .filter(|m| m.os_id.is_some())
            .map(|m| rel_name(&m.rel_path).to_lowercase())
            .collect();
        let mut tier1: Vec<usize> = candidate_indices
            .iter()
            .copied()
            .filter(|&si| {
                let rel = &scanned[si].rel_path;
                missing_parents.contains(&rel_parent(rel))
                    || missing_names.contains(&rel_name(rel).to_lowercase())
            })
            .take(MAX_WINDOWS_L2_TIER_PROBES)
            .collect();
        probed.extend(tier1.iter().copied());
        match_l2_windows_tier(
            root,
            input,
            scanned,
            &tier1,
            &mut matched_scan,
            &mut matched_db,
            &mut l2_moves,
        );
        tier1.clear();

        // Tier 2: if missing entries with OS IDs still remain, probe size-matched files
        // (and remaining candidates if the total unprobed pool is small).
        let unresolved_os_missing: Vec<&DbEntry> = input
            .missing
            .iter()
            .filter(|m| m.os_id.is_some() && !matched_db.contains(&m.id))
            .collect();
        if !unresolved_os_missing.is_empty() {
            let unprobed: Vec<usize> = candidate_indices
                .iter()
                .copied()
                .filter(|si| !matched_scan.contains(si) && !probed.contains(si))
                .collect();
            let tier2: Vec<usize> = if unprobed.len() <= MAX_WINDOWS_L2_TIER_PROBES {
                unprobed
            } else {
                let needed_sizes: HashSet<u64> = unresolved_os_missing
                    .iter()
                    .filter(|m| m.kind == EntryKind::File)
                    .filter_map(|m| m.size)
                    .collect();
                let need_dirs = unresolved_os_missing
                    .iter()
                    .any(|m| m.kind == EntryKind::Dir);
                unprobed
                    .par_iter()
                    .copied()
                    .filter(|&si| match scanned[si].kind {
                        EntryKind::Dir => need_dirs,
                        EntryKind::File => {
                            if needed_sizes.is_empty() {
                                return false;
                            }
                            let abs = join_rel_path(root, &scanned[si].rel_path);
                            std::fs::symlink_metadata(&abs)
                                .ok()
                                .is_some_and(|m| needed_sizes.contains(&m.len()))
                        }
                    })
                    .collect::<Vec<_>>()
                    .into_iter()
                    .take(MAX_WINDOWS_L2_TIER_PROBES)
                    .collect()
            };
            match_l2_windows_tier(
                root,
                input,
                scanned,
                &tier2,
                &mut matched_scan,
                &mut matched_db,
                &mut l2_moves,
            );
        }
    }

    let mut remaining_missing: Vec<DbEntry> = input
        .missing
        .iter()
        .filter(|m| !matched_db.contains(&m.id))
        .cloned()
        .collect();
    let remaining_scan: Vec<usize> = candidate_indices
        .into_iter()
        .filter(|si| !matched_scan.contains(si))
        .collect();

    // Pass 3: L3 content/structure fingerprint matching.
    let mut l3_moves: Vec<(DbEntry, usize)> = Vec::new();
    if !remaining_missing.is_empty() && !remaining_scan.is_empty() {
        let (file_matches, dir_matches) = match_l3(
            root,
            &input.config,
            &remaining_missing,
            scanned,
            &remaining_scan,
        );
        let mut l3_ids: HashSet<EntryId> = HashSet::new();
        for (db, si) in file_matches.into_iter().chain(dir_matches) {
            matched_scan.insert(si);
            matched_db.insert(db.id);
            l3_ids.insert(db.id);
            l3_moves.push((db, si));
        }
        remaining_missing.retain(|m| !l3_ids.contains(&m.id));
    }

    // Pass 4: in-place atomic-save fallback ONLY for previously-present entries that
    // suffered an identity mismatch at their own path AND whose original path was not
    // claimed by any other entry in Pass 2/3.
    let mut in_place_updates: Vec<PlannedInPlaceUpdate> = Vec::new();
    if !remaining_missing.is_empty() && !input.in_place_fallback_ids.is_empty() {
        let mut fallback_matched: HashSet<EntryId> = HashSet::new();
        for db in &remaining_missing {
            if !input.in_place_fallback_ids.contains(&db.id) {
                continue;
            }
            if let Some(&si) = by_path.get(db.rel_path.as_str())
                && !matched_scan.contains(&si)
                && scanned[si].kind == db.kind
            {
                matched_scan.insert(si);
                fallback_matched.insert(db.id);
                let item = &scanned[si];
                let abs = join_rel_path(root, &item.rel_path);
                let meta = std::fs::symlink_metadata(&abs).ok();
                let size = if item.kind == EntryKind::File {
                    meta.as_ref().map(|m| m.len())
                } else {
                    None
                };
                let mtime_ms = meta.as_ref().and_then(meta_mtime_ms);
                let os_id = meta.as_ref().and_then(|m| os_id_from_meta(&abs, m));
                in_place_updates.push(PlannedInPlaceUpdate {
                    entry_id: db.id,
                    kind: db.kind,
                    rel_path: item.rel_path.clone(),
                    size,
                    mtime_ms,
                    os_id,
                });
            }
        }
        remaining_missing.retain(|m| !fallback_matched.contains(&m.id));
    }

    let mut moves = Vec::with_capacity(l2_moves.len() + l3_moves.len());
    for (db, si, is_l3) in l2_moves
        .into_iter()
        .map(|(d, s)| (d, s, false))
        .chain(l3_moves.into_iter().map(|(d, s)| (d, s, true)))
    {
        let item = &scanned[si];
        let abs = join_rel_path(root, &item.rel_path);
        let meta = std::fs::symlink_metadata(&abs).ok();
        let size = if item.kind == EntryKind::File {
            meta.as_ref().map(|m| m.len())
        } else {
            None
        };
        let mtime_ms = meta.as_ref().and_then(meta_mtime_ms);
        let os_id = meta.as_ref().and_then(|m| os_id_from_meta(&abs, m));
        moves.push(PlannedMove {
            entry_id: db.id,
            old_rel_path: db.rel_path,
            new_rel_path: item.rel_path.clone(),
            size,
            mtime_ms,
            os_id,
            is_l3,
        });
    }

    let unmatched_missing_ids = remaining_missing
        .into_iter()
        .map(|db| (db.id, db.status))
        .collect();

    ReconcilePlan {
        moves,
        in_place_updates,
        unmatched_missing_ids,
    }
}

type MatchPair = (DbEntry, usize);

fn rel_ext_lower(rel: &str) -> Option<String> {
    Path::new(rel_name(rel))
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
}

/// For large files (`> eager_hash_max_bytes`) lacking a full `content_hash`, require
/// corroborating evidence beyond the 48 KiB `quick_hash` to avoid false L3 collisions:
/// matching filename (case-insensitive), matching `mtime_ms`, or same parent directory
/// with matching file extension.
fn large_file_quick_match_corroborated(
    db: &DbEntry,
    cand_rel: &str,
    cand_mtime_ms: Option<i64>,
) -> bool {
    if db.mtime_ms.is_some() && db.mtime_ms == cand_mtime_ms {
        return true;
    }
    path_corroborates_rename_or_edit(&db.rel_path, cand_rel)
}

fn match_l3(
    root: &Path,
    config: &WorkspaceConfig,
    missing: &[DbEntry],
    scanned: &[ScannedItem],
    unmatched_scan: &[usize],
) -> (Vec<MatchPair>, Vec<MatchPair>) {
    let mut used_scan: HashSet<usize> = HashSet::new();
    let mut file_matches: Vec<MatchPair> = Vec::new();

    let needed_sizes: HashSet<u64> = missing
        .iter()
        .filter(|m| m.kind == EntryKind::File && m.quick_hash.is_some())
        .filter_map(|m| m.size)
        .collect();
    let mut scan_files_by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut scan_file_mtime: HashMap<usize, Option<i64>> = HashMap::new();
    if !needed_sizes.is_empty() {
        let sized: Vec<(u64, usize, Option<i64>)> = unmatched_scan
            .par_iter()
            .filter_map(|&si| {
                if scanned[si].kind != EntryKind::File {
                    return None;
                }
                let abs = join_rel_path(root, &scanned[si].rel_path);
                let meta = std::fs::symlink_metadata(&abs).ok()?;
                let len = meta.len();
                needed_sizes
                    .contains(&len)
                    .then(|| (len, si, meta_mtime_ms(&meta)))
            })
            .collect();
        for (len, si, mt) in sized {
            scan_files_by_size.entry(len).or_default().push(si);
            scan_file_mtime.insert(si, mt);
        }
    }

    // Parallel quick-hash computation across all size-matched candidates.
    let all_size_cands: Vec<usize> = scan_files_by_size
        .values()
        .flatten()
        .copied()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let quick_cache: HashMap<usize, Option<String>> = all_size_cands
        .par_iter()
        .map(|&si| {
            let abs = join_rel_path(root, &scanned[si].rel_path);
            (si, compute_quick_hash(&abs).ok())
        })
        .collect();

    // Parallel full-hash computation only for candidates whose quick_hash matches
    // a missing entry that carries a full content_hash.
    let needed_full_qhs: HashSet<&str> = missing
        .iter()
        .filter(|m| m.kind == EntryKind::File && m.content_hash.is_some())
        .filter_map(|m| m.quick_hash.as_deref())
        .collect();
    let full_cand_indices: Vec<usize> = if needed_full_qhs.is_empty() {
        Vec::new()
    } else {
        all_size_cands
            .iter()
            .copied()
            .filter(|si| {
                quick_cache
                    .get(si)
                    .and_then(|o| o.as_deref())
                    .is_some_and(|qh| needed_full_qhs.contains(qh))
            })
            .collect()
    };
    let full_cache: HashMap<usize, Option<String>> = full_cand_indices
        .par_iter()
        .map(|&si| {
            let abs = join_rel_path(root, &scanned[si].rel_path);
            (si, compute_full_hash(&abs).ok())
        })
        .collect();

    for db in missing {
        if db.kind != EntryKind::File {
            continue;
        }
        let Some(sz) = db.size else { continue };
        let Some(ref db_qh) = db.quick_hash else {
            continue;
        };
        let Some(cands) = scan_files_by_size.get(&sz) else {
            continue;
        };

        let mut scored: Vec<((u8, u8, usize), usize)> = Vec::new();
        for &si in cands {
            if used_scan.contains(&si) {
                continue;
            }
            if quick_cache.get(&si).and_then(|o| o.as_deref()) != Some(db_qh.as_str()) {
                continue;
            }
            if let Some(ref db_ch) = db.content_hash {
                if full_cache.get(&si).and_then(|o| o.as_deref()) != Some(db_ch.as_str()) {
                    continue;
                }
            } else if sz > config.eager_hash_max_bytes
                && !large_file_quick_match_corroborated(
                    db,
                    &scanned[si].rel_path,
                    scan_file_mtime.get(&si).copied().flatten(),
                )
            {
                continue;
            }
            scored.push((path_affinity_score(&db.rel_path, &scanned[si].rel_path), si));
        }

        if scored.is_empty() {
            continue;
        }
        scored.sort_by_key(|a| std::cmp::Reverse(a.0));
        if scored.len() == 1 || scored[0].0 > scored[1].0 {
            let best = scored[0].1;
            used_scan.insert(best);
            file_matches.push((db.clone(), best));
        }
    }

    let has_missing_dirs = missing
        .iter()
        .any(|m| m.kind == EntryKind::Dir && m.dir_sig.is_some());
    let mut dir_matches: Vec<MatchPair> = Vec::new();
    if has_missing_dirs {
        let new_dirs: Vec<(usize, DirSignature)> = unmatched_scan
            .par_iter()
            .copied()
            .filter(|&si| scanned[si].kind == EntryKind::Dir && !used_scan.contains(&si))
            .filter_map(|si| {
                let abs = join_rel_path(root, &scanned[si].rel_path);
                DirSignature::from_dir(&abs, config).ok().map(|s| (si, s))
            })
            .collect();

        for db in missing {
            if db.kind != EntryKind::Dir {
                continue;
            }
            let Some(ref sig_json) = db.dir_sig else {
                continue;
            };
            let Ok(db_sig) = DirSignature::from_json(sig_json) else {
                continue;
            };
            if db_sig.children.is_empty() {
                continue;
            }

            let mut scored: Vec<(i64, (u8, u8, usize), usize)> = Vec::new();
            for (si, dsig) in &new_dirs {
                if used_scan.contains(si) {
                    continue;
                }
                let (sim, inter) = db_sig.similarity(dsig);
                let strong = sim >= 0.8
                    && (inter >= 2
                        || (inter == 1 && db_sig.children.len() == 1 && dsig.children.len() == 1));
                if strong {
                    let sim_key = (sim * 1_000_000.0) as i64;
                    scored.push((
                        sim_key,
                        path_affinity_score(&db.rel_path, &scanned[*si].rel_path),
                        *si,
                    ));
                }
            }
            if scored.is_empty() {
                continue;
            }
            scored.sort_by_key(|a| std::cmp::Reverse((a.0, a.1)));
            if scored.len() == 1 || (scored[0].0, scored[0].1) > (scored[1].0, scored[1].1) {
                let best = scored[0].2;
                used_scan.insert(best);
                dir_matches.push((db.clone(), best));
            }
        }
    }

    (file_matches, dir_matches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn reconcile_skips_unmanaged_files_and_fast_paths_when_intact() {
        let dir = tempdir().unwrap();
        for i in 0..50 {
            std::fs::write(dir.path().join(format!("unmanaged_{i}.wav")), b"raw").unwrap();
        }
        std::fs::write(dir.path().join("tagged.wav"), b"tagged").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t = ws.ensure_tag_path("drums").unwrap();
        ws.tag_path("tagged.wav", EntryKind::File, t).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l2, 0);
        assert_eq!(rep.moved_l3, 0);
        assert_eq!(rep.marked_missing, 0);
        assert_eq!(ws.state().present_path_to_entry.len(), 1);
    }

    #[test]
    fn l2_tracks_external_rename_of_tagged_file_and_dir() {
        let dir = tempdir().unwrap();
        let f = dir.path().join("kick.wav");
        let d = dir.path().join("vocals");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(&f, b"kick audio bytes").unwrap();
        std::fs::write(d.join("lead.wav"), b"lead bytes").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t_kick = ws.ensure_tag_path("drums/kick").unwrap();
        let t_stem = ws.ensure_tag_path("stem").unwrap();
        let ef = ws.tag_path("kick.wav", EntryKind::File, t_kick).unwrap();
        let ed = ws.tag_path("vocals", EntryKind::Dir, t_stem).unwrap();
        ws.reconcile().unwrap();

        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::rename(&f, dir.path().join("sub/kick_new.wav")).unwrap();
        std::fs::rename(&d, dir.path().join("vox_moved")).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l2, 2);
        assert_eq!(ws.missing_count(), 0);
        assert_eq!(ws.entry_explicit_tags(ef), vec![t_kick]);
        assert_eq!(ws.entry_explicit_tags(ed), vec![t_stem]);
    }

    #[test]
    fn l3_tracks_copy_delete_for_file_and_dir() {
        let dir = tempdir().unwrap();
        let f = dir.path().join("pad.wav");
        let d = dir.path().join("stems");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(&f, b"unique synth pad content 123456").unwrap();
        std::fs::write(d.join("a.wav"), b"aaaa").unwrap();
        std::fs::write(d.join("b.wav"), b"bbbb").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t_synth = ws.ensure_tag_path("synth").unwrap();
        let t_pack = ws.ensure_tag_path("pack").unwrap();
        let ef = ws.tag_path("pad.wav", EntryKind::File, t_synth).unwrap();
        let ed = ws.tag_path("stems", EntryKind::Dir, t_pack).unwrap();
        ws.reconcile().unwrap();

        let f_new = dir.path().join("pad_moved.wav");
        std::fs::copy(&f, &f_new).unwrap();
        std::fs::remove_file(&f).unwrap();

        let d_new = dir.path().join("stems_moved");
        std::fs::create_dir_all(&d_new).unwrap();
        std::fs::copy(d.join("a.wav"), d_new.join("a.wav")).unwrap();
        std::fs::copy(d.join("b.wav"), d_new.join("b.wav")).unwrap();
        std::fs::remove_dir_all(&d).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l3, 2);
        assert_eq!(ws.missing_count(), 0);
        assert_eq!(ws.entry_explicit_tags(ef), vec![t_synth]);
        assert_eq!(ws.entry_explicit_tags(ed), vec![t_pack]);
    }

    #[test]
    fn apply_computed_fingerprints_persists_in_sqlite() {
        let dir = tempdir().unwrap();
        let f = dir.path().join("big.bin");
        std::fs::write(&f, b"initial").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t = ws.ensure_tag_path("asset").unwrap();
        let e = ws.tag_path("big.bin", EntryKind::File, t).unwrap();

        let fp = ComputedFingerprint {
            entry_id: e,
            quick_hash: Some("qhash-updated".into()),
            content_hash: Some("chash-updated".into()),
            dir_sig: None,
            os_id: None,
        };
        let n = ws.apply_computed_fingerprints(&[fp]).unwrap();
        assert_eq!(n, 1);

        ws.reload_state().unwrap();
        let state = ws.state().entries.get(&e).unwrap();
        assert_eq!(state.quick_hash.as_deref(), Some("qhash-updated"));
        assert_eq!(state.content_hash.as_deref(), Some("chash-updated"));
    }

    #[test]
    fn atomic_save_preserves_tags() {
        let dir = tempdir().unwrap();
        let f = dir.path().join("notes.md");
        std::fs::write(&f, b"v1").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t = ws.ensure_tag_path("doc").unwrap();
        let e = ws.tag_path("notes.md", EntryKind::File, t).unwrap();

        let tmp = dir.path().join("notes.md.tmp");
        std::fs::write(&tmp, b"v2 updated content").unwrap();
        std::fs::rename(&tmp, &f).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.marked_missing, 0);
        assert_eq!(ws.entry_explicit_tags(e), vec![t]);
    }

    #[test]
    fn duplicate_identical_content_does_not_misbind() {
        let dir = tempdir().unwrap();
        let orig = dir.path().join("orig.bin");
        std::fs::write(&orig, b"identical bytes everywhere").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t = ws.ensure_tag_path("sample").unwrap();
        let e = ws.tag_path("orig.bin", EntryKind::File, t).unwrap();

        std::fs::copy(&orig, dir.path().join("copy_1.bin")).unwrap();
        std::fs::copy(&orig, dir.path().join("copy_2.bin")).unwrap();
        std::fs::remove_file(&orig).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l3, 0);
        assert_eq!(rep.marked_missing, 1);
        assert_eq!(ws.entry_explicit_tags(e), vec![t]);
    }

    #[test]
    fn missing_relink_and_purge() {
        let dir = tempdir().unwrap();
        let f = dir.path().join("ref.pdf");
        std::fs::write(&f, b"pdf-1").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t = ws.ensure_tag_path("ref").unwrap();
        let e = ws.tag_path("ref.pdf", EntryKind::File, t).unwrap();

        std::fs::remove_file(&f).unwrap();
        ws.reconcile().unwrap();
        assert_eq!(ws.missing_count(), 1);
        assert_eq!(ws.entry_explicit_tags(e), vec![t]);

        let alt = dir.path().join("new_ref.pdf");
        std::fs::write(&alt, b"different content").unwrap();
        ws.relink_missing(e, "new_ref.pdf").unwrap();
        assert_eq!(ws.missing_count(), 0);
        assert_eq!(ws.entry_explicit_tags(e), vec![t]);

        std::fs::remove_file(&alt).unwrap();
        ws.reconcile().unwrap();
        assert_eq!(ws.missing_count(), 1);
        ws.purge_missing(e).unwrap();
        assert_eq!(ws.missing_count(), 0);
    }

    #[test]
    fn nested_workspace_is_isolated() {
        let dir = tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.path().join("top.txt"), b"top").unwrap();
        std::fs::write(sub.join("inside.txt"), b"inside").unwrap();

        let _sub_ws = Workspace::init_and_open(&sub).unwrap();
        let root_ws = Workspace::init_and_open(dir.path()).unwrap();

        let browse = root_ws
            .read_dir_merged(None, crate::query::SortOrder::NameAsc)
            .unwrap();
        let paths: Vec<String> = browse.into_iter().map(|r| r.rel_path).collect();
        assert_eq!(paths, vec!["top.txt"]);
    }

    #[test]
    fn relink_missing_merges_into_existing_managed_entry() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("old.wav"), b"old").unwrap();
        std::fs::write(dir.path().join("new.wav"), b"new").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t_a = ws.ensure_tag_path("a").unwrap();
        let t_b = ws.ensure_tag_path("a/b").unwrap();
        let e_old = ws.tag_path("old.wav", EntryKind::File, t_b).unwrap();
        let e_new = ws.tag_path("new.wav", EntryKind::File, t_a).unwrap();

        std::fs::remove_file(dir.path().join("old.wav")).unwrap();
        ws.reconcile().unwrap();
        assert_eq!(ws.missing_count(), 1);

        ws.relink_missing(e_old, "new.wav").unwrap();
        assert_eq!(ws.missing_count(), 0);
        assert_eq!(ws.entry_explicit_tags(e_new), vec![t_b]);
    }

    #[test]
    fn verify_managed_distinguishes_newly_missing_from_known_missing() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("gone.wav"), b"gone").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t = ws.ensure_tag_path("sfx").unwrap();
        let e = ws.tag_path("gone.wav", EntryKind::File, t).unwrap();
        std::fs::remove_file(dir.path().join("gone.wav")).unwrap();

        let v1 = ws.verify_managed().unwrap();
        assert_eq!(v1.newly_missing_ids, vec![e]);
        assert!(v1.known_missing_ids.is_empty());

        ws.reconcile().unwrap();
        assert_eq!(ws.missing_count(), 1);

        let v2 = ws.verify_managed().unwrap();
        assert!(v2.newly_missing_ids.is_empty());
        assert_eq!(v2.known_missing_ids, vec![e]);
    }

    #[test]
    fn l3_dir_match_respects_custom_ignore_patterns() {
        let dir = tempdir().unwrap();
        let d = dir.path().join("album");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("track.wav"), b"music").unwrap();
        std::fs::write(d.join("temp.scratch"), b"ignored-1").unwrap();

        crate::workspace_fs::init_workspace(dir.path()).unwrap();
        let cfg_path = crate::workspace_fs::config_path(dir.path());
        let mut cfg = WorkspaceConfig::load(&cfg_path).unwrap();
        cfg.ignore_patterns.push("*.scratch".into());
        cfg.save(&cfg_path).unwrap();

        let mut ws = Workspace::open(dir.path()).unwrap();
        let tag = ws.ensure_tag_path("music").unwrap();
        let ed = ws.tag_path("album", EntryKind::Dir, tag).unwrap();
        ws.reconcile().unwrap();

        let d_new = dir.path().join("album_moved");
        std::fs::create_dir_all(&d_new).unwrap();
        std::fs::copy(d.join("track.wav"), d_new.join("track.wav")).unwrap();
        std::fs::write(d_new.join("noise_a.scratch"), b"ignored-a").unwrap();
        std::fs::write(d_new.join("noise_b.scratch"), b"ignored-b").unwrap();
        std::fs::write(d_new.join("noise_c.scratch"), b"ignored-c").unwrap();
        std::fs::remove_dir_all(&d).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l3, 1);
        assert_eq!(ws.missing_count(), 0);
        assert_eq!(ws.entry_explicit_tags(ed), vec![tag]);
    }

    #[test]
    fn verify_managed_persists_size_and_mtime_in_sqlite() {
        let dir = tempdir().unwrap();
        let f = dir.path().join("clip.wav");
        std::fs::write(&f, b"short").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t = ws.ensure_tag_path("sfx").unwrap();
        let e = ws.tag_path("clip.wav", EntryKind::File, t).unwrap();
        ws.reconcile().unwrap();
        let old_size = ws.state().entries.get(&e).unwrap().size;
        assert_eq!(old_size, Some(5));

        std::fs::write(&f, b"much longer updated audio content").unwrap();
        let expected_size = std::fs::metadata(&f).unwrap().len();

        let vr = ws.verify_managed().unwrap();
        assert_eq!(vr.metadata_updated, 1);
        assert_eq!(vr.stale_hashes.len(), 1);

        ws.reload_state().unwrap();
        let entry = ws.state().entries.get(&e).unwrap();
        assert_eq!(entry.size, Some(expected_size));
        assert_eq!(ws.entry_explicit_tags(e), vec![t]);
    }

    #[test]
    fn prepare_reconcile_missing_from_verify_reuses_verify_ids() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("keep.wav"), b"keep").unwrap();
        std::fs::write(dir.path().join("gone.wav"), b"gone").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t = ws.ensure_tag_path("sfx").unwrap();
        ws.tag_path("keep.wav", EntryKind::File, t).unwrap();
        let e_gone = ws.tag_path("gone.wav", EntryKind::File, t).unwrap();

        std::fs::remove_file(dir.path().join("gone.wav")).unwrap();
        let vr = ws.verify_managed().unwrap();
        assert_eq!(vr.newly_missing_ids, vec![e_gone]);

        let input = ws
            .prepare_reconcile_missing_from_verify(&vr, false)
            .unwrap();
        assert!(!input.is_empty());
        assert_eq!(input.missing.len(), 1);
        assert_eq!(input.missing[0].id, e_gone);
        assert!(input.present_paths.contains("keep.wav"));
        assert!(!input.present_paths.contains("gone.wav"));

        ws.reconcile().unwrap();
        let vr2 = ws.verify_managed().unwrap();
        assert!(vr2.newly_missing_ids.is_empty());
        assert_eq!(vr2.known_missing_ids, vec![e_gone]);

        let input_skip = ws
            .prepare_reconcile_missing_from_verify(&vr2, false)
            .unwrap();
        assert!(input_skip.is_empty());

        let input_incl = ws
            .prepare_reconcile_missing_from_verify(&vr2, true)
            .unwrap();
        assert_eq!(input_incl.missing.len(), 1);
        assert_eq!(input_incl.missing[0].id, e_gone);
    }

    #[test]
    fn delete_2_and_rename_3_to_2_tracks_3_by_identity_when_both_managed() {
        // Variant A: L2 rename
        {
            let dir = tempdir().unwrap();
            std::fs::write(dir.path().join("1.png"), b"content-one-111").unwrap();
            std::fs::write(dir.path().join("2.png"), b"content-two-22222").unwrap();
            std::fs::write(dir.path().join("3.png"), b"content-three-3333333").unwrap();

            let mut ws = Workspace::init_and_open(dir.path()).unwrap();
            let t1 = ws.ensure_tag_path("tag1").unwrap();
            let t2 = ws.ensure_tag_path("tag2").unwrap();
            let t3 = ws.ensure_tag_path("tag3").unwrap();
            let e1 = ws.tag_path("1.png", EntryKind::File, t1).unwrap();
            let e2 = ws.tag_path("2.png", EntryKind::File, t2).unwrap();
            let e3 = ws.tag_path("3.png", EntryKind::File, t3).unwrap();
            ws.reconcile().unwrap();

            std::fs::remove_file(dir.path().join("2.png")).unwrap();
            std::fs::rename(dir.path().join("3.png"), dir.path().join("2.png")).unwrap();

            let rep = ws.reconcile().unwrap();
            assert_eq!(rep.moved_l2, 1);
            assert_eq!(rep.marked_missing, 1);

            assert_eq!(ws.state().entries[&e1].rel_path, "1.png");
            assert_eq!(ws.state().entries[&e1].status, EntryStatus::Present);
            assert_eq!(ws.entry_explicit_tags(e1), vec![t1]);

            assert_eq!(ws.state().entries[&e3].rel_path, "2.png");
            assert_eq!(ws.state().entries[&e3].status, EntryStatus::Present);
            assert_eq!(ws.entry_explicit_tags(e3), vec![t3]);

            assert_eq!(ws.state().entries[&e2].rel_path, "2.png");
            assert_eq!(ws.state().entries[&e2].status, EntryStatus::Missing);
            assert_eq!(ws.entry_explicit_tags(e2), vec![t2]);
        }

        // Variant B: L3 copy + delete
        {
            let dir = tempdir().unwrap();
            std::fs::write(dir.path().join("1.png"), b"content-one-111").unwrap();
            std::fs::write(dir.path().join("2.png"), b"content-two-22222").unwrap();
            std::fs::write(dir.path().join("3.png"), b"content-three-3333333").unwrap();

            let mut ws = Workspace::init_and_open(dir.path()).unwrap();
            let t1 = ws.ensure_tag_path("tag1").unwrap();
            let t2 = ws.ensure_tag_path("tag2").unwrap();
            let t3 = ws.ensure_tag_path("tag3").unwrap();
            let _e1 = ws.tag_path("1.png", EntryKind::File, t1).unwrap();
            let e2 = ws.tag_path("2.png", EntryKind::File, t2).unwrap();
            let e3 = ws.tag_path("3.png", EntryKind::File, t3).unwrap();
            ws.reconcile().unwrap();

            std::fs::remove_file(dir.path().join("2.png")).unwrap();
            std::fs::copy(dir.path().join("3.png"), dir.path().join("2.png")).unwrap();
            std::fs::remove_file(dir.path().join("3.png")).unwrap();

            let rep = ws.reconcile().unwrap();
            assert_eq!(rep.moved_l3, 1);
            assert_eq!(rep.marked_missing, 1);

            assert_eq!(ws.state().entries[&e3].rel_path, "2.png");
            assert_eq!(ws.state().entries[&e3].status, EntryStatus::Present);
            assert_eq!(ws.entry_explicit_tags(e3), vec![t3]);

            assert_eq!(ws.state().entries[&e2].rel_path, "2.png");
            assert_eq!(ws.state().entries[&e2].status, EntryStatus::Missing);
            assert_eq!(ws.entry_explicit_tags(e2), vec![t2]);
        }
    }

    #[test]
    fn delete_2_and_rename_3_to_2_when_2_was_already_missing() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("2.png"), b"old-two-bytes").unwrap();
        std::fs::write(dir.path().join("3.png"), b"three-bytes-different").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t2 = ws.ensure_tag_path("old2").unwrap();
        let t3 = ws.ensure_tag_path("keep3").unwrap();
        let e2 = ws.tag_path("2.png", EntryKind::File, t2).unwrap();
        let e3 = ws.tag_path("3.png", EntryKind::File, t3).unwrap();

        // First delete 2 and reconcile so 2 is already marked Missing.
        std::fs::remove_file(dir.path().join("2.png")).unwrap();
        let r1 = ws.reconcile().unwrap();
        assert_eq!(r1.marked_missing, 1);
        assert_eq!(ws.state().entries[&e2].status, EntryStatus::Missing);

        // Now rename 3 -> 2 and reconcile again.
        std::fs::rename(dir.path().join("3.png"), dir.path().join("2.png")).unwrap();
        let r2 = ws.reconcile().unwrap();
        assert_eq!(r2.moved_l2, 1);
        assert_eq!(r2.marked_missing, 0);

        assert_eq!(ws.state().entries[&e3].rel_path, "2.png");
        assert_eq!(ws.state().entries[&e3].status, EntryStatus::Present);
        assert_eq!(ws.entry_explicit_tags(e3), vec![t3]);

        assert_eq!(ws.state().entries[&e2].rel_path, "2.png");
        assert_eq!(ws.state().entries[&e2].status, EntryStatus::Missing);
        assert_eq!(ws.entry_explicit_tags(e2), vec![t2]);
    }

    #[test]
    fn delete_2_and_rename_3_to_2_when_2_untagged_and_3_tagged() {
        // Rename (L2)
        {
            let dir = tempdir().unwrap();
            std::fs::write(dir.path().join("1.png"), b"one").unwrap();
            std::fs::write(dir.path().join("2.png"), b"two-untagged").unwrap();
            std::fs::write(dir.path().join("3.png"), b"three-tagged-payload").unwrap();

            let mut ws = Workspace::init_and_open(dir.path()).unwrap();
            let t = ws.ensure_tag_path("fav").unwrap();
            let e1 = ws.tag_path("1.png", EntryKind::File, t).unwrap();
            let e3 = ws.tag_path("3.png", EntryKind::File, t).unwrap();
            ws.reconcile().unwrap();

            std::fs::remove_file(dir.path().join("2.png")).unwrap();
            std::fs::rename(dir.path().join("3.png"), dir.path().join("2.png")).unwrap();

            let rep = ws.reconcile().unwrap();
            assert_eq!(rep.moved_l2, 1);
            assert_eq!(rep.marked_missing, 0);
            assert_eq!(ws.missing_count(), 0);
            assert_eq!(ws.state().entries[&e1].rel_path, "1.png");
            assert_eq!(ws.state().entries[&e3].rel_path, "2.png");
            assert_eq!(ws.entry_explicit_tags(e3), vec![t]);
        }

        // Copy + delete (L3)
        {
            let dir = tempdir().unwrap();
            std::fs::write(dir.path().join("1.png"), b"one").unwrap();
            std::fs::write(dir.path().join("2.png"), b"two-untagged").unwrap();
            std::fs::write(dir.path().join("3.png"), b"three-tagged-payload").unwrap();

            let mut ws = Workspace::init_and_open(dir.path()).unwrap();
            let t = ws.ensure_tag_path("fav").unwrap();
            let _e1 = ws.tag_path("1.png", EntryKind::File, t).unwrap();
            let e3 = ws.tag_path("3.png", EntryKind::File, t).unwrap();
            ws.reconcile().unwrap();

            std::fs::remove_file(dir.path().join("2.png")).unwrap();
            std::fs::copy(dir.path().join("3.png"), dir.path().join("2.png")).unwrap();
            std::fs::remove_file(dir.path().join("3.png")).unwrap();

            let rep = ws.reconcile().unwrap();
            assert_eq!(rep.moved_l3, 1);
            assert_eq!(rep.marked_missing, 0);
            assert_eq!(ws.missing_count(), 0);
            assert_eq!(ws.state().entries[&e3].rel_path, "2.png");
            assert_eq!(ws.entry_explicit_tags(e3), vec![t]);
        }
    }

    #[test]
    fn swap_two_managed_files_preserves_each_files_tags() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("2.png"), b"payload-two-222").unwrap();
        std::fs::write(dir.path().join("3.png"), b"payload-three-333333").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t2 = ws.ensure_tag_path("two").unwrap();
        let t3 = ws.ensure_tag_path("three").unwrap();
        let e2 = ws.tag_path("2.png", EntryKind::File, t2).unwrap();
        let e3 = ws.tag_path("3.png", EntryKind::File, t3).unwrap();
        ws.reconcile().unwrap();

        ws.upsert_media_meta(&[
            (
                "2.png".into(),
                crate::db::MediaMeta {
                    size: 15,
                    mtime_ms: 100,
                    width: Some(200),
                    height: Some(100),
                    duration_ms: None,
                },
            ),
            (
                "3.png".into(),
                crate::db::MediaMeta {
                    size: 20,
                    mtime_ms: 200,
                    width: Some(300),
                    height: Some(400),
                    duration_ms: None,
                },
            ),
        ])
        .unwrap();

        std::fs::rename(dir.path().join("2.png"), dir.path().join("tmp.png")).unwrap();
        std::fs::rename(dir.path().join("3.png"), dir.path().join("2.png")).unwrap();
        std::fs::rename(dir.path().join("tmp.png"), dir.path().join("3.png")).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l2, 2);
        assert_eq!(rep.marked_missing, 0);
        assert_eq!(ws.missing_count(), 0);

        assert_eq!(ws.state().entries[&e2].rel_path, "3.png");
        assert_eq!(ws.entry_explicit_tags(e2), vec![t2]);
        assert_eq!(ws.state().entries[&e3].rel_path, "2.png");
        assert_eq!(ws.entry_explicit_tags(e3), vec![t3]);

        assert_eq!(
            ws.get_media_meta("3.png").unwrap().unwrap().width,
            Some(200)
        );
        assert_eq!(
            ws.get_media_meta("2.png").unwrap().unwrap().width,
            Some(300)
        );
    }

    #[test]
    fn missing_entry_does_not_resurrect_onto_unrelated_file_at_same_path() {
        let dir = tempdir().unwrap();
        let original = b"original-content-alpha";
        std::fs::write(dir.path().join("2.png"), original).unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t = ws.ensure_tag_path("orig").unwrap();
        let e = ws.tag_path("2.png", EntryKind::File, t).unwrap();
        ws.reconcile().unwrap();

        std::fs::remove_file(dir.path().join("2.png")).unwrap();
        ws.reconcile().unwrap();
        assert_eq!(ws.state().entries[&e].status, EntryStatus::Missing);

        // Place a completely different file at 2.png.
        std::fs::write(dir.path().join("2.png"), b"unrelated-content-beta-xyz").unwrap();
        let vr = ws.verify_managed().unwrap();
        assert_eq!(vr.restored_present, 0);
        assert_eq!(vr.known_missing_ids, vec![e]);

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l2, 0);
        assert_eq!(rep.moved_l3, 0);
        assert_eq!(ws.state().entries[&e].status, EntryStatus::Missing);

        // Now restore the exact original content at 2.png; entry should restore cleanly.
        std::fs::write(dir.path().join("2.png"), original).unwrap();
        let vr2 = ws.verify_managed().unwrap();
        assert_eq!(vr2.restored_present, 1);
        assert_eq!(ws.state().entries[&e].status, EntryStatus::Present);
        assert_eq!(ws.entry_explicit_tags(e), vec![t]);
    }

    #[test]
    fn read_dir_merged_and_query_keep_present_and_missing_separate_at_same_path() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("2.png"), b"old-two-content").unwrap();
        std::fs::write(dir.path().join("3.png"), b"three-content-newer").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t2 = ws.ensure_tag_path("old2").unwrap();
        let t3 = ws.ensure_tag_path("tag3").unwrap();
        let e2 = ws.tag_path("2.png", EntryKind::File, t2).unwrap();
        let e3 = ws.tag_path("3.png", EntryKind::File, t3).unwrap();
        ws.reconcile().unwrap();

        std::fs::remove_file(dir.path().join("2.png")).unwrap();
        std::fs::rename(dir.path().join("3.png"), dir.path().join("2.png")).unwrap();
        ws.reconcile().unwrap();

        // read_dir_merged must return both Present (e3) and Missing (e2) at "2.png".
        let browsed = ws
            .read_dir_merged(None, crate::query::SortOrder::NameAsc)
            .unwrap();
        assert_eq!(browsed.len(), 2);
        assert_eq!(browsed[0].rel_path, "2.png");
        assert_eq!(browsed[0].entry_id, Some(e3));
        assert_eq!(browsed[0].status, EntryStatus::Present);
        assert_eq!(browsed[0].explicit_tags, vec![t3]);
        assert_eq!(browsed[1].rel_path, "2.png");
        assert_eq!(browsed[1].entry_id, Some(e2));
        assert_eq!(browsed[1].status, EntryStatus::Missing);
        assert_eq!(browsed[1].explicit_tags, vec![t2]);

        // eval_query_output with a scanned disk list must also emit both Present and Missing.
        let scanned = vec![ScannedItem {
            rel_path: "2.png".into(),
            kind: EntryKind::File,
            ino: None,
        }];
        let q = crate::query::QuerySpec::all().with_term(crate::query::Term::Text("2.png".into()));
        let out = ws.eval_query_output(
            &q,
            &scanned,
            &HashMap::new(),
            &crate::workspace::MediaDimsCache::new(),
        );
        assert_eq!(out.items.len(), 2);
        assert_eq!(out.items[0].entry_id, Some(e3));
        assert_eq!(out.items[0].status, EntryStatus::Present);
        assert_eq!(out.items[1].entry_id, Some(e2));
        assert_eq!(out.items[1].status, EntryStatus::Missing);
    }

    #[test]
    fn reused_os_file_id_does_not_steal_l3_content_match() {
        for target_name in ["2.png", "4.png"] {
            let dir = tempdir().unwrap();
            std::fs::write(dir.path().join("2.png"), b"old-two-content-bytes").unwrap();
            std::fs::write(dir.path().join("3.png"), b"three-content-newer-payload").unwrap();

            let mut ws = Workspace::init_and_open(dir.path()).unwrap();
            let t2 = ws.ensure_tag_path("tag2").unwrap();
            let t3 = ws.ensure_tag_path("tag3").unwrap();
            let e2 = ws.tag_path("2.png", EntryKind::File, t2).unwrap();
            let e3 = ws.tag_path("3.png", EntryKind::File, t3).unwrap();
            ws.reconcile().unwrap();

            // Simulate Linux inode reuse: delete 2.png, copy 3.png -> target, delete 3.png,
            // and assign target's OS file ID to e2.
            std::fs::remove_file(dir.path().join("2.png")).unwrap();
            let target_abs = dir.path().join(target_name);
            std::fs::copy(dir.path().join("3.png"), &target_abs).unwrap();
            std::fs::remove_file(dir.path().join("3.png")).unwrap();

            let reused_fid = OsFileId::from_path(&target_abs).unwrap();
            crate::db::set_local_file_id(ws.conn_mut(), e2, &reused_fid, current_wall_ms())
                .unwrap();

            let rep = ws.reconcile().unwrap();
            assert_eq!(rep.moved_l2, 0, "target={target_name}");
            assert_eq!(rep.moved_l3, 1, "target={target_name}");
            assert_eq!(rep.marked_missing, 1, "target={target_name}");

            assert_eq!(ws.state().entries[&e3].rel_path, target_name);
            assert_eq!(ws.state().entries[&e3].status, EntryStatus::Present);
            assert_eq!(ws.entry_explicit_tags(e3), vec![t3]);

            assert_eq!(ws.state().entries[&e2].rel_path, "2.png");
            assert_eq!(ws.state().entries[&e2].status, EntryStatus::Missing);
            assert_eq!(ws.entry_explicit_tags(e2), vec![t2]);
        }
    }

    #[test]
    fn atomic_reconcile_rollback_leaves_no_sentinels_or_partial_writes() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.png"), b"alpha-img-bytes").unwrap();
        std::fs::write(dir.path().join("b.png"), b"beta-img-bytes-2").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t1 = ws.ensure_tag_path("t1").unwrap();
        let t2 = ws.ensure_tag_path("t2").unwrap();
        let ea = ws.tag_path("a.png", EntryKind::File, t1).unwrap();
        let eb = ws.tag_path("b.png", EntryKind::File, t2).unwrap();
        ws.reconcile().unwrap();

        let meta_a = crate::db::MediaMeta {
            size: 15,
            mtime_ms: 100,
            width: Some(100),
            height: Some(200),
            duration_ms: None,
        };
        let meta_b = crate::db::MediaMeta {
            size: 16,
            mtime_ms: 200,
            width: Some(300),
            height: Some(400),
            duration_ms: None,
        };
        ws.upsert_media_meta(&[("a.png".into(), meta_a), ("b.png".into(), meta_b)])
            .unwrap();

        let orig_fids = load_local_file_ids(ws.conn()).unwrap();

        // Swap a.png <-> b.png on disk.
        std::fs::rename(dir.path().join("a.png"), dir.path().join("tmp.png")).unwrap();
        std::fs::rename(dir.path().join("b.png"), dir.path().join("a.png")).unwrap();
        std::fs::rename(dir.path().join("tmp.png"), dir.path().join("b.png")).unwrap();

        // Inject a trigger that fails mid-transaction during local_media_meta rename.
        ws.conn()
            .execute_batch(
                "CREATE TRIGGER fail_on_sentinel_finalize
                 BEFORE UPDATE OF rel_path ON local_media_meta
                 WHEN NEW.rel_path = 'b.png' AND OLD.rel_path LIKE '__taggy_mv__:%'
                 BEGIN
                     SELECT RAISE(ABORT, 'simulated mid-reconcile failure');
                 END;",
            )
            .unwrap();

        let err = ws.reconcile();
        assert!(err.is_err(), "expected simulated mid-reconcile failure");

        // Zero sentinel rows remain, and entries / local_file_ids / local_media_meta are intact.
        let cache = ws.load_media_meta_cache().unwrap();
        assert!(
            !cache.keys().any(|k| k.starts_with("__taggy_mv__")),
            "leftover sentinel in local_media_meta: {cache:?}"
        );
        assert_eq!(cache.get("a.png"), Some(&meta_a));
        assert_eq!(cache.get("b.png"), Some(&meta_b));
        assert_eq!(load_local_file_ids(ws.conn()).unwrap(), orig_fids);
        assert_eq!(ws.state().entries[&ea].rel_path, "a.png");
        assert_eq!(ws.state().entries[&eb].rel_path, "b.png");
    }

    #[test]
    fn relink_missing_validates_id_and_preserves_antichain_in_sqlite() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("old1.wav"), b"o1").unwrap();
        std::fs::write(dir.path().join("old2.wav"), b"o2").unwrap();
        std::fs::write(dir.path().join("present1.wav"), b"p1").unwrap();
        std::fs::write(dir.path().join("present2.wav"), b"p2").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let parent = ws.ensure_tag_path("audio").unwrap();
        let child = ws.ensure_tag_path("audio/kick").unwrap();

        // 1. Invalid EntryId fails before writing anything to local_file_ids.
        let bogus_id = EntryId::new_v7();
        let before_fids = load_local_file_ids(ws.conn()).unwrap();
        let err = ws.relink_missing(bogus_id, "present1.wav").unwrap_err();
        assert!(matches!(err, TaggyError::EntryNotFound(id) if id == bogus_id));
        assert_eq!(load_local_file_ids(ws.conn()).unwrap(), before_fids);

        // 2. Direction A: missing has `parent`, present target has `parent/child` -> SQLite keeps ONLY `child`.
        let e_miss_parent = ws.tag_path("old1.wav", EntryKind::File, parent).unwrap();
        let e_pres_child = ws.tag_path("present1.wav", EntryKind::File, child).unwrap();
        std::fs::remove_file(dir.path().join("old1.wav")).unwrap();
        ws.reconcile().unwrap();
        ws.relink_missing(e_miss_parent, "present1.wav").unwrap();

        let raw_tags_1: Vec<String> = {
            let mut stmt = ws
                .conn()
                .prepare("SELECT tag_id FROM entry_tags WHERE entry_id = ?1")
                .unwrap();
            stmt.query_map(rusqlite::params![e_pres_child.to_string()], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert_eq!(raw_tags_1, vec![child.to_string()]);

        // 3. Direction B: missing has `parent/child`, present target has `parent` -> SQLite prunes `parent` and keeps ONLY `child`.
        let e_miss_child = ws.tag_path("old2.wav", EntryKind::File, child).unwrap();
        let e_pres_parent = ws
            .tag_path("present2.wav", EntryKind::File, parent)
            .unwrap();
        std::fs::remove_file(dir.path().join("old2.wav")).unwrap();
        ws.reconcile().unwrap();
        ws.relink_missing(e_miss_child, "present2.wav").unwrap();

        let raw_tags_2: Vec<String> = {
            let mut stmt = ws
                .conn()
                .prepare("SELECT tag_id FROM entry_tags WHERE entry_id = ?1")
                .unwrap();
            stmt.query_map(rusqlite::params![e_pres_parent.to_string()], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert_eq!(raw_tags_2, vec![child.to_string()]);
    }

    #[test]
    fn l3_large_file_without_content_hash_requires_corroboration() {
        let dir = tempdir().unwrap();
        let root = dir.path();

        // Lower eager_hash_max_bytes to 64 KiB so a 100 KiB file exercises the >64 MB
        // quick_hash-only path without writing 65 MB to disk in tests.
        crate::workspace_fs::init_workspace(root).unwrap();
        let cfg_path = crate::workspace_fs::config_path(root);
        let mut cfg = WorkspaceConfig::load(&cfg_path).unwrap();
        cfg.eager_hash_max_bytes = 64 * 1024;
        cfg.save(&cfg_path).unwrap();

        // Build two 100 KiB files with IDENTICAL head/mid/tail 16 KiB chunks (same quick_hash)
        // but different bytes outside the 3 sampled windows.
        let mut data_a = vec![0xAA_u8; 100 * 1024];
        let mut data_b = data_a.clone();
        data_a[20 * 1024] = 0x11;
        data_b[20 * 1024] = 0x22;

        std::fs::create_dir_all(root.join("dir_a")).unwrap();
        std::fs::create_dir_all(root.join("dir_b")).unwrap();
        std::fs::write(root.join("dir_a/original.bin"), &data_a).unwrap();

        let mut ws = Workspace::open(root).unwrap();
        let tag = ws.ensure_tag_path("large").unwrap();
        let eid = ws
            .tag_path("dir_a/original.bin", EntryKind::File, tag)
            .unwrap();
        ws.reconcile().unwrap();
        assert!(ws.state().entries[&eid].quick_hash.is_some());
        assert!(ws.state().entries[&eid].content_hash.is_none());

        // Remove original and write an unrelated file in a different directory with a different name
        // and different mtime (sleep briefly so mtime differs).
        std::fs::remove_file(root.join("dir_a/original.bin")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(root.join("dir_b/unrelated.dat"), &data_b).unwrap();

        // Must NOT falsely match solely on 48 KiB quick_hash without corroboration.
        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l2, 0);
        assert_eq!(rep.moved_l3, 0);
        assert_eq!(ws.state().entries[&eid].status, EntryStatus::Missing);

        // Moving with matching basename (`dir_b/original.bin`) corroborates the L3 match.
        std::fs::rename(
            root.join("dir_b/unrelated.dat"),
            root.join("dir_b/original.bin"),
        )
        .unwrap();
        let rep2 = ws.reconcile().unwrap();
        assert_eq!(rep2.moved_l3, 1);
        assert_eq!(ws.state().entries[&eid].status, EntryStatus::Present);
        assert_eq!(ws.state().entries[&eid].rel_path, "dir_b/original.bin");
    }

    #[test]
    fn apply_verify_plan_skips_absent_and_mismatch_for_renamed_entries() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        crate::workspace_fs::init_workspace(root).unwrap();
        std::fs::write(root.join("a.txt"), b"alpha").unwrap();
        std::fs::write(root.join("c.txt"), b"charlie").unwrap();

        let mut ws = Workspace::open(root).unwrap();
        let tag = ws.ensure_tag_path("docs").unwrap();
        let eid_a = ws.tag_path("a.txt", EntryKind::File, tag).unwrap();
        let eid_c = ws.tag_path("c.txt", EntryKind::File, tag).unwrap();
        // Populate os_id/quick_hash for c.txt so replacing c.txt triggers IdentityMismatch.
        ws.reconcile().unwrap();

        // Snapshot before in-app renames (simulating prepare_verify_managed before async I/O).
        let input = ws.prepare_verify_managed().unwrap();

        // Rename a.txt -> b.txt (leaves old path absent).
        ws.rename_path("a.txt", "b.txt").unwrap();
        // Rename c.txt -> d.txt and place an unrelated file at c.txt (triggers IdentityMismatch).
        ws.rename_path("c.txt", "d.txt").unwrap();
        std::fs::write(root.join("c.txt"), b"completely different replacement file").unwrap();

        // Off-thread plan sees old "a.txt" as Absent and old "c.txt" as IdentityMismatch.
        let plan = plan_verify_managed(&input);
        assert!(plan.entries.iter().any(|e| matches!(
            e,
            PlannedVerifyEntry::Absent { id, old_rel, was_missing: false }
                if *id == eid_a && old_rel == "a.txt"
        )));
        assert!(plan.entries.iter().any(|e| matches!(
            e,
            PlannedVerifyEntry::IdentityMismatch { id, old_rel, was_missing: false }
                if *id == eid_c && old_rel == "c.txt"
        )));

        // Committing the stale plan must skip both renamed entries.
        let report = ws.apply_verify_plan(plan).unwrap();
        assert!(report.newly_missing_ids.is_empty());
        assert!(report.identity_mismatch_ids.is_empty());
        assert_eq!(ws.state().entries[&eid_a].status, EntryStatus::Present);
        assert_eq!(ws.state().entries[&eid_a].rel_path, "b.txt");
        assert_eq!(ws.state().entries[&eid_c].status, EntryStatus::Present);
        assert_eq!(ws.state().entries[&eid_c].rel_path, "d.txt");
    }

    #[test]
    fn reused_os_file_id_by_unrelated_unmanaged_file_does_not_steal_tags() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("dir_a")).unwrap();
        std::fs::create_dir_all(root.join("dir_b")).unwrap();
        std::fs::write(root.join("dir_a/vacation.jpg"), b"jpeg-vacation-bytes").unwrap();

        let mut ws = Workspace::init_and_open(root).unwrap();
        let tag = ws.ensure_tag_path("photos").unwrap();
        let eid = ws
            .tag_path("dir_a/vacation.jpg", EntryKind::File, tag)
            .unwrap();
        ws.reconcile().unwrap();

        // Simulate Linux inode reuse by a brand-new unrelated unmanaged file.
        std::fs::remove_file(root.join("dir_a/vacation.jpg")).unwrap();
        let notes = root.join("dir_b/notes.txt");
        std::fs::write(&notes, b"completely unrelated text note").unwrap();
        let reused_fid = OsFileId::from_path(&notes).unwrap();
        crate::db::set_local_file_id(ws.conn_mut(), eid, &reused_fid, current_wall_ms()).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l2, 0);
        assert_eq!(rep.moved_l3, 0);
        assert_eq!(ws.state().entries[&eid].status, EntryStatus::Missing);
        assert_eq!(ws.state().entries[&eid].rel_path, "dir_a/vacation.jpg");
    }

    #[test]
    fn missing_entry_does_not_resurrect_via_reused_os_file_id() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("2.png"), b"original-image-data").unwrap();

        let mut ws = Workspace::init_and_open(root).unwrap();
        let tag = ws.ensure_tag_path("art").unwrap();
        let eid = ws.tag_path("2.png", EntryKind::File, tag).unwrap();
        ws.reconcile().unwrap();

        std::fs::remove_file(root.join("2.png")).unwrap();
        ws.reconcile().unwrap();
        assert_eq!(ws.state().entries[&eid].status, EntryStatus::Missing);

        // Place an unrelated file at the same path and assign it to the missing entry's OS ID.
        let replacement = root.join("2.png");
        std::fs::write(&replacement, b"totally-different-replacement-payload").unwrap();
        let reused_fid = OsFileId::from_path(&replacement).unwrap();
        crate::db::set_local_file_id(ws.conn_mut(), eid, &reused_fid, current_wall_ms()).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l2, 0);
        assert_eq!(rep.moved_l3, 0);
        assert_eq!(ws.state().entries[&eid].status, EntryStatus::Missing);
    }

    #[test]
    fn l2_tracks_moved_large_file_and_renamed_edited_file() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        crate::workspace_fs::init_workspace(root).unwrap();
        let cfg_path = crate::workspace_fs::config_path(root);
        let mut cfg = WorkspaceConfig::load(&cfg_path).unwrap();
        cfg.eager_hash_max_bytes = 64 * 1024;
        cfg.save(&cfg_path).unwrap();

        std::fs::create_dir_all(root.join("dir_a")).unwrap();
        std::fs::create_dir_all(root.join("dir_b")).unwrap();
        let big = vec![0x55_u8; 100 * 1024];
        std::fs::write(root.join("dir_a/video.mp4"), &big).unwrap();
        std::fs::write(root.join("dir_a/draft.md"), b"initial draft text").unwrap();

        let mut ws = Workspace::open(root).unwrap();
        let t_vid = ws.ensure_tag_path("videos").unwrap();
        let t_doc = ws.ensure_tag_path("docs").unwrap();
        let eid_vid = ws
            .tag_path("dir_a/video.mp4", EntryKind::File, t_vid)
            .unwrap();
        let eid_doc = ws
            .tag_path("dir_a/draft.md", EntryKind::File, t_doc)
            .unwrap();
        ws.reconcile().unwrap();
        assert!(ws.state().entries[&eid_vid].content_hash.is_none());

        // (a) Genuine rename/move of a large file to a different dir & name preserves mtime_ms.
        std::fs::rename(root.join("dir_a/video.mp4"), root.join("dir_b/movie.mov")).unwrap();
        // (b) Rename + edit in the same dir with matching extension.
        std::fs::rename(root.join("dir_a/draft.md"), root.join("dir_a/final.md")).unwrap();
        std::fs::write(
            root.join("dir_a/final.md"),
            b"updated and expanded final document contents",
        )
        .unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l2, 2);
        assert_eq!(rep.moved_l3, 0);
        assert_eq!(ws.state().entries[&eid_vid].status, EntryStatus::Present);
        assert_eq!(ws.state().entries[&eid_vid].rel_path, "dir_b/movie.mov");
        assert_eq!(ws.state().entries[&eid_doc].status, EntryStatus::Present);
        assert_eq!(ws.state().entries[&eid_doc].rel_path, "dir_a/final.md");
    }
}
