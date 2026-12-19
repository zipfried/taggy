use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::types::Value;

use crate::error::Result;
use crate::id::{EntryId, TagId};
use crate::oplog::{EntryKind, EntryStatus};
use crate::workspace::{EntryRecord, Workspace, path_prefix_bounds};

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
    /// Filename/path text search (via FTS5).
    Text(String),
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

        // Structured filters (`ext:`, `size:`, `date:`, `res:`, `width:`, `height:`, `orientation:`).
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

        // Plain token: try resolving as a tag path / leaf name first; fallback to FTS text.
        if let Some(tid) = self.resolve_tag_or_none(tok)? {
            return Ok(vec![Term::TagSubtree(tid)]);
        }
        let by_leaf = self.find_tags_by_leaf_name(tok)?;
        if !by_leaf.is_empty() {
            return Ok(by_leaf.into_iter().map(Term::TagSubtree).collect());
        }
        Ok(vec![Term::Text(tok.to_string())])
    }

    fn resolve_tag_term(&self, raw: &str, negated: bool, direct: bool) -> Result<Vec<Term>> {
        let ids: Vec<TagId> = if raw.contains('/') {
            self.resolve_tag_or_none(raw)?.into_iter().collect()
        } else {
            let leaves = self.find_tags_by_leaf_name(raw)?;
            if leaves.is_empty() {
                self.resolve_tag_or_none(raw)?.into_iter().collect()
            } else {
                leaves
            }
        };
        if ids.is_empty() {
            // Unresolved tag: if negated, no-op (matches nothing to exclude); else matches no entries.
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
        // Reject invalid characters before hitting resolve_tag_path.
        if trimmed.contains('\0')
            || trimmed
                .split('/')
                .any(|s| s.is_empty() || s.starts_with('=') || s.starts_with('-'))
        {
            return Ok(None);
        }
        self.resolve_tag_path(trimmed)
    }

    /// Execute a `QuerySpec` against local SQLite and return matching entries with explicit tags.
    pub fn query(&self, spec: &QuerySpec) -> Result<Vec<EntryRecord>> {
        let mut where_clauses: Vec<String> = Vec::new();
        let mut bind: Vec<Value> = Vec::new();

        let needs_media_join = spec.groups.iter().flatten().any(|t| {
            matches!(
                t,
                Term::ImageResolution { .. }
                    | Term::ImageOrientation(_)
                    | Term::NotImageOrientation(_)
            )
        });

        if let Some(scope) = &spec.dir_scope {
            let dir = scope.rel_path.trim_matches('/');
            if !dir.is_empty() {
                let (lo, hi) = path_prefix_bounds(dir);
                bind.push(Value::Text(lo));
                let p1 = bind.len();
                bind.push(Value::Text(hi));
                let p2 = bind.len();
                if scope.recursive {
                    where_clauses.push(format!("(e.rel_path >= ?{p1} AND e.rel_path < ?{p2})"));
                } else {
                    where_clauses.push(format!(
                        "(e.rel_path >= ?{p1} AND e.rel_path < ?{p2} AND instr(substr(e.rel_path, length(?{p1}) + 1), '/') = 0)"
                    ));
                }
            } else if !scope.recursive {
                where_clauses.push("instr(e.rel_path, '/') = 0".into());
            }
        }

        for group in &spec.groups {
            if group.is_empty() {
                continue;
            }
            let mut or_parts: Vec<String> = Vec::new();
            for term in group {
                let clause = match term {
                    Term::TagSubtree(tid) => {
                        bind.push(Value::Text(tid.to_string()));
                        let p = bind.len();
                        format!(
                            "EXISTS (
                                SELECT 1 FROM entry_tags et
                                JOIN tag_closure tc ON tc.descendant_id = et.tag_id
                                WHERE et.entry_id = e.id AND tc.ancestor_id = ?{p}
                            )"
                        )
                    }
                    Term::TagDirect(tid) => {
                        bind.push(Value::Text(tid.to_string()));
                        let p = bind.len();
                        format!(
                            "EXISTS (
                                SELECT 1 FROM entry_tags et
                                WHERE et.entry_id = e.id AND et.tag_id = ?{p}
                            )"
                        )
                    }
                    Term::NotTagSubtree(tid) => {
                        bind.push(Value::Text(tid.to_string()));
                        let p = bind.len();
                        format!(
                            "NOT EXISTS (
                                SELECT 1 FROM entry_tags et
                                JOIN tag_closure tc ON tc.descendant_id = et.tag_id
                                WHERE et.entry_id = e.id AND tc.ancestor_id = ?{p}
                            )"
                        )
                    }
                    Term::NotTagDirect(tid) => {
                        bind.push(Value::Text(tid.to_string()));
                        let p = bind.len();
                        format!(
                            "NOT EXISTS (
                                SELECT 1 FROM entry_tags et
                                WHERE et.entry_id = e.id AND et.tag_id = ?{p}
                            )"
                        )
                    }
                    Term::Kind(k) => {
                        bind.push(Value::Text(k.as_str().into()));
                        format!("e.kind = ?{}", bind.len())
                    }
                    Term::Untagged => {
                        "NOT EXISTS (SELECT 1 FROM entry_tags et WHERE et.entry_id = e.id)".into()
                    }
                    Term::Status(s) => {
                        bind.push(Value::Text(s.as_str().into()));
                        format!("e.status = ?{}", bind.len())
                    }
                    Term::Ext(exts) => {
                        let conds = build_ext_sql(exts, &mut bind);
                        format!("(e.kind = 'file' AND ({conds}))")
                    }
                    Term::NotExt(exts) => {
                        let conds = build_ext_sql(exts, &mut bind);
                        format!("NOT (e.kind = 'file' AND ({conds}))")
                    }
                    Term::Size(range) => {
                        let mut parts = vec!["e.kind = 'file'".to_string(), "e.size IS NOT NULL".to_string()];
                        push_range_sql("e.size", range.min.map(|(v, i)| (v as i64, i)), range.max.map(|(v, i)| (v as i64, i)), &mut parts, &mut bind);
                        format!("({})", parts.join(" AND "))
                    }
                    Term::ModifiedMs(range) => {
                        let mut parts = vec!["e.mtime_ms IS NOT NULL".to_string()];
                        push_range_sql("e.mtime_ms", range.min, range.max, &mut parts, &mut bind);
                        format!("({})", parts.join(" AND "))
                    }
                    Term::ImageResolution { width, height } => {
                        let mut parts = vec![
                            "e.kind = 'file'".to_string(),
                            "m.width IS NOT NULL".to_string(),
                            "m.height IS NOT NULL".to_string(),
                        ];
                        push_range_sql(
                            "m.width",
                            width.min.map(|(v, i)| (v as i64, i)),
                            width.max.map(|(v, i)| (v as i64, i)),
                            &mut parts,
                            &mut bind,
                        );
                        push_range_sql(
                            "m.height",
                            height.min.map(|(v, i)| (v as i64, i)),
                            height.max.map(|(v, i)| (v as i64, i)),
                            &mut parts,
                            &mut bind,
                        );
                        format!("({})", parts.join(" AND "))
                    }
                    Term::ImageOrientation(ori) => {
                        let cmp = orientation_sql(*ori);
                        format!("(e.kind = 'file' AND m.width > 0 AND m.height > 0 AND {cmp})")
                    }
                    Term::NotImageOrientation(ori) => {
                        let cmp = orientation_sql(*ori);
                        format!("NOT (e.kind = 'file' AND m.width > 0 AND m.height > 0 AND {cmp})")
                    }
                    Term::Text(t) => {
                        let escaped = escape_like_pattern(t);
                        let pat = format!("%{escaped}%");
                        let fts = escape_fts_prefix(t);
                        bind.push(Value::Text(fts));
                        let p_fts = bind.len();
                        bind.push(Value::Text(pat));
                        let p_like = bind.len();
                        format!(
                            "(e.id IN (SELECT entry_id FROM entries_fts WHERE entries_fts MATCH ?{p_fts})
                              OR e.rel_path LIKE ?{p_like} ESCAPE '\\' COLLATE NOCASE)"
                        )
                    }
                };
                or_parts.push(clause);
            }
            if or_parts.len() == 1 {
                where_clauses.push(or_parts.pop().unwrap());
            } else {
                where_clauses.push(format!("({})", or_parts.join(" OR ")));
            }
        }

        let order_sql = match spec.sort {
            SortOrder::NameAsc => "e.kind = 'file', e.rel_path COLLATE NOCASE ASC",
            SortOrder::NameDesc => "e.kind = 'file', e.rel_path COLLATE NOCASE DESC",
            SortOrder::SizeDesc => "COALESCE(e.size, -1) DESC, e.rel_path COLLATE NOCASE ASC",
            SortOrder::ModifiedDesc => {
                "COALESCE(e.mtime_ms, 0) DESC, e.rel_path COLLATE NOCASE ASC"
            }
        };

        let mut sql = String::from(
            "SELECT e.id, e.kind, e.rel_path, e.managed, e.size, e.mtime_ms, e.status
             FROM entries e",
        );
        if needs_media_join {
            sql.push_str(" LEFT JOIN local_media_meta m ON m.rel_path = e.rel_path");
        }
        if !where_clauses.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&where_clauses.join(" AND "));
        }
        sql.push_str(" ORDER BY ");
        sql.push_str(order_sql);

        let mut stmt = self.conn.prepare(&sql)?;
        let mut records: Vec<EntryRecord> = stmt
            .query_map(rusqlite::params_from_iter(bind.iter()), |r| {
                let id_s: String = r.get(0)?;
                let kind_s: String = r.get(1)?;
                let rel_path: String = r.get(2)?;
                let managed: i64 = r.get(3)?;
                let size: Option<i64> = r.get(4)?;
                let mtime_ms: Option<i64> = r.get(5)?;
                let status_s: String = r.get(6)?;
                Ok(EntryRecord {
                    id: EntryId::from_str(&id_s).unwrap(),
                    kind: EntryKind::parse(&kind_s),
                    rel_path,
                    managed: managed != 0,
                    size: size.map(|v| v.max(0) as u64),
                    mtime_ms,
                    status: EntryStatus::parse(&status_s),
                    explicit_tags: Vec::new(),
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        if !records.is_empty() {
            let ids: Vec<EntryId> = records.iter().map(|r| r.id).collect();
            let mut tags_map = self.tags_for_entry_ids(&ids)?;
            for rec in &mut records {
                if let Some(t) = tags_map.remove(&rec.id) {
                    rec.explicit_tags = t;
                }
            }
        }

        Ok(records)
    }
}

fn build_ext_sql(exts: &[String], bind: &mut Vec<Value>) -> String {
    let mut parts = Vec::with_capacity(exts.len());
    for ext in exts {
        let escaped = escape_like_pattern(ext);
        bind.push(Value::Text(format!("%.{escaped}")));
        parts.push(format!("lower(e.rel_path) LIKE ?{} ESCAPE '\\'", bind.len()));
    }
    parts.join(" OR ")
}

fn push_range_sql(
    col: &str,
    min: Option<(i64, bool)>,
    max: Option<(i64, bool)>,
    parts: &mut Vec<String>,
    bind: &mut Vec<Value>,
) {
    if let Some((v, inc)) = min {
        bind.push(Value::Integer(v));
        let op = if inc { ">=" } else { ">" };
        parts.push(format!("{col} {op} ?{}", bind.len()));
    }
    if let Some((v, inc)) = max {
        bind.push(Value::Integer(v));
        let op = if inc { "<=" } else { "<" };
        parts.push(format!("{col} {op} ?{}", bind.len()));
    }
}

fn orientation_sql(ori: ImageOrientation) -> &'static str {
    match ori {
        ImageOrientation::Portrait => "m.height > m.width",
        ImageOrientation::Landscape => "m.width > m.height",
        ImageOrientation::Square => "m.width = m.height",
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

fn parse_range<T: Ord + Copy>(raw: &str, parse_val: impl Fn(&str) -> Option<T>) -> Option<RangeFilter<T>> {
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
    // Relative window like `date:7d`, `date:24h`, `date:2w`, `date:3m`, `date:1y`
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

fn escape_fts_prefix(raw: &str) -> String {
    let cleaned = raw.replace('"', "\"\"");
    format!("\"{cleaned}\"*")
}

fn escape_like_pattern(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn query_subtree_vs_direct_and_exclusions() {
        let dir = tempdir().unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();

        let drums = ws.ensure_tag_path("drums").unwrap();
        let kick = ws.ensure_tag_path("drums/kick").unwrap();
        let snare = ws.ensure_tag_path("drums/snare").unwrap();
        let wip = ws.ensure_tag_path("wip").unwrap();

        let e_root = ws
            .ensure_entry_for_path("drums/misc.wav", EntryKind::File, Some(10), None)
            .unwrap();
        let e_kick = ws
            .ensure_entry_for_path("drums/kick_01.wav", EntryKind::File, Some(20), None)
            .unwrap();
        let e_snare = ws
            .ensure_entry_for_path("drums/snare_01.wav", EntryKind::File, Some(30), None)
            .unwrap();
        let e_dir = ws
            .ensure_entry_for_path("drums", EntryKind::Dir, None, None)
            .unwrap();
        let _e_untagged = ws
            .ensure_entry_for_path("readme.txt", EntryKind::File, Some(5), None)
            .unwrap();

        ws.tag_entry(e_root, drums).unwrap();
        ws.tag_entry(e_kick, kick).unwrap();
        ws.tag_entry(e_kick, wip).unwrap();
        ws.tag_entry(e_snare, snare).unwrap();
        ws.tag_entry(e_dir, drums).unwrap();

        let paths = |q: &str| -> Vec<String> {
            let spec = ws.parse_query(q).unwrap();
            ws.query(&spec)
                .unwrap()
                .into_iter()
                .map(|r| r.rel_path)
                .collect()
        };

        // Subtree hits drums, drums/kick, drums/snare
        let all_drums = paths("drums");
        assert_eq!(all_drums.len(), 4);

        // Direct (=drums) only hits unrefined items directly on drums
        let direct = paths("=drums");
        assert_eq!(direct, vec!["drums", "drums/misc.wav"]);

        // Exclusion (subtree and direct-only both -= and =-)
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

        // OR
        assert_eq!(
            paths("drums/kick | drums/snare"),
            vec!["drums/kick_01.wav", "drums/snare_01.wav"]
        );

        // type filter & untagged
        assert_eq!(paths("type:dir"), vec!["drums"]);
        assert_eq!(paths("untagged"), vec!["readme.txt"]);

        // FTS/filename text filter
        assert_eq!(paths("kick_01"), vec!["drums/kick_01.wav"]);
    }

    #[test]
    fn query_ext_size_date_resolution_and_orientation() {
        let dir = tempdir().unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();

        let t_2024 = days_from_civil(2024, 6, 15) * MS_PER_DAY + 1000;
        let t_2025 = days_from_civil(2025, 3, 20) * MS_PER_DAY + 1000;

        ws.ensure_entry_for_path("wide.png", EntryKind::File, Some(2 * 1024 * 1024), Some(t_2025))
            .unwrap();
        ws.ensure_entry_for_path("tall.jxl", EntryKind::File, Some(500 * 1024), Some(t_2024))
            .unwrap();
        ws.ensure_entry_for_path("sq.webp", EntryKind::File, Some(1024), Some(t_2025))
            .unwrap();
        ws.ensure_entry_for_path("notes.md", EntryKind::File, Some(128), Some(t_2024))
            .unwrap();

        ws.upsert_media_dims(&[
            ("wide.png".into(), 2 * 1024 * 1024, t_2025, Some((3840, 2160))),
            ("tall.jxl".into(), 500 * 1024, t_2024, Some((1080, 1920))),
            ("sq.webp".into(), 1024, t_2025, Some((800, 800))),
        ])
        .unwrap();

        let paths = |q: &str| -> Vec<String> {
            let spec = ws.parse_query(q).unwrap();
            ws.query(&spec)
                .unwrap()
                .into_iter()
                .map(|r| r.rel_path)
                .collect()
        };

        // 1. ext
        assert_eq!(paths("ext:png"), vec!["wide.png"]);
        assert_eq!(paths("ext:.png,jxl"), vec!["tall.jxl", "wide.png"]);
        assert_eq!(paths("-ext:png,jxl,webp"), vec!["notes.md"]);

        // 2. size
        assert_eq!(paths("size:>1m"), vec!["wide.png"]);
        assert_eq!(paths("size:100k..1m"), vec!["tall.jxl"]);
        assert_eq!(paths("size:<1k"), vec!["notes.md"]);
        assert_eq!(paths("size:1k"), vec!["sq.webp"]);

        // 3. date
        assert_eq!(paths("date:2024"), vec!["notes.md", "tall.jxl"]);
        assert_eq!(paths("date:2025-03"), vec!["sq.webp", "wide.png"]);
        assert_eq!(paths("date:2025-03-20"), vec!["sq.webp", "wide.png"]);
        assert_eq!(paths("date:>=2025-01-01"), vec!["sq.webp", "wide.png"]);
        assert_eq!(paths("date:2024-01-01..2024-12-31"), vec!["notes.md", "tall.jxl"]);

        // 4. resolution
        assert_eq!(paths("res:4k"), vec!["wide.png"]);
        assert_eq!(paths("res:>=1080x1080"), vec!["tall.jxl", "wide.png"]);
        assert_eq!(paths("res:800x800"), vec!["sq.webp"]);
        assert_eq!(paths("width:>2000"), vec!["wide.png"]);
        assert_eq!(paths("height:1000..2000"), vec!["tall.jxl"]);

        // 5. orientation
        assert_eq!(paths("orientation:landscape"), vec!["wide.png"]);
        assert_eq!(paths("is:portrait"), vec!["tall.jxl"]);
        assert_eq!(paths("aspect:square"), vec!["sq.webp"]);
        assert_eq!(paths("-orientation:landscape ext:png,jxl,webp"), vec!["sq.webp", "tall.jxl"]);

        // Incomplete structured token while typing should not break or turn into text search
        assert!(ws.parse_query("ext:").unwrap().groups.is_empty());
        assert!(ws.parse_query("size:>").unwrap().groups.is_empty());
        assert!(ws.parse_query("date:2025-").unwrap().groups.is_empty());
        assert!(ws.parse_query("res:").unwrap().groups.is_empty());
        assert!(ws.parse_query("orientation:").unwrap().groups.is_empty());
    }
}
