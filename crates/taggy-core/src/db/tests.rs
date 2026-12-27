use std::collections::HashSet;

use rusqlite::{Connection, params};

use super::schema::init_connection;
use super::*;
use crate::domain::{DomainPatch, EntryKind, EntryStatus, TagState};
use crate::error::TaggyError;
use crate::id::{EntryId, SavedViewId, TagId};
use crate::os_id::OsFileId;

#[test]
fn fresh_database_initializes_to_current_version() {
    let conn = Connection::open_in_memory().unwrap();
    init_connection(&conn).unwrap();

    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, DB_VERSION);
    assert!(is_domain_empty(&conn).unwrap());
    assert!(load_local_file_ids(&conn).unwrap().is_empty());
    assert!(load_media_meta_cache(&conn).unwrap().is_empty());
}

#[test]
fn newer_database_version_errors_without_dropping_data() {
    let conn = Connection::open_in_memory().unwrap();
    let future_version = DB_VERSION + 1;
    conn.execute_batch(&format!(
        "CREATE TABLE tags (id TEXT PRIMARY KEY, name TEXT);
             INSERT INTO tags (id, name) VALUES ('t1', 'keep-me');
             PRAGMA user_version = {future_version};"
    ))
    .unwrap();

    let err = init_connection(&conn).unwrap_err();
    assert!(matches!(
        err,
        TaggyError::DatabaseTooNew {
            db_version,
            app_version,
        } if db_version == future_version && app_version == DB_VERSION
    ));

    let preserved: String = conn
        .query_row("SELECT name FROM tags WHERE id = 't1'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(preserved, "keep-me");
}

#[test]
fn older_unrecognized_database_version_errors_without_dropping_data() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE tags (id TEXT PRIMARY KEY, name TEXT);
             INSERT INTO tags (id, name) VALUES ('t1', 'legacy-row');
             PRAGMA user_version = 2;",
    )
    .unwrap();

    let err = init_connection(&conn).unwrap_err();
    assert!(matches!(
        err,
        TaggyError::UnsupportedDatabaseVersion {
            db_version: 2,
            app_version,
        } if app_version == DB_VERSION
    ));

    let preserved: String = conn
        .query_row("SELECT name FROM tags WHERE id = 't1'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(preserved, "legacy-row");
}

#[test]
fn local_file_ids_replaces_conflicting_entry_or_inode() {
    let mut conn = open_in_memory().unwrap();
    let e1 = EntryId::new_v7();
    let e2 = EntryId::new_v7();
    for (eid, rel) in [(e1, "a.png"), (e2, "b.png")] {
        conn.execute(
            "INSERT INTO entries (id, rel_path, kind, status) VALUES (?1, ?2, 'file', 'present')",
            params![eid.to_string(), rel],
        )
        .unwrap();
    }
    let fid_a = OsFileId {
        volume_id: "dev:1".into(),
        file_id: "ino:10".into(),
    };
    let fid_b = OsFileId {
        volume_id: "dev:1".into(),
        file_id: "ino:20".into(),
    };

    set_local_file_id(&mut conn, e1, &fid_a, 100).unwrap();
    assert_eq!(load_local_file_ids(&conn).unwrap().get(&e1), Some(&fid_a));

    set_local_file_id(&mut conn, e2, &fid_a, 200).unwrap();
    let loaded = load_local_file_ids(&conn).unwrap();
    assert!(!loaded.contains_key(&e1));
    assert_eq!(loaded.get(&e2), Some(&fid_a));

    set_local_file_id(&mut conn, e2, &fid_b, 300).unwrap();
    assert_eq!(load_local_file_ids(&conn).unwrap().get(&e2), Some(&fid_b));

    delete_local_file_id(&conn, e2).unwrap();
    assert!(load_local_file_ids(&conn).unwrap().is_empty());
}

#[test]
fn unified_media_meta_upsert_rename_delete_and_dims_compat() {
    let mut conn = open_in_memory().unwrap();
    upsert_media_meta(
        &mut conn,
        &[
            (
                "dir/clip.mp4".into(),
                MediaMeta {
                    size: 500,
                    mtime_ms: 42,
                    width: Some(1920),
                    height: Some(1080),
                    duration_ms: Some(12_345),
                },
            ),
            (
                "dir_other/b.png".into(),
                MediaMeta {
                    size: 200,
                    mtime_ms: 20,
                    width: Some(100),
                    height: Some(100),
                    duration_ms: None,
                },
            ),
        ],
    )
    .unwrap();

    // upsert_media_dims with same size/mtime preserves duration_ms.
    upsert_media_dims(
        &mut conn,
        &[("dir/clip.mp4".into(), 500, 42, Some((1920, 1080)))],
    )
    .unwrap();
    assert_eq!(
        get_media_meta(&conn, "dir/clip.mp4")
            .unwrap()
            .unwrap()
            .duration_ms,
        Some(12_345)
    );

    // Rename migrates both dimensions and duration_ms.
    rename_media_meta(&mut conn, "dir", "renamed").unwrap();
    assert!(get_media_meta(&conn, "dir/clip.mp4").unwrap().is_none());
    assert_eq!(
        get_media_meta(&conn, "renamed/clip.mp4").unwrap(),
        Some(MediaMeta {
            size: 500,
            mtime_ms: 42,
            width: Some(1920),
            height: Some(1080),
            duration_ms: Some(12_345),
        })
    );

    // upsert_media_dims with changed size clears stale duration_ms.
    upsert_media_dims(
        &mut conn,
        &[("renamed/clip.mp4".into(), 999, 42, Some((1280, 720)))],
    )
    .unwrap();
    assert_eq!(
        get_media_meta(&conn, "renamed/clip.mp4")
            .unwrap()
            .unwrap()
            .duration_ms,
        None
    );

    delete_media_meta(&conn, "renamed").unwrap();
    assert!(get_media_meta(&conn, "renamed/clip.mp4").unwrap().is_none());
    assert!(get_media_meta(&conn, "dir_other/b.png").unwrap().is_some());
}

#[test]
fn recent_tags_upsert_prunes_cascades_and_upgrades_existing_v3_db() {
    let mut conn = open_in_memory().unwrap();
    let t1 = TagId::new_v7();
    let t2 = TagId::new_v7();
    let t3 = TagId::new_v7();
    for (id, name) in [(t1, "a"), (t2, "b"), (t3, "c")] {
        conn.execute(
            "INSERT INTO tags (id, name, is_divider, sort_order) VALUES (?1, ?2, 0, 0)",
            params![id.to_string(), name],
        )
        .unwrap();
    }

    upsert_recent_tag(&mut conn, t1, 100, 2).unwrap();
    upsert_recent_tag(&mut conn, t2, 200, 2).unwrap();
    upsert_recent_tag(&mut conn, t3, 300, 2).unwrap();

    let loaded = load_recent_tags(&conn).unwrap();
    assert_eq!(loaded.len(), 2);
    assert!(!loaded.contains_key(&t1));
    assert_eq!(loaded.get(&t2), Some(&200));
    assert_eq!(loaded.get(&t3), Some(&300));

    // Deleting a tag cascades into local_recent_tags.
    conn.execute("DELETE FROM tags WHERE id = ?1", params![t3.to_string()])
        .unwrap();
    let after_delete = load_recent_tags(&conn).unwrap();
    assert_eq!(after_delete.len(), 1);
    assert_eq!(after_delete.get(&t2), Some(&200));

    // Existing v3 DB without local_recent_tags gets upgraded non-destructively.
    conn.execute("DROP TABLE local_recent_tags", []).unwrap();
    init_connection(&conn).unwrap();
    assert!(load_recent_tags(&conn).unwrap().is_empty());
    let tag_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM tags", [], |r| r.get(0))
        .unwrap();
    assert_eq!(tag_count, 2);
}

#[test]
fn upgrades_v3_database_to_v4_preserving_entries_and_tags() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
             CREATE TABLE tags (
                 id         TEXT PRIMARY KEY,
                 name       TEXT NOT NULL,
                 parent_id  TEXT,
                 color      TEXT,
                 is_divider INTEGER NOT NULL DEFAULT 0,
                 sort_order INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE entries (
                 id           TEXT PRIMARY KEY,
                 rel_path     TEXT NOT NULL UNIQUE,
                 kind         TEXT NOT NULL,
                 status       TEXT NOT NULL,
                 size         INTEGER,
                 mtime_ms     INTEGER,
                 quick_hash   TEXT,
                 content_hash TEXT,
                 dir_sig_json TEXT
             );
             CREATE TABLE entry_tags (
                 entry_id TEXT NOT NULL,
                 tag_id   TEXT NOT NULL,
                 PRIMARY KEY (entry_id, tag_id),
                 FOREIGN KEY (entry_id) REFERENCES entries(id) ON DELETE CASCADE,
                 FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
             );
             INSERT INTO tags (id, name) VALUES ('t1', 'fav');
             INSERT INTO entries (id, rel_path, kind, status, size, mtime_ms)
             VALUES ('e1', '2.png', 'file', 'missing', 10, 100);
             INSERT INTO entry_tags (entry_id, tag_id) VALUES ('e1', 't1');
             PRAGMA user_version = 3;",
    )
    .unwrap();

    init_connection(&conn).unwrap();

    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, DB_VERSION);
    let fk: i32 = conn
        .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
        .unwrap();
    assert_eq!(fk, 1);

    let tag_links: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM entry_tags WHERE entry_id = 'e1' AND tag_id = 't1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tag_links, 1);

    // A present entry can now coexist with a missing entry at the same rel_path.
    conn.execute(
        "INSERT INTO entries (id, rel_path, kind, status, size, mtime_ms)
             VALUES ('e2', '2.png', 'file', 'present', 20, 200)",
        [],
    )
    .unwrap();

    // Two present entries at the same rel_path must still be rejected.
    let dup_present = conn.execute(
        "INSERT INTO entries (id, rel_path, kind, status, size, mtime_ms)
             VALUES ('e3', '2.png', 'file', 'present', 30, 300)",
        [],
    );
    assert!(dup_present.is_err());
}

#[test]
fn init_connection_sets_pragmas_and_immediate_tx_handles_contention() {
    let dir = tempfile::tempdir().unwrap();
    let db_file = dir.path().join("taggy.sqlite");
    let conn1 = open_db(&db_file).unwrap();

    let busy: i64 = conn1
        .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
        .unwrap();
    let journal: String = conn1
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    let sync: i64 = conn1
        .query_row("PRAGMA synchronous", [], |r| r.get(0))
        .unwrap();
    let fk: i64 = conn1
        .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
        .unwrap();
    assert_eq!(busy, 5000);
    assert_eq!(journal.to_lowercase(), "wal");
    assert_eq!(sync, 1); // NORMAL
    assert_eq!(fk, 1);

    // Hold an IMMEDIATE write transaction on conn1 briefly while conn2 executes a patch.
    // With BEGIN IMMEDIATE + busy_timeout, conn2 waits instead of failing with SQLITE_BUSY.
    let (tx_locked, rx_locked) = std::sync::mpsc::channel();
    let db_file_clone = db_file.clone();
    let writer_handle = std::thread::spawn(move || {
        let mut conn2 = open_db(&db_file_clone).unwrap();
        rx_locked.recv().unwrap();
        let mut patch = DomainPatch::default();
        let tid = TagId::new_v7();
        patch.tags.insert(
            tid,
            (
                None,
                Some(TagState {
                    id: tid,
                    parent_id: None,
                    is_divider: false,
                    name: "contended".into(),
                    color: None,
                    sort_order: 0,
                }),
            ),
        );
        apply_domain_patch(&mut conn2, &patch, true).unwrap();
        tid
    });

    conn1.execute_batch("BEGIN IMMEDIATE;").unwrap();
    tx_locked.send(()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(120));
    conn1.execute_batch("COMMIT;").unwrap();

    let written_tid = writer_handle.join().unwrap();
    let state = load_domain_state(&conn1).unwrap();
    assert!(state.tags.contains_key(&written_tid));
}

#[test]
fn file_backed_v3_upgrade_creates_backup_and_checks_foreign_keys() {
    let dir = tempfile::tempdir().unwrap();
    let db_file = dir.path().join("taggy.sqlite");
    {
        let conn = Connection::open(&db_file).unwrap();
        conn.execute_batch(
                "PRAGMA foreign_keys = ON;
                 CREATE TABLE tags (
                     id TEXT PRIMARY KEY, name TEXT NOT NULL, parent_id TEXT,
                     color TEXT, is_divider INTEGER NOT NULL DEFAULT 0, sort_order INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE entries (
                     id TEXT PRIMARY KEY, rel_path TEXT NOT NULL UNIQUE, kind TEXT NOT NULL,
                     status TEXT NOT NULL, size INTEGER, mtime_ms INTEGER,
                     quick_hash TEXT, content_hash TEXT, dir_sig_json TEXT
                 );
                 CREATE TABLE entry_tags (
                     entry_id TEXT NOT NULL, tag_id TEXT NOT NULL,
                     PRIMARY KEY (entry_id, tag_id),
                     FOREIGN KEY (entry_id) REFERENCES entries(id) ON DELETE CASCADE,
                     FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
                 );
                 INSERT INTO tags (id, name) VALUES ('t1', 'fav');
                 INSERT INTO entries (id, rel_path, kind, status) VALUES ('e1', 'a.png', 'file', 'present');
                 INSERT INTO entry_tags (entry_id, tag_id) VALUES ('e1', 't1');
                 PRAGMA user_version = 3;",
            )
            .unwrap();
    }

    let conn = open_db(&db_file).unwrap();
    let bak_file = dir.path().join("taggy.sqlite.v3.bak");
    assert!(bak_file.is_file(), "expected pre-migration backup file");

    // Backup contains original v3 schema version and rows.
    let bak_conn = Connection::open(&bak_file).unwrap();
    let bak_ver: i32 = bak_conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(bak_ver, 3);
    drop(bak_conn);
    drop(conn);

    // Corrupt FK row should be caught by post-migration foreign_key_check.
    let bad_file = dir.path().join("bad.sqlite");
    {
        let conn = Connection::open(&bad_file).unwrap();
        conn.execute_batch(
                "PRAGMA foreign_keys = OFF;
                 CREATE TABLE tags (
                     id TEXT PRIMARY KEY, name TEXT NOT NULL, parent_id TEXT,
                     color TEXT, is_divider INTEGER NOT NULL DEFAULT 0, sort_order INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE entries (
                     id TEXT PRIMARY KEY, rel_path TEXT NOT NULL UNIQUE, kind TEXT NOT NULL,
                     status TEXT NOT NULL, size INTEGER, mtime_ms INTEGER,
                     quick_hash TEXT, content_hash TEXT, dir_sig_json TEXT
                 );
                 CREATE TABLE entry_tags (
                     entry_id TEXT NOT NULL, tag_id TEXT NOT NULL,
                     PRIMARY KEY (entry_id, tag_id),
                     FOREIGN KEY (entry_id) REFERENCES entries(id) ON DELETE CASCADE,
                     FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
                 );
                 INSERT INTO entry_tags (entry_id, tag_id) VALUES ('ghost_e', 'ghost_t');
                 PRAGMA user_version = 3;",
            )
            .unwrap();
    }
    let err = open_db(&bad_file).unwrap_err();
    assert!(matches!(err, TaggyError::DatabaseIntegrity(_)));
}

#[test]
fn load_domain_state_reports_corrupt_and_coerced_rows() {
    let conn = open_in_memory().unwrap();
    let good_tag = TagId::new_v7();
    let good_entry = EntryId::new_v7();

    conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
    conn.execute(
        "INSERT INTO tags (id, name, parent_id) VALUES (?1, 'valid', 'not-a-uuid')",
        params![good_tag.to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO tags (id, name) VALUES ('bad-tag-uuid', 'broken')",
        [],
    )
    .unwrap();
    conn.execute(
            "INSERT INTO entries (id, rel_path, kind, status) VALUES (?1, 'ok.png', 'weird_kind', 'weird_status')",
            params![good_entry.to_string()],
        )
        .unwrap();
    conn.execute(
            "INSERT INTO entries (id, rel_path, kind, status) VALUES ('bad-entry-uuid', 'bad.png', 'file', 'present')",
            [],
        )
        .unwrap();
    conn.execute(
        "INSERT INTO entry_tags (entry_id, tag_id) VALUES (?1, ?2)",
        params![good_entry.to_string(), good_tag.to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO entry_tags (entry_id, tag_id) VALUES ('bad-entry-uuid', ?1)",
        params![good_tag.to_string()],
    )
    .unwrap();

    let (state, diag) = load_domain_state_with_diagnostics(&conn).unwrap();
    assert_eq!(diag.skipped_tags, 1);
    assert_eq!(diag.invalid_tag_parents, 1);
    assert_eq!(diag.skipped_entries, 1);
    assert_eq!(diag.invalid_entry_kinds, 1);
    assert_eq!(diag.invalid_entry_statuses, 1);
    assert_eq!(diag.skipped_entry_tags, 1);
    assert_eq!(diag.total_issues(), 6);
    assert!(!diag.is_clean());
    assert_eq!(state.tags.len(), 1);
    assert_eq!(state.entries.len(), 1);
    assert_eq!(state.entries[&good_entry].kind, EntryKind::File);
    assert_eq!(state.entries[&good_entry].status, EntryStatus::Present);
}

#[test]
fn upgrades_v4_to_v5_drops_unused_indexes_cascades_file_ids_and_creates_backup() {
    let dir = tempfile::tempdir().unwrap();
    let db_file = dir.path().join("v4.sqlite");
    let e1 = EntryId::new_v7();
    let orphan = EntryId::new_v7();
    {
        let conn = Connection::open(&db_file).unwrap();
        conn.execute_batch(
                "PRAGMA foreign_keys = ON;
                 CREATE TABLE tags (
                     id TEXT PRIMARY KEY, name TEXT NOT NULL, parent_id TEXT,
                     color TEXT, is_divider INTEGER NOT NULL DEFAULT 0, sort_order INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE INDEX idx_tags_parent ON tags(parent_id);
                 CREATE TABLE entries (
                     id TEXT PRIMARY KEY, rel_path TEXT NOT NULL, kind TEXT NOT NULL,
                     status TEXT NOT NULL, size INTEGER, mtime_ms INTEGER,
                     quick_hash TEXT, content_hash TEXT, dir_sig_json TEXT
                 );
                 CREATE INDEX idx_entries_rel_path ON entries(rel_path);
                 CREATE UNIQUE INDEX idx_entries_present_rel_path ON entries(rel_path) WHERE status = 'present';
                 CREATE INDEX idx_entries_status ON entries(status);
                 CREATE INDEX idx_entries_quick_hash ON entries(quick_hash);
                 CREATE INDEX idx_entries_content_hash ON entries(content_hash);
                 CREATE TABLE entry_tags (
                     entry_id TEXT NOT NULL, tag_id TEXT NOT NULL,
                     PRIMARY KEY (entry_id, tag_id),
                     FOREIGN KEY (entry_id) REFERENCES entries(id) ON DELETE CASCADE,
                     FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
                 );
                 CREATE INDEX idx_entry_tags_tag ON entry_tags(tag_id);
                 CREATE TABLE local_file_ids (
                     entry_id TEXT PRIMARY KEY, volume_id TEXT NOT NULL,
                     file_id TEXT NOT NULL, updated_at INTEGER NOT NULL,
                     UNIQUE (volume_id, file_id)
                 );
                 CREATE TABLE local_media_meta (
                     rel_path TEXT PRIMARY KEY, size INTEGER NOT NULL, mtime_ms INTEGER NOT NULL,
                     width INTEGER, height INTEGER, duration_ms INTEGER
                 );
                 CREATE TABLE local_recent_tags (
                     tag_id TEXT PRIMARY KEY, last_used_at INTEGER NOT NULL,
                     FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
                 );
                 CREATE INDEX idx_local_recent_tags_used ON local_recent_tags(last_used_at DESC);
                 PRAGMA user_version = 4;",
            )
            .unwrap();
        conn.execute(
                "INSERT INTO entries (id, rel_path, kind, status) VALUES (?1, 'keep.png', 'file', 'present')",
                params![e1.to_string()],
            )
            .unwrap();
        conn.execute(
                "INSERT INTO local_file_ids (entry_id, volume_id, file_id, updated_at) VALUES (?1, 'v1', 'f1', 100)",
                params![e1.to_string()],
            )
            .unwrap();
        conn.execute(
                "INSERT INTO local_file_ids (entry_id, volume_id, file_id, updated_at) VALUES (?1, 'v1', 'f2', 100)",
                params![orphan.to_string()],
            )
            .unwrap();
    }

    let mut conn = open_db(&db_file).unwrap();
    let bak_file = dir.path().join("v4.sqlite.v4.bak");
    assert!(bak_file.is_file(), "expected v4 pre-migration backup");

    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, DB_VERSION);

    // Orphan row was filtered out during migration; valid row preserved.
    let file_ids = load_local_file_ids(&conn).unwrap();
    assert_eq!(file_ids.len(), 1);
    assert!(file_ids.contains_key(&e1));
    assert!(!file_ids.contains_key(&orphan));

    // Exactly the 5 retained explicit indexes exist in sqlite_master.
    let mut stmt = conn
        .prepare(
            "SELECT name FROM sqlite_master
                 WHERE type = 'index' AND name NOT LIKE 'sqlite_autoindex_%'
                 ORDER BY name",
        )
        .unwrap();
    let indexes: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    drop(stmt);
    assert_eq!(
        indexes,
        vec![
            "idx_entries_present_rel_path",
            "idx_entry_tags_tag",
            "idx_local_recent_tags_used",
            "idx_tag_aliases_lower",
            "idx_tags_parent",
        ]
    );

    // Deleting an entry (or replacing domain state) cascades into local_file_ids.
    conn.execute("DELETE FROM entries WHERE id = ?1", params![e1.to_string()])
        .unwrap();
    assert!(load_local_file_ids(&conn).unwrap().is_empty());

    // Inserting a local_file_ids row for a non-existent entry is rejected by FK.
    let orphan_insert = set_local_file_id(
        &mut conn,
        orphan,
        &OsFileId {
            volume_id: "v1".into(),
            file_id: "f9".into(),
        },
        200,
    );
    assert!(orphan_insert.is_err());
}

#[test]
fn upgrades_v5_to_v6_creates_saved_views_and_tag_aliases_with_backup() {
    let dir = tempfile::tempdir().unwrap();
    let db_file = dir.path().join("v5.sqlite");
    let t1 = TagId::new_v7();
    let missing_tag = TagId::new_v7();
    {
        let conn = Connection::open(&db_file).unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE tags (
                 id TEXT PRIMARY KEY, name TEXT NOT NULL, parent_id TEXT,
                 color TEXT, is_divider INTEGER NOT NULL DEFAULT 0, sort_order INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX idx_tags_parent ON tags(parent_id);
             CREATE TABLE entries (
                 id TEXT PRIMARY KEY, rel_path TEXT NOT NULL, kind TEXT NOT NULL,
                 status TEXT NOT NULL, size INTEGER, mtime_ms INTEGER,
                 quick_hash TEXT, content_hash TEXT, dir_sig_json TEXT
             );
             CREATE UNIQUE INDEX idx_entries_present_rel_path ON entries(rel_path) WHERE status = 'present';
             CREATE TABLE entry_tags (
                 entry_id TEXT NOT NULL, tag_id TEXT NOT NULL,
                 PRIMARY KEY (entry_id, tag_id),
                 FOREIGN KEY (entry_id) REFERENCES entries(id) ON DELETE CASCADE,
                 FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
             );
             CREATE INDEX idx_entry_tags_tag ON entry_tags(tag_id);
             CREATE TABLE local_file_ids (
                 entry_id TEXT PRIMARY KEY, volume_id TEXT NOT NULL,
                 file_id TEXT NOT NULL, updated_at INTEGER NOT NULL,
                 UNIQUE (volume_id, file_id),
                 FOREIGN KEY (entry_id) REFERENCES entries(id) ON DELETE CASCADE
             );
             CREATE TABLE local_media_meta (
                 rel_path TEXT PRIMARY KEY, size INTEGER NOT NULL, mtime_ms INTEGER NOT NULL,
                 width INTEGER, height INTEGER, duration_ms INTEGER
             );
             CREATE TABLE local_recent_tags (
                 tag_id TEXT PRIMARY KEY, last_used_at INTEGER NOT NULL,
                 FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
             );
             CREATE INDEX idx_local_recent_tags_used ON local_recent_tags(last_used_at DESC);
             PRAGMA user_version = 5;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO tags (id, name) VALUES (?1, 'drums')",
            params![t1.to_string()],
        )
        .unwrap();
    }

    let conn = open_db(&db_file).unwrap();
    let bak_file = dir.path().join("v5.sqlite.v5.bak");
    assert!(bak_file.is_file(), "expected v5 pre-migration backup");

    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 6);

    // Both new tables are usable and FK-enforced.
    let sv_id = SavedViewId::new_v7();
    conn.execute(
        "INSERT INTO saved_views (id, name, query, sort_order, dir_scope, dir_recursive, sort_idx)
         VALUES (?1, 'Drums', 'tag:drums', 'name_asc', 'samples', 1, 0)",
        params![sv_id.to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO tag_aliases (tag_id, alias, alias_lower) VALUES (?1, 'Perc', 'perc')",
        params![t1.to_string()],
    )
    .unwrap();
    let orphan_alias = conn.execute(
        "INSERT INTO tag_aliases (tag_id, alias, alias_lower) VALUES (?1, 'Bad', 'bad')",
        params![missing_tag.to_string()],
    );
    assert!(orphan_alias.is_err());

    // Deleting tag cascades into tag_aliases.
    conn.execute("DELETE FROM tags WHERE id = ?1", params![t1.to_string()])
        .unwrap();
    let alias_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM tag_aliases", [], |r| r.get(0))
        .unwrap();
    assert_eq!(alias_count, 0);

    // Saved view survives and loads cleanly via load_domain_state.
    let (state, diag) = load_domain_state_with_diagnostics(&conn).unwrap();
    assert!(diag.is_clean());
    assert_eq!(state.saved_views.len(), 1);
    assert_eq!(state.saved_views[&sv_id].name, "Drums");
    assert!(state.saved_views[&sv_id].dir_recursive);
}

#[test]
fn prune_orphan_media_meta_removes_only_stale_paths() {
    let mut conn = open_in_memory().unwrap();
    upsert_media_meta(
        &mut conn,
        &[
            (
                "keep.png".into(),
                MediaMeta {
                    size: 10,
                    mtime_ms: 1,
                    width: Some(100),
                    height: Some(100),
                    duration_ms: None,
                },
            ),
            (
                "gone.png".into(),
                MediaMeta {
                    size: 20,
                    mtime_ms: 2,
                    width: Some(200),
                    height: Some(200),
                    duration_ms: None,
                },
            ),
            (
                "sub/also_gone.mp4".into(),
                MediaMeta {
                    size: 30,
                    mtime_ms: 3,
                    width: Some(640),
                    height: Some(480),
                    duration_ms: Some(1000),
                },
            ),
        ],
    )
    .unwrap();

    let live: HashSet<String> = ["keep.png".to_string()].into_iter().collect();
    let pruned = prune_orphan_media_meta(&mut conn, &live).unwrap();
    assert_eq!(pruned, 2);
    assert!(get_media_meta(&conn, "keep.png").unwrap().is_some());
    assert!(get_media_meta(&conn, "gone.png").unwrap().is_none());
    assert!(
        get_media_meta(&conn, "sub/also_gone.mp4")
            .unwrap()
            .is_none()
    );
    assert_eq!(prune_orphan_media_meta(&mut conn, &live).unwrap(), 0);
}
