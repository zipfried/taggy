use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::time::{SystemTime, UNIX_EPOCH};

use rayon::prelude::*;

use crate::error::Result;
use crate::id::TagId;
use crate::oplog::{EntryKind, EntryStatus};
use crate::path::join_rel_path;
use crate::scanner::{ScannedItem, scan_workspace_parallel};
use crate::workspace::{BrowseItem, MediaDimsCache, Workspace, sort_browse_items};

const MAX_QUERY_RESULTS: usize = 5_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirScope {
    pub rel_path: String,
    pub recursive: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SortOrder {
    #[default]
    NameAsc,
    NameDesc,
    SizeDesc,
    ModifiedDesc,
}

/// Closed/open numeric range filter. Each bound stores `(value, inclusive)`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RangeFilter<T> {
    pub min: Option<(T, bool)>,
    pub max: Option<(T, bool)>,
}

impl<T: Ord + Copy> RangeFilter<T> {
    pub fn any() -> Self {
        Self {
            min: None,
            max: None,
        }
    }

    pub fn is_unconstrained(&self) -> bool {
        self.min.is_none() && self.max.is_none()
    }

    pub fn matches(&self, val: T) -> bool {
        if let Some((lo, inc)) = self.min
            && (if inc { val < lo } else { val <= lo })
        {
            return false;
        }
        if let Some((hi, inc)) = self.max
            && (if inc { val > hi } else { val >= hi })
        {
            return false;
        }
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageOrientation {
    Portrait,
    Landscape,
    Square,
}

impl ImageOrientation {
    pub fn matches(&self, w: u32, h: u32) -> bool {
        if w == 0 || h == 0 {
            return false;
        }
        match self {
            ImageOrientation::Portrait => h > w,
            ImageOrientation::Landscape => w > h,
            ImageOrientation::Square => w == h,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Term {
    /// Matches a tag and all descendants (subtree).
    TagSubtree(TagId),
    /// Matches entries holding the tag directly (unrefined, `=tag`).
    TagDirect(TagId),
    /// Negates a tag subtree (`-tag`).
    NotTagSubtree(TagId),
    /// Negates a direct tag (`-=tag` / `=-tag`).
    NotTagDirect(TagId),
    /// Filter by entry kind (`type:file` / `type:dir`).
    Kind(EntryKind),
    /// Only entries with no tags (`untagged`).
    Untagged,
    /// Filter by presence status (`status:missing` / `status:present`).
    Status(EntryStatus),
    /// Match file extensions (lowercase, without leading dot), e.g. `ext:png,jpg`.
    Ext(Vec<String>),
    /// Exclude file extensions, e.g. `-ext:tmp,bak`.
    NotExt(Vec<String>),
    /// Match file size in bytes, e.g. `size:>10m`, `size:100k..5m`.
    Size(RangeFilter<u64>),
    /// Match file modification time in Unix epoch milliseconds, e.g. `date:2025`, `date:7d`.
    ModifiedMs(RangeFilter<i64>),
    /// Match image pixel resolution, e.g. `res:>=1920x1080`, `res:4k`, `width:>1000`.
    ImageResolution {
        width: RangeFilter<u32>,
        height: RangeFilter<u32>,
    },
    /// Match image orientation (`portrait`, `landscape`, `square`).
    ImageOrientation(ImageOrientation),
    /// Exclude image orientation.
    NotImageOrientation(ImageOrientation),
    /// Filename/path substring search.
    Text(String),
}

impl Term {
    pub fn needs_meta(&self) -> bool {
        matches!(
            self,
            Term::Size(_)
                | Term::ModifiedMs(_)
                | Term::ImageResolution { .. }
                | Term::ImageOrientation(_)
                | Term::NotImageOrientation(_)
        )
    }

    pub fn needs_image_dims(&self) -> bool {
        matches!(
            self,
            Term::ImageResolution { .. }
                | Term::ImageOrientation(_)
                | Term::NotImageOrientation(_)
        )
    }
}

#[derive(Debug, Clone, Default)]
pub struct QuerySpec {
    /// Conjunction (AND) of disjunctions (OR).
    pub groups: Vec<Vec<Term>>,
    pub dir_scope: Option<DirScope>,
    pub sort: SortOrder,
}

impl QuerySpec {
    pub fn all() -> Self {
        Self::default()
    }

    pub fn with_term(mut self, term: Term) -> Self {
        self.groups.push(vec![term]);
        self
    }

    pub fn with_dir_scope(mut self, scope: Option<DirScope>) -> Self {
        self.dir_scope = scope;
        self
    }

    pub fn with_sort(mut self, sort: SortOrder) -> Self {
        self.sort = sort;
        self
    }

    pub fn needs_meta(&self) -> bool {
        self.groups.iter().flatten().any(Term::needs_meta)
    }

    pub fn needs_image_dims(&self) -> bool {
        self.groups.iter().flatten().any(Term::needs_image_dims)
    }

    /// True if every matching item must be a managed entry in `DomainState`.
    pub fn requires_managed(&self) -> bool {
        self.groups.iter().any(|g| {
            !g.is_empty()
                && g.iter().all(|t| {
                    matches!(
                        t,
                        Term::TagSubtree(_)
                            | Term::TagDirect(_)
                            | Term::Status(EntryStatus::Missing)
                    )
                })
        })
    }

    /// True if the query does not explicitly restrict to `status:present`.
    pub fn can_match_missing(&self) -> bool {
        self.groups.iter().all(|g| {
            g.iter()
                .all(|t| !matches!(t, Term::Status(EntryStatus::Present)))
        })
    }
}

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

fn valid_cached_dims(
    media_dims: &MediaDimsCache,
    rel_path: &str,
    size: Option<u64>,
    mtime_ms: Option<i64>,
) -> Option<(u32, u32)> {
    let (Some(sz), Some(mt)) = (size, mtime_ms) else {
        return None;
    };
    let &(cached_sz, cached_mt, dims) = media_dims.get(rel_path)?;
    if cached_sz == sz && cached_mt == mt {
        dims
    } else {
        None
    }
}

fn has_valid_dims_entry(
    media_dims: &MediaDimsCache,
    rel_path: &str,
    size: Option<u64>,
    mtime_ms: Option<i64>,
) -> bool {
    let (Some(sz), Some(mt)) = (size, mtime_ms) else {
        return false;
    };
    matches!(media_dims.get(rel_path), Some(&(cs, cm, _)) if cs == sz && cm == mt)
}

fn pre_lower_groups(groups: &[Vec<Term>]) -> Vec<Vec<(Term, Option<String>)>> {
    groups
        .iter()
        .map(|g| {
            g.iter()
                .map(|t| {
                    let lc = match t {
                        Term::Text(s) => Some(s.to_lowercase()),
                        _ => None,
                    };
                    (t.clone(), lc)
                })
                .collect()
        })
        .collect()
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
) -> bool {
    for group in groups {
        if group.is_empty() {
            continue;
        }
        let ok = group.iter().any(|(term, lower)| match term {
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
            Term::Text(_) => lower.as_deref().is_some_and(|l| rel_lower.contains(l)),
        });
        if !ok {
            return false;
        }
    }
    true
}

/// Tokenize a query string preserving quoted phrases and `|` OR separators.
fn tokenize_query(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut buf = String::new();
    let mut in_quotes = false;

    for ch in input.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if !in_quotes && ch.is_whitespace() {
            if !buf.is_empty() {
                tokens.push(std::mem::take(&mut buf));
            }
            continue;
        }
        if !in_quotes && ch == '|' {
            if !buf.is_empty() {
                tokens.push(std::mem::take(&mut buf));
            }
            tokens.push("|".into());
            continue;
        }
        buf.push(ch);
    }
    if !buf.is_empty() {
        tokens.push(buf);
    }
    tokens
}

impl Workspace {
    /// Parse a user query string into a `QuerySpec`, resolving tag names/paths against
    /// this workspace's current tag forest.
    pub fn parse_query(&self, input: &str) -> Result<QuerySpec> {
        let tokens = tokenize_query(input);
        let mut groups: Vec<Vec<Term>> = Vec::new();
        let mut pending_or = false;

        for tok in tokens {
            if tok == "|" {
                pending_or = true;
                continue;
            }
            let terms = self.parse_single_token(&tok)?;
            if terms.is_empty() {
                pending_or = false;
                continue;
            }
            if pending_or && let Some(last) = groups.last_mut() {
                last.extend(terms);
            } else {
                groups.push(terms);
            }
            pending_or = false;
        }

        Ok(QuerySpec {
            groups,
            dir_scope: None,
            sort: SortOrder::default(),
        })
    }

    fn parse_single_token(&self, tok: &str) -> Result<Vec<Term>> {
        let lower = tok.to_lowercase();
        match lower.as_str() {
            "type:file" => return Ok(vec![Term::Kind(EntryKind::File)]),
            "type:dir" | "type:folder" => return Ok(vec![Term::Kind(EntryKind::Dir)]),
            "untagged" => return Ok(vec![Term::Untagged]),
            "status:missing" => return Ok(vec![Term::Status(EntryStatus::Missing)]),
            "status:present" => return Ok(vec![Term::Status(EntryStatus::Present)]),
            _ => {}
        }

        if let Some(rest) = strip_prefix_ci(tok, "-ext:") {
            let exts = parse_ext_list(rest);
            return Ok(if exts.is_empty() {
                vec![]
            } else {
                vec![Term::NotExt(exts)]
            });
        }
        if let Some(rest) = strip_prefix_ci(tok, "ext:") {
            let exts = parse_ext_list(rest);
            return Ok(if exts.is_empty() {
                vec![]
            } else {
                vec![Term::Ext(exts)]
            });
        }
        if let Some(rest) = strip_prefix_ci(tok, "size:") {
            return Ok(parse_range(rest, parse_byte_size)
                .map(Term::Size)
                .into_iter()
                .collect());
        }
        if let Some(rest) = strip_prefix_ci(tok, "date:")
            .or_else(|| strip_prefix_ci(tok, "modified:"))
            .or_else(|| strip_prefix_ci(tok, "mtime:"))
        {
            return Ok(parse_date_filter(rest)
                .map(Term::ModifiedMs)
                .into_iter()
                .collect());
        }
        if let Some(rest) = strip_prefix_ci(tok, "res:")
            .or_else(|| strip_prefix_ci(tok, "resolution:"))
            .or_else(|| strip_prefix_ci(tok, "dim:"))
        {
            return Ok(parse_resolution_filter(rest).into_iter().collect());
        }
        if let Some(rest) = strip_prefix_ci(tok, "width:").or_else(|| strip_prefix_ci(tok, "w:")) {
            return Ok(parse_range(rest, parse_u32)
                .map(|width| Term::ImageResolution {
                    width,
                    height: RangeFilter::any(),
                })
                .into_iter()
                .collect());
        }
        if let Some(rest) = strip_prefix_ci(tok, "height:").or_else(|| strip_prefix_ci(tok, "h:")) {
            return Ok(parse_range(rest, parse_u32)
                .map(|height| Term::ImageResolution {
                    width: RangeFilter::any(),
                    height,
                })
                .into_iter()
                .collect());
        }
        for pfx in ["-orientation:", "-aspect:", "-ratio:", "-is:"] {
            if let Some(rest) = strip_prefix_ci(tok, pfx) {
                return Ok(parse_orientation(rest)
                    .map(Term::NotImageOrientation)
                    .into_iter()
                    .collect());
            }
        }
        for pfx in ["orientation:", "aspect:", "ratio:", "is:"] {
            if let Some(rest) = strip_prefix_ci(tok, pfx) {
                return Ok(parse_orientation(rest)
                    .map(Term::ImageOrientation)
                    .into_iter()
                    .collect());
            }
        }

        if let Some(r) = tok.strip_prefix("-=").or_else(|| tok.strip_prefix("=-"))
            && !r.is_empty()
        {
            return self.resolve_tag_term(r, true, true);
        }
        let (negated, rest) = if let Some(r) = tok.strip_prefix('-') {
            (true, r)
        } else {
            (false, tok)
        };
        let (direct, rest) = if let Some(r) = rest.strip_prefix('=') {
            (true, r)
        } else {
            (false, rest)
        };

        if (negated || direct) && !rest.is_empty() {
            return self.resolve_tag_term(rest, negated, direct);
        }

        // Plain token: try resolving as a tag path / leaf name first; fallback to text search.
        if let Some(tid) = self.resolve_tag_or_none(tok)? {
            return Ok(vec![Term::TagSubtree(tid)]);
        }
        let by_leaf = self.find_tags_by_leaf_name(tok);
        if !by_leaf.is_empty() {
            return Ok(by_leaf.into_iter().map(Term::TagSubtree).collect());
        }
        Ok(vec![Term::Text(tok.to_string())])
    }

    fn resolve_tag_term(&self, raw: &str, negated: bool, direct: bool) -> Result<Vec<Term>> {
        let ids: Vec<TagId> = if raw.contains('/') {
            self.resolve_tag_or_none(raw)?.into_iter().collect()
        } else {
            let leaves = self.find_tags_by_leaf_name(raw);
            if leaves.is_empty() {
                self.resolve_tag_or_none(raw)?.into_iter().collect()
            } else {
                leaves
            }
        };
        if ids.is_empty() {
            if negated {
                return Ok(vec![]);
            }
            return Ok(vec![Term::Text(raw.to_string())]);
        }
        let make = |id: TagId| match (negated, direct) {
            (false, false) => Term::TagSubtree(id),
            (false, true) => Term::TagDirect(id),
            (true, false) => Term::NotTagSubtree(id),
            (true, true) => Term::NotTagDirect(id),
        };
        Ok(ids.into_iter().map(make).collect())
    }

    fn resolve_tag_or_none(&self, raw: &str) -> Result<Option<TagId>> {
        let trimmed = raw.trim().trim_matches('/');
        if trimmed.is_empty() {
            return Ok(None);
        }
        if trimmed.contains('\0')
            || trimmed
                .split('/')
                .any(|s| s.is_empty() || s.starts_with('=') || s.starts_with('-'))
        {
            return Ok(None);
        }
        self.resolve_tag_path(trimmed)
    }

    /// Identify candidate relative paths that still need filesystem stat and/or image header
    /// dimension probing to evaluate `spec` accurately.
    #[allow(clippy::too_many_arguments)]
    pub fn collect_unprobed_candidates(
        &self,
        spec: &QuerySpec,
        disk_items: &[ScannedItem],
        meta_cache: &HashMap<String, (u64, i64)>,
        media_dims: &MediaDimsCache,
        is_image: impl Fn(&str) -> bool,
        max_batch: usize,
    ) -> Vec<String> {
        let need_meta = spec.needs_meta();
        let need_dims = spec.needs_image_dims();
        if !need_meta && !need_dims {
            return Vec::new();
        }
        let mut to_probe = Vec::new();
        let lower_groups = pre_lower_groups(&spec.groups);
        let cheap_groups: Vec<Vec<(Term, Option<String>)>> = lower_groups
            .into_iter()
            .filter(|g| g.iter().all(|(t, _)| !t.needs_meta()))
            .collect();
        let scope = spec.dir_scope.as_ref();

        if spec.requires_managed() {
            if !need_dims {
                return Vec::new();
            }
            for e in self.state.entries.values() {
                if e.deleted || e.kind != EntryKind::File {
                    continue;
                }
                let status = self
                    .state
                    .entry_status(e.id)
                    .unwrap_or(EntryStatus::Missing);
                if status != EntryStatus::Present
                    || !matches_dir_scope(&e.rel_path, scope)
                    || !is_image(&e.rel_path)
                {
                    continue;
                }
                let (sz, mt) = meta_cache
                    .get(&e.rel_path)
                    .map(|&(s, m)| (Some(s), Some(m)))
                    .unwrap_or((e.size, e.mtime_ms));
                if !has_valid_dims_entry(media_dims, &e.rel_path, sz, mt) {
                    to_probe.push(e.rel_path.clone());
                    if to_probe.len() >= max_batch {
                        break;
                    }
                }
            }
            return to_probe;
        }

        let closure = self.tag_closure_ancestors();
        let source_iter: Vec<(String, EntryKind, Option<u64>, Option<i64>)> =
            if !disk_items.is_empty() {
                disk_items
                    .iter()
                    .filter(|s| matches_dir_scope(&s.rel_path, scope))
                    .map(|s| {
                        let (sz, mt) = meta_cache
                            .get(&s.rel_path)
                            .map(|&(sz, mt)| (Some(sz), Some(mt)))
                            .unwrap_or((None, None));
                        (s.rel_path.clone(), s.kind, sz, mt)
                    })
                    .collect()
            } else {
                self.read_dir_merged(scope.map(|s| s.rel_path.as_str()), SortOrder::NameAsc)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|bi| bi.status == EntryStatus::Present)
                    .map(|bi| (bi.rel_path, bi.kind, bi.size, bi.mtime_ms))
                    .collect()
            };

        for (rel, kind, sz, mt) in source_iter {
            let rel_lower = rel.to_lowercase();
            let explicit = self
                .state
                .present_path_to_entry
                .get(&rel)
                .map(|&eid| self.state.active_entry_tags(eid))
                .unwrap_or(&[]);
            if !cheap_groups.is_empty()
                && !eval_groups_in_mem(
                    &cheap_groups,
                    kind,
                    EntryStatus::Present,
                    &rel_lower,
                    explicit,
                    closure,
                    None,
                    None,
                    None,
                )
            {
                continue;
            }
            let missing_meta = sz.is_none() || mt.is_none();
            let missing_dims = need_dims
                && kind == EntryKind::File
                && is_image(&rel)
                && !has_valid_dims_entry(media_dims, &rel, sz, mt);
            if missing_meta || missing_dims {
                to_probe.push(rel);
                if to_probe.len() >= max_batch {
                    break;
                }
            }
        }
        to_probe
    }

    /// Single unified in-memory query evaluator.
    /// Sorts ALL matching items before truncating to `MAX_QUERY_RESULTS`.
    pub fn eval_query(
        &self,
        spec: &QuerySpec,
        disk_items: &[ScannedItem],
        meta_cache: &HashMap<String, (u64, i64)>,
        media_dims: &MediaDimsCache,
    ) -> Vec<BrowseItem> {
        let lower_groups = pre_lower_groups(&spec.groups);
        let closure = self.tag_closure_ancestors();
        let scope = spec.dir_scope.as_ref();
        let need_dims = spec.needs_image_dims();
        let mut out = Vec::new();

        if spec.requires_managed() {
            for e in self.state.entries.values() {
                if e.deleted || !matches_dir_scope(&e.rel_path, scope) {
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
                let explicit = self.state.active_entry_tags(e.id);
                let rel_lower = e.rel_path.to_lowercase();
                if eval_groups_in_mem(
                    &lower_groups,
                    e.kind,
                    status,
                    &rel_lower,
                    explicit,
                    closure,
                    size,
                    mtime_ms,
                    dims,
                ) {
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
            sort_browse_items(&mut out, spec.sort);
            out.truncate(MAX_QUERY_RESULTS);
            return out;
        }

        let mut seen_paths = HashSet::new();
        if !disk_items.is_empty() {
            for item in disk_items {
                if !matches_dir_scope(&item.rel_path, scope) {
                    continue;
                }
                let managed_id = self.state.present_path_to_entry.get(&item.rel_path).copied();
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
                let rel_lower = item.rel_path.to_lowercase();
                if eval_groups_in_mem(
                    &lower_groups,
                    item.kind,
                    EntryStatus::Present,
                    &rel_lower,
                    explicit,
                    closure,
                    size,
                    mtime_ms,
                    dims,
                ) {
                    seen_paths.insert(item.rel_path.clone());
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
                let rel_lower = bi.rel_path.to_lowercase();
                if eval_groups_in_mem(
                    &lower_groups,
                    bi.kind,
                    bi.status,
                    &rel_lower,
                    &bi.explicit_tags,
                    closure,
                    bi.size,
                    bi.mtime_ms,
                    dims,
                ) {
                    seen_paths.insert(bi.rel_path.clone());
                    out.push(bi);
                }
            }
        }

        if spec.can_match_missing() {
            for e in self.state.entries.values() {
                if e.deleted || !matches_dir_scope(&e.rel_path, scope) {
                    continue;
                }
                let status = self
                    .state
                    .entry_status(e.id)
                    .unwrap_or(EntryStatus::Missing);
                if status != EntryStatus::Missing || seen_paths.contains(&e.rel_path) {
                    continue;
                }
                let explicit = self.state.active_entry_tags(e.id);
                let rel_lower = e.rel_path.to_lowercase();
                if eval_groups_in_mem(
                    &lower_groups,
                    e.kind,
                    EntryStatus::Missing,
                    &rel_lower,
                    explicit,
                    closure,
                    e.size,
                    e.mtime_ms,
                    None,
                ) {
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

        sort_browse_items(&mut out, spec.sort);
        out.truncate(MAX_QUERY_RESULTS);
        out
    }

    /// Convenience synchronous query used by tests and non-UI callers.
    pub fn query(&self, spec: &QuerySpec) -> Result<Vec<BrowseItem>> {
        let media_dims = self.load_media_dims_cache().unwrap_or_default();
        if spec.requires_managed() {
            return Ok(self.eval_query(spec, &[], &HashMap::new(), &media_dims));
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
        Ok(self.eval_query(spec, &disk_items, &meta_cache, &media_dims))
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let n = prefix.len();
    if s.len() >= n && s.is_char_boundary(n) && s[..n].eq_ignore_ascii_case(prefix) {
        Some(&s[n..])
    } else {
        None
    }
}

fn parse_ext_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().trim_start_matches('.').to_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

fn parse_u32(raw: &str) -> Option<u32> {
    raw.trim().parse::<u32>().ok()
}

fn parse_byte_size(raw: &str) -> Option<u64> {
    let s = raw.trim().to_lowercase();
    if s.is_empty() {
        return None;
    }
    let split = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let num_s = &s[..split];
    let unit = s[split..].trim();
    if num_s.is_empty() {
        return None;
    }
    let val: f64 = num_s.parse().ok()?;
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    let mult: f64 = match unit {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((val * mult).round() as u64)
}

fn parse_range<T: Ord + Copy>(
    raw: &str,
    parse_val: impl Fn(&str) -> Option<T>,
) -> Option<RangeFilter<T>> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some((a, b)) = s.split_once("..") {
        let min = if a.trim().is_empty() {
            None
        } else {
            Some((parse_val(a)?, true))
        };
        let max = if b.trim().is_empty() {
            None
        } else {
            Some((parse_val(b)?, true))
        };
        return if min.is_none() && max.is_none() {
            None
        } else {
            Some(RangeFilter { min, max })
        };
    }
    if let Some(rest) = s.strip_prefix(">=") {
        return Some(RangeFilter {
            min: Some((parse_val(rest)?, true)),
            max: None,
        });
    }
    if let Some(rest) = s.strip_prefix("<=") {
        return Some(RangeFilter {
            min: None,
            max: Some((parse_val(rest)?, true)),
        });
    }
    if let Some(rest) = s.strip_prefix('>') {
        return Some(RangeFilter {
            min: Some((parse_val(rest)?, false)),
            max: None,
        });
    }
    if let Some(rest) = s.strip_prefix('<') {
        return Some(RangeFilter {
            min: None,
            max: Some((parse_val(rest)?, false)),
        });
    }
    let rest = s.strip_prefix('=').unwrap_or(s);
    let v = parse_val(rest)?;
    Some(RangeFilter {
        min: Some((v, true)),
        max: Some((v, true)),
    })
}

fn parse_orientation(raw: &str) -> Option<ImageOrientation> {
    match raw.trim().to_lowercase().as_str() {
        "portrait" | "vertical" | "v" => Some(ImageOrientation::Portrait),
        "landscape" | "horizontal" | "h" => Some(ImageOrientation::Landscape),
        "square" | "sq" => Some(ImageOrientation::Square),
        _ => None,
    }
}

fn parse_wxh(raw: &str) -> Option<(u32, u32)> {
    let s = raw.trim();
    let sep = s.find(['x', 'X', '×'])?;
    let w = s[..sep].trim().parse::<u32>().ok()?;
    let sep_len = s[sep..].chars().next()?.len_utf8();
    let h = s[sep + sep_len..].trim().parse::<u32>().ok()?;
    Some((w, h))
}

fn parse_resolution_filter(raw: &str) -> Option<Term> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    match s.to_lowercase().as_str() {
        "4k" | "uhd" => {
            return Some(Term::ImageResolution {
                width: RangeFilter {
                    min: Some((3840, true)),
                    max: None,
                },
                height: RangeFilter {
                    min: Some((2160, true)),
                    max: None,
                },
            });
        }
        "2k" | "qhd" => {
            return Some(Term::ImageResolution {
                width: RangeFilter {
                    min: Some((2560, true)),
                    max: None,
                },
                height: RangeFilter {
                    min: Some((1440, true)),
                    max: None,
                },
            });
        }
        "1080p" | "fhd" => {
            return Some(Term::ImageResolution {
                width: RangeFilter {
                    min: Some((1920, true)),
                    max: None,
                },
                height: RangeFilter {
                    min: Some((1080, true)),
                    max: None,
                },
            });
        }
        "720p" | "hd" => {
            return Some(Term::ImageResolution {
                width: RangeFilter {
                    min: Some((1280, true)),
                    max: None,
                },
                height: RangeFilter {
                    min: Some((720, true)),
                    max: None,
                },
            });
        }
        _ => {}
    }

    if let Some((a, b)) = s.split_once("..") {
        let mut width = RangeFilter::any();
        let mut height = RangeFilter::any();
        if !a.trim().is_empty() {
            let (w, h) = parse_wxh(a)?;
            width.min = Some((w, true));
            height.min = Some((h, true));
        }
        if !b.trim().is_empty() {
            let (w, h) = parse_wxh(b)?;
            width.max = Some((w, true));
            height.max = Some((h, true));
        }
        if width.is_unconstrained() && height.is_unconstrained() {
            return None;
        }
        return Some(Term::ImageResolution { width, height });
    }

    if let Some(rest) = s.strip_prefix(">=") {
        let (w, h) = parse_wxh(rest)?;
        return Some(Term::ImageResolution {
            width: RangeFilter {
                min: Some((w, true)),
                max: None,
            },
            height: RangeFilter {
                min: Some((h, true)),
                max: None,
            },
        });
    }
    if let Some(rest) = s.strip_prefix("<=") {
        let (w, h) = parse_wxh(rest)?;
        return Some(Term::ImageResolution {
            width: RangeFilter {
                min: None,
                max: Some((w, true)),
            },
            height: RangeFilter {
                min: None,
                max: Some((h, true)),
            },
        });
    }
    if let Some(rest) = s.strip_prefix('>') {
        let (w, h) = parse_wxh(rest)?;
        return Some(Term::ImageResolution {
            width: RangeFilter {
                min: Some((w, false)),
                max: None,
            },
            height: RangeFilter {
                min: Some((h, false)),
                max: None,
            },
        });
    }
    if let Some(rest) = s.strip_prefix('<') {
        let (w, h) = parse_wxh(rest)?;
        return Some(Term::ImageResolution {
            width: RangeFilter {
                min: None,
                max: Some((w, false)),
            },
            height: RangeFilter {
                min: None,
                max: Some((h, false)),
            },
        });
    }
    let rest = s.strip_prefix('=').unwrap_or(s);
    let (w, h) = parse_wxh(rest)?;
    Some(Term::ImageResolution {
        width: RangeFilter {
            min: Some((w, true)),
            max: Some((w, true)),
        },
        height: RangeFilter {
            min: Some((h, true)),
            max: Some((h, true)),
        },
    })
}

const MS_PER_HOUR: i64 = 3_600_000;
const MS_PER_DAY: i64 = 86_400_000;

/// Howard Hinnant's civil-to-days algorithm (UTC, Gregorian proleptic calendar).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
            if leap { 29 } else { 28 }
        }
        _ => 30,
    }
}

/// Parse `YYYY`, `YYYY-MM`, or `YYYY-MM-DD` (UTC) into inclusive `(start_ms, end_ms)`.
fn parse_date_bounds(raw: &str) -> Option<(i64, i64)> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("today") {
        let now = current_now_ms();
        let day_start = now.div_euclid(MS_PER_DAY) * MS_PER_DAY;
        return Some((day_start, day_start + MS_PER_DAY - 1));
    }
    if s.eq_ignore_ascii_case("yesterday") {
        let now = current_now_ms();
        let day_start = (now.div_euclid(MS_PER_DAY) - 1) * MS_PER_DAY;
        return Some((day_start, day_start + MS_PER_DAY - 1));
    }
    let parts: Vec<&str> = s.split('-').collect();
    match parts.as_slice() {
        [ys] if ys.len() == 4 => {
            let y: i64 = ys.parse().ok()?;
            let start = days_from_civil(y, 1, 1) * MS_PER_DAY;
            let end = days_from_civil(y + 1, 1, 1) * MS_PER_DAY - 1;
            Some((start, end))
        }
        [ys, ms] if ys.len() == 4 && ms.len() == 2 => {
            let y: i64 = ys.parse().ok()?;
            let m: u32 = ms.parse().ok()?;
            if !(1..=12).contains(&m) {
                return None;
            }
            let start = days_from_civil(y, m, 1) * MS_PER_DAY;
            let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
            let end = days_from_civil(ny, nm, 1) * MS_PER_DAY - 1;
            Some((start, end))
        }
        [ys, ms, ds] if ys.len() == 4 && ms.len() == 2 && ds.len() == 2 => {
            let y: i64 = ys.parse().ok()?;
            let m: u32 = ms.parse().ok()?;
            let d: u32 = ds.parse().ok()?;
            if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
                return None;
            }
            let start = days_from_civil(y, m, d) * MS_PER_DAY;
            Some((start, start + MS_PER_DAY - 1))
        }
        _ => None,
    }
}

fn parse_relative_duration_ms(raw: &str) -> Option<i64> {
    let s = raw.trim().to_lowercase();
    if s.len() < 2 {
        return None;
    }
    let split = s.find(|c: char| !c.is_ascii_digit())?;
    let n: i64 = s[..split].parse().ok()?;
    let unit = &s[split..];
    let mult = match unit {
        "h" => MS_PER_HOUR,
        "d" => MS_PER_DAY,
        "w" => 7 * MS_PER_DAY,
        "m" => 30 * MS_PER_DAY,
        "y" => 365 * MS_PER_DAY,
        _ => return None,
    };
    Some(n.saturating_mul(mult))
}

fn current_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn parse_date_filter(raw: &str) -> Option<RangeFilter<i64>> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(dur) = parse_relative_duration_ms(s) {
        return Some(RangeFilter {
            min: Some((current_now_ms().saturating_sub(dur), true)),
            max: None,
        });
    }
    if let Some((a, b)) = s.split_once("..") {
        let min = if a.trim().is_empty() {
            None
        } else {
            Some((parse_date_bounds(a)?.0, true))
        };
        let max = if b.trim().is_empty() {
            None
        } else {
            Some((parse_date_bounds(b)?.1, true))
        };
        return if min.is_none() && max.is_none() {
            None
        } else {
            Some(RangeFilter { min, max })
        };
    }
    if let Some(rest) = s.strip_prefix(">=") {
        return Some(RangeFilter {
            min: Some((parse_date_bounds(rest)?.0, true)),
            max: None,
        });
    }
    if let Some(rest) = s.strip_prefix("<=") {
        return Some(RangeFilter {
            min: None,
            max: Some((parse_date_bounds(rest)?.1, true)),
        });
    }
    if let Some(rest) = s.strip_prefix('>') {
        return Some(RangeFilter {
            min: Some((parse_date_bounds(rest)?.1, false)),
            max: None,
        });
    }
    if let Some(rest) = s.strip_prefix('<') {
        return Some(RangeFilter {
            min: None,
            max: Some((parse_date_bounds(rest)?.0, false)),
        });
    }
    let rest = s.strip_prefix('=').unwrap_or(s);
    let (start, end) = parse_date_bounds(rest)?;
    Some(RangeFilter {
        min: Some((start, true)),
        max: Some((end, true)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn query_subtree_vs_direct_and_exclusions() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("drums")).unwrap();
        std::fs::write(root.join("drums/misc.wav"), b"0123456789").unwrap();
        std::fs::write(root.join("drums/kick_01.wav"), b"kick-bytes").unwrap();
        std::fs::write(root.join("drums/snare_01.wav"), b"snare-bytes").unwrap();
        std::fs::write(root.join("readme.txt"), b"hello").unwrap();

        let mut ws = Workspace::init_and_open(root).unwrap();
        let drums = ws.ensure_tag_path("drums").unwrap();
        let kick = ws.ensure_tag_path("drums/kick").unwrap();
        let snare = ws.ensure_tag_path("drums/snare").unwrap();
        let wip = ws.ensure_tag_path("wip").unwrap();

        ws.tag_path("drums/misc.wav", EntryKind::File, drums)
            .unwrap();
        let e_kick = ws
            .tag_path("drums/kick_01.wav", EntryKind::File, kick)
            .unwrap();
        ws.tag_entry(e_kick, wip).unwrap();
        ws.tag_path("drums/snare_01.wav", EntryKind::File, snare)
            .unwrap();
        ws.tag_path("drums", EntryKind::Dir, drums).unwrap();

        let paths = |q: &str| -> Vec<String> {
            let spec = ws.parse_query(q).unwrap();
            ws.query(&spec)
                .unwrap()
                .into_iter()
                .map(|r| r.rel_path)
                .collect()
        };

        assert_eq!(paths("drums").len(), 4);
        assert_eq!(paths("=drums"), vec!["drums", "drums/misc.wav"]);
        assert_eq!(
            paths("drums -wip"),
            vec!["drums", "drums/misc.wav", "drums/snare_01.wav"]
        );
        assert_eq!(
            paths("drums -=drums"),
            vec!["drums/kick_01.wav", "drums/snare_01.wav"]
        );
        assert_eq!(
            paths("drums =-drums"),
            vec!["drums/kick_01.wav", "drums/snare_01.wav"]
        );
        assert_eq!(
            paths("drums/kick | drums/snare"),
            vec!["drums/kick_01.wav", "drums/snare_01.wav"]
        );
        assert_eq!(paths("type:dir"), vec!["drums"]);
        assert_eq!(paths("untagged"), vec!["readme.txt"]);
        assert_eq!(paths("kick_01"), vec!["drums/kick_01.wav"]);
    }

    #[test]
    fn query_ext_size_date_res_orientation_and_stale_cache_invalidation() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("wide.png"), vec![0u8; 2048]).unwrap();
        std::fs::write(root.join("tall.jxl"), vec![0u8; 512]).unwrap();
        std::fs::write(root.join("sq.webp"), vec![0u8; 1024]).unwrap();
        std::fs::write(root.join("notes.md"), vec![0u8; 128]).unwrap();

        let mut ws = Workspace::init_and_open(root).unwrap();
        let disk = scan_workspace_parallel(root, ws.config(), &AtomicBool::new(false));

        let t_2024 = days_from_civil(2024, 6, 15) * MS_PER_DAY + 1000;
        let t_2025 = days_from_civil(2025, 3, 20) * MS_PER_DAY + 1000;

        let mut meta_cache = HashMap::new();
        meta_cache.insert("wide.png".into(), (2 * 1024 * 1024, t_2025));
        meta_cache.insert("tall.jxl".into(), (500 * 1024, t_2024));
        meta_cache.insert("sq.webp".into(), (1024, t_2025));
        meta_cache.insert("notes.md".into(), (128, t_2024));

        ws.upsert_media_dims(&[
            ("wide.png".into(), 2 * 1024 * 1024, t_2025, Some((3840, 2160))),
            ("tall.jxl".into(), 500 * 1024, t_2024, Some((1080, 1920))),
            ("sq.webp".into(), 1024, t_2025, Some((800, 800))),
        ])
        .unwrap();
        let media = ws.load_media_dims_cache().unwrap();

        let paths = |q: &str, mc: &HashMap<String, (u64, i64)>, md: &MediaDimsCache| -> Vec<String> {
            let spec = ws.parse_query(q).unwrap();
            ws.eval_query(&spec, &disk, mc, md)
                .into_iter()
                .map(|r| r.rel_path)
                .collect()
        };

        assert_eq!(paths("ext:png", &meta_cache, &media), vec!["wide.png"]);
        assert_eq!(
            paths("ext:.png,jxl", &meta_cache, &media),
            vec!["tall.jxl", "wide.png"]
        );
        assert_eq!(
            paths("-ext:png,jxl,webp", &meta_cache, &media),
            vec!["notes.md"]
        );
        assert_eq!(paths("size:>1m", &meta_cache, &media), vec!["wide.png"]);
        assert_eq!(
            paths("size:100k..1m", &meta_cache, &media),
            vec!["tall.jxl"]
        );
        assert_eq!(paths("size:<1k", &meta_cache, &media), vec!["notes.md"]);
        assert_eq!(paths("size:1k", &meta_cache, &media), vec!["sq.webp"]);
        assert_eq!(
            paths("date:2024", &meta_cache, &media),
            vec!["notes.md", "tall.jxl"]
        );
        assert_eq!(
            paths("date:2025-03", &meta_cache, &media),
            vec!["sq.webp", "wide.png"]
        );
        assert_eq!(
            paths("date:2025-03-20", &meta_cache, &media),
            vec!["sq.webp", "wide.png"]
        );
        assert_eq!(
            paths("date:>=2025-01-01", &meta_cache, &media),
            vec!["sq.webp", "wide.png"]
        );
        assert_eq!(
            paths("date:2024-01-01..2024-12-31", &meta_cache, &media),
            vec!["notes.md", "tall.jxl"]
        );
        assert_eq!(paths("res:4k", &meta_cache, &media), vec!["wide.png"]);
        assert_eq!(
            paths("res:>=1080x1080", &meta_cache, &media),
            vec!["tall.jxl", "wide.png"]
        );
        assert_eq!(paths("res:800x800", &meta_cache, &media), vec!["sq.webp"]);
        assert_eq!(paths("width:>2000", &meta_cache, &media), vec!["wide.png"]);
        assert_eq!(
            paths("height:1000..2000", &meta_cache, &media),
            vec!["tall.jxl"]
        );
        assert_eq!(
            paths("orientation:landscape", &meta_cache, &media),
            vec!["wide.png"]
        );
        assert_eq!(
            paths("is:portrait", &meta_cache, &media),
            vec!["tall.jxl"]
        );
        assert_eq!(
            paths("aspect:square", &meta_cache, &media),
            vec!["sq.webp"]
        );
        assert_eq!(
            paths("-orientation:landscape ext:png,jxl,webp", &meta_cache, &media),
            vec!["sq.webp", "tall.jxl"]
        );

        // Changing file size invalidates cached media dimensions (never returns stale 4k).
        meta_cache.insert("wide.png".into(), (9999, t_2025));
        assert!(paths("res:4k", &meta_cache, &media).is_empty());

        // rename_path migrates local_media_meta.
        ws.rename_path("tall.jxl", "portrait.jxl").unwrap();
        let renamed_cache = ws.load_media_dims_cache().unwrap();
        assert!(!renamed_cache.contains_key("tall.jxl"));
        assert_eq!(
            renamed_cache.get("portrait.jxl"),
            Some(&(500 * 1024, t_2024, Some((1080, 1920))))
        );

        // Incomplete structured token while typing does not break.
        assert!(ws.parse_query("ext:").unwrap().groups.is_empty());
        assert!(ws.parse_query("size:>").unwrap().groups.is_empty());
        assert!(ws.parse_query("date:2025-").unwrap().groups.is_empty());
        assert!(ws.parse_query("res:").unwrap().groups.is_empty());
        assert!(ws.parse_query("orientation:").unwrap().groups.is_empty());
    }
}
