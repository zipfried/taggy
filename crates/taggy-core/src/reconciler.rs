use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::UNIX_EPOCH;

use rayon::prelude::*;

use crate::config::WorkspaceConfig;
use crate::db::{delete_local_file_id, load_local_file_ids, rename_media_meta, set_local_file_id};
use crate::error::{Result, TaggyError};
use crate::hash::{DirSignature, compute_full_hash, compute_quick_hash};
use crate::hlc::current_wall_ms;
use crate::id::{EntryId, TagId};
use crate::oplog::{EntryKind, EntryStatus, Op, OpKind};
use crate::os_id::OsFileId;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use crate::path::normalize_rel_path;
use crate::path::{join_rel_path, normalize_rel_str, rel_name, rel_parent};
use crate::scanner::{ScannedItem, scan_workspace_parallel};
use crate::workspace::Workspace;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerifyReport {
    pub synced_oplogs: bool,
    /// Managed entries previously `present` that are now absent on disk.
    pub newly_missing_ids: Vec<EntryId>,
    /// Managed entries already marked `missing` that remain absent on disk.
    pub known_missing_ids: Vec<EntryId>,
    /// Managed entries whose quick/full hash or directory signature needs background refresh.
    pub stale_hashes: Vec<(EntryId, EntryKind, String)>,
    pub restored_present: usize,
    pub case_updated: usize,
    /// Managed entries whose `size` or `mtime_ms` changed and was persisted to the oplog.
    pub metadata_updated: usize,
}

#[derive(Debug, Clone)]
pub struct ComputedFingerprint {
    pub entry_id: EntryId,
    pub quick_hash: Option<String>,
    pub content_hash: Option<String>,
    pub dir_sig: Option<String>,
}

/// Pure background-safe I/O computation of file hashes and directory signatures.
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
    was_missing: bool,
    new_rel_path: String,
    size: Option<u64>,
    mtime_ms: Option<i64>,
    os_id: Option<OsFileId>,
    is_l3: bool,
}

/// Precomputed L2/L3 reconciliation plan safe to produce off the UI thread.
#[derive(Debug, Clone, Default)]
pub struct ReconcilePlan {
    moves: Vec<PlannedMove>,
    unmatched_missing_ids: Vec<(EntryId, EntryStatus)>,
}

impl ReconcilePlan {
    pub fn is_empty(&self) -> bool {
        self.moves.is_empty()
            && self
                .unmatched_missing_ids
                .iter()
                .all(|(_, s)| *s == EntryStatus::Missing)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub synced_oplogs: bool,
    pub moved_l2: usize,
    pub moved_l3: usize,
    pub marked_missing: usize,
    pub refreshed_hashes: usize,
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
        .filter(|e| !e.deleted)
        .map(|e| {
            let status = ws
                .state
                .entry_status(e.id)
                .unwrap_or(EntryStatus::Missing);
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

impl Workspace {
    /// Stage 1 (O(managed), zero full-disk scan, zero file hashing):
    /// Sync foreign oplogs and `symlink_metadata` only managed entries at their recorded paths.
    pub fn verify_managed(&mut self) -> Result<VerifyReport> {
        let mut report = VerifyReport {
            synced_oplogs: self.sync_oplogs_if_needed()?,
            ..Default::default()
        };

        let managed = load_managed_entries(self)?;
        if managed.is_empty() {
            return Ok(report);
        }

        let now_ms = current_wall_ms() as i64;
        let mut ops: Vec<Op> = Vec::new();

        for db in managed {
            let abs = join_rel_path(&self.root, &db.rel_path);
            let meta = std::fs::symlink_metadata(&abs).ok();
            let matches_kind = meta.as_ref().is_some_and(|m| {
                !m.file_type().is_symlink()
                    && match db.kind {
                        EntryKind::Dir => m.is_dir(),
                        EntryKind::File => m.is_file(),
                    }
            });

            if !matches_kind {
                if db.status == EntryStatus::Missing {
                    report.known_missing_ids.push(db.id);
                } else {
                    report.newly_missing_ids.push(db.id);
                }
                continue;
            }

            let meta = meta.unwrap();
            let size = if db.kind == EntryKind::File {
                Some(meta.len())
            } else {
                None
            };
            let mtime_ms = meta_mtime_ms(&meta);
            let fid = os_id_from_meta(&abs, &meta);

            #[cfg_attr(
                not(any(target_os = "macos", target_os = "windows")),
                allow(unused_mut)
            )]
            let mut effective_rel = db.rel_path.clone();

            let mut rel_or_status_changed = false;

            #[cfg(any(target_os = "macos", target_os = "windows"))]
            if let Ok(canon) = abs.canonicalize()
                && let Ok(disk_rel) = normalize_rel_path(&self.root, &canon)
                && disk_rel != db.rel_path
                && disk_rel.eq_ignore_ascii_case(&db.rel_path)
            {
                let _ = rename_media_meta(&self.conn, &db.rel_path, &disk_rel);
                effective_rel = disk_rel;
                rel_or_status_changed = true;
                report.case_updated += 1;
            }

            if db.status == EntryStatus::Missing {
                rel_or_status_changed = true;
                report.restored_present += 1;
            }

            let changed = db.size != size || db.mtime_ms != mtime_ms;
            if changed {
                ops.push(self.make_op(OpKind::UpsertEntry {
                    entry_id: db.id,
                    entry_kind: db.kind,
                    rel_path: effective_rel.clone(),
                    size,
                    mtime_ms,
                    quick_hash: None,
                    content_hash: None,
                    dir_sig: None,
                }));
                report.metadata_updated += 1;
            } else if rel_or_status_changed {
                ops.push(self.make_op(OpKind::MoveEntry {
                    entry_id: db.id,
                    rel_path: effective_rel.clone(),
                }));
            }

            if let Some(ref f) = fid
                && db.os_id.as_ref() != Some(f)
            {
                let _ = set_local_file_id(&self.conn, db.id, f, now_ms);
            }

            let needs_hash = match db.kind {
                EntryKind::File => changed || db.quick_hash.is_none(),
                EntryKind::Dir => changed || db.dir_sig.is_none(),
            };
            if needs_hash {
                report.stale_hashes.push((db.id, db.kind, effective_rel));
            }
        }

        self.commit_ops(&ops)?;
        Ok(report)
    }

    /// Persist background-computed fingerprints to oplog and `DomainState` so they
    /// survive `replay_oplogs()` and sync to other devices.
    pub fn apply_computed_fingerprints(&mut self, fps: &[ComputedFingerprint]) -> Result<usize> {
        if fps.is_empty() {
            return Ok(0);
        }
        let mut ops = Vec::new();
        for fp in fps {
            let Some(e) = self.state.entries.get(&fp.entry_id).filter(|e| !e.deleted) else {
                continue;
            };
            let qh_changed = fp.quick_hash.is_some() && fp.quick_hash != e.quick_hash;
            let ch_changed = fp.content_hash.is_some() && fp.content_hash != e.content_hash;
            let ds_changed = fp.dir_sig.is_some() && fp.dir_sig != e.dir_sig;
            if !qh_changed && !ch_changed && !ds_changed {
                continue;
            }
            ops.push(Op {
                hlc: self.clock.now(),
                op_id: crate::id::OpId::new_v7(),
                kind: OpKind::UpsertEntry {
                    entry_id: e.id,
                    entry_kind: e.kind,
                    rel_path: e.rel_path.clone(),
                    size: e.size,
                    mtime_ms: e.mtime_ms,
                    quick_hash: fp.quick_hash.clone(),
                    content_hash: fp.content_hash.clone(),
                    dir_sig: fp.dir_sig.clone(),
                },
            });
        }
        let updated = ops.len();
        self.commit_ops(&ops)?;
        Ok(updated)
    }

    /// Prepare a snapshot of missing managed entries by reusing the missing IDs
    /// returned by `verify_managed`, avoiding a second full `symlink_metadata` pass.
    pub fn prepare_reconcile_missing_from_verify(
        &self,
        verify: &VerifyReport,
        include_known_missing: bool,
    ) -> Result<MissingReconcileInput> {
        let managed = load_managed_entries(self)?;
        let newly_missing: HashSet<EntryId> = verify.newly_missing_ids.iter().copied().collect();
        let known_missing: HashSet<EntryId> = verify.known_missing_ids.iter().copied().collect();
        let mut present_paths: HashSet<String> = HashSet::new();
        let mut missing: Vec<DbEntry> = Vec::new();

        for m in managed {
            let is_newly_missing = newly_missing.contains(&m.id);
            let is_known_missing = known_missing.contains(&m.id);
            if is_newly_missing || (include_known_missing && is_known_missing) {
                missing.push(m);
            } else if !is_known_missing && m.status == EntryStatus::Present {
                present_paths.insert(m.rel_path);
            }
        }

        Ok(MissingReconcileInput {
            missing,
            present_paths,
            config: self.config.clone(),
        })
    }

    /// Prepare a snapshot of missing managed entries for off-thread L2/L3 planning.
    /// Prefer `prepare_reconcile_missing_from_verify` when a fresh `VerifyReport` is available.
    pub fn prepare_reconcile_missing(
        &self,
        include_known_missing: bool,
    ) -> Result<MissingReconcileInput> {
        let managed = load_managed_entries(self)?;
        let mut present_paths: HashSet<String> = HashSet::new();
        let mut missing: Vec<DbEntry> = Vec::new();

        for m in managed {
            let abs = join_rel_path(&self.root, &m.rel_path);
            let exists_matching = std::fs::symlink_metadata(&abs).ok().is_some_and(|meta| {
                !meta.file_type().is_symlink()
                    && match m.kind {
                        EntryKind::Dir => meta.is_dir(),
                        EntryKind::File => meta.is_file(),
                    }
            });
            if exists_matching && m.status == EntryStatus::Present {
                present_paths.insert(m.rel_path);
            } else if include_known_missing || m.status == EntryStatus::Present {
                missing.push(m);
            }
        }

        Ok(MissingReconcileInput {
            missing,
            present_paths,
            config: self.config.clone(),
        })
    }

    /// Apply a precomputed `ReconcilePlan` into `DomainState`, oplog, and local caches.
    pub fn apply_reconcile_plan(&mut self, plan: ReconcilePlan) -> Result<ReconcileReport> {
        let mut report = ReconcileReport::default();
        if plan.is_empty() {
            return Ok(report);
        }

        let mut ops: Vec<Op> = Vec::new();
        let now_ms = current_wall_ms() as i64;

        for mv in plan.moves {
            if let Some(ref f) = mv.os_id {
                let _ = set_local_file_id(&self.conn, mv.entry_id, f, now_ms);
            }
            if mv.old_rel_path != mv.new_rel_path {
                let _ = rename_media_meta(&self.conn, &mv.old_rel_path, &mv.new_rel_path);
            }
            if let Some(entry_state) = self.state.entries.get_mut(&mv.entry_id) {
                entry_state.size = mv.size;
                entry_state.mtime_ms = mv.mtime_ms;
            }
            if mv.old_rel_path != mv.new_rel_path || mv.was_missing {
                ops.push(self.make_op(OpKind::MoveEntry {
                    entry_id: mv.entry_id,
                    rel_path: mv.new_rel_path,
                }));
            }
            if mv.is_l3 {
                report.moved_l3 += 1;
            } else {
                report.moved_l2 += 1;
            }
        }

        for (eid, status) in plan.unmatched_missing_ids {
            if status == EntryStatus::Present {
                let _ = delete_local_file_id(&self.conn, eid);
                ops.push(self.make_op(OpKind::MarkMissing { entry_id: eid }));
                report.marked_missing += 1;
            }
        }

        self.commit_ops(&ops)?;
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
    /// falling back to the parallel `rayon` scan only if any managed entry is missing.
    pub fn reconcile(&mut self) -> Result<ReconcileReport> {
        let vr = self.verify_managed()?;
        let refreshed_hashes = if !vr.stale_hashes.is_empty() {
            let fps = compute_entry_fingerprints(&self.root, &self.config, &vr.stale_hashes);
            self.apply_computed_fingerprints(&fps)?
        } else {
            0
        };
        if vr.newly_missing_ids.is_empty() && vr.known_missing_ids.is_empty() {
            return Ok(ReconcileReport {
                synced_oplogs: vr.synced_oplogs,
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
        rep.synced_oplogs = vr.synced_oplogs;
        rep.refreshed_hashes = refreshed_hashes;
        Ok(rep)
    }

    // -------------------------------------------------------------------------
    // L1 In-App Filesystem Operations
    // -------------------------------------------------------------------------

    pub fn create_dir(&mut self, parent_rel: Option<&str>, name: &str) -> Result<String> {
        let seg = name.trim();
        if seg.is_empty() || seg.contains('/') || seg.contains('\\') || seg == "." || seg == ".." {
            return Err(TaggyError::InvalidPath(format!("invalid dir name: {name}")));
        }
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
            .filter(|e| !e.deleted)
            .map(|e| e.rel_path.clone())
            .ok_or(TaggyError::EntryNotFound(entry_id))?;
        self.rename_path(&old_rel, new_name)
    }

    pub fn move_entry(&mut self, entry_id: EntryId, dest_dir_rel: Option<&str>) -> Result<String> {
        let old_rel = self
            .state
            .entries
            .get(&entry_id)
            .filter(|e| !e.deleted)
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

        if let Some(&target_id) = self
            .state
            .present_path_to_entry
            .get(&target_rel)
            .filter(|&&id| id != missing_entry_id)
        {
            let tag_ids: Vec<TagId> = self.state.active_entry_tags(missing_entry_id).to_vec();
            let mut ops = Vec::new();
            for tid in tag_ids {
                ops.push(self.make_op(OpKind::TagEntry {
                    entry_id: target_id,
                    tag_id: tid,
                }));
            }
            ops.push(self.make_op(OpKind::DeleteEntry {
                entry_id: missing_entry_id,
            }));
            let _ = delete_local_file_id(&self.conn, missing_entry_id);
            self.commit_ops(&ops)?;
            return Ok(());
        }

        let size = if meta.is_file() {
            Some(meta.len())
        } else {
            None
        };
        let mtime_ms = meta_mtime_ms(&meta);
        let os_id = os_id_from_meta(&abs, &meta);
        if let Some(ref fid) = os_id {
            let _ = set_local_file_id(&self.conn, missing_entry_id, fid, current_wall_ms() as i64);
        }
        if let Some(entry_state) = self.state.entries.get_mut(&missing_entry_id) {
            entry_state.size = size;
            entry_state.mtime_ms = mtime_ms;
        }

        let op = self.make_op(OpKind::MoveEntry {
            entry_id: missing_entry_id,
            rel_path: target_rel,
        });
        self.commit_ops(&[op])
    }

    /// Permanently delete a missing entry and its tag associations.
    pub fn purge_missing(&mut self, missing_entry_id: EntryId) -> Result<()> {
        let _ = delete_local_file_id(&self.conn, missing_entry_id);
        let op = self.make_op(OpKind::DeleteEntry {
            entry_id: missing_entry_id,
        });
        self.commit_ops(&[op])
    }

    pub fn missing_count(&self) -> usize {
        self.state
            .effective_status
            .values()
            .filter(|&&s| s == EntryStatus::Missing)
            .count()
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
    let by_full_os_id: HashMap<OsFileId, Vec<usize>> = if !has_any_ino && has_missing_os_ids {
        let pairs: Vec<(OsFileId, usize)> = candidate_indices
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
    } else {
        HashMap::new()
    };

    let by_path: HashMap<&str, usize> = candidate_indices
        .iter()
        .map(|&si| (scanned[si].rel_path.as_str(), si))
        .collect();

    let mut matched_scan: HashSet<usize> = HashSet::new();
    let mut matched_db: HashSet<EntryId> = HashSet::new();
    let mut l2_moves: Vec<(DbEntry, usize)> = Vec::new();

    // Pass 2: L2 OS File ID match (O(1) lookup).
    for db in &input.missing {
        if let Some(&si) = by_path.get(db.rel_path.as_str())
            && !matched_scan.contains(&si)
            && scanned[si].kind == db.kind
        {
            matched_scan.insert(si);
            matched_db.insert(db.id);
            l2_moves.push((db.clone(), si));
            continue;
        }
        let Some(ref oid) = db.os_id else { continue };
        let target_ino = oid
            .file_id
            .strip_prefix("ino:")
            .and_then(|s| s.parse::<u64>().ok());
        if let Some(ino) = target_ino {
            if let Some(cands) = by_ino.get(&ino) {
                for &si in cands {
                    if matched_scan.contains(&si) || scanned[si].kind != db.kind {
                        continue;
                    }
                    let abs = join_rel_path(root, &scanned[si].rel_path);
                    if let Ok(actual) = OsFileId::from_path(&abs)
                        && &actual == oid
                    {
                        matched_scan.insert(si);
                        matched_db.insert(db.id);
                        l2_moves.push((db.clone(), si));
                        break;
                    }
                }
            }
        } else if let Some(cands) = by_full_os_id.get(oid) {
            for &si in cands {
                if matched_scan.contains(&si) || scanned[si].kind != db.kind {
                    continue;
                }
                matched_scan.insert(si);
                matched_db.insert(db.id);
                l2_moves.push((db.clone(), si));
                break;
            }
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
            was_missing: db.status == EntryStatus::Missing,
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
        unmatched_missing_ids,
    }
}

type MatchPair = (DbEntry, usize);

fn match_l3(
    root: &Path,
    config: &WorkspaceConfig,
    missing: &[DbEntry],
    scanned: &[ScannedItem],
    unmatched_scan: &[usize],
) -> (Vec<MatchPair>, Vec<MatchPair>) {
    let mut quick_cache: HashMap<usize, Option<String>> = HashMap::new();
    let mut full_cache: HashMap<usize, Option<String>> = HashMap::new();
    let mut used_scan: HashSet<usize> = HashSet::new();
    let mut file_matches: Vec<MatchPair> = Vec::new();

    let needed_sizes: HashSet<u64> = missing
        .iter()
        .filter(|m| m.kind == EntryKind::File && m.quick_hash.is_some())
        .filter_map(|m| m.size)
        .collect();
    let mut scan_files_by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    if !needed_sizes.is_empty() {
        let sized: Vec<(u64, usize)> = unmatched_scan
            .par_iter()
            .filter_map(|&si| {
                if scanned[si].kind != EntryKind::File {
                    return None;
                }
                let abs = join_rel_path(root, &scanned[si].rel_path);
                let meta = std::fs::symlink_metadata(&abs).ok()?;
                let len = meta.len();
                needed_sizes.contains(&len).then_some((len, si))
            })
            .collect();
        for (len, si) in sized {
            scan_files_by_size.entry(len).or_default().push(si);
        }
    }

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
            let abs = join_rel_path(root, &scanned[si].rel_path);
            let qh = quick_cache
                .entry(si)
                .or_insert_with(|| compute_quick_hash(&abs).ok());
            if qh.as_deref() != Some(db_qh.as_str()) {
                continue;
            }
            if let Some(ref db_ch) = db.content_hash {
                let ch = full_cache
                    .entry(si)
                    .or_insert_with(|| compute_full_hash(&abs).ok());
                if ch.as_deref() != Some(db_ch.as_str()) {
                    continue;
                }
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
                        || (inter == 1
                            && db_sig.children.len() == 1
                            && dsig.children.len() == 1));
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
    use crate::workspace_fs::oplog_dir;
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
    fn apply_computed_fingerprints_persists_across_replay_oplogs() {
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
        };
        let n = ws.apply_computed_fingerprints(&[fp]).unwrap();
        assert_eq!(n, 1);

        ws.replay_oplogs().unwrap();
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
    fn multi_device_oplog_sync_converges() {
        let d_a = tempdir().unwrap();
        let d_b = tempdir().unwrap();
        std::fs::write(d_a.path().join("song.wav"), b"audio").unwrap();
        std::fs::write(d_b.path().join("song.wav"), b"audio").unwrap();

        let mut ws_a = Workspace::init_and_open(d_a.path()).unwrap();
        let mut ws_b = Workspace::init_and_open(d_b.path()).unwrap();

        let drums = ws_a.ensure_tag_path("drums").unwrap();
        let e_a = ws_a.tag_path("song.wav", EntryKind::File, drums).unwrap();

        for f in std::fs::read_dir(oplog_dir(d_a.path())).unwrap() {
            let f = f.unwrap();
            std::fs::copy(f.path(), oplog_dir(d_b.path()).join(f.file_name())).unwrap();
        }

        let rep = ws_b.reconcile().unwrap();
        assert!(rep.synced_oplogs);
        assert_eq!(ws_b.resolve_tag_path("drums").unwrap(), Some(drums));
        assert_eq!(ws_b.entry_explicit_tags(e_a), vec![drums]);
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

        // Initialize workspace with custom ignore pattern "*.scratch".
        crate::workspace_fs::init_workspace(dir.path()).unwrap();
        let cfg_path = crate::workspace_fs::config_path(dir.path());
        let mut cfg = WorkspaceConfig::load(&cfg_path).unwrap();
        cfg.ignore_patterns.push("*.scratch".into());
        cfg.save(&cfg_path).unwrap();

        let mut ws = Workspace::open(dir.path()).unwrap();
        let tag = ws.ensure_tag_path("music").unwrap();
        let ed = ws.tag_path("album", EntryKind::Dir, tag).unwrap();

        // Copy + delete with different custom-ignored files in the destination dir.
        // Without respecting custom ignore_patterns, Jaccard similarity drops below 0.8
        // (1 shared / 4 total = 0.25) and L3 fails to match.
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
    fn verify_managed_persists_size_and_mtime_across_replay_oplogs() {
        let dir = tempdir().unwrap();
        let f = dir.path().join("clip.wav");
        std::fs::write(&f, b"short").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t = ws.ensure_tag_path("sfx").unwrap();
        let e = ws.tag_path("clip.wav", EntryKind::File, t).unwrap();
        let old_size = ws.state().entries.get(&e).unwrap().size;
        assert_eq!(old_size, Some(5));

        std::fs::write(&f, b"much longer updated audio content").unwrap();
        let expected_size = std::fs::metadata(&f).unwrap().len();

        let vr = ws.verify_managed().unwrap();
        assert_eq!(vr.metadata_updated, 1);
        assert_eq!(vr.stale_hashes.len(), 1);

        // Must survive replay_oplogs even without apply_computed_fingerprints.
        ws.replay_oplogs().unwrap();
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

        let input = ws.prepare_reconcile_missing_from_verify(&vr, false).unwrap();
        assert!(!input.is_empty());
        assert_eq!(input.missing.len(), 1);
        assert_eq!(input.missing[0].id, e_gone);
        assert!(input.present_paths.contains("keep.wav"));
        assert!(!input.present_paths.contains("gone.wav"));

        // After marking missing, include_known_missing=false yields empty input.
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
}
