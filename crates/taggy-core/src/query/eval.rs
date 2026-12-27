use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::time::UNIX_EPOCH;

use rayon::prelude::*;

use crate::domain::{DomainState, EntryKind, EntryStatus};
use crate::error::Result;
use crate::id::{EntryId, TagId};
use crate::path::{join_rel_path, rel_name, rel_parent};
use crate::scanner::{ScannedItem, scan_workspace_parallel};
use crate::workspace::{BrowseItem, Workspace, sort_browse_items};

use super::{
    DirScope, MAX_QUERY_RESULTS, MediaDimsLookup, QueryExpr, QueryOutput, QuerySpec, SortOrder,
    Term,
};

pub fn matches_dir_scope(rel_path: &str, scope: Option<&DirScope>) -> bool {
    let Some(scope) = scope else {
        return true;
    };
    let dir = scope.rel_path.trim_matches('/');
    if dir.is_empty() {
        return scope.recursive || !rel_path.contains('/');
    }
    let prefix = format!("{dir}/");
    let Some(rest) = rel_path.strip_prefix(&prefix) else {
        return false;
    };
    scope.recursive || !rest.contains('/')
}

fn matches_any_ext(rel_lower: &str, exts: &[String]) -> bool {
    let Some((_, file_ext)) = rel_lower.rsplit_once('.') else {
        return false;
    };
    !file_ext.contains('/') && exts.iter().any(|e| e == file_ext)
}

fn valid_cached_dims<D: MediaDimsLookup + ?Sized>(
    media_dims: &D,
    rel_path: &str,
    size: Option<u64>,
    mtime_ms: Option<i64>,
) -> Option<(u32, u32)> {
    let (Some(sz), Some(mt)) = (size, mtime_ms) else {
        return None;
    };
    let (cached_sz, cached_mt, dims) = media_dims.get_dims_entry(rel_path)?;
    if cached_sz == sz && cached_mt == mt {
        dims
    } else {
        None
    }
}

pub(super) fn has_valid_dims_entry<D: MediaDimsLookup + ?Sized>(
    media_dims: &D,
    rel_path: &str,
    size: Option<u64>,
    mtime_ms: Option<i64>,
) -> bool {
    let (Some(sz), Some(mt)) = (size, mtime_ms) else {
        return false;
    };
    matches!(media_dims.get_dims_entry(rel_path), Some((cs, cm, _)) if cs == sz && cm == mt)
}

fn valid_cached_duration<D: MediaDimsLookup + ?Sized>(
    media_dims: &D,
    rel_path: &str,
    size: Option<u64>,
    mtime_ms: Option<i64>,
) -> Option<u64> {
    let (Some(sz), Some(mt)) = (size, mtime_ms) else {
        return None;
    };
    let (cached_sz, cached_mt, dur) = media_dims.get_duration_entry(rel_path)?;
    if cached_sz == sz && cached_mt == mt {
        dur
    } else {
        None
    }
}

pub(super) fn has_valid_duration_entry<D: MediaDimsLookup + ?Sized>(
    media_dims: &D,
    rel_path: &str,
    size: Option<u64>,
    mtime_ms: Option<i64>,
) -> bool {
    let (Some(sz), Some(mt)) = (size, mtime_ms) else {
        return false;
    };
    matches!(media_dims.get_duration_entry(rel_path), Some((cs, cm, _)) if cs == sz && cm == mt)
}

fn term_pre_lower(term: &Term) -> Option<String> {
    match term {
        Term::Text(s) | Term::Name(s) => Some(s.to_lowercase()),
        Term::Path(s) => Some(s.replace('\\', "/").to_lowercase()),
        Term::Dir(s) => Some(s.replace('\\', "/").trim_matches('/').to_lowercase()),
        _ => None,
    }
}

fn matches_dir_filter(rel_lower: &str, needle: &str) -> bool {
    let Some(parent) = rel_parent(rel_lower) else {
        return false;
    };
    if parent == needle {
        return true;
    }
    let needle_len = needle.len();
    if parent.len() <= needle_len {
        return false;
    }
    let mut search = parent;
    while let Some(pos) = search.find(needle) {
        let before_ok = pos == 0 || search.as_bytes()[pos - 1] == b'/';
        let after_pos = pos + needle_len;
        let after_ok = after_pos == search.len() || search.as_bytes()[after_pos] == b'/';
        if before_ok && after_ok {
            return true;
        }
        let next = pos + needle.chars().next().map_or(1, char::len_utf8);
        if next >= search.len() {
            break;
        }
        search = &search[next..];
    }
    false
}

fn compute_duplicate_entry_ids(state: &DomainState) -> HashSet<EntryId> {
    let mut by_hash: HashMap<&str, Vec<EntryId>> = HashMap::new();
    for e in state.entries.values() {
        if e.kind == EntryKind::File
            && state.entry_status(e.id).unwrap_or(EntryStatus::Missing) == EntryStatus::Present
            && let Some(h) = e.content_hash.as_deref()
            && !h.is_empty()
        {
            by_hash.entry(h).or_default().push(e.id);
        }
    }
    let mut dups = HashSet::new();
    for ids in by_hash.into_values() {
        if ids.len() >= 2 {
            dups.extend(ids);
        }
    }
    dups
}

pub(super) fn pre_lower_groups(groups: &[Vec<Term>]) -> Vec<Vec<(Term, Option<String>)>> {
    groups
        .iter()
        .map(|g| g.iter().map(|t| (t.clone(), term_pre_lower(t))).collect())
        .collect()
}

pub(super) enum LoweredExpr {
    And(Vec<LoweredExpr>),
    Or(Vec<LoweredExpr>),
    Not(Box<LoweredExpr>),
    Term(Term, Option<String>),
}

pub(super) fn pre_lower_expr(expr: &QueryExpr) -> LoweredExpr {
    match expr {
        QueryExpr::And(es) => LoweredExpr::And(es.iter().map(pre_lower_expr).collect()),
        QueryExpr::Or(es) => LoweredExpr::Or(es.iter().map(pre_lower_expr).collect()),
        QueryExpr::Not(inner) => LoweredExpr::Not(Box::new(pre_lower_expr(inner))),
        QueryExpr::Term(t) => LoweredExpr::Term(t.clone(), term_pre_lower(t)),
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_term_in_mem(
    term: &Term,
    lower: Option<&str>,
    kind: EntryKind,
    status: EntryStatus,
    rel_lower: &str,
    explicit: &[TagId],
    closure: &HashMap<TagId, HashSet<TagId>>,
    size: Option<u64>,
    mtime_ms: Option<i64>,
    dims: Option<(u32, u32)>,
    duration_ms: Option<u64>,
    is_duplicate: bool,
) -> bool {
    match term {
        Term::TagSubtree(tid) => explicit
            .iter()
            .any(|et| closure.get(et).is_some_and(|ancs| ancs.contains(tid))),
        Term::TagDirect(tid) => explicit.contains(tid),
        Term::NotTagSubtree(tid) => !explicit
            .iter()
            .any(|et| closure.get(et).is_some_and(|ancs| ancs.contains(tid))),
        Term::NotTagDirect(tid) => !explicit.contains(tid),
        Term::Kind(k) => kind == *k,
        Term::Untagged => explicit.is_empty(),
        Term::Status(s) => status == *s,
        Term::Ext(exts) => kind == EntryKind::File && matches_any_ext(rel_lower, exts),
        Term::NotExt(exts) => !(kind == EntryKind::File && matches_any_ext(rel_lower, exts)),
        Term::Size(range) => kind == EntryKind::File && size.is_some_and(|s| range.matches(s)),
        Term::ModifiedMs(range) => mtime_ms.is_some_and(|m| range.matches(m)),
        Term::Duration(range) => {
            kind == EntryKind::File && duration_ms.is_some_and(|d| range.matches(d))
        }
        Term::ImageResolution { width, height } => {
            kind == EntryKind::File
                && dims.is_some_and(|(w, h)| width.matches(w) && height.matches(h))
        }
        Term::ImageOrientation(ori) => {
            kind == EntryKind::File && dims.is_some_and(|(w, h)| ori.matches(w, h))
        }
        Term::NotImageOrientation(ori) => {
            !(kind == EntryKind::File && dims.is_some_and(|(w, h)| ori.matches(w, h)))
        }
        Term::UnknownNegatedTag(_) => true,
        Term::UnknownTag(_) => false,
        Term::Text(_) | Term::Path(_) => lower.is_some_and(|l| rel_lower.contains(l)),
        Term::Dir(_) => lower.is_some_and(|l| matches_dir_filter(rel_lower, l)),
        Term::Name(_) => lower.is_some_and(|l| rel_name(rel_lower).contains(l)),
        Term::TagCount(range) => range.matches(explicit.len()),
        Term::Duplicate => is_duplicate,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn eval_lowered_expr_in_mem_ctx(
    expr: &LoweredExpr,
    kind: EntryKind,
    status: EntryStatus,
    rel_lower: &str,
    explicit: &[TagId],
    closure: &HashMap<TagId, HashSet<TagId>>,
    size: Option<u64>,
    mtime_ms: Option<i64>,
    dims: Option<(u32, u32)>,
    duration_ms: Option<u64>,
    is_duplicate: bool,
) -> bool {
    match expr {
        LoweredExpr::And(es) => es.iter().all(|e| {
            eval_lowered_expr_in_mem_ctx(
                e,
                kind,
                status,
                rel_lower,
                explicit,
                closure,
                size,
                mtime_ms,
                dims,
                duration_ms,
                is_duplicate,
            )
        }),
        LoweredExpr::Or(es) => es.iter().any(|e| {
            eval_lowered_expr_in_mem_ctx(
                e,
                kind,
                status,
                rel_lower,
                explicit,
                closure,
                size,
                mtime_ms,
                dims,
                duration_ms,
                is_duplicate,
            )
        }),
        LoweredExpr::Not(inner) => !eval_lowered_expr_in_mem_ctx(
            inner,
            kind,
            status,
            rel_lower,
            explicit,
            closure,
            size,
            mtime_ms,
            dims,
            duration_ms,
            is_duplicate,
        ),
        LoweredExpr::Term(term, lower) => eval_term_in_mem(
            term,
            lower.as_deref(),
            kind,
            status,
            rel_lower,
            explicit,
            closure,
            size,
            mtime_ms,
            dims,
            duration_ms,
            is_duplicate,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn eval_lowered_expr_in_mem(
    expr: &LoweredExpr,
    kind: EntryKind,
    status: EntryStatus,
    rel_lower: &str,
    explicit: &[TagId],
    closure: &HashMap<TagId, HashSet<TagId>>,
    size: Option<u64>,
    mtime_ms: Option<i64>,
    dims: Option<(u32, u32)>,
    duration_ms: Option<u64>,
) -> bool {
    eval_lowered_expr_in_mem_ctx(
        expr,
        kind,
        status,
        rel_lower,
        explicit,
        closure,
        size,
        mtime_ms,
        dims,
        duration_ms,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn eval_groups_in_mem_ctx(
    groups: &[Vec<(Term, Option<String>)>],
    kind: EntryKind,
    status: EntryStatus,
    rel_lower: &str,
    explicit: &[TagId],
    closure: &HashMap<TagId, HashSet<TagId>>,
    size: Option<u64>,
    mtime_ms: Option<i64>,
    dims: Option<(u32, u32)>,
    duration_ms: Option<u64>,
    is_duplicate: bool,
) -> bool {
    for group in groups {
        if group.is_empty() {
            continue;
        }
        let ok = group.iter().any(|(term, lower)| {
            eval_term_in_mem(
                term,
                lower.as_deref(),
                kind,
                status,
                rel_lower,
                explicit,
                closure,
                size,
                mtime_ms,
                dims,
                duration_ms,
                is_duplicate,
            )
        });
        if !ok {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub fn eval_expr_in_mem(
    expr: &QueryExpr,
    kind: EntryKind,
    status: EntryStatus,
    rel_lower: &str,
    explicit: &[TagId],
    closure: &HashMap<TagId, HashSet<TagId>>,
    size: Option<u64>,
    mtime_ms: Option<i64>,
    dims: Option<(u32, u32)>,
    duration_ms: Option<u64>,
) -> bool {
    let lowered = pre_lower_expr(expr);
    eval_lowered_expr_in_mem_ctx(
        &lowered,
        kind,
        status,
        rel_lower,
        explicit,
        closure,
        size,
        mtime_ms,
        dims,
        duration_ms,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn eval_groups_in_mem(
    groups: &[Vec<(Term, Option<String>)>],
    kind: EntryKind,
    status: EntryStatus,
    rel_lower: &str,
    explicit: &[TagId],
    closure: &HashMap<TagId, HashSet<TagId>>,
    size: Option<u64>,
    mtime_ms: Option<i64>,
    dims: Option<(u32, u32)>,
    duration_ms: Option<u64>,
) -> bool {
    eval_groups_in_mem_ctx(
        groups,
        kind,
        status,
        rel_lower,
        explicit,
        closure,
        size,
        mtime_ms,
        dims,
        duration_ms,
        false,
    )
}

impl Workspace {
    /// Single unified in-memory query evaluator returning truncation metadata and parse warnings.
    /// Sorts ALL matching items before truncating to `MAX_QUERY_RESULTS`.
    pub fn eval_query_output<D: MediaDimsLookup + ?Sized>(
        &self,
        spec: &QuerySpec,
        disk_items: &[ScannedItem],
        meta_cache: &HashMap<String, (u64, i64)>,
        media_dims: &D,
    ) -> QueryOutput {
        let lower_groups = pre_lower_groups(&spec.groups);
        let lower_expr = spec.expr.as_ref().map(pre_lower_expr);
        let closure = self.tag_closure_ancestors();
        let scope = spec.dir_scope.as_ref();
        let need_dims = spec.needs_image_dims();
        let need_duration = spec.needs_duration();
        let dup_ids = spec
            .needs_duplicates()
            .then(|| compute_duplicate_entry_ids(&self.state));
        let mut out = Vec::new();

        if spec.requires_managed() {
            for e in self.state.entries.values() {
                if !matches_dir_scope(&e.rel_path, scope) {
                    continue;
                }
                let status = self
                    .state
                    .entry_status(e.id)
                    .unwrap_or(EntryStatus::Missing);
                let (size, mtime_ms) = meta_cache
                    .get(&e.rel_path)
                    .map(|&(s, m)| (Some(s), Some(m)))
                    .unwrap_or((e.size, e.mtime_ms));
                let dims = if need_dims && status == EntryStatus::Present {
                    valid_cached_dims(media_dims, &e.rel_path, size, mtime_ms)
                } else {
                    None
                };
                let duration_ms = if need_duration && status == EntryStatus::Present {
                    valid_cached_duration(media_dims, &e.rel_path, size, mtime_ms)
                } else {
                    None
                };
                let explicit = self.state.active_entry_tags(e.id);
                let rel_lower = e.rel_path.to_lowercase();
                let is_dup = dup_ids.as_ref().is_some_and(|s| s.contains(&e.id));
                if eval_groups_in_mem_ctx(
                    &lower_groups,
                    e.kind,
                    status,
                    &rel_lower,
                    explicit,
                    closure,
                    size,
                    mtime_ms,
                    dims,
                    duration_ms,
                    is_dup,
                ) && lower_expr.as_ref().is_none_or(|ex| {
                    eval_lowered_expr_in_mem_ctx(
                        ex,
                        e.kind,
                        status,
                        &rel_lower,
                        explicit,
                        closure,
                        size,
                        mtime_ms,
                        dims,
                        duration_ms,
                        is_dup,
                    )
                }) {
                    out.push(BrowseItem {
                        entry_id: Some(e.id),
                        kind: e.kind,
                        rel_path: e.rel_path.clone(),
                        size,
                        mtime_ms,
                        status,
                        explicit_tags: explicit.to_vec(),
                    });
                }
            }
            return finalize_query_output(out, spec.sort, &spec.warnings);
        }

        let mut seen_entry_ids: HashSet<EntryId> = HashSet::new();
        if !disk_items.is_empty() {
            for item in disk_items {
                if !matches_dir_scope(&item.rel_path, scope) {
                    continue;
                }
                let managed_id = self
                    .state
                    .present_path_to_entry
                    .get(&item.rel_path)
                    .copied();
                let explicit = managed_id
                    .map(|eid| self.state.active_entry_tags(eid))
                    .unwrap_or(&[]);
                let (size, mtime_ms) = meta_cache
                    .get(&item.rel_path)
                    .map(|&(s, m)| (Some(s), Some(m)))
                    .unwrap_or((None, None));
                let dims = if need_dims {
                    valid_cached_dims(media_dims, &item.rel_path, size, mtime_ms)
                } else {
                    None
                };
                let duration_ms = if need_duration {
                    valid_cached_duration(media_dims, &item.rel_path, size, mtime_ms)
                } else {
                    None
                };
                let rel_lower = item.rel_path.to_lowercase();
                let is_dup = managed_id
                    .is_some_and(|eid| dup_ids.as_ref().is_some_and(|s| s.contains(&eid)));
                if eval_groups_in_mem_ctx(
                    &lower_groups,
                    item.kind,
                    EntryStatus::Present,
                    &rel_lower,
                    explicit,
                    closure,
                    size,
                    mtime_ms,
                    dims,
                    duration_ms,
                    is_dup,
                ) && lower_expr.as_ref().is_none_or(|ex| {
                    eval_lowered_expr_in_mem_ctx(
                        ex,
                        item.kind,
                        EntryStatus::Present,
                        &rel_lower,
                        explicit,
                        closure,
                        size,
                        mtime_ms,
                        dims,
                        duration_ms,
                        is_dup,
                    )
                }) {
                    if let Some(eid) = managed_id {
                        seen_entry_ids.insert(eid);
                    }
                    out.push(BrowseItem {
                        entry_id: managed_id,
                        kind: item.kind,
                        rel_path: item.rel_path.clone(),
                        size,
                        mtime_ms,
                        status: EntryStatus::Present,
                        explicit_tags: explicit.to_vec(),
                    });
                }
            }
        } else {
            let dir_items = self
                .read_dir_merged(scope.map(|s| s.rel_path.as_str()), SortOrder::NameAsc)
                .unwrap_or_default();
            for bi in dir_items {
                if bi.status != EntryStatus::Present {
                    continue;
                }
                let dims = if need_dims {
                    valid_cached_dims(media_dims, &bi.rel_path, bi.size, bi.mtime_ms)
                } else {
                    None
                };
                let duration_ms = if need_duration {
                    valid_cached_duration(media_dims, &bi.rel_path, bi.size, bi.mtime_ms)
                } else {
                    None
                };
                let rel_lower = bi.rel_path.to_lowercase();
                let is_dup = bi
                    .entry_id
                    .is_some_and(|eid| dup_ids.as_ref().is_some_and(|s| s.contains(&eid)));
                if eval_groups_in_mem_ctx(
                    &lower_groups,
                    bi.kind,
                    bi.status,
                    &rel_lower,
                    &bi.explicit_tags,
                    closure,
                    bi.size,
                    bi.mtime_ms,
                    dims,
                    duration_ms,
                    is_dup,
                ) && lower_expr.as_ref().is_none_or(|ex| {
                    eval_lowered_expr_in_mem_ctx(
                        ex,
                        bi.kind,
                        bi.status,
                        &rel_lower,
                        &bi.explicit_tags,
                        closure,
                        bi.size,
                        bi.mtime_ms,
                        dims,
                        duration_ms,
                        is_dup,
                    )
                }) {
                    if let Some(eid) = bi.entry_id {
                        seen_entry_ids.insert(eid);
                    }
                    out.push(bi);
                }
            }
        }

        if spec.can_match_missing() {
            for e in self.state.entries.values() {
                if !matches_dir_scope(&e.rel_path, scope) {
                    continue;
                }
                let status = self
                    .state
                    .entry_status(e.id)
                    .unwrap_or(EntryStatus::Missing);
                if status != EntryStatus::Missing || seen_entry_ids.contains(&e.id) {
                    continue;
                }
                let explicit = self.state.active_entry_tags(e.id);
                let rel_lower = e.rel_path.to_lowercase();
                if eval_groups_in_mem_ctx(
                    &lower_groups,
                    e.kind,
                    EntryStatus::Missing,
                    &rel_lower,
                    explicit,
                    closure,
                    e.size,
                    e.mtime_ms,
                    None,
                    None,
                    false,
                ) && lower_expr.as_ref().is_none_or(|ex| {
                    eval_lowered_expr_in_mem_ctx(
                        ex,
                        e.kind,
                        EntryStatus::Missing,
                        &rel_lower,
                        explicit,
                        closure,
                        e.size,
                        e.mtime_ms,
                        None,
                        None,
                        false,
                    )
                }) {
                    out.push(BrowseItem {
                        entry_id: Some(e.id),
                        kind: e.kind,
                        rel_path: e.rel_path.clone(),
                        size: e.size,
                        mtime_ms: e.mtime_ms,
                        status: EntryStatus::Missing,
                        explicit_tags: explicit.to_vec(),
                    });
                }
            }
        }

        finalize_query_output(out, spec.sort, &spec.warnings)
    }

    /// Single unified in-memory query evaluator.
    /// Sorts ALL matching items before truncating to `MAX_QUERY_RESULTS`.
    pub fn eval_query<D: MediaDimsLookup + ?Sized>(
        &self,
        spec: &QuerySpec,
        disk_items: &[ScannedItem],
        meta_cache: &HashMap<String, (u64, i64)>,
        media_dims: &D,
    ) -> Vec<BrowseItem> {
        self.eval_query_output(spec, disk_items, meta_cache, media_dims)
            .items
    }

    /// Convenience synchronous query returning truncation metadata and parse warnings.
    pub fn query_output(&self, spec: &QuerySpec) -> Result<QueryOutput> {
        let media_meta = self.load_media_meta_cache().unwrap_or_default();
        if spec.requires_managed() {
            return Ok(self.eval_query_output(spec, &[], &HashMap::new(), &media_meta));
        }
        let disk_items = scan_workspace_parallel(&self.root, &self.config, &AtomicBool::new(false));
        let mut meta_cache = HashMap::new();
        if spec.needs_meta() {
            let root = self.root.as_path();
            let metas: Vec<(String, u64, i64)> = disk_items
                .par_iter()
                .filter_map(|item| {
                    let abs = join_rel_path(root, &item.rel_path);
                    let meta = std::fs::symlink_metadata(&abs).ok()?;
                    let sz = if meta.is_file() { meta.len() } else { 0 };
                    let mt = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    Some((item.rel_path.clone(), sz, mt))
                })
                .collect();
            for (rel, sz, mt) in metas {
                meta_cache.insert(rel, (sz, mt));
            }
        }
        Ok(self.eval_query_output(spec, &disk_items, &meta_cache, &media_meta))
    }

    /// Convenience synchronous query used by tests and non-UI callers.
    pub fn query(&self, spec: &QuerySpec) -> Result<Vec<BrowseItem>> {
        self.query_output(spec).map(|o| o.items)
    }
}

fn finalize_query_output(
    mut items: Vec<BrowseItem>,
    sort: SortOrder,
    warnings: &[String],
) -> QueryOutput {
    sort_browse_items(&mut items, sort);
    let total_matched = items.len();
    let truncated = total_matched > MAX_QUERY_RESULTS;
    items.truncate(MAX_QUERY_RESULTS);
    QueryOutput {
        items,
        truncated,
        total_matched,
        warnings: warnings.to_vec(),
    }
}
