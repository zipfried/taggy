use std::collections::HashMap;
use std::str::FromStr;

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
        match tok.to_lowercase().as_str() {
            "type:file" => return Ok(vec![Term::Kind(EntryKind::File)]),
            "type:dir" | "type:folder" => return Ok(vec![Term::Kind(EntryKind::Dir)]),
            "untagged" => return Ok(vec![Term::Untagged]),
            "status:missing" => return Ok(vec![Term::Status(EntryStatus::Missing)]),
            "status:present" => return Ok(vec![Term::Status(EntryStatus::Present)]),
            _ => {}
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
            let mut tags_map: HashMap<EntryId, Vec<TagId>> = HashMap::new();
            let mut tstmt = self.conn.prepare(
                "SELECT et.entry_id, et.tag_id
                 FROM entry_tags et
                 JOIN tags t ON t.id = et.tag_id AND t.deleted = 0
                 ORDER BY t.name COLLATE NOCASE ASC",
            )?;
            let rows = tstmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (eid_s, tid_s) = row?;
                if let (Ok(eid), Ok(tid)) = (EntryId::from_str(&eid_s), TagId::from_str(&tid_s)) {
                    tags_map.entry(eid).or_default().push(tid);
                }
            }
            for rec in &mut records {
                if let Some(t) = tags_map.remove(&rec.id) {
                    rec.explicit_tags = t;
                }
            }
        }

        Ok(records)
    }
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
}
