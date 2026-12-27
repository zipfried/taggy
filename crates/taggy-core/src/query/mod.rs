use crate::db::MediaMetaCache;
use crate::domain::{EntryKind, EntryStatus};
use crate::id::TagId;
use crate::workspace::{BrowseItem, MediaDimsCache};

mod eval;
mod parse;
mod probe;

pub use eval::{eval_expr_in_mem, eval_groups_in_mem, matches_dir_scope};
#[cfg(test)]
pub(crate) use parse::parse_date_bounds_in_tz;

/// Cached `(size, mtime_ms, optional (width, height))` for a media file.
pub type MediaDimsEntry = (u64, i64, Option<(u32, u32)>);

/// Cached `(size, mtime_ms, optional duration_ms)` for a video file.
pub type MediaDurationEntry = (u64, i64, Option<u64>);

/// Abstraction over cached image dimensions (and optional video duration) so callers can pass
/// either a legacy `MediaDimsCache` or a unified `MediaMetaCache` without duplicate maps.
pub trait MediaDimsLookup {
    fn get_dims_entry(&self, rel_path: &str) -> Option<MediaDimsEntry>;

    fn get_duration_entry(&self, _rel_path: &str) -> Option<MediaDurationEntry> {
        None
    }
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

    fn get_duration_entry(&self, rel_path: &str) -> Option<MediaDurationEntry> {
        let m = self.get(rel_path)?;
        Some((m.size, m.mtime_ms, m.duration_ms))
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
    SizeAsc,
    SizeDesc,
    ModifiedAsc,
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
    /// Match video duration in milliseconds, e.g. `dur:<30s`, `dur:500ms..10s`, `dur:01:30`.
    Duration(RangeFilter<u64>),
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
    /// Case-insensitive substring match against normalized `rel_path` (`path:sub/dir`).
    Path(String),
    /// Match entries whose parent directory path equals/contains the given segment/prefix (`dir:kicks`).
    Dir(String),
    /// Case-insensitive substring match against basename only (`name:kick`).
    Name(String),
    /// Match count of explicit tags on an entry (`tags:0`, `tags:>=2`, `tags:1..3`, `tagged`).
    TagCount(RangeFilter<usize>),
    /// Match present managed files sharing a non-empty `content_hash` with another present file.
    Duplicate,
}

impl Term {
    pub fn needs_meta(&self) -> bool {
        matches!(
            self,
            Term::Size(_)
                | Term::ModifiedMs(_)
                | Term::Duration(_)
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

    pub fn needs_duration(&self) -> bool {
        matches!(self, Term::Duration(_))
    }

    pub fn needs_duplicates(&self) -> bool {
        matches!(self, Term::Duplicate)
    }
}

/// Recursive boolean query AST supporting grouping, `OR`, and uniform `-` negation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryExpr {
    And(Vec<QueryExpr>),
    Or(Vec<QueryExpr>),
    Not(Box<QueryExpr>),
    Term(Term),
}

impl QueryExpr {
    pub fn needs_meta(&self) -> bool {
        match self {
            QueryExpr::Term(t) => t.needs_meta(),
            QueryExpr::Not(inner) => inner.needs_meta(),
            QueryExpr::And(es) | QueryExpr::Or(es) => es.iter().any(QueryExpr::needs_meta),
        }
    }

    pub fn needs_image_dims(&self) -> bool {
        match self {
            QueryExpr::Term(t) => t.needs_image_dims(),
            QueryExpr::Not(inner) => inner.needs_image_dims(),
            QueryExpr::And(es) | QueryExpr::Or(es) => es.iter().any(QueryExpr::needs_image_dims),
        }
    }

    pub fn needs_duration(&self) -> bool {
        match self {
            QueryExpr::Term(t) => t.needs_duration(),
            QueryExpr::Not(inner) => inner.needs_duration(),
            QueryExpr::And(es) | QueryExpr::Or(es) => es.iter().any(QueryExpr::needs_duration),
        }
    }

    pub fn needs_duplicates(&self) -> bool {
        match self {
            QueryExpr::Term(t) => t.needs_duplicates(),
            QueryExpr::Not(inner) => inner.needs_duplicates(),
            QueryExpr::And(es) | QueryExpr::Or(es) => es.iter().any(QueryExpr::needs_duplicates),
        }
    }

    pub fn requires_managed(&self) -> bool {
        self.requires_managed_inner(false)
    }

    fn requires_managed_inner(&self, negated: bool) -> bool {
        match (self, negated) {
            (QueryExpr::Not(inner), neg) => inner.requires_managed_inner(!neg),
            (QueryExpr::Term(t), false) => match t {
                Term::TagSubtree(_)
                | Term::TagDirect(_)
                | Term::Status(EntryStatus::Missing)
                | Term::UnknownTag(_)
                | Term::Duplicate => true,
                Term::TagCount(r) => !r.matches(0),
                _ => false,
            },
            (QueryExpr::Term(t), true) => match t {
                Term::Untagged
                | Term::Status(EntryStatus::Present)
                | Term::NotTagSubtree(_)
                | Term::NotTagDirect(_)
                | Term::UnknownNegatedTag(_) => true,
                Term::TagCount(r) => r.matches(0),
                _ => false,
            },
            (QueryExpr::And(es), false) | (QueryExpr::Or(es), true) => {
                es.iter().any(|e| e.requires_managed_inner(negated))
            }
            (QueryExpr::Or(es), false) | (QueryExpr::And(es), true) => {
                !es.is_empty() && es.iter().all(|e| e.requires_managed_inner(negated))
            }
        }
    }

    pub fn can_match_missing(&self) -> bool {
        !self.forbids_missing_inner(false)
    }

    fn forbids_missing_inner(&self, negated: bool) -> bool {
        match (self, negated) {
            (QueryExpr::Not(inner), neg) => inner.forbids_missing_inner(!neg),
            (QueryExpr::Term(t), false) => {
                matches!(t, Term::Status(EntryStatus::Present) | Term::Duplicate)
            }
            (QueryExpr::Term(t), true) => matches!(t, Term::Status(EntryStatus::Missing)),
            (QueryExpr::And(es), false) | (QueryExpr::Or(es), true) => {
                es.iter().any(|e| e.forbids_missing_inner(negated))
            }
            (QueryExpr::Or(es), false) | (QueryExpr::And(es), true) => {
                !es.is_empty() && es.iter().all(|e| e.forbids_missing_inner(negated))
            }
        }
    }

    /// Soundly relax metadata-dependent subexpressions so non-matching disk items can be
    /// skipped before stat/image/video probing.
    pub(super) fn strip_meta_for_prefilter(&self) -> Option<QueryExpr> {
        match self {
            QueryExpr::Term(t) => (!t.needs_meta()).then(|| self.clone()),
            QueryExpr::Not(inner) => (!inner.needs_meta()).then(|| self.clone()),
            QueryExpr::And(es) => {
                let kept: Vec<QueryExpr> = es
                    .iter()
                    .filter_map(Self::strip_meta_for_prefilter)
                    .collect();
                match kept.len() {
                    0 => None,
                    1 => kept.into_iter().next(),
                    _ => Some(QueryExpr::And(kept)),
                }
            }
            QueryExpr::Or(es) => {
                if es.iter().any(QueryExpr::needs_meta) {
                    None
                } else {
                    Some(self.clone())
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct QuerySpec {
    /// Conjunction (AND) of disjunctions (OR). Kept for direct programmatic filters and simple queries.
    pub groups: Vec<Vec<Term>>,
    /// Optional recursive boolean AST (ANDed with `groups` when both are present).
    pub expr: Option<QueryExpr>,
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
            || self.expr.as_ref().is_some_and(QueryExpr::needs_meta)
    }

    pub fn needs_image_dims(&self) -> bool {
        self.groups.iter().flatten().any(Term::needs_image_dims)
            || self.expr.as_ref().is_some_and(QueryExpr::needs_image_dims)
    }

    pub fn needs_duration(&self) -> bool {
        self.groups.iter().flatten().any(Term::needs_duration)
            || self.expr.as_ref().is_some_and(QueryExpr::needs_duration)
    }

    pub fn needs_duplicates(&self) -> bool {
        self.groups.iter().flatten().any(Term::needs_duplicates)
            || self.expr.as_ref().is_some_and(QueryExpr::needs_duplicates)
    }

    /// True if every matching item must be a managed entry in `DomainState`.
    pub fn requires_managed(&self) -> bool {
        self.expr.as_ref().is_some_and(QueryExpr::requires_managed)
            || self.groups.iter().any(|g| {
                !g.is_empty()
                    && g.iter().all(|t| match t {
                        Term::TagSubtree(_)
                        | Term::TagDirect(_)
                        | Term::Status(EntryStatus::Missing)
                        | Term::UnknownTag(_)
                        | Term::Duplicate => true,
                        Term::TagCount(r) => !r.matches(0),
                        _ => false,
                    })
            })
    }

    /// True if the query does not explicitly restrict to `status:present`.
    pub fn can_match_missing(&self) -> bool {
        self.expr.as_ref().is_none_or(QueryExpr::can_match_missing)
            && self.groups.iter().all(|g| {
                g.is_empty()
                    || g.iter()
                        .any(|t| !matches!(t, Term::Status(EntryStatus::Present) | Term::Duplicate))
            })
    }
}

#[cfg(test)]
mod tests;
