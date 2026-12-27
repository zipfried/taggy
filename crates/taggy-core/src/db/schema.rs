use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{Connection, Transaction, TransactionBehavior, params};

use crate::error::{Result, TaggyError};

use super::DB_VERSION;

static BACKUP_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS tags (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    parent_id  TEXT,
    color      TEXT,
    is_divider INTEGER NOT NULL DEFAULT 0,
    sort_order INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_tags_parent ON tags(parent_id);

CREATE TABLE IF NOT EXISTS entries (
    id           TEXT PRIMARY KEY,
    rel_path     TEXT NOT NULL,
    kind         TEXT NOT NULL,
    status       TEXT NOT NULL,
    size         INTEGER,
    mtime_ms     INTEGER,
    quick_hash   TEXT,
    content_hash TEXT,
    dir_sig_json TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_entries_present_rel_path ON entries(rel_path) WHERE status = 'present';

CREATE TABLE IF NOT EXISTS entry_tags (
    entry_id TEXT NOT NULL,
    tag_id   TEXT NOT NULL,
    PRIMARY KEY (entry_id, tag_id),
    FOREIGN KEY (entry_id) REFERENCES entries(id) ON DELETE CASCADE,
    FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_entry_tags_tag ON entry_tags(tag_id);

CREATE TABLE IF NOT EXISTS local_file_ids (
    entry_id   TEXT PRIMARY KEY,
    volume_id  TEXT NOT NULL,
    file_id    TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (volume_id, file_id),
    FOREIGN KEY (entry_id) REFERENCES entries(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS local_media_meta (
    rel_path    TEXT PRIMARY KEY,
    size        INTEGER NOT NULL,
    mtime_ms    INTEGER NOT NULL,
    width       INTEGER,
    height      INTEGER,
    duration_ms INTEGER
);

CREATE TABLE IF NOT EXISTS local_recent_tags (
    tag_id       TEXT PRIMARY KEY,
    last_used_at INTEGER NOT NULL,
    FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_local_recent_tags_used ON local_recent_tags(last_used_at DESC);

CREATE TABLE IF NOT EXISTS saved_views (
    id            TEXT PRIMARY KEY,
    name          TEXT NOT NULL,
    query         TEXT NOT NULL,
    sort_order    TEXT,
    dir_scope     TEXT,
    dir_recursive INTEGER NOT NULL DEFAULT 0,
    sort_idx      INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS tag_aliases (
    tag_id      TEXT NOT NULL,
    alias       TEXT NOT NULL,
    alias_lower TEXT NOT NULL,
    PRIMARY KEY (tag_id, alias_lower),
    FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_tag_aliases_lower ON tag_aliases(alias_lower);
"#;

pub fn open_db(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    init_connection(&conn)?;
    Ok(conn)
}

/// Read SQLite's `PRAGMA data_version`, which increments whenever *another* connection
/// commits a change to the database file.
pub fn query_data_version(conn: &Connection) -> Result<i64> {
    let v: i64 = conn.query_row("PRAGMA data_version", [], |r| r.get(0))?;
    Ok(v)
}

#[cfg(test)]
pub fn open_in_memory() -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    init_connection(&conn)?;
    Ok(conn)
}

pub(super) fn init_connection(conn: &Connection) -> Result<()> {
    // Set busy_timeout FIRST so concurrent opens don't fail immediately on journal_mode = WAL.
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;",
    )?;
    let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    match version.cmp(&DB_VERSION) {
        std::cmp::Ordering::Equal => {
            conn.execute_batch(SCHEMA_SQL)?;
        }
        std::cmp::Ordering::Greater => {
            return Err(TaggyError::DatabaseTooNew {
                db_version: version,
                app_version: DB_VERSION,
            });
        }
        std::cmp::Ordering::Less => {
            if version == 0 {
                conn.execute_batch(SCHEMA_SQL)?;
                conn.execute_batch(&format!("PRAGMA user_version = {DB_VERSION};"))?;
            } else {
                upgrade_schema(conn, version)?;
            }
        }
    }
    Ok(())
}

fn main_db_file_path(conn: &Connection) -> Option<PathBuf> {
    let mut stmt = conn.prepare("PRAGMA database_list").ok()?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
        .ok()?;
    for row in rows.flatten() {
        if row.0 == "main" && !row.1.is_empty() {
            return Some(PathBuf::from(row.1));
        }
    }
    None
}

fn backup_db_before_upgrade(conn: &Connection, from_version: i32) -> Result<()> {
    let Some(db_file) = main_db_file_path(conn) else {
        return Ok(());
    };
    let mut bak_os = db_file.into_os_string();
    bak_os.push(format!(".v{from_version}.bak"));
    let bak_path = PathBuf::from(bak_os);

    let seq = BACKUP_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp_os = bak_path.as_os_str().to_os_string();
    tmp_os.push(format!(".tmp.{}.{seq}", std::process::id()));
    let tmp_path = PathBuf::from(tmp_os);

    let tmp_str = tmp_path.to_string_lossy().into_owned();
    let res = conn.execute("VACUUM INTO ?1", params![tmp_str]);
    if let Err(err) = res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    if let Err(err) = std::fs::rename(&tmp_path, &bak_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(())
}

fn check_foreign_keys(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
    let violations: Vec<(String, i64, String, i64)> = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if !violations.is_empty() {
        return Err(TaggyError::DatabaseIntegrity(format!(
            "PRAGMA foreign_key_check reported {} violation(s): {:?}",
            violations.len(),
            violations
        )));
    }
    Ok(())
}

/// Incremental schema upgrade hook for older database versions (`0 < version < DB_VERSION`).
fn upgrade_schema(conn: &Connection, from_version: i32) -> Result<()> {
    match from_version {
        3..=5 => {
            backup_db_before_upgrade(conn, from_version)?;
            let mut ver = from_version;
            if ver == 3 {
                migrate_v3_to_v4(conn)?;
                ver = 4;
            }
            if ver == 4 {
                migrate_v4_to_v5(conn)?;
                ver = 5;
            }
            if ver == 5 {
                migrate_v5_to_v6(conn)?;
            }
            check_foreign_keys(conn)?;
            Ok(())
        }
        _ => Err(TaggyError::UnsupportedDatabaseVersion {
            db_version: from_version,
            app_version: DB_VERSION,
        }),
    }
}

/// Migrate schema v3 -> v4: replace table-level `UNIQUE(rel_path)` on `entries`
/// with a partial unique index `WHERE status = 'present'` so a `Present` entry
/// and a `Missing` entry can coexist at the same relative path.
fn migrate_v3_to_v4(conn: &Connection) -> Result<()> {
    conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
    let res = (|| -> Result<()> {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE entries_v4 (
                id           TEXT PRIMARY KEY,
                rel_path     TEXT NOT NULL,
                kind         TEXT NOT NULL,
                status       TEXT NOT NULL,
                size         INTEGER,
                mtime_ms     INTEGER,
                quick_hash   TEXT,
                content_hash TEXT,
                dir_sig_json TEXT
            );
            INSERT INTO entries_v4 (id, rel_path, kind, status, size, mtime_ms, quick_hash, content_hash, dir_sig_json)
            SELECT id, rel_path, kind, status, size, mtime_ms, quick_hash, content_hash, dir_sig_json
            FROM entries;
            DROP TABLE entries;
            ALTER TABLE entries_v4 RENAME TO entries;
            CREATE UNIQUE INDEX IF NOT EXISTS idx_entries_present_rel_path ON entries(rel_path) WHERE status = 'present';
            PRAGMA user_version = 4;",
        )?;
        tx.commit()?;
        Ok(())
    })();
    let _ = conn.execute_batch("PRAGMA foreign_keys = ON;");
    res
}

/// Migrate schema v4 -> v5: recreate `local_file_ids` with `ON DELETE CASCADE`
/// foreign key to `entries(id)` (filtering any orphaned rows), and drop the 4 unused
/// secondary indexes on `entries`.
fn migrate_v4_to_v5(conn: &Connection) -> Result<()> {
    conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
    let res = (|| -> Result<()> {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS local_file_ids (
                entry_id   TEXT PRIMARY KEY,
                volume_id  TEXT NOT NULL,
                file_id    TEXT NOT NULL,
                updated_at INTEGER NOT NULL,
                UNIQUE (volume_id, file_id)
            );
            CREATE TABLE local_file_ids_v5 (
                entry_id   TEXT PRIMARY KEY,
                volume_id  TEXT NOT NULL,
                file_id    TEXT NOT NULL,
                updated_at INTEGER NOT NULL,
                UNIQUE (volume_id, file_id),
                FOREIGN KEY (entry_id) REFERENCES entries(id) ON DELETE CASCADE
            );
            INSERT INTO local_file_ids_v5 (entry_id, volume_id, file_id, updated_at)
            SELECT entry_id, volume_id, file_id, updated_at
            FROM local_file_ids
            WHERE entry_id IN (SELECT id FROM entries);
            DROP TABLE local_file_ids;
            ALTER TABLE local_file_ids_v5 RENAME TO local_file_ids;
            DROP INDEX IF EXISTS idx_entries_rel_path;
            DROP INDEX IF EXISTS idx_entries_status;
            DROP INDEX IF EXISTS idx_entries_quick_hash;
            DROP INDEX IF EXISTS idx_entries_content_hash;",
        )?;
        tx.execute_batch(SCHEMA_SQL)?;
        tx.execute_batch("PRAGMA user_version = 5;")?;
        tx.commit()?;
        Ok(())
    })();
    let _ = conn.execute_batch("PRAGMA foreign_keys = ON;");
    res
}

/// Migrate schema v5 -> v6: add `saved_views` and `tag_aliases` tables (with `idx_tag_aliases_lower`).
fn migrate_v5_to_v6(conn: &Connection) -> Result<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    tx.execute_batch(SCHEMA_SQL)?;
    tx.execute_batch("PRAGMA user_version = 6;")?;
    tx.commit()?;
    Ok(())
}
