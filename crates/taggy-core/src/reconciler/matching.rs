use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::UNIX_EPOCH;

use rayon::prelude::*;

use crate::config::WorkspaceConfig;
use crate::db::load_local_file_ids;
use crate::domain::{EntryKind, EntryStatus};
use crate::error::Result;
use crate::hash::{DirSignature, compute_full_hash, compute_quick_hash};
use crate::id::EntryId;
use crate::os_id::OsFileId;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use crate::path::normalize_rel_path;
use crate::path::{join_rel_path, rel_name, rel_parent};
use crate::scanner::ScannedItem;
use crate::workspace::Workspace;

use super::{
    DbEntry, MissingReconcileInput, PlannedInPlaceUpdate, PlannedMove, PlannedVerifyEntry,
    ReconcilePlan, VerifyInput, VerifyPlan,
};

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

pub(super) fn meta_mtime_ms(meta: &std::fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
}

pub(super) fn os_id_from_meta(abs: &Path, meta: &std::fs::Metadata) -> Option<OsFileId> {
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

pub(super) fn load_managed_entries(ws: &Workspace) -> Result<Vec<DbEntry>> {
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

pub(super) enum EntryDiskCheck {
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

pub(super) fn build_os_id_owner_map(managed: &[DbEntry]) -> HashMap<OsFileId, EntryId> {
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

pub(super) fn check_entry_on_disk(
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
