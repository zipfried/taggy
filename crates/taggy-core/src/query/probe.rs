use std::collections::HashMap;

use crate::domain::{EntryKind, EntryStatus};
use crate::scanner::ScannedItem;
use crate::workspace::Workspace;

use super::eval::{
    compute_duplicate_entry_ids, eval_groups_in_mem_ctx, eval_lowered_expr_in_mem_ctx,
    has_valid_dims_entry, has_valid_duration_entry, matches_dir_scope, pre_lower_expr,
    pre_lower_groups,
};
use super::{MediaDimsLookup, QuerySpec, SortOrder, Term};

impl Workspace {
    /// Identify candidate relative paths that still need filesystem stat and/or image header
    /// dimension probing to evaluate `spec` accurately.
    #[allow(clippy::too_many_arguments)]
    pub fn collect_unprobed_candidates<D: MediaDimsLookup + ?Sized>(
        &self,
        spec: &QuerySpec,
        disk_items: &[ScannedItem],
        meta_cache: &HashMap<String, (u64, i64)>,
        media_dims: &D,
        is_image: impl Fn(&str) -> bool,
        max_batch: usize,
    ) -> Vec<String> {
        self.collect_unprobed_candidates_with_videos(
            spec,
            disk_items,
            meta_cache,
            media_dims,
            is_image,
            |_| false,
            max_batch,
        )
    }

    /// Identify candidate relative paths that still need filesystem stat, image header dimension
    /// probing, and/or video duration probing to evaluate `spec` accurately.
    ///
    /// Entries whose cached `(size, mtime_ms)` matches `media_dims` are skipped (including rows
    /// where `duration_ms` is `None`, which represent already-probed/unavailable files).
    #[allow(clippy::too_many_arguments)]
    pub fn collect_unprobed_candidates_with_videos<D: MediaDimsLookup + ?Sized>(
        &self,
        spec: &QuerySpec,
        disk_items: &[ScannedItem],
        meta_cache: &HashMap<String, (u64, i64)>,
        media_dims: &D,
        is_image: impl Fn(&str) -> bool,
        is_video: impl Fn(&str) -> bool,
        max_batch: usize,
    ) -> Vec<String> {
        let need_meta = spec.needs_meta();
        let need_dims = spec.needs_image_dims();
        let need_duration = spec.needs_duration();
        if !need_meta && !need_dims && !need_duration {
            return Vec::new();
        }
        let mut to_probe = Vec::new();
        let lower_groups = pre_lower_groups(&spec.groups);
        let cheap_groups: Vec<Vec<(Term, Option<String>)>> = lower_groups
            .into_iter()
            .filter(|g| g.iter().all(|(t, _)| !t.needs_meta()))
            .collect();
        let cheap_expr = spec
            .expr
            .as_ref()
            .and_then(|e| e.strip_meta_for_prefilter())
            .map(|e| pre_lower_expr(&e));
        let scope = spec.dir_scope.as_ref();

        if spec.requires_managed() {
            if !need_dims && !need_duration {
                return Vec::new();
            }
            for e in self.state.entries.values() {
                if e.kind != EntryKind::File {
                    continue;
                }
                let status = self
                    .state
                    .entry_status(e.id)
                    .unwrap_or(EntryStatus::Missing);
                if status != EntryStatus::Present || !matches_dir_scope(&e.rel_path, scope) {
                    continue;
                }
                let (sz, mt) = meta_cache
                    .get(&e.rel_path)
                    .map(|&(s, m)| (Some(s), Some(m)))
                    .unwrap_or((e.size, e.mtime_ms));
                let missing_dims = need_dims
                    && is_image(&e.rel_path)
                    && !has_valid_dims_entry(media_dims, &e.rel_path, sz, mt);
                let missing_duration = need_duration
                    && is_video(&e.rel_path)
                    && !has_valid_duration_entry(media_dims, &e.rel_path, sz, mt);
                if missing_dims || missing_duration {
                    to_probe.push(e.rel_path.clone());
                    if to_probe.len() >= max_batch {
                        break;
                    }
                }
            }
            return to_probe;
        }

        let closure = self.tag_closure_ancestors();
        let dup_ids = spec
            .needs_duplicates()
            .then(|| compute_duplicate_entry_ids(&self.state));
        let mut consider = |rel: &str, kind: EntryKind, sz: Option<u64>, mt: Option<i64>| -> bool {
            let managed_id = self.state.present_path_to_entry.get(rel).copied();
            let explicit = managed_id
                .map(|eid| self.state.active_entry_tags(eid))
                .unwrap_or(&[]);
            if !cheap_groups.is_empty() || cheap_expr.is_some() {
                let rel_lower = rel.to_lowercase();
                let is_dup = managed_id
                    .is_some_and(|eid| dup_ids.as_ref().is_some_and(|s| s.contains(&eid)));
                if !eval_groups_in_mem_ctx(
                    &cheap_groups,
                    kind,
                    EntryStatus::Present,
                    &rel_lower,
                    explicit,
                    closure,
                    None,
                    None,
                    None,
                    None,
                    is_dup,
                ) || cheap_expr.as_ref().is_some_and(|ex| {
                    !eval_lowered_expr_in_mem_ctx(
                        ex,
                        kind,
                        EntryStatus::Present,
                        &rel_lower,
                        explicit,
                        closure,
                        None,
                        None,
                        None,
                        None,
                        is_dup,
                    )
                }) {
                    return false;
                }
            }
            let missing_meta = sz.is_none() || mt.is_none();
            let missing_dims = need_dims
                && kind == EntryKind::File
                && is_image(rel)
                && !has_valid_dims_entry(media_dims, rel, sz, mt);
            let missing_duration = need_duration
                && kind == EntryKind::File
                && is_video(rel)
                && !has_valid_duration_entry(media_dims, rel, sz, mt);
            if missing_meta || missing_dims || missing_duration {
                to_probe.push(rel.to_string());
                if to_probe.len() >= max_batch {
                    return true;
                }
            }
            false
        };

        if !disk_items.is_empty() {
            for s in disk_items {
                if !matches_dir_scope(&s.rel_path, scope) {
                    continue;
                }
                let (sz, mt) = meta_cache
                    .get(&s.rel_path)
                    .map(|&(sz, mt)| (Some(sz), Some(mt)))
                    .unwrap_or((None, None));
                if consider(&s.rel_path, s.kind, sz, mt) {
                    break;
                }
            }
        } else {
            for bi in self
                .read_dir_merged(scope.map(|s| s.rel_path.as_str()), SortOrder::NameAsc)
                .unwrap_or_default()
            {
                if bi.status != EntryStatus::Present {
                    continue;
                }
                if consider(&bi.rel_path, bi.kind, bi.size, bi.mtime_ms) {
                    break;
                }
            }
        }
        to_probe
    }
}
