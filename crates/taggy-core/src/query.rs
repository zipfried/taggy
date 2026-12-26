use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::time::{SystemTime, UNIX_EPOCH};

use rayon::prelude::*;

use crate::db::MediaMetaCache;
use crate::domain::{EntryKind, EntryStatus};
use crate::error::Result;
use crate::id::{EntryId, TagId};
use crate::path::join_rel_path;
use crate::scanner::{ScannedItem, scan_workspace_parallel};
use crate::workspace::{BrowseItem, MediaDimsCache, Workspace, sort_browse_items};

/// Cached `(size, mtime_ms, optional (width, height))` for a media file.
pub type MediaDimsEntry = (u64, i64, Option<(u32, u32)>);

/// Abstraction over cached image dimensions so callers can pass either a legacy
/// `MediaDimsCache` or a unified `MediaMetaCache` without maintaining duplicate maps.
pub trait MediaDimsLookup {
    fn get_dims_entry(&self, rel_path: &str) -> Option<MediaDimsEntry>;
}

impl MediaDimsLookup for MediaDimsCache {
    fn get_dims_entry(&self, rel_path: &str) -> Option<MediaDimsEntry> {
        self.get(rel_path).copied()
    }
}

impl MediaDimsLookup for MediaMetaCache {
    fn get_dims_entry(&self, rel_path: &str) -> Option<MediaDimsEntry> {
        let m = self.get(rel_path)?;
        let dims = match (m.width, m.height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => Some((w, h)),
            _ => None,
        };
        Some((m.size, m.mtime_ms, dims))
    }
}

pub const MAX_QUERY_RESULTS: usize = 5_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryOutput {
    pub items: Vec<BrowseItem>,
    pub truncated: bool,
    pub total_matched: usize,
    pub warnings: Vec<String>,
}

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
    /// Negates a tag that does not exist in the workspace (`-unknown_tag`).
    /// Evaluates to `true` consistently across AND/OR expressions while parse warnings
    /// surface the unknown tag to the user.
    UnknownNegatedTag(String),
    /// Explicitly references a tag (`#unknown_tag` / `=#unknown_tag`) that does not exist.
    /// Evaluates to `false` consistently across AND/OR expressions while parse warnings
    /// surface the unknown tag to the user.
    UnknownTag(String),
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
            Term::ImageResolution { .. } | Term::ImageOrientation(_) | Term::NotImageOrientation(_)
        )
    }
}

#[derive(Debug, Clone, Default)]
pub struct QuerySpec {
    /// Conjunction (AND) of disjunctions (OR).
    pub groups: Vec<Vec<Term>>,
    pub dir_scope: Option<DirScope>,
    pub sort: SortOrder,
    /// Non-fatal warnings produced while parsing the query.
    pub warnings: Vec<String>,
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
                            | Term::UnknownTag(_)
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

fn has_valid_dims_entry<D: MediaDimsLookup + ?Sized>(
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
            Term::UnknownNegatedTag(_) => true,
            Term::UnknownTag(_) => false,
            Term::Text(_) => lower.as_deref().is_some_and(|l| rel_lower.contains(l)),
        });
        if !ok {
            return false;
        }
    }
    true
}

struct QueryToken {
    text: String,
    /// True when the token began with an opening quote (`"..."`), forcing literal text search
    /// and disabling `OR` / `|` / tag / prefix operator interpretation.
    quoted: bool,
}

/// Tokenize a query string preserving quoted phrases and `|` OR separators.
fn tokenize_query(input: &str) -> Vec<QueryToken> {
    let mut tokens = Vec::new();
    let mut buf = String::new();
    let mut in_quotes = false;
    let mut quoted = false;

    for ch in input.chars() {
        if ch == '"' {
            if !in_quotes && buf.is_empty() {
                quoted = true;
            }
            in_quotes = !in_quotes;
            continue;
        }
        if !in_quotes && ch.is_whitespace() {
            if !buf.is_empty() {
                tokens.push(QueryToken {
                    text: std::mem::take(&mut buf),
                    quoted,
                });
            }
            quoted = false;
            continue;
        }
        if !in_quotes && ch == '|' {
            if !buf.is_empty() {
                tokens.push(QueryToken {
                    text: std::mem::take(&mut buf),
                    quoted,
                });
            }
            quoted = false;
            tokens.push(QueryToken {
                text: "|".into(),
                quoted: false,
            });
            continue;
        }
        buf.push(ch);
    }
    if !buf.is_empty() {
        tokens.push(QueryToken { text: buf, quoted });
    }
    tokens
}

impl Workspace {
    /// Parse a user query string into a `QuerySpec` plus any non-fatal warnings.
    pub fn parse_query_with_warnings(&self, input: &str) -> Result<(QuerySpec, Vec<String>)> {
        let tokens = tokenize_query(input);
        let mut groups: Vec<Vec<Term>> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();
        let mut pending_or = false;

        for tok in tokens {
            if !tok.quoted && (tok.text == "|" || tok.text == "OR") {
                pending_or = true;
                continue;
            }
            let terms = if tok.quoted {
                vec![Term::Text(tok.text)]
            } else {
                self.parse_single_token(&tok.text, &mut warnings)?
            };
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

        let spec = QuerySpec {
            groups,
            dir_scope: None,
            sort: SortOrder::default(),
            warnings: warnings.clone(),
        };
        Ok((spec, warnings))
    }

    /// Parse a user query string into a `QuerySpec`, resolving tag names/paths against
    /// this workspace's current tag forest. Warnings are stored on `QuerySpec::warnings`.
    pub fn parse_query(&self, input: &str) -> Result<QuerySpec> {
        self.parse_query_with_warnings(input).map(|(spec, _)| spec)
    }

    fn parse_single_token(&self, tok: &str, warnings: &mut Vec<String>) -> Result<Vec<Term>> {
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
            if exts.is_empty() {
                if !rest.trim().is_empty() {
                    warnings.push(format!("Invalid filter '{tok}'"));
                }
                return Ok(vec![]);
            }
            return Ok(vec![Term::NotExt(exts)]);
        }
        if let Some(rest) = strip_prefix_ci(tok, "ext:") {
            let exts = parse_ext_list(rest);
            if exts.is_empty() {
                if !rest.trim().is_empty() {
                    warnings.push(format!("Invalid filter '{tok}'"));
                }
                return Ok(vec![]);
            }
            return Ok(vec![Term::Ext(exts)]);
        }
        if let Some(rest) = strip_prefix_ci(tok, "size:") {
            let parsed = parse_range(rest, parse_byte_size).map(Term::Size);
            if parsed.is_none() && !is_incomplete_filter_value(rest) {
                warnings.push(format!("Invalid size filter '{tok}'"));
            }
            return Ok(parsed.into_iter().collect());
        }
        if let Some(rest) = strip_prefix_ci(tok, "date:")
            .or_else(|| strip_prefix_ci(tok, "modified:"))
            .or_else(|| strip_prefix_ci(tok, "mtime:"))
        {
            let parsed = parse_date_filter(rest).map(Term::ModifiedMs);
            if parsed.is_none() && !is_incomplete_filter_value(rest) {
                warnings.push(format!("Invalid date filter '{tok}'"));
            }
            return Ok(parsed.into_iter().collect());
        }
        if let Some(rest) = strip_prefix_ci(tok, "res:")
            .or_else(|| strip_prefix_ci(tok, "resolution:"))
            .or_else(|| strip_prefix_ci(tok, "dim:"))
        {
            let parsed = parse_resolution_filter(rest);
            if parsed.is_none() && !is_incomplete_filter_value(rest) {
                warnings.push(format!("Invalid resolution filter '{tok}'"));
            }
            return Ok(parsed.into_iter().collect());
        }
        if let Some(rest) = strip_prefix_ci(tok, "width:").or_else(|| strip_prefix_ci(tok, "w:")) {
            let parsed = parse_range(rest, parse_u32).map(|width| Term::ImageResolution {
                width,
                height: RangeFilter::any(),
            });
            if parsed.is_none() && !is_incomplete_filter_value(rest) {
                warnings.push(format!("Invalid width filter '{tok}'"));
            }
            return Ok(parsed.into_iter().collect());
        }
        if let Some(rest) = strip_prefix_ci(tok, "height:").or_else(|| strip_prefix_ci(tok, "h:")) {
            let parsed = parse_range(rest, parse_u32).map(|height| Term::ImageResolution {
                width: RangeFilter::any(),
                height,
            });
            if parsed.is_none() && !is_incomplete_filter_value(rest) {
                warnings.push(format!("Invalid height filter '{tok}'"));
            }
            return Ok(parsed.into_iter().collect());
        }
        for pfx in ["-orientation:", "-aspect:", "-ratio:", "-is:"] {
            if let Some(rest) = strip_prefix_ci(tok, pfx) {
                let parsed = parse_orientation(rest).map(Term::NotImageOrientation);
                if parsed.is_none() && !rest.trim().is_empty() {
                    warnings.push(format!("Invalid orientation filter '{tok}'"));
                }
                return Ok(parsed.into_iter().collect());
            }
        }
        for pfx in ["orientation:", "aspect:", "ratio:", "is:"] {
            if let Some(rest) = strip_prefix_ci(tok, pfx) {
                let parsed = parse_orientation(rest).map(Term::ImageOrientation);
                if parsed.is_none() && !rest.trim().is_empty() {
                    warnings.push(format!("Invalid orientation filter '{tok}'"));
                }
                return Ok(parsed.into_iter().collect());
            }
        }

        let (negated, direct, explicit_tag, rest) = if let Some(r) = tok
            .strip_prefix("-=#")
            .or_else(|| tok.strip_prefix("=-#"))
            .or_else(|| tok.strip_prefix("-#="))
        {
            (true, true, true, r)
        } else if let Some(r) = tok.strip_prefix("-=").or_else(|| tok.strip_prefix("=-")) {
            (true, true, false, r)
        } else if let Some(r) = tok.strip_prefix("-#") {
            (true, false, true, r)
        } else if let Some(r) = tok.strip_prefix("=#").or_else(|| tok.strip_prefix("#=")) {
            (false, true, true, r)
        } else if let Some(r) = tok.strip_prefix('-') {
            (true, false, false, r)
        } else if let Some(r) = tok.strip_prefix('=') {
            (false, true, false, r)
        } else if let Some(r) = tok.strip_prefix('#') {
            (false, false, true, r)
        } else {
            (false, false, false, tok)
        };

        if (negated || direct || explicit_tag) && !rest.is_empty() {
            return self.resolve_tag_term(rest, negated, direct, explicit_tag, warnings);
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

    fn resolve_tag_term(
        &self,
        raw: &str,
        negated: bool,
        direct: bool,
        explicit_tag: bool,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<Term>> {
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
            let prefix = tag_prefix_str(negated, direct, explicit_tag);
            if negated {
                warnings.push(format!("Unknown tag '{prefix}{raw}'"));
                return Ok(vec![Term::UnknownNegatedTag(raw.to_string())]);
            }
            if explicit_tag {
                warnings.push(format!("Unknown tag '{prefix}{raw}'"));
                return Ok(vec![Term::UnknownTag(raw.to_string())]);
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
    pub fn collect_unprobed_candidates<D: MediaDimsLookup + ?Sized>(
        &self,
        spec: &QuerySpec,
        disk_items: &[ScannedItem],
        meta_cache: &HashMap<String, (u64, i64)>,
        media_dims: &D,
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
                if e.kind != EntryKind::File {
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
        let mut consider = |rel: &str, kind: EntryKind, sz: Option<u64>, mt: Option<i64>| -> bool {
            let explicit = self
                .state
                .present_path_to_entry
                .get(rel)
                .map(|&eid| self.state.active_entry_tags(eid))
                .unwrap_or(&[]);
            if !cheap_groups.is_empty() {
                let rel_lower = rel.to_lowercase();
                if !eval_groups_in_mem(
                    &cheap_groups,
                    kind,
                    EntryStatus::Present,
                    &rel_lower,
                    explicit,
                    closure,
                    None,
                    None,
                    None,
                ) {
                    return false;
                }
            }
            let missing_meta = sz.is_none() || mt.is_none();
            let missing_dims = need_dims
                && kind == EntryKind::File
                && is_image(rel)
                && !has_valid_dims_entry(media_dims, rel, sz, mt);
            if missing_meta || missing_dims {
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
        let closure = self.tag_closure_ancestors();
        let scope = spec.dir_scope.as_ref();
        let need_dims = spec.needs_image_dims();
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
        let media_dims = self.load_media_dims_cache().unwrap_or_default();
        if spec.requires_managed() {
            return Ok(self.eval_query_output(spec, &[], &HashMap::new(), &media_dims));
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
        Ok(self.eval_query_output(spec, &disk_items, &meta_cache, &media_dims))
    }

    /// Convenience synchronous query used by tests and non-UI callers.
    pub fn query(&self, spec: &QuerySpec) -> Result<Vec<BrowseItem>> {
        self.query_output(spec).map(|o| o.items)
    }
}

fn tag_prefix_str(negated: bool, direct: bool, explicit_tag: bool) -> &'static str {
    match (negated, direct, explicit_tag) {
        (true, true, true) => "-=#",
        (true, true, false) => "-=",
        (true, false, true) => "-#",
        (true, false, false) => "-",
        (false, true, true) => "=#",
        (false, true, false) => "=",
        (false, false, true) => "#",
        (false, false, false) => "",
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

fn is_incomplete_filter_value(raw: &str) -> bool {
    let s = raw.trim();
    s.is_empty()
        || matches!(s, ">" | ">=" | "<" | "<=" | "=" | "..")
        || s.ends_with('-')
        || s.ends_with("..")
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

#[derive(Clone, Copy)]
enum ParsedRangeOp<'a> {
    Between(Option<&'a str>, Option<&'a str>),
    Gte(&'a str),
    Lte(&'a str),
    Gt(&'a str),
    Lt(&'a str),
    Eq(&'a str),
}

fn parse_range_op(raw: &str) -> Option<ParsedRangeOp<'_>> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some((a, b)) = s.split_once("..") {
        let min = (!a.trim().is_empty()).then_some(a);
        let max = (!b.trim().is_empty()).then_some(b);
        return if min.is_none() && max.is_none() {
            None
        } else {
            Some(ParsedRangeOp::Between(min, max))
        };
    }
    if let Some(rest) = s.strip_prefix(">=") {
        return Some(ParsedRangeOp::Gte(rest));
    }
    if let Some(rest) = s.strip_prefix("<=") {
        return Some(ParsedRangeOp::Lte(rest));
    }
    if let Some(rest) = s.strip_prefix('>') {
        return Some(ParsedRangeOp::Gt(rest));
    }
    if let Some(rest) = s.strip_prefix('<') {
        return Some(ParsedRangeOp::Lt(rest));
    }
    Some(ParsedRangeOp::Eq(s.strip_prefix('=').unwrap_or(s)))
}

fn range_from_op<T: Ord + Copy>(
    op: ParsedRangeOp<'_>,
    parse_bounds: impl Fn(&str) -> Option<(T, T)>,
) -> Option<RangeFilter<T>> {
    match op {
        ParsedRangeOp::Between(a, b) => {
            let min = match a {
                Some(s) => Some((parse_bounds(s)?.0, true)),
                None => None,
            };
            let max = match b {
                Some(s) => Some((parse_bounds(s)?.1, true)),
                None => None,
            };
            Some(RangeFilter { min, max })
        }
        ParsedRangeOp::Gte(r) => Some(RangeFilter {
            min: Some((parse_bounds(r)?.0, true)),
            max: None,
        }),
        ParsedRangeOp::Lte(r) => Some(RangeFilter {
            min: None,
            max: Some((parse_bounds(r)?.1, true)),
        }),
        ParsedRangeOp::Gt(r) => Some(RangeFilter {
            min: Some((parse_bounds(r)?.1, false)),
            max: None,
        }),
        ParsedRangeOp::Lt(r) => Some(RangeFilter {
            min: None,
            max: Some((parse_bounds(r)?.0, false)),
        }),
        ParsedRangeOp::Eq(r) => {
            let (lo, hi) = parse_bounds(r)?;
            Some(RangeFilter {
                min: Some((lo, true)),
                max: Some((hi, true)),
            })
        }
    }
}

fn parse_range<T: Ord + Copy>(
    raw: &str,
    parse_val: impl Fn(&str) -> Option<T>,
) -> Option<RangeFilter<T>> {
    let op = parse_range_op(raw)?;
    range_from_op(op, |s| parse_val(s).map(|v| (v, v)))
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

    let op = parse_range_op(s)?;
    let width = range_from_op(op, |x| parse_wxh(x).map(|(w, _)| (w, w)))?;
    let height = range_from_op(op, |x| parse_wxh(x).map(|(_, h)| (h, h)))?;
    Some(Term::ImageResolution { width, height })
}

const MS_PER_HOUR: i64 = 3_600_000;
const MS_PER_DAY: i64 = 86_400_000;

fn local_day_range_ms(
    start_date: jiff::civil::Date,
    end_date_exclusive: jiff::civil::Date,
    tz: &jiff::tz::TimeZone,
) -> Option<(i64, i64)> {
    let start_ms = start_date
        .to_zoned_datetime(tz.clone())
        .ok()?
        .timestamp()
        .as_millisecond();
    let end_ms = end_date_exclusive
        .to_zoned_datetime(tz.clone())
        .ok()?
        .timestamp()
        .as_millisecond()
        .saturating_sub(1);
    Some((start_ms, end_ms))
}

/// Parse `today`, `yesterday`, `YYYY`, `YYYY-MM`, or `YYYY-MM-DD` in the given timezone
/// into inclusive `(start_ms, end_ms)` epoch milliseconds (exact across DST transitions).
pub(crate) fn parse_date_bounds_in_tz(
    raw: &str,
    now_ms: i64,
    tz: &jiff::tz::TimeZone,
) -> Option<(i64, i64)> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("today") {
        let today = jiff::Timestamp::from_millisecond(now_ms)
            .ok()?
            .to_zoned_datetime(tz.clone())
            .date();
        return local_day_range_ms(today, today.tomorrow().ok()?, tz);
    }
    if s.eq_ignore_ascii_case("yesterday") {
        let today = jiff::Timestamp::from_millisecond(now_ms)
            .ok()?
            .to_zoned_datetime(tz.clone())
            .date();
        let yday = today.yesterday().ok()?;
        return local_day_range_ms(yday, today, tz);
    }
    let parts: Vec<&str> = s.split('-').collect();
    match parts.as_slice() {
        [ys] if ys.len() == 4 => {
            let y: i16 = ys.parse().ok()?;
            let start = jiff::civil::Date::new(y, 1, 1).ok()?;
            let end_excl = jiff::civil::Date::new(y.checked_add(1)?, 1, 1).ok()?;
            local_day_range_ms(start, end_excl, tz)
        }
        [ys, ms] if ys.len() == 4 && ms.len() == 2 => {
            let y: i16 = ys.parse().ok()?;
            let m: i8 = ms.parse().ok()?;
            let start = jiff::civil::Date::new(y, m, 1).ok()?;
            let (ny, nm) = if m == 12 {
                (y.checked_add(1)?, 1)
            } else {
                (y, m + 1)
            };
            let end_excl = jiff::civil::Date::new(ny, nm, 1).ok()?;
            local_day_range_ms(start, end_excl, tz)
        }
        [ys, ms, ds] if ys.len() == 4 && ms.len() == 2 && ds.len() == 2 => {
            let y: i16 = ys.parse().ok()?;
            let m: i8 = ms.parse().ok()?;
            let d: i8 = ds.parse().ok()?;
            let start = jiff::civil::Date::new(y, m, d).ok()?;
            let end_excl = start.tomorrow().ok()?;
            local_day_range_ms(start, end_excl, tz)
        }
        _ => None,
    }
}

/// Parse `today`, `yesterday`, `YYYY`, `YYYY-MM`, or `YYYY-MM-DD` in the system local timezone
/// into inclusive `(start_ms, end_ms)`.
fn parse_date_bounds(raw: &str) -> Option<(i64, i64)> {
    let tz = jiff::tz::TimeZone::system();
    parse_date_bounds_in_tz(raw, current_now_ms(), &tz)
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
    let op = parse_range_op(s)?;
    range_from_op(op, parse_date_bounds)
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

        let t_2024 = parse_date_bounds("2024-06-15").unwrap().0 + 1000;
        let t_2025 = parse_date_bounds("2025-03-20").unwrap().0 + 1000;

        let mut meta_cache = HashMap::new();
        meta_cache.insert("wide.png".into(), (2 * 1024 * 1024, t_2025));
        meta_cache.insert("tall.jxl".into(), (500 * 1024, t_2024));
        meta_cache.insert("sq.webp".into(), (1024, t_2025));
        meta_cache.insert("notes.md".into(), (128, t_2024));

        ws.upsert_media_dims(&[
            (
                "wide.png".into(),
                2 * 1024 * 1024,
                t_2025,
                Some((3840, 2160)),
            ),
            ("tall.jxl".into(), 500 * 1024, t_2024, Some((1080, 1920))),
            ("sq.webp".into(), 1024, t_2025, Some((800, 800))),
        ])
        .unwrap();
        let media = ws.load_media_dims_cache().unwrap();

        let paths =
            |q: &str, mc: &HashMap<String, (u64, i64)>, md: &MediaDimsCache| -> Vec<String> {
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
        assert_eq!(paths("is:portrait", &meta_cache, &media), vec!["tall.jxl"]);
        assert_eq!(paths("aspect:square", &meta_cache, &media), vec!["sq.webp"]);
        assert_eq!(
            paths(
                "-orientation:landscape ext:png,jxl,webp",
                &meta_cache,
                &media
            ),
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

    #[test]
    fn query_unknown_negated_tag_warns_and_is_consistent() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.wav"), b"a").unwrap();
        std::fs::write(root.join("b.wav"), b"b").unwrap();

        let mut ws = Workspace::init_and_open(root).unwrap();
        let drums = ws.ensure_tag_path("drums").unwrap();
        ws.tag_path("a.wav", EntryKind::File, drums).unwrap();

        let (spec_alone, warns_alone) = ws.parse_query_with_warnings("-nonexistent").unwrap();
        assert_eq!(warns_alone, vec!["Unknown tag '-nonexistent'"]);
        assert_eq!(spec_alone.warnings, warns_alone);
        assert_eq!(
            spec_alone.groups,
            vec![vec![Term::UnknownNegatedTag("nonexistent".into())]]
        );
        let out_alone = ws.query_output(&spec_alone).unwrap();
        assert_eq!(out_alone.total_matched, 2);
        assert!(!out_alone.truncated);
        assert_eq!(out_alone.warnings, warns_alone);

        let (spec_and, warns_and) = ws.parse_query_with_warnings("drums -=missing_tag").unwrap();
        assert_eq!(warns_and, vec!["Unknown tag '-=missing_tag'"]);
        let out_and = ws.query_output(&spec_and).unwrap();
        let paths_and: Vec<String> = out_and.items.into_iter().map(|r| r.rel_path).collect();
        assert_eq!(paths_and, vec!["a.wav"]);
        assert_eq!(out_and.warnings, warns_and);

        let (spec_or, warns_or) = ws
            .parse_query_with_warnings("drums | -nonexistent")
            .unwrap();
        assert_eq!(warns_or, vec!["Unknown tag '-nonexistent'"]);
        let out_or = ws.query_output(&spec_or).unwrap();
        assert_eq!(out_or.total_matched, 2);

        // Malformed structured filters surface warnings; incomplete ones do not.
        let (_, w_bad) = ws
            .parse_query_with_warnings("size:abc res:nope orientation:diag")
            .unwrap();
        assert_eq!(w_bad.len(), 3);
        let (_, w_inc) = ws
            .parse_query_with_warnings("ext: size:> date:2025- res:")
            .unwrap();
        assert!(w_inc.is_empty());
    }

    #[test]
    fn query_output_reports_truncation_metadata() {
        let dir = tempdir().unwrap();
        let ws = Workspace::init_and_open(dir.path()).unwrap();
        let total = MAX_QUERY_RESULTS + 5;
        let disk_items: Vec<ScannedItem> = (0..total)
            .map(|i| ScannedItem {
                rel_path: format!("f_{i:05}.bin"),
                kind: EntryKind::File,
                ino: None,
            })
            .collect();

        let spec = ws.parse_query("").unwrap();
        let out = ws.eval_query_output(&spec, &disk_items, &HashMap::new(), &MediaDimsCache::new());
        assert!(out.truncated);
        assert_eq!(out.total_matched, total);
        assert_eq!(out.items.len(), MAX_QUERY_RESULTS);
        assert!(out.warnings.is_empty());
    }

    #[test]
    fn query_or_keyword_and_explicit_hash_tag_prefixes() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("drums")).unwrap();
        std::fs::write(root.join("drums/misc.wav"), b"m").unwrap();
        std::fs::write(root.join("drums/kick.wav"), b"k").unwrap();
        std::fs::write(root.join("synth.wav"), b"s").unwrap();
        std::fs::write(root.join("catalog.pdf"), b"c").unwrap();
        std::fs::write(root.join("order_OR_log.txt"), b"o").unwrap();
        std::fs::write(root.join("wip.wav"), b"w").unwrap();

        let mut ws = Workspace::init_and_open(root).unwrap();
        let drums = ws.ensure_tag_path("drums").unwrap();
        let kick = ws.ensure_tag_path("drums/kick").unwrap();
        let synth = ws.ensure_tag_path("synth").unwrap();
        let cat = ws.ensure_tag_path("cat").unwrap();

        ws.tag_path("drums/misc.wav", EntryKind::File, drums)
            .unwrap();
        ws.tag_path("drums/kick.wav", EntryKind::File, kick)
            .unwrap();
        ws.tag_path("synth.wav", EntryKind::File, synth).unwrap();
        ws.tag_path("wip.wav", EntryKind::File, cat).unwrap();

        let paths = |q: &str| -> Vec<String> {
            let spec = ws.parse_query(q).unwrap();
            ws.query(&spec)
                .unwrap()
                .into_iter()
                .map(|r| r.rel_path)
                .collect()
        };

        // OR keyword behaves identically to `|` when unquoted and uppercase.
        assert_eq!(
            paths("drums OR synth"),
            vec!["drums/kick.wav", "drums/misc.wav", "synth.wav"]
        );
        assert_eq!(paths("drums/kick OR synth"), paths("drums/kick | synth"));
        assert_eq!(
            paths("drums OR synth -kick"),
            vec!["drums/misc.wav", "synth.wav"]
        );
        // Normal words containing "or" / "OR" are unaffected.
        assert_eq!(paths("order"), vec!["order_OR_log.txt"]);
        assert_eq!(paths("order_OR_log"), vec!["order_OR_log.txt"]);
        // Lowercase `or` is not treated as the disjunction operator.
        assert_eq!(paths("drums or synth"), Vec::<String>::new());
        // Quoted `"OR"` forces literal filename substring search.
        assert_eq!(paths("\"OR\""), vec!["order_OR_log.txt"]);
        assert_eq!(
            paths("synth OR \"OR\""),
            vec!["order_OR_log.txt", "synth.wav"]
        );
        // Quoted `"cat"` forces filename substring search even though tag `cat` exists.
        assert_eq!(paths("cat"), vec!["wip.wav"]);
        assert_eq!(paths("\"cat\""), vec!["catalog.pdf"]);

        // Explicit `#tag`, `=#tag`, `#=tag`, `-#tag`, `-=#tag`, `=-#tag`, `-#=tag`.
        assert_eq!(paths("#cat"), vec!["wip.wav"]);
        assert_eq!(paths("#drums"), vec!["drums/kick.wav", "drums/misc.wav"]);
        assert_eq!(paths("=#drums"), vec!["drums/misc.wav"]);
        assert_eq!(paths("#=drums"), vec!["drums/misc.wav"]);
        assert_eq!(paths("#drums -#kick"), vec!["drums/misc.wav"]);
        assert_eq!(paths("#drums -=#drums"), vec!["drums/kick.wav"]);
        assert_eq!(paths("#drums =-#drums"), vec!["drums/kick.wav"]);
        assert_eq!(paths("#drums -#=drums"), vec!["drums/kick.wav"]);
        assert_eq!(
            paths("#drums OR #synth"),
            vec!["drums/kick.wav", "drums/misc.wav", "synth.wav"]
        );
        assert_eq!(paths("#drums/kick"), vec!["drums/kick.wav"]);

        // Unknown explicit positive `#tag` warns and matches nothing (never falls back to text).
        let (spec_unk, warns_unk) = ws.parse_query_with_warnings("#catalog").unwrap();
        assert_eq!(warns_unk, vec!["Unknown tag '#catalog'"]);
        assert_eq!(
            spec_unk.groups,
            vec![vec![Term::UnknownTag("catalog".into())]]
        );
        assert!(ws.query(&spec_unk).unwrap().is_empty());

        // In OR with a valid tag, unknown `#tag` yields the valid tag results.
        let (spec_or_unk, warns_or_unk) = ws.parse_query_with_warnings("#synth OR #nope").unwrap();
        assert_eq!(warns_or_unk, vec!["Unknown tag '#nope'"]);
        let or_unk_paths: Vec<String> = ws
            .query(&spec_or_unk)
            .unwrap()
            .into_iter()
            .map(|r| r.rel_path)
            .collect();
        assert_eq!(or_unk_paths, vec!["synth.wav"]);

        // Unknown negated `-#tag` / `-=#tag` warn with the exact prefix and preserve matches.
        let (spec_neg_unk, warns_neg_unk) = ws.parse_query_with_warnings("#synth -#nope").unwrap();
        assert_eq!(warns_neg_unk, vec!["Unknown tag '-#nope'"]);
        let neg_unk_paths: Vec<String> = ws
            .query(&spec_neg_unk)
            .unwrap()
            .into_iter()
            .map(|r| r.rel_path)
            .collect();
        assert_eq!(neg_unk_paths, vec!["synth.wav"]);

        let (_, warns_neg_dir_unk) = ws.parse_query_with_warnings("-=#nope").unwrap();
        assert_eq!(warns_neg_dir_unk, vec!["Unknown tag '-=#nope'"]);
    }

    #[test]
    fn date_bounds_respect_non_utc_timezones_and_dst() {
        // Invalid leap day still rejected.
        assert!(parse_date_bounds("2025-02-29").is_none());

        // UTC+8 (fixed +08:00): 2025-06-15 17:00:00Z is already 2025-06-16 01:00:00+08:00.
        let tz_plus8 = jiff::tz::TimeZone::fixed(jiff::tz::offset(8));
        let now_utc: jiff::Timestamp = "2025-06-15T17:00:00Z".parse().unwrap();
        let (today_start, today_end) =
            parse_date_bounds_in_tz("today", now_utc.as_millisecond(), &tz_plus8).unwrap();
        let expected_start: jiff::Timestamp = "2025-06-15T16:00:00Z".parse().unwrap();
        let expected_end: jiff::Timestamp = "2025-06-16T15:59:59.999Z".parse().unwrap();
        assert_eq!(today_start, expected_start.as_millisecond());
        assert_eq!(today_end, expected_end.as_millisecond());

        let (yday_start, yday_end) =
            parse_date_bounds_in_tz("yesterday", now_utc.as_millisecond(), &tz_plus8).unwrap();
        let exp_yday_start: jiff::Timestamp = "2025-06-14T16:00:00Z".parse().unwrap();
        let exp_yday_end: jiff::Timestamp = "2025-06-15T15:59:59.999Z".parse().unwrap();
        assert_eq!(yday_start, exp_yday_start.as_millisecond());
        assert_eq!(yday_end, exp_yday_end.as_millisecond());

        // UTC-7 (fixed -07:00): 2025-06-16 02:00:00Z is still 2025-06-15 19:00:00-07:00.
        let tz_minus7 = jiff::tz::TimeZone::fixed(jiff::tz::offset(-7));
        let now_utc2: jiff::Timestamp = "2025-06-16T02:00:00Z".parse().unwrap();
        let (t2_start, t2_end) =
            parse_date_bounds_in_tz("today", now_utc2.as_millisecond(), &tz_minus7).unwrap();
        let exp2_start: jiff::Timestamp = "2025-06-15T07:00:00Z".parse().unwrap();
        let exp2_end: jiff::Timestamp = "2025-06-16T06:59:59.999Z".parse().unwrap();
        assert_eq!(t2_start, exp2_start.as_millisecond());
        assert_eq!(t2_end, exp2_end.as_millisecond());

        // DST spring-forward day in America/New_York (2025-03-09 has 23 hours).
        if let Ok(ny_tz) = jiff::tz::TimeZone::get("America/New_York") {
            let (s, e) = parse_date_bounds_in_tz("2025-03-09", 0, &ny_tz).unwrap();
            assert_eq!(e - s + 1, 23 * MS_PER_HOUR);
            // Fall-back day (2025-11-02 has 25 hours).
            let (s2, e2) = parse_date_bounds_in_tz("2025-11-02", 0, &ny_tz).unwrap();
            assert_eq!(e2 - s2 + 1, 25 * MS_PER_HOUR);
        }
    }

    #[test]
    fn collect_unprobed_candidates_streams_lazily_and_stops_at_max_batch() {
        let dir = tempdir().unwrap();
        let ws = Workspace::init_and_open(dir.path()).unwrap();
        let disk_items: Vec<ScannedItem> = (0..500)
            .map(|i| ScannedItem {
                rel_path: if i % 2 == 0 {
                    format!("img/photo_{i:04}.png")
                } else {
                    format!("other/doc_{i:04}.txt")
                },
                kind: EntryKind::File,
                ino: None,
            })
            .collect();

        let mut meta_cache = HashMap::new();
        meta_cache.insert("img/photo_0000.png".to_string(), (100, 1000));
        let mut dims_cache = MediaDimsCache::new();
        dims_cache.insert(
            "img/photo_0000.png".to_string(),
            (100, 1000, Some((1920, 1080))),
        );

        // `res:4k` needs image dims + meta; `photo_0000.png` is already cached, so batch starts at `0002`.
        let spec = ws.parse_query("ext:png res:4k").unwrap();
        let batch = ws.collect_unprobed_candidates(
            &spec,
            &disk_items,
            &meta_cache,
            &dims_cache,
            |p| p.ends_with(".png"),
            5,
        );
        assert_eq!(
            batch,
            vec![
                "img/photo_0002.png",
                "img/photo_0004.png",
                "img/photo_0006.png",
                "img/photo_0008.png",
                "img/photo_0010.png",
            ]
        );
    }
}
