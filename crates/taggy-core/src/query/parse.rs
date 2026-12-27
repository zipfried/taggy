use std::time::{SystemTime, UNIX_EPOCH};

use crate::domain::{EntryKind, EntryStatus};
use crate::error::Result;
use crate::id::TagId;
use crate::workspace::Workspace;

use super::{ImageOrientation, QueryExpr, QuerySpec, RangeFilter, SortOrder, Term};

struct QueryToken {
    text: String,
    /// True when the token began with an opening quote (`"..."`), forcing literal text search
    /// and disabling `OR` / `|` / parens / tag / prefix operator interpretation.
    quoted: bool,
}

/// Tokenize a query string preserving quoted phrases, `|` OR separators, and `(` / `-( ` / `)`.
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
        if !in_quotes && (ch == '|' || ch == '(' || ch == ')') {
            if ch == '(' && buf == "-" && !quoted {
                buf.clear();
                tokens.push(QueryToken {
                    text: "-(".into(),
                    quoted: false,
                });
                continue;
            }
            if !buf.is_empty() {
                tokens.push(QueryToken {
                    text: std::mem::take(&mut buf),
                    quoted,
                });
            }
            quoted = false;
            tokens.push(QueryToken {
                text: ch.to_string(),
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

fn is_or_tok(tok: &QueryToken) -> bool {
    !tok.quoted && (tok.text == "|" || tok.text == "OR")
}

fn combine_and(mut parts: Vec<QueryExpr>) -> Option<QueryExpr> {
    match parts.len() {
        0 => None,
        1 => parts.pop(),
        _ => Some(QueryExpr::And(parts)),
    }
}

fn combine_or(mut parts: Vec<QueryExpr>) -> Option<QueryExpr> {
    match parts.len() {
        0 => None,
        1 => parts.pop(),
        _ => Some(QueryExpr::Or(parts)),
    }
}

fn flatten_or(expr: QueryExpr, out: &mut Vec<QueryExpr>) {
    match expr {
        QueryExpr::Or(children) => {
            for c in children {
                flatten_or(c, out);
            }
        }
        other => out.push(other),
    }
}

fn expr_to_cnf_groups(expr: &QueryExpr) -> Option<Vec<Vec<Term>>> {
    match expr {
        QueryExpr::Term(t) => Some(vec![vec![t.clone()]]),
        QueryExpr::Not(_) => None,
        QueryExpr::Or(es) => {
            let mut terms = Vec::with_capacity(es.len());
            for e in es {
                match e {
                    QueryExpr::Term(t) => terms.push(t.clone()),
                    _ => return None,
                }
            }
            Some(vec![terms])
        }
        QueryExpr::And(es) => {
            let mut groups = Vec::with_capacity(es.len());
            for e in es {
                match e {
                    QueryExpr::Term(t) => groups.push(vec![t.clone()]),
                    QueryExpr::Or(inner) => {
                        let mut terms = Vec::with_capacity(inner.len());
                        for ie in inner {
                            match ie {
                                QueryExpr::Term(t) => terms.push(t.clone()),
                                _ => return None,
                            }
                        }
                        groups.push(terms);
                    }
                    _ => return None,
                }
            }
            Some(groups)
        }
    }
}

struct QueryParser<'a> {
    ws: &'a Workspace,
    tokens: Vec<QueryToken>,
    pos: usize,
    warnings: Vec<String>,
}

impl<'a> QueryParser<'a> {
    fn peek(&self) -> Option<&QueryToken> {
        self.tokens.get(self.pos)
    }

    fn next_tok(&mut self) -> Option<QueryToken> {
        if self.pos < self.tokens.len() {
            let idx = self.pos;
            self.pos += 1;
            Some(std::mem::replace(
                &mut self.tokens[idx],
                QueryToken {
                    text: String::new(),
                    quoted: false,
                },
            ))
        } else {
            None
        }
    }

    fn parse_expr(&mut self, stop_at_rparen: bool) -> Result<Option<QueryExpr>> {
        let mut and_parts = Vec::new();
        while let Some(tok) = self.peek() {
            if !tok.quoted && tok.text == ")" {
                if stop_at_rparen {
                    break;
                }
                self.warnings.push("Unmatched ')' in query".into());
                self.next_tok();
                continue;
            }
            if is_or_tok(tok) {
                self.next_tok();
                continue;
            }
            if let Some(group) = self.parse_or_group()? {
                and_parts.push(group);
            }
        }
        Ok(combine_and(and_parts))
    }

    fn parse_or_group(&mut self) -> Result<Option<QueryExpr>> {
        let Some(first) = self.parse_primary()? else {
            return Ok(None);
        };
        let mut parts = Vec::new();
        flatten_or(first, &mut parts);
        while let Some(tok) = self.peek() {
            if !is_or_tok(tok) {
                break;
            }
            self.next_tok();
            while let Some(dup) = self.peek() {
                if is_or_tok(dup) {
                    self.next_tok();
                } else {
                    break;
                }
            }
            if let Some(next) = self.parse_primary()? {
                flatten_or(next, &mut parts);
            } else if !self.peek().is_some_and(is_or_tok) {
                break;
            }
        }
        Ok(combine_or(parts))
    }

    fn parse_primary(&mut self) -> Result<Option<QueryExpr>> {
        let Some(tok) = self.peek() else {
            return Ok(None);
        };
        if !tok.quoted && tok.text == ")" {
            return Ok(None);
        }
        if !tok.quoted && is_or_tok(tok) {
            return Ok(None);
        }
        let tok = self.next_tok().unwrap();
        if !tok.quoted && tok.text == "(" {
            let inner = self.parse_expr(true)?;
            if let Some(close) = self.peek()
                && !close.quoted
                && close.text == ")"
            {
                self.next_tok();
            } else {
                self.warnings.push("Unmatched '(' in query".into());
            }
            return Ok(inner);
        }
        if !tok.quoted && tok.text == "-(" {
            let inner = self.parse_expr(true)?;
            if let Some(close) = self.peek()
                && !close.quoted
                && close.text == ")"
            {
                self.next_tok();
            } else {
                self.warnings.push("Unmatched '(' in query".into());
            }
            return Ok(inner.map(|e| QueryExpr::Not(Box::new(e))));
        }
        if tok.quoted {
            return Ok(Some(QueryExpr::Term(Term::Text(tok.text))));
        }
        self.ws
            .parse_single_token_expr(&tok.text, &mut self.warnings)
    }
}

impl Workspace {
    /// Parse a user query string into a `QuerySpec` plus any non-fatal warnings.
    pub fn parse_query_with_warnings(&self, input: &str) -> Result<(QuerySpec, Vec<String>)> {
        let tokens = tokenize_query(input);
        let mut parser = QueryParser {
            ws: self,
            tokens,
            pos: 0,
            warnings: Vec::new(),
        };
        let parsed = parser.parse_expr(false)?;
        let warnings = parser.warnings;
        let (groups, expr) = match parsed {
            None => (Vec::new(), None),
            Some(e) => match expr_to_cnf_groups(&e) {
                Some(g) => (g, None),
                None => (Vec::new(), Some(e)),
            },
        };

        let spec = QuerySpec {
            groups,
            expr,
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

    fn parse_positive_filter(
        &self,
        tok: &str,
        raw_for_warn: &str,
        warnings: &mut Vec<String>,
    ) -> Option<Term> {
        let lower = tok.to_lowercase();
        match lower.as_str() {
            "type:file" => return Some(Term::Kind(EntryKind::File)),
            "type:dir" | "type:folder" => return Some(Term::Kind(EntryKind::Dir)),
            "untagged" => return Some(Term::Untagged),
            "tagged" => {
                return Some(Term::TagCount(RangeFilter {
                    min: Some((1, true)),
                    max: None,
                }));
            }
            "status:missing" => return Some(Term::Status(EntryStatus::Missing)),
            "status:present" => return Some(Term::Status(EntryStatus::Present)),
            _ => {}
        }

        if let Some(rest) = strip_prefix_ci(tok, "path:") {
            let norm = rest.replace('\\', "/");
            let trimmed = norm.trim();
            return (!trimmed.is_empty()).then(|| Term::Path(trimmed.to_string()));
        }
        if let Some(rest) = strip_prefix_ci(tok, "dir:") {
            let norm = rest.replace('\\', "/");
            let trimmed = norm.trim().trim_matches('/');
            return (!trimmed.is_empty()).then(|| Term::Dir(trimmed.to_string()));
        }
        if let Some(rest) = strip_prefix_ci(tok, "name:") {
            let trimmed = rest.trim();
            return (!trimmed.is_empty()).then(|| Term::Name(trimmed.to_string()));
        }
        if let Some(rest) = strip_prefix_ci(tok, "tags:") {
            let parsed = parse_range(rest, |s| s.trim().parse::<usize>().ok()).map(Term::TagCount);
            if parsed.is_none() && !is_incomplete_filter_value(rest) {
                warnings.push(format!("Invalid tags filter '{raw_for_warn}'"));
            }
            return parsed;
        }

        if let Some(rest) = strip_prefix_ci(tok, "ext:") {
            let exts = parse_ext_list(rest);
            if exts.is_empty() && !rest.trim().is_empty() {
                warnings.push(format!("Invalid filter '{raw_for_warn}'"));
            }
            return (!exts.is_empty()).then_some(Term::Ext(exts));
        }
        if let Some(rest) = strip_prefix_ci(tok, "size:") {
            let parsed = parse_range(rest, parse_byte_size).map(Term::Size);
            if parsed.is_none() && !is_incomplete_filter_value(rest) {
                warnings.push(format!("Invalid size filter '{raw_for_warn}'"));
            }
            return parsed;
        }
        if let Some(rest) = strip_prefix_ci(tok, "date:")
            .or_else(|| strip_prefix_ci(tok, "modified:"))
            .or_else(|| strip_prefix_ci(tok, "mtime:"))
        {
            let parsed = parse_date_filter(rest).map(Term::ModifiedMs);
            if parsed.is_none() && !is_incomplete_filter_value(rest) {
                warnings.push(format!("Invalid date filter '{raw_for_warn}'"));
            }
            return parsed;
        }
        if let Some(rest) =
            strip_prefix_ci(tok, "dur:").or_else(|| strip_prefix_ci(tok, "duration:"))
        {
            let parsed = parse_duration_filter(rest).map(Term::Duration);
            if parsed.is_none() && !is_incomplete_filter_value(rest) {
                warnings.push(format!("Invalid duration filter '{raw_for_warn}'"));
            }
            return parsed;
        }
        if let Some(rest) = strip_prefix_ci(tok, "res:")
            .or_else(|| strip_prefix_ci(tok, "resolution:"))
            .or_else(|| strip_prefix_ci(tok, "dim:"))
        {
            let parsed = parse_resolution_filter(rest);
            if parsed.is_none() && !is_incomplete_filter_value(rest) {
                warnings.push(format!("Invalid resolution filter '{raw_for_warn}'"));
            }
            return parsed;
        }
        if let Some(rest) = strip_prefix_ci(tok, "width:").or_else(|| strip_prefix_ci(tok, "w:")) {
            let parsed = parse_range(rest, parse_u32).map(|width| Term::ImageResolution {
                width,
                height: RangeFilter::any(),
            });
            if parsed.is_none() && !is_incomplete_filter_value(rest) {
                warnings.push(format!("Invalid width filter '{raw_for_warn}'"));
            }
            return parsed;
        }
        if let Some(rest) = strip_prefix_ci(tok, "height:").or_else(|| strip_prefix_ci(tok, "h:")) {
            let parsed = parse_range(rest, parse_u32).map(|height| Term::ImageResolution {
                width: RangeFilter::any(),
                height,
            });
            if parsed.is_none() && !is_incomplete_filter_value(rest) {
                warnings.push(format!("Invalid height filter '{raw_for_warn}'"));
            }
            return parsed;
        }
        for pfx in ["orientation:", "aspect:", "ratio:", "is:"] {
            if let Some(rest) = strip_prefix_ci(tok, pfx) {
                if pfx == "is:" {
                    let val = rest.trim().to_lowercase();
                    if matches!(val.as_str(), "duplicate" | "dup") {
                        return Some(Term::Duplicate);
                    }
                }
                let parsed = parse_orientation(rest).map(Term::ImageOrientation);
                if parsed.is_none() && !rest.trim().is_empty() {
                    warnings.push(format!("Invalid orientation filter '{raw_for_warn}'"));
                }
                return parsed;
            }
        }
        None
    }

    fn is_structured_filter_token(tok: &str) -> bool {
        let lower = tok.to_lowercase();
        if matches!(
            lower.as_str(),
            "type:file"
                | "type:dir"
                | "type:folder"
                | "untagged"
                | "tagged"
                | "status:missing"
                | "status:present"
        ) {
            return true;
        }
        [
            "path:",
            "dir:",
            "name:",
            "tags:",
            "ext:",
            "size:",
            "date:",
            "modified:",
            "mtime:",
            "dur:",
            "duration:",
            "res:",
            "resolution:",
            "dim:",
            "width:",
            "w:",
            "height:",
            "h:",
            "orientation:",
            "aspect:",
            "ratio:",
            "is:",
        ]
        .iter()
        .any(|pfx| strip_prefix_ci(tok, pfx).is_some())
    }

    fn parse_single_token_expr(
        &self,
        tok: &str,
        warnings: &mut Vec<String>,
    ) -> Result<Option<QueryExpr>> {
        if let Some(rest) = strip_prefix_ci(tok, "-ext:") {
            let exts = parse_ext_list(rest);
            if exts.is_empty() {
                if !rest.trim().is_empty() {
                    warnings.push(format!("Invalid filter '{tok}'"));
                }
                return Ok(None);
            }
            return Ok(Some(QueryExpr::Term(Term::NotExt(exts))));
        }
        for pfx in ["-orientation:", "-aspect:", "-ratio:", "-is:"] {
            if let Some(rest) = strip_prefix_ci(tok, pfx) {
                if pfx == "-is:" {
                    let val = rest.trim().to_lowercase();
                    if matches!(val.as_str(), "duplicate" | "dup") {
                        return Ok(Some(QueryExpr::Not(Box::new(QueryExpr::Term(
                            Term::Duplicate,
                        )))));
                    }
                }
                let parsed = parse_orientation(rest).map(Term::NotImageOrientation);
                if parsed.is_none() && !rest.trim().is_empty() {
                    warnings.push(format!("Invalid orientation filter '{tok}'"));
                }
                return Ok(parsed.map(QueryExpr::Term));
            }
        }
        if Self::is_structured_filter_token(tok) {
            return Ok(self
                .parse_positive_filter(tok, tok, warnings)
                .map(QueryExpr::Term));
        }
        if let Some(rest) = tok.strip_prefix('-')
            && Self::is_structured_filter_token(rest)
        {
            return Ok(self
                .parse_positive_filter(rest, tok, warnings)
                .map(|t| QueryExpr::Not(Box::new(QueryExpr::Term(t)))));
        }

        let terms = self.parse_tag_or_text_token(tok, warnings)?;
        let is_negated_tag = terms
            .first()
            .is_some_and(|t| matches!(t, Term::NotTagSubtree(_) | Term::NotTagDirect(_)));
        let mut exprs: Vec<QueryExpr> = terms.into_iter().map(QueryExpr::Term).collect();
        Ok(match exprs.len() {
            0 => None,
            1 => exprs.pop(),
            _ if is_negated_tag => Some(QueryExpr::And(exprs)),
            _ => Some(QueryExpr::Or(exprs)),
        })
    }

    fn parse_tag_or_text_token(&self, tok: &str, warnings: &mut Vec<String>) -> Result<Vec<Term>> {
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

        // Plain token: exact path/leaf match takes precedence over alias match; fallback to text.
        if let Some(tid) = self.resolve_tag_or_none(tok)? {
            return Ok(vec![Term::TagSubtree(tid)]);
        }
        let by_leaf = self.find_tags_by_leaf_name(tok);
        if !by_leaf.is_empty() {
            return Ok(by_leaf.into_iter().map(Term::TagSubtree).collect());
        }
        let by_alias = self.find_tags_by_leaf_or_alias(tok);
        if !by_alias.is_empty() {
            return Ok(by_alias.into_iter().map(Term::TagSubtree).collect());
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
            if !leaves.is_empty() {
                leaves
            } else if let Some(tid) = self.resolve_tag_or_none(raw)? {
                vec![tid]
            } else {
                self.find_tags_by_leaf_or_alias(raw)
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

fn is_incomplete_filter_value(raw: &str) -> bool {
    let s = raw.trim();
    s.is_empty()
        || matches!(s, ">" | ">=" | "<" | "<=" | "=" | "..")
        || s.ends_with('-')
        || s.ends_with(':')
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

pub(super) const MS_PER_HOUR: i64 = 3_600_000;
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
pub(super) fn parse_date_bounds(raw: &str) -> Option<(i64, i64)> {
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

/// Parse a duration string into inclusive `(lo_ms, hi_ms)` bounds:
/// - Unit format: `ms`, `s`, `m`, `h` (single or compound like `1m30s`, `1h2m3s500ms`, or fractional `1.5s`).
/// - Colon format: `mm:ss` or `hh:mm:ss` (e.g. `01:30`, `1:00:00`).
/// - Exact-value semantics: values containing `ms` or a fractional part match the exact millisecond
///   `(ms, ms)`; whole-second / `m` / `h` / colon values match the whole second `(ms, ms + 999)`
///   so e.g. `dur:10s` matches `[10_000, 10_999]` and `dur:500ms` matches `500` ms exactly.
pub(super) fn parse_duration_bounds(raw: &str) -> Option<(u64, u64)> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }

    if s.contains(':') {
        let parts: Vec<&str> = s.split(':').collect();
        let (h, m, sec): (u64, u64, u64) = match parts.as_slice() {
            [ms, ss] => {
                if ms.is_empty()
                    || ss.is_empty()
                    || !ms.bytes().all(|b| b.is_ascii_digit())
                    || !ss.bytes().all(|b| b.is_ascii_digit())
                {
                    return None;
                }
                let m = ms.parse().ok()?;
                let sec = ss.parse().ok()?;
                if sec >= 60 {
                    return None;
                }
                (0, m, sec)
            }
            [hs, ms, ss] => {
                if hs.is_empty()
                    || ms.is_empty()
                    || ss.is_empty()
                    || !hs.bytes().all(|b| b.is_ascii_digit())
                    || !ms.bytes().all(|b| b.is_ascii_digit())
                    || !ss.bytes().all(|b| b.is_ascii_digit())
                {
                    return None;
                }
                let h = hs.parse().ok()?;
                let m = ms.parse().ok()?;
                let sec = ss.parse().ok()?;
                if m >= 60 || sec >= 60 {
                    return None;
                }
                (h, m, sec)
            }
            _ => return None,
        };
        let total_ms = h
            .checked_mul(3_600_000)?
            .checked_add(m.checked_mul(60_000)?)?
            .checked_add(sec.checked_mul(1_000)?)?;
        return Some((total_ms, total_ms.saturating_add(999)));
    }

    let lower = s.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;
    let mut total_ms: u64 = 0;
    let mut exact_ms = false;

    while i < bytes.len() {
        let num_start = i;
        let mut saw_dot = false;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || (!saw_dot && bytes[i] == b'.')) {
            if bytes[i] == b'.' {
                saw_dot = true;
            }
            i += 1;
        }
        let num_s = &lower[num_start..i];
        if num_s.is_empty() || num_s == "." {
            return None;
        }
        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let unit = &lower[unit_start..i];
        let mult: f64 = match unit {
            "ms" => {
                exact_ms = true;
                1.0
            }
            "s" => 1_000.0,
            "m" => 60_000.0,
            "h" => 3_600_000.0,
            _ => return None,
        };
        if saw_dot {
            exact_ms = true;
            let val: f64 = num_s.parse().ok()?;
            if !val.is_finite() || val < 0.0 {
                return None;
            }
            let part = (val * mult).round();
            if !part.is_finite() || part < 0.0 || part >= (u64::MAX as f64) {
                return None;
            }
            total_ms = total_ms.checked_add(part as u64)?;
        } else {
            let val: u64 = num_s.parse().ok()?;
            total_ms = total_ms.checked_add(val.checked_mul(mult as u64)?)?;
        }
    }

    if i != bytes.len() {
        return None;
    }
    if exact_ms {
        Some((total_ms, total_ms))
    } else {
        Some((total_ms, total_ms.saturating_add(999)))
    }
}

fn parse_duration_filter(raw: &str) -> Option<RangeFilter<u64>> {
    let op = parse_range_op(raw)?;
    range_from_op(op, parse_duration_bounds)
}
