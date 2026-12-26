use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

use crate::db::{current_wall_ms, get_local_file_id_row, load_local_file_ids};
use crate::domain::{DomainPatch, EntryStatus, MediaMetaOp};
use crate::error::Result;
use crate::id::EntryId;
use crate::scanner::{ScannedItem, scan_workspace_parallel};
use crate::workspace::Workspace;

use super::matching::{
    ComputedFingerprint, EntryDiskCheck, build_os_id_owner_map, check_entry_on_disk,
    compute_entry_fingerprints, load_managed_entries, plan_reconcile_missing, plan_verify_managed,
};
use super::{
    DbEntry, MissingReconcileInput, PlannedVerifyEntry, ReconcilePlan, ReconcileReport,
    VerifyInput, VerifyPlan, VerifyReport,
};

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
}
