use std::collections::{HashMap, VecDeque};
use std::path::Path;

use rusqlite::{Connection, Transaction, params};

use crate::error::Result;
use crate::id::TagId;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS tag_groups (
    id               TEXT PRIMARY KEY,
    parent_tag_id    TEXT REFERENCES tags(id),
    parent_group_id  TEXT REFERENCES tag_groups(id),
    name             TEXT NOT NULL,
    sort_order       INTEGER NOT NULL DEFAULT 0,
    deleted          INTEGER NOT NULL DEFAULT 0,
    name_hlc         TEXT NOT NULL DEFAULT '',
    parent_group_hlc TEXT NOT NULL DEFAULT '',
    sort_order_hlc   TEXT NOT NULL DEFAULT '',
    updated_hlc      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tags (
    id             TEXT PRIMARY KEY,
    parent_id      TEXT REFERENCES tags(id),
    group_id       TEXT REFERENCES tag_groups(id),
    name           TEXT NOT NULL,
    color          TEXT,
    sort_order     INTEGER NOT NULL DEFAULT 0,
    deleted        INTEGER NOT NULL DEFAULT 0,
    name_hlc       TEXT NOT NULL DEFAULT '',
    parent_hlc     TEXT NOT NULL DEFAULT '',
    group_hlc      TEXT NOT NULL DEFAULT '',
    color_hlc      TEXT NOT NULL DEFAULT '',
    sort_order_hlc TEXT NOT NULL DEFAULT '',
    updated_hlc    TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_tags_unique_root_name
    ON tags(name COLLATE NOCASE)
    WHERE parent_id IS NULL AND deleted = 0;

CREATE UNIQUE INDEX IF NOT EXISTS idx_tags_unique_child_name
    ON tags(parent_id, name COLLATE NOCASE)
    WHERE parent_id IS NOT NULL AND deleted = 0;

CREATE TABLE IF NOT EXISTS tag_closure (
    ancestor_id   TEXT NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    descendant_id TEXT NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    depth         INTEGER NOT NULL,
    PRIMARY KEY (ancestor_id, descendant_id)
);

CREATE INDEX IF NOT EXISTS idx_tag_closure_descendant
    ON tag_closure(descendant_id, ancestor_id);

CREATE TABLE IF NOT EXISTS entries (
    id           TEXT PRIMARY KEY,
    kind         TEXT NOT NULL CHECK (kind IN ('file', 'dir')),
    rel_path     TEXT NOT NULL,
    managed      INTEGER NOT NULL DEFAULT 0,
    size         INTEGER,
    mtime_ms     INTEGER,
    quick_hash   TEXT,
    content_hash TEXT,
    dir_sig      TEXT,
    status       TEXT NOT NULL DEFAULT 'present'
                 CHECK (status IN ('present', 'missing')),
    created_hlc  TEXT NOT NULL,
    updated_hlc  TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_entries_present_path
    ON entries(rel_path)
    WHERE status = 'present';

CREATE INDEX IF NOT EXISTS idx_entries_content_hash
    ON entries(content_hash)
    WHERE content_hash IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_entries_quick_hash
    ON entries(quick_hash)
    WHERE quick_hash IS NOT NULL;

CREATE TABLE IF NOT EXISTS entry_tags (
    entry_id    TEXT NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
    tag_id      TEXT NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    updated_hlc TEXT NOT NULL,
    PRIMARY KEY (entry_id, tag_id)
);

CREATE INDEX IF NOT EXISTS idx_entry_tags_tag
    ON entry_tags(tag_id, entry_id);

CREATE TABLE IF NOT EXISTS local_file_ids (
    entry_id   TEXT PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
    volume_id  TEXT NOT NULL,
    file_id    TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (volume_id, file_id)
);

CREATE VIRTUAL TABLE IF NOT EXISTS entries_fts USING fts5(
    entry_id UNINDEXED,
    name,
    rel_path,
    tokenize = 'unicode61'
);

CREATE TABLE IF NOT EXISTS sync_cursors (
    device_id   TEXT PRIMARY KEY,
    byte_offset INTEGER NOT NULL DEFAULT 0,
    last_hlc    TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS local_media_meta (
    rel_path TEXT PRIMARY KEY,
    size     INTEGER NOT NULL,
    mtime_ms INTEGER NOT NULL,
    width    INTEGER,
    height   INTEGER
);
"#;

pub fn open_db(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    init_connection(&conn)?;
    Ok(conn)
}

#[cfg(test)]
pub fn open_in_memory() -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    init_connection(&conn)?;
    Ok(conn)
}

fn init_connection(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA journal_mode = WAL;
         PRAGMA busy_timeout = 5000;",
    )?;
    conn.execute_batch(SCHEMA_SQL)?;
    let (has_sort_order_hlc, has_group_id, has_group_hlc) = {
        let mut stmt = conn.prepare("PRAGMA table_info(tags)")?;
        let mut rows = stmt.query([])?;
        let mut sort_order_hlc = false;
        let mut group_id = false;
        let mut group_hlc = false;
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            match name.as_str() {
                "sort_order_hlc" => sort_order_hlc = true,
                "group_id" => group_id = true,
                "group_hlc" => group_hlc = true,
                _ => {}
            }
        }
        (sort_order_hlc, group_id, group_hlc)
    };
    if !has_sort_order_hlc {
        conn.execute(
            "ALTER TABLE tags ADD COLUMN sort_order_hlc TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    if !has_group_id {
        conn.execute(
            "ALTER TABLE tags ADD COLUMN group_id TEXT REFERENCES tag_groups(id)",
            [],
        )?;
    }
    if !has_group_hlc {
        conn.execute(
            "ALTER TABLE tags ADD COLUMN group_hlc TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    let (has_parent_tag_id, has_parent_group_id, has_parent_group_hlc) = {
        let mut stmt = conn.prepare("PRAGMA table_info(tag_groups)")?;
        let mut rows = stmt.query([])?;
        let mut parent_tag_id = false;
        let mut parent_group_id = false;
        let mut parent_group_hlc = false;
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            match name.as_str() {
                "parent_tag_id" => parent_tag_id = true,
                "parent_group_id" => parent_group_id = true,
                "parent_group_hlc" => parent_group_hlc = true,
                _ => {}
            }
        }
        (parent_tag_id, parent_group_id, parent_group_hlc)
    };
    if !has_parent_tag_id {
        conn.execute(
            "ALTER TABLE tag_groups ADD COLUMN parent_tag_id TEXT REFERENCES tags(id)",
            [],
        )?;
    }
    if !has_parent_group_id {
        conn.execute(
            "ALTER TABLE tag_groups ADD COLUMN parent_group_id TEXT REFERENCES tag_groups(id)",
            [],
        )?;
    }
    if !has_parent_group_hlc {
        conn.execute(
            "ALTER TABLE tag_groups ADD COLUMN parent_group_hlc TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    conn.execute_batch(
        "DROP INDEX IF EXISTS idx_tag_groups_unique_name;
         CREATE UNIQUE INDEX IF NOT EXISTS idx_tag_groups_unique_scoped_name
             ON tag_groups(COALESCE(parent_tag_id, ''), COALESCE(parent_group_id, ''), name COLLATE NOCASE)
             WHERE deleted = 0;",
    )?;
    Ok(())
}

/// Rebuild `tag_closure` from all active (non-deleted) rows in `tags`.
pub fn rebuild_tag_closure(tx: &Transaction<'_>) -> Result<()> {
    tx.execute("DELETE FROM tag_closure", [])?;
    let mut children: HashMap<Option<String>, Vec<String>> = HashMap::new();
    let mut active_ids: Vec<String> = Vec::new();
    {
        let mut stmt = tx.prepare("SELECT id, parent_id FROM tags WHERE deleted = 0")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        for row in rows {
            let (id, parent_id) = row?;
            active_ids.push(id.clone());
            children.entry(parent_id).or_default().push(id);
        }
    }

    let mut insert = tx.prepare(
        "INSERT OR REPLACE INTO tag_closure (ancestor_id, descendant_id, depth) VALUES (?1, ?2, ?3)",
    )?;
    let mut active_set: std::collections::HashSet<&str> =
        active_ids.iter().map(String::as_str).collect();

    // Build closure from every root (and any orphaned node whose parent is deleted).
    let mut roots: Vec<String> = Vec::new();
    {
        let mut stmt = tx.prepare("SELECT id, parent_id FROM tags WHERE deleted = 0")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        for row in rows {
            let (id, parent_id) = row?;
            match parent_id {
                None => roots.push(id),
                Some(p) if !active_set.contains(p.as_str()) => roots.push(id),
                _ => {}
            }
        }
    }

    let mut queue: VecDeque<(String, Vec<String>)> = VecDeque::new();
    for root in roots {
        queue.push_back((root, Vec::new()));
    }

    while let Some((node, ancestors)) = queue.pop_front() {
        // Self row (depth 0)
        insert.execute(params![node, node, 0_i64])?;
        for (idx, anc) in ancestors.iter().rev().enumerate() {
            insert.execute(params![anc, node, (idx + 1) as i64])?;
        }
        active_set.remove(node.as_str());
        if let Some(kids) = children.get(&Some(node.clone())) {
            let mut next_anc = ancestors;
            next_anc.push(node);
            for kid in kids {
                queue.push_back((kid.clone(), next_anc.clone()));
            }
        }
    }
    Ok(())
}

/// Insert closure rows for a newly created active tag.
pub fn insert_closure_for_new_tag(
    tx: &Transaction<'_>,
    tag_id: TagId,
    parent_id: Option<TagId>,
) -> Result<()> {
    let tid = tag_id.to_string();
    tx.execute(
        "INSERT OR REPLACE INTO tag_closure (ancestor_id, descendant_id, depth) VALUES (?1, ?1, 0)",
        params![tid],
    )?;
    if let Some(pid) = parent_id {
        let p = pid.to_string();
        tx.execute(
            "INSERT OR REPLACE INTO tag_closure (ancestor_id, descendant_id, depth)
             SELECT ancestor_id, ?1, depth + 1
             FROM tag_closure
             WHERE descendant_id = ?2",
            params![tid, p],
        )?;
    }
    Ok(())
}

/// Return true if `candidate_ancestor` is equal to or an ancestor of `node`.
pub fn is_ancestor_or_self(
    conn: &Connection,
    candidate_ancestor: TagId,
    node: TagId,
) -> Result<bool> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM tag_closure
            WHERE ancestor_id = ?1 AND descendant_id = ?2
        )",
        params![candidate_ancestor.to_string(), node.to_string()],
        |row| row.get(0),
    )?;
    Ok(exists)
}

/// Enforce the canonical antichain invariant for a single entry inside `tx`:
/// if an entry has both an ancestor and a strict descendant, delete the ancestor.
pub fn canonicalize_entry_tags(tx: &Transaction<'_>, entry_id: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM entry_tags
         WHERE entry_id = ?1
           AND tag_id IN (
               SELECT tc.ancestor_id
               FROM tag_closure tc
               JOIN entry_tags et ON et.tag_id = tc.descendant_id
               WHERE et.entry_id = ?1 AND tc.depth > 0
           )",
        params![entry_id],
    )?;
    Ok(())
}

/// Enforce canonical antichain across every entry in `tx`.
pub fn canonicalize_all_entry_tags(tx: &Transaction<'_>) -> Result<()> {
    tx.execute(
        "DELETE FROM entry_tags
         WHERE EXISTS (
             SELECT 1
             FROM tag_closure tc
             JOIN entry_tags et2
               ON et2.entry_id = entry_tags.entry_id
              AND et2.tag_id = tc.descendant_id
             WHERE tc.ancestor_id = entry_tags.tag_id
               AND tc.depth > 0
         )",
        [],
    )?;
    Ok(())
}

/// Refresh the FTS5 index row for an entry in O(log N) via `entries.rowid`.
pub fn upsert_fts_entry(tx: &Transaction<'_>, entry_id: &str, rel_path: &str) -> Result<()> {
    let rowid: i64 = {
        let mut stmt = tx.prepare_cached("SELECT rowid FROM entries WHERE id = ?1")?;
        stmt.query_row(params![entry_id], |r| r.get(0))?
    };
    {
        let mut del = tx.prepare_cached("DELETE FROM entries_fts WHERE rowid = ?1")?;
        del.execute(params![rowid])?;
    }
    let name = crate::path::rel_name(rel_path);
    let mut ins = tx.prepare_cached(
        "INSERT INTO entries_fts (rowid, entry_id, name, rel_path) VALUES (?1, ?2, ?3, ?4)",
    )?;
    ins.execute(params![rowid, entry_id, name, rel_path])?;
    Ok(())
}

/// Delete the FTS5 index row for an entry in O(log N) via `entries.rowid`.
/// Must be called BEFORE deleting the row from `entries`.
pub fn delete_fts_entry(tx: &Transaction<'_>, entry_id: &str) -> Result<()> {
    let rowid: Option<i64> = {
        let mut stmt = tx.prepare_cached("SELECT rowid FROM entries WHERE id = ?1")?;
        match stmt.query_row(params![entry_id], |r| r.get(0)) {
            Ok(id) => Some(id),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => return Err(e.into()),
        }
    };
    if let Some(rid) = rowid {
        let mut del = tx.prepare_cached("DELETE FROM entries_fts WHERE rowid = ?1")?;
        del.execute(params![rid])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_unique_index_enforces_root_and_allows_cross_level_dupes() {
        let conn = open_in_memory().unwrap();
        conn.execute(
            "INSERT INTO tags (id, parent_id, name, updated_hlc) VALUES ('t1', NULL, 'foo', '1')",
            [],
        )
        .unwrap();
        // Case-insensitive duplicate root MUST fail
        assert!(
            conn.execute(
                "INSERT INTO tags (id, parent_id, name, updated_hlc) VALUES ('t2', NULL, 'FOO', '2')",
                []
            )
            .is_err()
        );
        // Deleted root does not block reuse
        conn.execute("UPDATE tags SET deleted = 1 WHERE id = 't1'", [])
            .unwrap();
        conn.execute(
            "INSERT INTO tags (id, parent_id, name, updated_hlc) VALUES ('t2', NULL, 'foo', '3')",
            [],
        )
        .unwrap();
        // Root `bar` + `foo/bar` + `bar/foo` MUST all succeed
        conn.execute(
            "INSERT INTO tags (id, parent_id, name, updated_hlc) VALUES ('t3', NULL, 'bar', '4')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO tags (id, parent_id, name, updated_hlc) VALUES ('t4', 't2', 'bar', '5')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO tags (id, parent_id, name, updated_hlc) VALUES ('t5', 't3', 'foo', '6')",
            [],
        )
        .unwrap();
        // Duplicate sibling MUST fail
        assert!(
            conn.execute(
                "INSERT INTO tags (id, parent_id, name, updated_hlc) VALUES ('t6', 't2', 'BAR', '7')",
                []
            )
            .is_err()
        );
    }

    #[test]
    fn fts5_and_closure_work() {
        let mut conn = open_in_memory().unwrap();
        let tx = conn.transaction().unwrap();
        tx.execute(
            "INSERT INTO tags (id, parent_id, name, updated_hlc) VALUES ('a', NULL, 'drums', '1')",
            [],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO tags (id, parent_id, name, updated_hlc) VALUES ('b', 'a', 'kick', '2')",
            [],
        )
        .unwrap();
        rebuild_tag_closure(&tx).unwrap();
        tx.execute(
            "INSERT INTO entries (id, kind, rel_path, managed, status, created_hlc, updated_hlc)
             VALUES ('e1', 'file', 'samples/kick_01.wav', 1, 'present', '1', '1')",
            [],
        )
        .unwrap();
        upsert_fts_entry(&tx, "e1", "samples/kick_01.wav").unwrap();
        tx.commit().unwrap();

        let depth: i64 = conn
            .query_row(
                "SELECT depth FROM tag_closure WHERE ancestor_id = 'a' AND descendant_id = 'b'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(depth, 1);

        let matched: String = conn
            .query_row(
                "SELECT entry_id FROM entries_fts WHERE entries_fts MATCH 'kick*'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(matched, "e1");

        // Verify fast bulk upsert & delete via rowid (no O(N^2) scan).
        let tx = conn.transaction().unwrap();
        for i in 0..1_500 {
            let id = format!("bulk-{i}");
            let path = format!("dir/file_{i}.wav");
            tx.execute(
                "INSERT INTO entries (id, kind, rel_path, managed, status, created_hlc, updated_hlc)
                 VALUES (?1, 'file', ?2, 1, 'present', '1', '1')",
                params![id, path],
            )
            .unwrap();
            upsert_fts_entry(&tx, &id, &path).unwrap();
        }
        delete_fts_entry(&tx, "bulk-42").unwrap();
        tx.commit().unwrap();

        let remaining: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM entries_fts WHERE entries_fts MATCH 'file_42'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 0);
    }
}
