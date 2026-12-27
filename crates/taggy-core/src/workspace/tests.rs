use super::*;
use crate::domain::{DeleteTagMode, DomainPatch, EntryStatus};
use crate::os_id::OsFileId;
use crate::query::SortOrder;
use crate::undo::MAX_UNDO_STEPS;
use crate::workspace_fs::{legacy_index_db_path, legacy_oplog_dir, local_dir};
use tempfile::tempdir;

#[test]
fn multi_root_and_cross_level_duplicate_names() {
    let dir = tempdir().unwrap();
    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let foo = ws.create_tag(None, "foo", None).unwrap();
    let bar = ws.create_tag(None, "bar", None).unwrap();
    let foo_bar = ws.create_tag(Some(foo), "bar", None).unwrap();
    let bar_foo = ws.create_tag(Some(bar), "foo", None).unwrap();

    assert_ne!(foo_bar, bar_foo);
    assert_eq!(ws.tag_full_path(foo_bar).unwrap(), "foo/bar");
    assert_eq!(ws.tag_full_path(bar_foo).unwrap(), "bar/foo");
    assert_eq!(ws.resolve_tag_path("foo/bar").unwrap(), Some(foo_bar));
    assert_eq!(ws.resolve_tag_path("bar/foo").unwrap(), Some(bar_foo));
    assert!(matches!(
        ws.create_tag(None, "FOO", None),
        Err(TaggyError::DuplicateTagName(_))
    ));
}

#[test]
fn antichain_semantics_and_promote_to_parent() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.wav"), b"audio").unwrap();
    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let foo = ws.ensure_tag_path("foo").unwrap();
    let bar = ws.ensure_tag_path("foo/bar").unwrap();
    let e = ws.tag_path("a.wav", EntryKind::File, foo).unwrap();
    assert_eq!(ws.entry_explicit_tags(e), vec![foo]);

    ws.tag_entry(e, bar).unwrap();
    assert_eq!(ws.entry_explicit_tags(e), vec![bar]);
    assert!(ws.entry_effective_tags(e).contains(&foo));
    assert!(ws.entry_effective_tags(e).contains(&bar));

    // Tag foo again -> no-op (never downgrades)
    ws.tag_entry(e, foo).unwrap();
    assert_eq!(ws.entry_explicit_tags(e), vec![bar]);

    assert_eq!(
        ws.tag_counts()[&foo],
        TagCounts {
            subtree: 1,
            direct: 0
        }
    );
    assert_eq!(
        ws.tag_counts()[&bar],
        TagCounts {
            subtree: 1,
            direct: 1
        }
    );

    ws.promote_entry_tag_to_parent(e, bar).unwrap();
    assert_eq!(ws.entry_explicit_tags(e), vec![foo]);
    assert_eq!(
        ws.tag_counts()[&foo],
        TagCounts {
            subtree: 1,
            direct: 1
        }
    );
    assert_eq!(
        ws.tag_counts()[&bar],
        TagCounts {
            subtree: 0,
            direct: 0
        }
    );

    ws.promote_entry_tag_to_parent(e, foo).unwrap();
    assert!(ws.state().present_path_to_entry.is_empty());
    assert!(ws.state().entries.is_empty());
}

#[test]
fn move_tag_rejects_cycles_and_recanonicalizes() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("track.wav"), b"audio").unwrap();
    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let a = ws.ensure_tag_path("a").unwrap();
    let a1 = ws.ensure_tag_path("a/1").unwrap();
    let b = ws.ensure_tag_path("b").unwrap();

    assert!(matches!(
        ws.move_tag(a, Some(a1)),
        Err(TaggyError::CycleDetected)
    ));

    let e = ws.tag_path("track.wav", EntryKind::File, a).unwrap();
    ws.tag_entry(e, b).unwrap();
    assert_eq!(ws.entry_explicit_tags(e).len(), 2);

    ws.move_tag(b, Some(a)).unwrap();
    assert_eq!(ws.entry_explicit_tags(e), vec![b]);
    assert_eq!(ws.tag_full_path(b).unwrap(), "a/b");
}

#[test]
fn dividers_unnamed_named_reordering_and_parent_constraints() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("track.wav"), b"audio").unwrap();
    let mut ws = Workspace::init_and_open(dir.path()).unwrap();

    let d1 = ws.create_divider(None, "").unwrap();
    let d2 = ws.create_divider(None, "   ").unwrap();
    let d3 = ws.create_divider(None, "Misc").unwrap();
    let d4 = ws.create_divider(None, "Misc").unwrap();
    assert_eq!(ws.get_tag(d1).unwrap().name, "");
    assert_eq!(ws.get_tag(d2).unwrap().name, "");
    assert_eq!(ws.get_tag(d3).unwrap().name, "Misc");
    assert_eq!(ws.get_tag(d4).unwrap().name, "Misc");

    ws.rename_tag(d1, "Mood").unwrap();
    assert_eq!(ws.get_tag(d1).unwrap().name, "Mood");
    ws.rename_tag(d1, "").unwrap();
    assert_eq!(ws.get_tag(d1).unwrap().name, "");

    assert!(matches!(
        ws.tag_path("track.wav", EntryKind::File, d3),
        Err(TaggyError::CannotTagDivider(_))
    ));
    assert!(matches!(
        ws.create_tag(Some(d3), "warm", None),
        Err(TaggyError::CannotTagDivider(_))
    ));
    assert!(matches!(
        ws.create_divider(Some(d3), "inner"),
        Err(TaggyError::CannotTagDivider(_))
    ));

    let music = ws.create_tag(None, "music", None).unwrap();
    let warm = ws.create_tag(Some(music), "warm", None).unwrap();
    assert!(matches!(
        ws.move_tag(warm, Some(d3)),
        Err(TaggyError::CannotTagDivider(_))
    ));
    let eid = ws.tag_path("track.wav", EntryKind::File, warm).unwrap();

    let d_child = ws.create_divider(Some(music), "Vibe").unwrap();
    ws.reorder_tag(d_child, Some(music), Some(warm), None)
        .unwrap();
    let child_order = |w: &Workspace| -> Vec<(bool, String)> {
        w.list_tags()
            .into_iter()
            .filter(|t| t.parent_id == Some(music))
            .map(|t| (t.is_divider, t.name))
            .collect()
    };
    assert_eq!(
        child_order(&ws),
        vec![(true, "Vibe".into()), (false, "warm".into())]
    );
    ws.nudge_tag_order(d_child, 1).unwrap();
    assert_eq!(
        child_order(&ws),
        vec![(false, "warm".into()), (true, "Vibe".into())]
    );

    ws.delete_tag(music, DeleteTagMode::PromoteChildren)
        .unwrap();
    assert!(ws.get_tag(d_child).unwrap().is_divider);
    assert_eq!(ws.get_tag(d_child).unwrap().parent_id, None);
    assert_eq!(ws.get_tag(warm).unwrap().parent_id, None);
    assert_eq!(ws.entry_explicit_tags(eid), vec![warm]);

    ws.delete_tag(d_child, DeleteTagMode::PromoteChildren)
        .unwrap();
    assert!(ws.get_tag(d_child).is_err());
    assert_eq!(ws.entry_explicit_tags(eid), vec![warm]);
}

#[test]
fn merge_tags_transfers_entries_children_and_enforces_antichain() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("hit.wav"), b"hit").unwrap();
    std::fs::write(dir.path().join("both.wav"), b"both").unwrap();
    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let sfx = ws.ensure_tag_path("sfx").unwrap();
    let sfx_dup = ws.ensure_tag_path("sfx_dup").unwrap();
    let boom = ws.create_tag(Some(sfx_dup), "boom", None).unwrap();

    let e1 = ws.tag_path("hit.wav", EntryKind::File, sfx_dup).unwrap();
    let e2 = ws.tag_path("both.wav", EntryKind::File, sfx).unwrap();
    ws.tag_entry(e2, sfx_dup).unwrap();

    ws.merge_tags(sfx_dup, sfx).unwrap();

    assert!(ws.get_tag(sfx_dup).is_err());
    assert_eq!(ws.tag_full_path(boom).unwrap(), "sfx/boom");
    assert_eq!(ws.entry_explicit_tags(e1), vec![sfx]);
    assert_eq!(ws.entry_explicit_tags(e2), vec![sfx]);
}

#[test]
fn sqlite_wal_persists_across_reopen() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.wav"), b"audio").unwrap();
    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let div = ws.create_divider(None, "Mood").unwrap();
    let warm = ws.create_tag(None, "warm", Some("#ff8800".into())).unwrap();
    let eid = ws.tag_path("a.wav", EntryKind::File, warm).unwrap();
    ws.upsert_media_meta(&[(
        "a.wav".into(),
        MediaMeta {
            size: 5,
            mtime_ms: 123,
            width: Some(100),
            height: Some(200),
            duration_ms: Some(4567),
        },
    )])
    .unwrap();
    drop(ws);

    let ws2 = Workspace::open(dir.path()).unwrap();
    assert!(ws2.get_tag(div).unwrap().is_divider);
    assert_eq!(ws2.get_tag(div).unwrap().name, "Mood");
    assert_eq!(ws2.get_tag(warm).unwrap().color.as_deref(), Some("#ff8800"));
    assert_eq!(ws2.entry_explicit_tags(eid), vec![warm]);
    assert_eq!(
        ws2.get_media_meta("a.wav").unwrap(),
        Some(MediaMeta {
            size: 5,
            mtime_ms: 123,
            width: Some(100),
            height: Some(200),
            duration_ms: Some(4567),
        })
    );
}

#[test]
fn migrates_legacy_oplog_and_local_index_sqlite_once() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("track.wav"), b"legacy-audio").unwrap();

    // Construct a legacy workspace layout without taggy.sqlite.
    std::fs::create_dir_all(legacy_oplog_dir(root)).unwrap();
    std::fs::create_dir_all(local_dir(root)).unwrap();
    WorkspaceConfig::default()
        .save(&crate::workspace_fs::config_path(root))
        .unwrap();

    let t_music = TagId::new_v7();
    let t_div = TagId::new_v7();
    let t_old = TagId::new_v7();
    let e_id = EntryId::new_v7();
    let oplog_lines = [
        serde_json::json!({
            "hlc": "0000000000000100-00000000-dev-a",
            "op_id": "op-1",
            "kind": "create_tag",
            "tag_id": t_music,
            "parent_id": null,
            "name": "music",
            "color": "#336699",
            "sort_order": 1000
        }),
        serde_json::json!({
            "hlc": "0000000000000101-00000000-dev-a",
            "op_id": "op-2",
            "kind": "create_tag",
            "tag_id": t_div,
            "parent_id": null,
            "is_divider": true,
            "name": "Group",
            "sort_order": 2000
        }),
        serde_json::json!({
            "hlc": "0000000000000102-00000000-dev-a",
            "op_id": "op-3",
            "kind": "create_tag",
            "tag_id": t_old,
            "parent_id": null,
            "name": "deleted_tag",
            "sort_order": 3000
        }),
        serde_json::json!({
            "hlc": "0000000000000103-00000000-dev-a",
            "op_id": "op-4",
            "kind": "delete_tag",
            "tag_id": t_old,
            "mode": "promote_children"
        }),
        serde_json::json!({
            "hlc": "0000000000000104-00000000-dev-a",
            "op_id": "op-5",
            "kind": "upsert_entry",
            "entry_id": e_id,
            "entry_kind": "file",
            "rel_path": "track.wav",
            "size": 12,
            "mtime_ms": 999,
            "quick_hash": "legacy-qh",
            "content_hash": "legacy-ch"
        }),
        serde_json::json!({
            "hlc": "0000000000000105-00000000-dev-a",
            "op_id": "op-6",
            "kind": "tag_entry",
            "entry_id": e_id,
            "tag_id": t_music
        }),
    ];
    let mut content = oplog_lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    content.push_str("\n{truncated garbage line");
    std::fs::write(legacy_oplog_dir(root).join("dev-a.jsonl"), content).unwrap();

    // Create legacy .taggy/local/index.sqlite with local_file_ids + local_media_meta.
    let legacy_conn = Connection::open(legacy_index_db_path(root)).unwrap();
    legacy_conn
            .execute_batch(
                "CREATE TABLE local_file_ids (entry_id TEXT PRIMARY KEY, volume_id TEXT NOT NULL, file_id TEXT NOT NULL, updated_at INTEGER NOT NULL);
                 CREATE TABLE local_media_meta (rel_path TEXT PRIMARY KEY, size INTEGER NOT NULL, mtime_ms INTEGER NOT NULL, width INTEGER, height INTEGER);",
            )
            .unwrap();
    legacy_conn
        .execute(
            "INSERT INTO local_file_ids VALUES (?1, 'vol:1', 'hr:42', 777)",
            rusqlite::params![e_id.to_string()],
        )
        .unwrap();
    legacy_conn
        .execute(
            "INSERT INTO local_media_meta VALUES ('photo.png', 2048, 555, 800, 600)",
            [],
        )
        .unwrap();
    drop(legacy_conn);

    assert!(!db_path(root).exists());
    let mut ws = Workspace::open(root).unwrap();
    assert!(db_path(root).is_file());
    assert_eq!(ws.resolve_tag_path("music").unwrap(), Some(t_music));
    assert!(ws.get_tag(t_div).unwrap().is_divider);
    assert!(ws.get_tag(t_old).is_err());
    assert_eq!(ws.entry_explicit_tags(e_id), vec![t_music]);
    assert_eq!(
        ws.state().entries[&e_id].quick_hash.as_deref(),
        Some("legacy-qh")
    );
    assert_eq!(
        ws.get_media_meta("photo.png").unwrap(),
        Some(MediaMeta {
            size: 2048,
            mtime_ms: 555,
            width: Some(800),
            height: Some(600),
            duration_ms: None,
        })
    );
    assert_eq!(
        crate::db::load_local_file_ids(ws.conn())
            .unwrap()
            .get(&e_id),
        Some(&OsFileId {
            volume_id: "vol:1".into(),
            file_id: "hr:42".into(),
        })
    );

    // Mutations after migration persist in taggy.sqlite and are NOT overwritten by old oplog.
    ws.rename_tag(t_music, "audio").unwrap();
    drop(ws);

    let ws2 = Workspace::open(root).unwrap();
    assert_eq!(ws2.resolve_tag_path("audio").unwrap(), Some(t_music));
    assert_eq!(ws2.resolve_tag_path("music").unwrap(), None);
}

#[test]
fn undo_redo_covers_all_tag_and_tagging_mutations() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("a.wav"), b"aaa").unwrap();
    std::fs::write(root.join("b.wav"), b"bbb").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    assert!(!ws.can_undo());
    assert!(!ws.can_redo());

    // create_tag & create_divider
    let root_tag = ws.create_tag(None, "drums", None).unwrap();
    let child_tag = ws.create_tag(Some(root_tag), "kick", None).unwrap();
    let div = ws.create_divider(None, "Section").unwrap();
    assert!(ws.can_undo());

    // rename, recolor, reorder, move
    ws.rename_tag(child_tag, "bd").unwrap();
    ws.recolor_tag(child_tag, Some("#ff0000".into())).unwrap();
    ws.reorder_tag(div, None, Some(root_tag), None).unwrap();
    ws.move_tag(child_tag, None).unwrap();

    // tag_path & tag_paths (batch = single undo step)
    let e1 = ws.tag_path("a.wav", EntryKind::File, root_tag).unwrap();
    let ids = ws
        .tag_paths(
            &[("a.wav", EntryKind::File), ("b.wav", EntryKind::File)],
            child_tag,
        )
        .unwrap();
    assert_eq!(ids.len(), 2);
    let e2 = ids[1];

    // undo batch tag_paths restores both entries atomically
    assert!(ws.undo().unwrap().unwrap().contains("Tag 2 items"));
    assert_eq!(ws.entry_explicit_tags(e1), vec![root_tag]);
    assert!(!ws.state().entries.contains_key(&e2));

    // redo batch tag_paths restores both
    assert!(ws.redo().unwrap().unwrap().contains("Tag 2 items"));
    assert_eq!(ws.entry_explicit_tags(e1), vec![child_tag, root_tag]);
    assert_eq!(ws.entry_explicit_tags(e2), vec![child_tag]);

    // untag_entry (removes last tag -> deletes entry; undo restores entry + tag)
    ws.untag_entry(e2, child_tag).unwrap();
    assert!(!ws.state().entries.contains_key(&e2));
    ws.undo().unwrap();
    assert_eq!(ws.entry_explicit_tags(e2), vec![child_tag]);

    // move child back under root_tag to test promote_entry_tag_to_parent
    ws.move_tag(child_tag, Some(root_tag)).unwrap();
    assert_eq!(ws.entry_explicit_tags(e1), vec![child_tag]);
    ws.promote_entry_tag_to_parent(e1, child_tag).unwrap();
    assert_eq!(ws.entry_explicit_tags(e1), vec![root_tag]);
    ws.undo().unwrap();
    assert_eq!(ws.entry_explicit_tags(e1), vec![child_tag]);

    // merge_tags & undo/redo
    let other = ws.create_tag(None, "perc", None).unwrap();
    ws.merge_tags(child_tag, other).unwrap();
    assert!(ws.get_tag(child_tag).is_err());
    assert_eq!(ws.entry_explicit_tags(e1), vec![other]);
    ws.undo().unwrap();
    assert!(ws.get_tag(child_tag).is_ok());
    assert_eq!(ws.entry_explicit_tags(e1), vec![child_tag]);
    ws.redo().unwrap();
    assert!(ws.get_tag(child_tag).is_err());

    // delete_tag (Cascade) & undo
    ws.delete_tag(other, DeleteTagMode::Cascade).unwrap();
    assert!(ws.get_tag(other).is_err());
    assert!(!ws.state().entries.contains_key(&e1));
    ws.undo().unwrap();
    assert!(ws.get_tag(other).is_ok());
    assert_eq!(ws.entry_explicit_tags(e1), vec![other]);

    // purge_missing & undo
    std::fs::remove_file(root.join("a.wav")).unwrap();
    let vr = ws.reconcile().unwrap();
    assert_eq!(vr.marked_missing, 1);
    // reconcile MUST NOT clear redo or push onto undo stack
    assert!(ws.undo_label().unwrap().contains("Merge tag"));
    assert!(ws.redo_label().unwrap().contains("Delete tag"));
    ws.purge_missing(e1).unwrap();
    assert_eq!(ws.missing_count(), 0);
    ws.undo().unwrap();
    assert_eq!(ws.missing_count(), 1);
    assert_eq!(ws.entry_explicit_tags(e1), vec![other]);

    // Verify SQLite matches in-memory state after reopening.
    drop(ws);
    let ws2 = Workspace::open(root).unwrap();
    assert_eq!(ws2.missing_count(), 1);
    assert_eq!(ws2.entry_explicit_tags(e1), vec![other]);
}

#[test]
fn undo_after_external_rename_preserves_reconciled_path() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("orig.wav"), b"hello").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    let t1 = ws.create_tag(None, "alpha", None).unwrap();
    let t2 = ws.create_tag(None, "beta", None).unwrap();
    let eid = ws.tag_path("orig.wav", EntryKind::File, t1).unwrap();
    ws.tag_entry(eid, t2).unwrap();
    ws.reconcile().unwrap();

    std::fs::rename(root.join("orig.wav"), root.join("moved.wav")).unwrap();
    let rep = ws.reconcile().unwrap();
    assert_eq!(rep.moved_l2, 1);
    assert_eq!(ws.state().entries[&eid].rel_path, "moved.wav");

    // Undoing tag_entry for t2 must remove t2 WITHOUT reverting rel_path back to orig.wav.
    ws.undo().unwrap();
    assert_eq!(ws.entry_explicit_tags(eid), vec![t1]);
    assert_eq!(ws.state().entries[&eid].rel_path, "moved.wav");
}

#[test]
fn undo_stack_is_bounded_to_max_steps() {
    let dir = tempdir().unwrap();
    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    for i in 0..(MAX_UNDO_STEPS + 15) {
        ws.create_tag(None, &format!("t{i}"), None).unwrap();
    }
    let mut count = 0;
    while ws.undo().unwrap().is_some() {
        count += 1;
    }
    assert_eq!(count, MAX_UNDO_STEPS);
}

#[test]
fn recent_tags_track_tagging_promote_rename_delete_merge_and_persist() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("a.wav"), b"a").unwrap();
    std::fs::write(root.join("b.wav"), b"b").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    let drums = ws.ensure_tag_path("drums").unwrap();
    let kick = ws.ensure_tag_path("drums/kick").unwrap();
    let synth = ws.ensure_tag_path("synth").unwrap();
    let pad = ws.ensure_tag_path("pad").unwrap();
    assert!(ws.recent_tags().is_empty());

    // tag_path, tag_paths, and tag_entry record monotonic recency timestamps.
    let e_a = ws.tag_path("a.wav", EntryKind::File, synth).unwrap();
    ws.tag_paths(&[("b.wav", EntryKind::File)], kick).unwrap();
    ws.tag_entry(e_a, pad).unwrap();
    let ts_synth = ws.recent_tags()[&synth];
    let ts_kick = ws.recent_tags()[&kick];
    let ts_pad = ws.recent_tags()[&pad];
    assert!(ts_synth < ts_kick && ts_kick < ts_pad);

    // Promoting child tag to parent records parent tag as most recent.
    let e_b = ws.state().present_path_to_entry["b.wav"];
    ws.promote_entry_tag_to_parent(e_b, kick).unwrap();
    let ts_drums = ws.recent_tags()[&drums];
    assert!(ts_drums > ts_pad);

    // Renaming preserves recency by TagId.
    ws.rename_tag(synth, "analog_synth").unwrap();
    assert_eq!(ws.recent_tags().get(&synth), Some(&ts_synth));

    // Merging source into target transfers recency timestamp to target.
    ws.merge_tags(pad, synth).unwrap();
    assert!(!ws.recent_tags().contains_key(&pad));
    assert_eq!(ws.recent_tags().get(&synth), Some(&ts_pad));

    // Deleting a tag removes it from recent_tags.
    ws.delete_tag(kick, DeleteTagMode::PromoteChildren).unwrap();
    assert!(!ws.recent_tags().contains_key(&kick));

    // Persists across Workspace::open.
    drop(ws);
    let ws2 = Workspace::open(root).unwrap();
    assert_eq!(ws2.recent_tags().get(&drums), Some(&ts_drums));
    assert_eq!(ws2.recent_tags().get(&synth), Some(&ts_pad));
    assert!(!ws2.recent_tags().contains_key(&kick));
    assert!(!ws2.recent_tags().contains_key(&pad));
}

#[test]
fn batch_tag_ops_are_single_undo_steps_and_preserve_invariants() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("a.wav"), b"aaa").unwrap();
    std::fs::write(root.join("b.wav"), b"bbb").unwrap();
    std::fs::write(root.join("c.wav"), b"ccc").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    let drums = ws.ensure_tag_path("drums").unwrap();
    let kick = ws.ensure_tag_path("drums/kick").unwrap();
    let snare = ws.ensure_tag_path("drums/snare").unwrap();
    let synth = ws.ensure_tag_path("synth").unwrap();
    let div = ws.create_divider(None, "Section").unwrap();

    // Divider rejection is enforced before mutating anything.
    assert!(matches!(
        ws.tag_paths_multi(&[("a.wav", EntryKind::File)], &[synth, div]),
        Err(TaggyError::CannotTagDivider(_))
    ));
    assert!(ws.state().entries.is_empty());

    // tag_paths_multi canonicalizes antichain within tag_ids (drums + kick -> kick only)
    // and applies multiple tags to multiple paths as ONE undo step.
    let ids = ws
        .tag_paths_multi(
            &[
                ("a.wav", EntryKind::File),
                ("b.wav", EntryKind::File),
                ("a.wav", EntryKind::File),
            ],
            &[drums, kick, synth, kick],
        )
        .unwrap();
    assert_eq!(ids.len(), 3);
    assert_eq!(ids[0], ids[2]);
    let (e_a, e_b) = (ids[0], ids[1]);
    assert_eq!(ws.entry_explicit_tags(e_a), vec![kick, synth]);
    assert_eq!(ws.entry_explicit_tags(e_b), vec![kick, synth]);
    assert!(ws.recent_tags().contains_key(&drums));
    assert!(ws.recent_tags().contains_key(&kick));
    assert!(ws.recent_tags().contains_key(&synth));

    // Single undo reverts ALL tags & newly created entries.
    let label = ws.undo().unwrap().unwrap();
    assert_eq!(label, "Tag 2 items with 2 tags");
    assert!(ws.state().entries.is_empty());

    // Single redo reapplies everything cleanly.
    assert_eq!(ws.redo().unwrap().unwrap(), "Tag 2 items with 2 tags");
    assert_eq!(ws.entry_explicit_tags(e_a), vec![kick, synth]);
    assert_eq!(ws.entry_explicit_tags(e_b), vec![kick, synth]);

    // Tag c.wav with kick only, and add snare to b.wav (so b has kick+snare+synth).
    let e_c = ws.tag_path("c.wav", EntryKind::File, kick).unwrap();
    ws.tag_entry(e_b, snare).unwrap();

    // promote_entries_tag_batch promotes kick -> drums across a, b, c in ONE undo step,
    // respecting antichain on b (snare already covers drums!).
    let promoted = ws
        .promote_entries_tag_batch(&[e_a, e_b, e_c, e_a], kick)
        .unwrap();
    assert_eq!(promoted, 3);
    assert_eq!(ws.entry_explicit_tags(e_a), vec![drums, synth]);
    assert_eq!(ws.entry_explicit_tags(e_b), vec![snare, synth]);
    assert_eq!(ws.entry_explicit_tags(e_c), vec![drums]);

    // Single undo restores kick on all three entries.
    let p_label = ws.undo().unwrap().unwrap();
    assert_eq!(p_label, "Promote 'kick' to 'drums' (3 items)");
    assert_eq!(ws.entry_explicit_tags(e_a), vec![kick, synth]);
    assert_eq!(ws.entry_explicit_tags(e_b), vec![kick, snare, synth]);
    assert_eq!(ws.entry_explicit_tags(e_c), vec![kick]);

    // Single redo reapplies promotion.
    assert_eq!(ws.redo().unwrap().unwrap(), p_label);
    assert_eq!(ws.entry_explicit_tags(e_a), vec![drums, synth]);
    assert_eq!(ws.entry_explicit_tags(e_b), vec![snare, synth]);
    assert_eq!(ws.entry_explicit_tags(e_c), vec![drums]);

    // No-op when no entry holds the tag.
    assert_eq!(ws.promote_entries_tag_batch(&[e_a, e_b], kick).unwrap(), 0);
    assert_eq!(ws.undo_label().unwrap(), p_label);

    // untag_entries_batch removes drums from a and c (c loses last tag -> entry deleted)
    // and skips b (which does not directly hold drums) in ONE undo step.
    let untagged = ws
        .untag_entries_batch(&[e_a, e_b, e_c, e_c], drums)
        .unwrap();
    assert_eq!(untagged, 2);
    assert_eq!(ws.entry_explicit_tags(e_a), vec![synth]);
    assert_eq!(ws.entry_explicit_tags(e_b), vec![snare, synth]);
    assert!(!ws.state().entries.contains_key(&e_c));

    // Single undo restores drums on a and recreates c with drums.
    let u_label = ws.undo().unwrap().unwrap();
    assert_eq!(u_label, "Untag 'drums' from 2 items");
    assert_eq!(ws.entry_explicit_tags(e_a), vec![drums, synth]);
    assert_eq!(ws.entry_explicit_tags(e_c), vec![drums]);

    // Single redo deletes c again and removes drums from a.
    assert_eq!(ws.redo().unwrap().unwrap(), u_label);
    assert_eq!(ws.entry_explicit_tags(e_a), vec![synth]);
    assert!(!ws.state().entries.contains_key(&e_c));

    // Promoting a root tag (synth) removes it and deletes entries that lose their last tag.
    let root_promoted = ws.promote_entries_tag_batch(&[e_a, e_b], synth).unwrap();
    assert_eq!(root_promoted, 2);
    assert!(!ws.state().entries.contains_key(&e_a));
    assert_eq!(ws.entry_explicit_tags(e_b), vec![snare]);

    ws.undo().unwrap();
    assert_eq!(ws.entry_explicit_tags(e_a), vec![synth]);
    assert_eq!(ws.entry_explicit_tags(e_b), vec![snare, synth]);

    // Verify persistence after reopening.
    drop(ws);
    let ws2 = Workspace::open(root).unwrap();
    assert_eq!(ws2.entry_explicit_tags(e_a), vec![synth]);
    assert_eq!(ws2.entry_explicit_tags(e_b), vec![snare, synth]);
    assert!(!ws2.state().entries.contains_key(&e_c));
}

#[test]
fn workspace_advisory_lock_blocks_second_handle_until_dropped() {
    let dir = tempdir().unwrap();
    let ws1 = Workspace::init_and_open(dir.path()).unwrap();

    let err = Workspace::open(dir.path())
        .err()
        .expect("expected lock error");
    assert!(matches!(err, TaggyError::WorkspaceLocked(_)));

    drop(ws1);
    let ws2 = Workspace::open(dir.path()).unwrap();
    drop(ws2);
}

#[test]
fn external_db_write_triggers_data_version_reload_and_clears_undo() {
    let dir = tempdir().unwrap();
    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t_local = ws.create_tag(None, "local", None).unwrap();
    assert!(ws.can_undo());

    // Simulate an external writer (e.g. cloud sync) inserting a tag directly into SQLite.
    let ext_tid = TagId::new_v7();
    {
        let ext_conn = open_db(&db_path(dir.path())).unwrap();
        ext_conn
                .execute(
                    "INSERT INTO tags (id, name, is_divider, sort_order) VALUES (?1, 'synced', 0, 1000)",
                    rusqlite::params![ext_tid.to_string()],
                )
                .unwrap();
    }

    // Next write detects PRAGMA data_version change, reloads external state, clears stale undo,
    // and preserves the external row alongside the new local mutation.
    let t_after = ws.create_tag(None, "after_sync", None).unwrap();
    assert!(ws.get_tag(t_local).is_ok());
    assert_eq!(ws.get_tag(ext_tid).unwrap().name, "synced");
    assert_eq!(ws.get_tag(t_after).unwrap().name, "after_sync");
    // Only the post-sync mutation is undoable (pre-sync undo step was cleared).
    assert!(ws.undo().unwrap().is_some());
    assert!(ws.undo().unwrap().is_none());

    // Attempting to create a tag colliding with an externally inserted tag fails cleanly.
    let ext_dup = TagId::new_v7();
    {
        let ext_conn = open_db(&db_path(dir.path())).unwrap();
        ext_conn
                .execute(
                    "INSERT INTO tags (id, name, is_divider, sort_order) VALUES (?1, 'remote_only', 0, 2000)",
                    rusqlite::params![ext_dup.to_string()],
                )
                .unwrap();
    }
    assert!(matches!(
        ws.create_tag(None, "remote_only", None),
        Err(TaggyError::DuplicateTagName(_))
    ));
    assert!(!ws.can_undo());
}

#[test]
fn workspace_drop_checkpoints_and_truncates_wal() {
    let dir = tempdir().unwrap();
    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    for i in 0..20 {
        ws.create_tag(None, &format!("wal_tag_{i}"), None).unwrap();
    }
    let sqlite_file = db_path(dir.path());
    let wal_file = sqlite_file.with_file_name("taggy.sqlite-wal");
    drop(ws);

    // After clean drop + TRUNCATE checkpoint, WAL file is either absent or 0 bytes,
    // and all rows are readable directly from the main DB file.
    if wal_file.exists() {
        assert_eq!(std::fs::metadata(&wal_file).unwrap().len(), 0);
    }
    let ro = Connection::open(&sqlite_file).unwrap();
    let count: i64 = ro
        .query_row("SELECT COUNT(*) FROM tags", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 20);
}

#[test]
fn undo_redo_after_external_rename_and_reconcile_rebases_path() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("orig.wav"), b"hello-rebase").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    let t1 = ws.create_tag(None, "alpha", None).unwrap();
    let eid = ws.tag_path("orig.wav", EntryKind::File, t1).unwrap();
    ws.reconcile().unwrap();

    // Externally rename orig.wav -> moved.wav and reconcile.
    std::fs::rename(root.join("orig.wav"), root.join("moved.wav")).unwrap();
    let rep = ws.reconcile().unwrap();
    assert_eq!(rep.moved_l2, 1);
    assert_eq!(ws.state().entries[&eid].rel_path, "moved.wav");

    // Undo removes the entry cleanly.
    ws.undo().unwrap();
    assert!(!ws.state().entries.contains_key(&eid));

    // Redo restores the entry at the REBASED path `moved.wav`, NOT stale `orig.wav`.
    ws.redo().unwrap();
    assert_eq!(ws.state().entries.len(), 1);
    assert_eq!(ws.state().entries[&eid].rel_path, "moved.wav");
    assert_eq!(ws.entry_explicit_tags(eid), vec![t1]);

    // Also test in-app rename_path rebasing undo stack.
    ws.rename_path("moved.wav", "in_app.wav").unwrap();
    assert_eq!(ws.state().entries[&eid].rel_path, "in_app.wav");
    ws.undo().unwrap();
    assert!(!ws.state().entries.contains_key(&eid));
    ws.redo().unwrap();
    assert_eq!(ws.state().entries[&eid].rel_path, "in_app.wav");
}

#[test]
fn patch_conflict_check_catches_update_and_case_collisions() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("a.wav"), b"aaa").unwrap();
    std::fs::write(root.join("b.wav"), b"bbb").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    let t1 = ws.create_tag(None, "tag", None).unwrap();
    let ea = ws.tag_path("a.wav", EntryKind::File, t1).unwrap();
    let _eb = ws.tag_path("b.wav", EntryKind::File, t1).unwrap();

    // Build a (Some, Some) patch moving ea onto b.wav (or B.WAV on Win/macOS).
    let mut patch = DomainPatch::default();
    let mut collided = ws.state().entries[&ea].clone();
    collided.rel_path = if cfg!(any(windows, target_os = "macos")) {
        "B.WAV".into()
    } else {
        "b.wav".into()
    };
    patch.record_entry(ws.state(), ea, Some(collided));
    assert!(matches!(
        ws.check_patch_entry_path_conflicts(&patch, true),
        Err(TaggyError::InvalidPath(_))
    ));
}

#[test]
fn descendant_self_move_errors_without_creating_stray_dirs_and_reserved_names_rejected() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("folder")).unwrap();
    std::fs::write(root.join("folder/a.txt"), b"hi").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();

    // Moving folder into folder/sub must fail BEFORE create_dir_all creates folder/sub.
    let err = ws.move_path("folder", Some("folder/sub")).unwrap_err();
    assert!(matches!(err, TaggyError::InvalidPath(_)));
    assert!(
        !root.join("folder/sub").exists(),
        "stray directory should not be created on rejected self-move"
    );

    let err2 = ws.move_path("folder", Some("folder")).unwrap_err();
    assert!(matches!(err2, TaggyError::InvalidPath(_)));

    // Reserved names and illegal characters rejected in create_dir and rename_path.
    assert!(matches!(
        ws.create_dir(None, "CON"),
        Err(TaggyError::InvalidPath(_))
    ));
    assert!(matches!(
        ws.create_dir(None, "bad\0dir"),
        Err(TaggyError::InvalidPath(_))
    ));
    assert!(matches!(
        ws.rename_path("folder/a.txt", "NUL.txt"),
        Err(TaggyError::InvalidPath(_))
    ));
    assert!(matches!(
        ws.rename_path("folder/a.txt", "bad:file.txt"),
        Err(TaggyError::InvalidPath(_))
    ));
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn case_variant_tag_calls_reuse_existing_present_entry() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("Foo.png"), b"img").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t1 = ws.ensure_tag_path("alpha").unwrap();
    let t2 = ws.ensure_tag_path("beta").unwrap();

    let e1 = ws.tag_path("Foo.png", EntryKind::File, t1).unwrap();
    let e2 = ws.tag_path("foo.png", EntryKind::File, t2).unwrap();
    assert_eq!(e1, e2);
    assert_eq!(ws.state().entries.len(), 1);
    assert_eq!(ws.entry_explicit_tags(e1), vec![t1, t2]);

    let batch = ws
        .tag_paths(
            &[("FOO.PNG", EntryKind::File), ("foo.png", EntryKind::File)],
            t1,
        )
        .unwrap();
    assert_eq!(batch, vec![e1, e1]);
    assert_eq!(ws.state().entries.len(), 1);
}

#[test]
fn tag_probe_is_stat_only_and_deferred_to_background_fingerprinting() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("track.wav"), b"audio-bytes").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let tag = ws.ensure_tag_path("music").unwrap();
    let eid = ws.tag_path("track.wav", EntryKind::File, tag).unwrap();

    // Stat-only probe records size & mtime, leaving hashes and OS file IDs deferred.
    let e = &ws.state().entries[&eid];
    assert_eq!(e.size, Some(11));
    assert!(e.mtime_ms.is_some());
    assert!(e.quick_hash.is_none());
    assert!(e.content_hash.is_none());
    assert!(ws.entry_needs_fingerprint(eid));
    assert!(
        crate::db::load_local_file_ids(ws.conn())
            .unwrap()
            .is_empty()
    );

    // Background fingerprinting fills hashes and OS file IDs.
    let fps = crate::reconciler::compute_entry_fingerprints(
        ws.root(),
        ws.config(),
        &[(eid, EntryKind::File, "track.wav".into())],
    );
    assert_eq!(ws.apply_computed_fingerprints(&fps).unwrap(), 1);
    let e_after = &ws.state().entries[&eid];
    assert!(e_after.quick_hash.is_some());
    assert!(e_after.content_hash.is_some());
    assert!(!ws.entry_needs_fingerprint(eid));
    assert!(
        crate::db::load_local_file_ids(ws.conn())
            .unwrap()
            .contains_key(&eid)
    );
}

#[test]
fn sort_browse_items_orders_folders_mixed_case_unicode_size_and_mtime() {
    let make = |rel: &str, kind: EntryKind, size: Option<u64>, mtime: Option<i64>| BrowseItem {
        entry_id: None,
        kind,
        rel_path: rel.into(),
        size,
        mtime_ms: mtime,
        status: EntryStatus::Present,
        explicit_tags: Vec::new(),
    };
    let mut items = vec![
        make("beta.wav", EntryKind::File, Some(200), Some(10)),
        make("Alpha.wav", EntryKind::File, Some(100), Some(30)),
        make("Éclair.wav", EntryKind::File, Some(300), Some(20)),
        make("zebra_dir", EntryKind::Dir, None, Some(5)),
        make("Audio_dir", EntryKind::Dir, None, Some(40)),
    ];

    sort_browse_items(&mut items, SortOrder::NameAsc);
    let asc: Vec<&str> = items.iter().map(|i| i.rel_path.as_str()).collect();
    assert_eq!(
        asc,
        vec![
            "Audio_dir",
            "zebra_dir",
            "Alpha.wav",
            "beta.wav",
            "Éclair.wav"
        ]
    );

    sort_browse_items(&mut items, SortOrder::NameDesc);
    let desc: Vec<&str> = items.iter().map(|i| i.rel_path.as_str()).collect();
    assert_eq!(
        desc,
        vec![
            "zebra_dir",
            "Audio_dir",
            "Éclair.wav",
            "beta.wav",
            "Alpha.wav"
        ]
    );

    sort_browse_items(&mut items, SortOrder::SizeAsc);
    let by_size_asc: Vec<&str> = items.iter().map(|i| i.rel_path.as_str()).collect();
    assert_eq!(
        by_size_asc,
        vec![
            "Audio_dir",
            "zebra_dir",
            "Alpha.wav",
            "beta.wav",
            "Éclair.wav"
        ]
    );

    sort_browse_items(&mut items, SortOrder::SizeDesc);
    let by_size: Vec<&str> = items.iter().map(|i| i.rel_path.as_str()).collect();
    assert_eq!(
        by_size,
        vec![
            "Éclair.wav",
            "beta.wav",
            "Alpha.wav",
            "Audio_dir",
            "zebra_dir"
        ]
    );

    sort_browse_items(&mut items, SortOrder::ModifiedAsc);
    let by_mod_asc: Vec<&str> = items.iter().map(|i| i.rel_path.as_str()).collect();
    assert_eq!(
        by_mod_asc,
        vec![
            "zebra_dir",
            "beta.wav",
            "Éclair.wav",
            "Alpha.wav",
            "Audio_dir"
        ]
    );

    sort_browse_items(&mut items, SortOrder::ModifiedDesc);
    let by_mod: Vec<&str> = items.iter().map(|i| i.rel_path.as_str()).collect();
    assert_eq!(
        by_mod,
        vec![
            "Audio_dir",
            "Alpha.wav",
            "Éclair.wav",
            "beta.wav",
            "zebra_dir"
        ]
    );

    // Ensure `None` stays cleanly separated from `Some(0)` and negative timestamps.
    let make_with_status =
        |rel: &str, kind: EntryKind, size: Option<u64>, mtime: Option<i64>, status: EntryStatus| {
            BrowseItem {
                entry_id: None,
                kind,
                rel_path: rel.to_string(),
                size,
                mtime_ms: mtime,
                status,
                explicit_tags: Vec::new(),
            }
        };
    let mut mixed = vec![
        make_with_status(
            "zero.bin",
            EntryKind::File,
            Some(0),
            Some(0),
            EntryStatus::Present,
        ),
        make_with_status(
            "normal.bin",
            EntryKind::File,
            Some(42),
            Some(100),
            EntryStatus::Present,
        ),
        make_with_status(
            "pre_epoch.bin",
            EntryKind::File,
            Some(5),
            Some(-10),
            EntryStatus::Present,
        ),
        make_with_status(
            "folder",
            EntryKind::Dir,
            None,
            Some(50),
            EntryStatus::Present,
        ),
        make_with_status(
            "gone.bin",
            EntryKind::File,
            None,
            None,
            EntryStatus::Missing,
        ),
    ];

    sort_browse_items(&mut mixed, SortOrder::SizeAsc);
    let s_asc: Vec<&str> = mixed.iter().map(|i| i.rel_path.as_str()).collect();
    assert_eq!(
        s_asc,
        vec![
            "folder",
            "gone.bin",
            "zero.bin",
            "pre_epoch.bin",
            "normal.bin"
        ]
    );

    sort_browse_items(&mut mixed, SortOrder::SizeDesc);
    let s_desc: Vec<&str> = mixed.iter().map(|i| i.rel_path.as_str()).collect();
    assert_eq!(
        s_desc,
        vec![
            "normal.bin",
            "pre_epoch.bin",
            "zero.bin",
            "folder",
            "gone.bin"
        ]
    );

    sort_browse_items(&mut mixed, SortOrder::ModifiedAsc);
    let m_asc: Vec<&str> = mixed.iter().map(|i| i.rel_path.as_str()).collect();
    assert_eq!(
        m_asc,
        vec![
            "gone.bin",
            "pre_epoch.bin",
            "zero.bin",
            "folder",
            "normal.bin"
        ]
    );

    sort_browse_items(&mut mixed, SortOrder::ModifiedDesc);
    let m_desc: Vec<&str> = mixed.iter().map(|i| i.rel_path.as_str()).collect();
    assert_eq!(
        m_desc,
        vec![
            "normal.bin",
            "folder",
            "zero.bin",
            "pre_epoch.bin",
            "gone.bin"
        ]
    );
}

#[test]
fn saved_views_crud_persists_and_supports_undo_redo() {
    let dir = tempdir().unwrap();
    let (v1_id, v2_id) = {
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();

        // Validation
        assert!(matches!(
            ws.create_saved_view("   ", "tag:fav", None, None, false),
            Err(TaggyError::InvalidSavedView(_))
        ));
        assert!(matches!(
            ws.create_saved_view("Empty", "   ", None, Some("  ".into()), false),
            Err(TaggyError::InvalidSavedView(_))
        ));
        let bogus = SavedViewId::new_v7();
        assert!(matches!(
            ws.rename_saved_view(bogus, "Nope"),
            Err(TaggyError::SavedViewNotFound(id)) if id == bogus
        ));
        assert!(matches!(
            ws.delete_saved_view(bogus),
            Err(TaggyError::SavedViewNotFound(id)) if id == bogus
        ));

        // Create query-only and dir-scoped views
        let v1 = ws
            .create_saved_view(
                "  Favorites  ",
                " tag:fav ",
                Some("modified_desc".into()),
                None,
                false,
            )
            .unwrap();
        assert_eq!(v1.name, "Favorites");
        assert_eq!(v1.query, "tag:fav");
        assert_eq!(v1.sort_order.as_deref(), Some("modified_desc"));
        assert_eq!(v1.dir_scope, None);
        assert!(!v1.dir_recursive);
        assert_eq!(v1.sort_idx, 0);

        let v2 = ws
            .create_saved_view("Drum Loops", "", None, Some("samples\\drums".into()), true)
            .unwrap();
        assert_eq!(v2.dir_scope.as_deref(), Some("samples/drums"));
        assert!(v2.dir_recursive);
        assert_eq!(v2.sort_idx, 1);

        let listed = ws.list_saved_views();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, v1.id);
        assert_eq!(listed[1].id, v2.id);

        // Undo/redo create
        ws.undo().unwrap();
        assert_eq!(ws.list_saved_views().len(), 1);
        ws.redo().unwrap();
        assert_eq!(ws.list_saved_views().len(), 2);

        // Rename + undo/redo
        assert!(matches!(
            ws.rename_saved_view(v1.id, "  "),
            Err(TaggyError::InvalidSavedView(_))
        ));
        ws.rename_saved_view(v1.id, "Top Picks").unwrap();
        assert_eq!(ws.list_saved_views()[0].name, "Top Picks");
        ws.undo().unwrap();
        assert_eq!(ws.list_saved_views()[0].name, "Favorites");
        ws.redo().unwrap();
        assert_eq!(ws.list_saved_views()[0].name, "Top Picks");

        // Delete + undo/redo (leave v2 deleted? undo delete so both persist!)
        ws.delete_saved_view(v2.id).unwrap();
        assert_eq!(ws.list_saved_views().len(), 1);
        ws.undo().unwrap();
        assert_eq!(ws.list_saved_views().len(), 2);
        ws.redo().unwrap();
        assert_eq!(ws.list_saved_views().len(), 1);
        ws.undo().unwrap();
        assert_eq!(ws.list_saved_views().len(), 2);

        (v1.id, v2.id)
    };

    // Reopen from disk and verify persistence
    let ws = Workspace::open(dir.path()).unwrap();
    let listed = ws.list_saved_views();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].id, v1_id);
    assert_eq!(listed[0].name, "Top Picks");
    assert_eq!(listed[0].query, "tag:fav");
    assert_eq!(listed[0].sort_order.as_deref(), Some("modified_desc"));
    assert_eq!(listed[1].id, v2_id);
    assert_eq!(listed[1].name, "Drum Loops");
    assert_eq!(listed[1].dir_scope.as_deref(), Some("samples/drums"));
    assert!(listed[1].dir_recursive);
}

#[test]
fn tag_aliases_crud_merge_delete_persist_and_undo_redo() {
    let dir = tempdir().unwrap();
    let (kick_id, drums_id, bass_id) = {
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let div = ws.create_divider(None, "Section").unwrap();
        let kick = ws.create_tag(None, "kick", None).unwrap();
        let snare = ws.create_tag(None, "snare", None).unwrap();
        let drums = ws.create_tag(None, "drums", None).unwrap();
        let bass = ws.create_tag(None, "bass", None).unwrap();

        // Reject dividers, empty, slash, and control chars
        assert!(matches!(
            ws.set_tag_aliases(div, &["sec".into()]),
            Err(TaggyError::CannotTagDivider(id)) if id == div
        ));
        assert!(matches!(
            ws.set_tag_aliases(kick, &["   ".into()]),
            Err(TaggyError::InvalidTagName(_))
        ));
        assert!(matches!(
            ws.set_tag_aliases(kick, &["bad/alias".into()]),
            Err(TaggyError::InvalidTagName(_))
        ));
        assert!(matches!(
            ws.set_tag_aliases(kick, &["bad\nalias".into()]),
            Err(TaggyError::InvalidTagName(_))
        ));

        // Trim, dedup case-insensitively, drop tag's own name
        let saved = ws
            .set_tag_aliases(
                kick,
                &[
                    "  BD  ".into(),
                    "bd".into(),
                    "KICK".into(),
                    "BassDrum".into(),
                ],
            )
            .unwrap();
        assert_eq!(saved, vec!["BD", "BassDrum"]);
        assert_eq!(ws.tag_aliases(kick), vec!["BD", "BassDrum"]);
        assert_eq!(ws.find_tags_by_leaf_or_alias("bassdrum"), vec![kick]);
        assert_eq!(ws.all_tag_aliases().len(), 1);

        // Undo / redo set_tag_aliases
        ws.undo().unwrap();
        assert!(ws.tag_aliases(kick).is_empty());
        assert!(ws.find_tags_by_leaf_or_alias("bd").is_empty());
        ws.redo().unwrap();
        assert_eq!(ws.tag_aliases(kick), vec!["BD", "BassDrum"]);

        // Delete tag removes aliases; undo restores them
        ws.set_tag_aliases(snare, &["sd".into(), "rim".into()])
            .unwrap();
        assert_eq!(ws.find_tags_by_leaf_or_alias("SD"), vec![snare]);
        ws.delete_tag(snare, DeleteTagMode::PromoteChildren)
            .unwrap();
        assert!(ws.find_tags_by_leaf_or_alias("sd").is_empty());
        ws.undo().unwrap();
        assert_eq!(ws.tag_aliases(snare), vec!["sd", "rim"]);
        assert_eq!(ws.find_tags_by_leaf_or_alias("sd"), vec![snare]);

        // Merge transfers aliases (dedup & drop target's own name), undo restores both
        ws.set_tag_aliases(drums, &["SD".into(), "perc".into(), "kit".into()])
            .unwrap();
        ws.set_tag_aliases(snare, &["sd".into(), "rim".into(), "drums".into()])
            .unwrap();
        ws.merge_tags(snare, drums).unwrap();
        assert_eq!(ws.tag_aliases(drums), vec!["SD", "perc", "kit", "rim"]);
        assert!(ws.tag_aliases(snare).is_empty());
        ws.undo().unwrap();
        assert_eq!(ws.tag_aliases(drums), vec!["SD", "perc", "kit"]);
        assert_eq!(ws.tag_aliases(snare), vec!["sd", "rim", "drums"]);
        ws.redo().unwrap();
        assert_eq!(ws.tag_aliases(drums), vec!["SD", "perc", "kit", "rim"]);

        ws.set_tag_aliases(bass, &["sub".into()]).unwrap();
        (kick, drums, bass)
    };

    // Reopen from disk and verify persistence & alias lookup index
    let ws = Workspace::open(dir.path()).unwrap();
    assert_eq!(ws.tag_aliases(kick_id), vec!["BD", "BassDrum"]);
    assert_eq!(ws.tag_aliases(drums_id), vec!["SD", "perc", "kit", "rim"]);
    assert_eq!(ws.tag_aliases(bass_id), vec!["sub"]);
    assert_eq!(ws.find_tags_by_leaf_or_alias("SUB"), vec![bass_id]);
    assert_eq!(ws.all_tag_aliases().len(), 3);
}

#[test]
fn tag_tree_json_export_import_roundtrip_idempotent_and_undoable() {
    let src_dir = tempdir().unwrap();
    let dst_dir = tempdir().unwrap();

    let exported = {
        let mut ws = Workspace::init_and_open(src_dir.path()).unwrap();
        let _div = ws.create_divider(None, "Instruments").unwrap();
        let drums = ws
            .create_tag(None, "drums", Some("#ef4444".into()))
            .unwrap();
        let kick = ws
            .create_tag(Some(drums), "kick", Some("#22c55e".into()))
            .unwrap();
        ws.set_tag_aliases(kick, &["bd".into(), "bassdrum".into()])
            .unwrap();
        let _snare = ws.create_tag(Some(drums), "snare", None).unwrap();
        ws.export_tag_tree_json().unwrap()
    };

    // Malformed JSON and unsupported version fail cleanly.
    let mut dst = Workspace::init_and_open(dst_dir.path()).unwrap();
    assert!(dst.import_tag_tree_json("{not json").is_err());
    assert!(matches!(
        dst.import_tag_tree_json(r#"{"version": 99, "tags": []}"#),
        Err(TaggyError::InvalidTagExport(_))
    ));

    // Pre-populate `drums` with its own color to verify existing colors are NOT clobbered.
    let existing_drums = dst
        .create_tag(None, "DRUMS", Some("#3b82f6".into()))
        .unwrap();
    let summary = dst.import_tag_tree_json(&exported).unwrap();
    assert_eq!(
        summary,
        TagImportSummary {
            created_tags: 2,
            reused_tags: 1,
            added_aliases: 2,
            created_dividers: 1,
        }
    );
    assert_eq!(
        dst.get_tag(existing_drums).unwrap().color.as_deref(),
        Some("#3b82f6")
    );
    let imported_kick = dst.resolve_tag_path("drums/kick").unwrap().unwrap();
    assert_eq!(
        dst.get_tag(imported_kick).unwrap().color.as_deref(),
        Some("#22c55e")
    );
    assert_eq!(dst.tag_aliases(imported_kick), vec!["bd", "bassdrum"]);
    assert_eq!(dst.find_tags_by_leaf_or_alias("BD"), vec![imported_kick]);

    // Idempotent re-import changes nothing.
    let reimport = dst.import_tag_tree_json(&exported).unwrap();
    assert_eq!(
        reimport,
        TagImportSummary {
            created_tags: 0,
            reused_tags: 3,
            added_aliases: 0,
            created_dividers: 0,
        }
    );

    // Single Undo reverts entire import; Redo restores it.
    dst.undo().unwrap();
    assert!(dst.resolve_tag_path("drums/kick").unwrap().is_none());
    assert!(dst.resolve_tag_path("drums/snare").unwrap().is_none());
    assert_eq!(dst.list_tags().len(), 1);
    dst.redo().unwrap();
    assert!(dst.resolve_tag_path("drums/kick").unwrap().is_some());
    assert_eq!(dst.find_tags_by_leaf_or_alias("bassdrum").len(), 1);

    // Bug #5: divider children and aliases are rejected; divider color is normalized to None.
    assert!(matches!(
        dst.import_tag_tree_json(
            r#"{"version": 1, "tags": [{"name": "Bad", "is_divider": true, "children": [{"name": "child"}]}]}"#
        ),
        Err(TaggyError::InvalidTagExport(_))
    ));
    assert!(matches!(
        dst.import_tag_tree_json(
            r#"{"version": 1, "tags": [{"name": "Bad", "is_divider": true, "aliases": ["x"]}]}"#
        ),
        Err(TaggyError::InvalidTagExport(_))
    ));
    dst.import_tag_tree_json(
        r##"{"version": 1, "tags": [{"name": "ColoredDiv", "is_divider": true, "color": "#ff0000"}]}"##,
    )
    .unwrap();
    let div_rec = dst
        .list_tags()
        .into_iter()
        .find(|t| t.is_divider && t.name == "ColoredDiv")
        .unwrap();
    assert_eq!(div_rec.color, None);
}

#[test]
fn folder_to_tags_preview_apply_scope_antichain_idempotent_and_undo() {
    use crate::scanner::scan_workspace_parallel;
    use std::sync::atomic::AtomicBool;

    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("Samples/Drums/Kicks")).unwrap();
    std::fs::create_dir_all(root.join("Samples/Bass")).unwrap();
    std::fs::create_dir_all(root.join("Samples/-invalid")).unwrap();
    std::fs::create_dir_all(root.join("Other/Keep")).unwrap();
    std::fs::write(root.join("Samples/top.wav"), b"0").unwrap();
    std::fs::write(root.join("Samples/Drums/Kicks/kick01.wav"), b"1").unwrap();
    std::fs::write(root.join("Samples/Drums/top_drum.wav"), b"2").unwrap();
    std::fs::write(root.join("Samples/Bass/sub.wav"), b"3").unwrap();
    std::fs::write(root.join("Samples/-invalid/skip.wav"), b"4").unwrap();
    std::fs::write(root.join("Other/Keep/out.wav"), b"5").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    // Pre-existing `Drums` tag, and `kick01.wav` currently tagged only with `Drums`
    let drums = ws.create_tag(None, "Drums", None).unwrap();
    let kick_eid = ws
        .tag_path("Samples/Drums/Kicks/kick01.wav", EntryKind::File, drums)
        .unwrap();

    let disk = scan_workspace_parallel(root, ws.config(), &AtomicBool::new(false));

    // Preview scoped to `Samples`
    let preview = ws.preview_folder_to_tags(Some("Samples"), &disk).unwrap();
    assert_eq!(preview.scope_dir.as_deref(), Some("Samples"));
    assert_eq!(preview.new_tag_paths, vec!["Bass", "Drums/Kicks"]);
    assert_eq!(preview.reused_tag_count, 1);
    assert_eq!(preview.files_to_tag, 3); // kick01, top_drum, sub (skips top.wav, -invalid, Other/)

    // Apply in ONE undoable step
    let summary = ws.apply_folder_to_tags(Some("Samples"), &disk).unwrap();
    assert_eq!(
        summary,
        FolderToTagSummary {
            created_tags: 2,
            tagged_files: 3,
        }
    );

    let kicks = ws.resolve_tag_path("Drums/Kicks").unwrap().unwrap();
    let bass = ws.resolve_tag_path("Bass").unwrap().unwrap();
    // Antichain: kick01 promoted from `Drums` to `Drums/Kicks` (still implies `Drums`)
    assert_eq!(ws.entry_explicit_tags(kick_eid), vec![kicks]);
    assert!(ws.entry_effective_tags(kick_eid).contains(&drums));
    assert!(ws.entry_effective_tags(kick_eid).contains(&kicks));
    // Bug #4: verify raw SQLite `entry_tags` dropped the redundant `Drums` ancestor link.
    assert!(!ws.state().entry_tags.contains(&(kick_eid, drums)));
    assert!(ws.state().entry_tags.contains(&(kick_eid, kicks)));
    let raw_count: i64 = ws
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM entry_tags WHERE entry_id = ?1",
            rusqlite::params![kick_eid.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(raw_count, 1);

    let sub_eid = ws
        .state()
        .find_present_entry_by_path("Samples/Bass/sub.wav")
        .unwrap();
    assert_eq!(ws.entry_explicit_tags(sub_eid), vec![bass]);
    assert!(
        ws.state()
            .find_present_entry_by_path("Other/Keep/out.wav")
            .is_none()
    );
    assert!(
        ws.state()
            .find_present_entry_by_path("Samples/top.wav")
            .is_none()
    );
    assert!(
        ws.state()
            .find_present_entry_by_path("Samples/-invalid/skip.wav")
            .is_none()
    );

    // Idempotent re-run is a no-op
    let preview2 = ws.preview_folder_to_tags(Some("Samples"), &disk).unwrap();
    assert!(preview2.new_tag_paths.is_empty());
    assert_eq!(preview2.files_to_tag, 0);
    let summary2 = ws.apply_folder_to_tags(Some("Samples"), &disk).unwrap();
    assert_eq!(
        summary2,
        FolderToTagSummary {
            created_tags: 0,
            tagged_files: 0,
        }
    );

    // Single Undo reverts all created tags and restores kick01's explicit tag to [Drums]
    ws.undo().unwrap();
    assert!(ws.resolve_tag_path("Drums/Kicks").unwrap().is_none());
    assert!(ws.resolve_tag_path("Bass").unwrap().is_none());
    assert_eq!(ws.entry_explicit_tags(kick_eid), vec![drums]);
    assert!(
        ws.state()
            .find_present_entry_by_path("Samples/Bass/sub.wav")
            .is_none()
    );

    // Redo restores everything cleanly
    ws.redo().unwrap();
    assert!(ws.resolve_tag_path("Drums/Kicks").unwrap().is_some());
    assert!(ws.resolve_tag_path("Bass").unwrap().is_some());
    assert_eq!(ws.entry_explicit_tags(kick_eid), vec![kicks]);
}

#[test]
fn set_max_recent_tags_trims_immediately_and_persists() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("a.wav"), b"a").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    let t1 = ws.ensure_tag_path("t1").unwrap();
    let t2 = ws.ensure_tag_path("t2").unwrap();
    let t3 = ws.ensure_tag_path("t3").unwrap();
    let t4 = ws.ensure_tag_path("t4").unwrap();
    let t5 = ws.ensure_tag_path("t5").unwrap();
    let t6 = ws.ensure_tag_path("t6").unwrap();

    for tid in [t1, t2, t3, t4, t5] {
        ws.tag_path("a.wav", EntryKind::File, tid).unwrap();
    }
    assert_eq!(ws.recent_tags().len(), 5);

    // Lowering the limit trims memory and SQLite immediately, keeping most recent.
    ws.set_max_recent_tags(3).unwrap();
    assert_eq!(ws.max_recent_tags(), 3);
    assert_eq!(ws.recent_tags().len(), 3);
    assert!(!ws.recent_tags().contains_key(&t1));
    assert!(!ws.recent_tags().contains_key(&t2));
    assert!(ws.recent_tags().contains_key(&t3));
    assert!(ws.recent_tags().contains_key(&t4));
    assert!(ws.recent_tags().contains_key(&t5));

    // Subsequent tagging respects the updated limit.
    ws.tag_path("a.wav", EntryKind::File, t6).unwrap();
    assert_eq!(ws.recent_tags().len(), 3);
    assert!(!ws.recent_tags().contains_key(&t3));
    assert!(ws.recent_tags().contains_key(&t4));
    assert!(ws.recent_tags().contains_key(&t5));
    assert!(ws.recent_tags().contains_key(&t6));

    // Persists trimmed rows across reopen.
    drop(ws);
    let mut ws2 = Workspace::open(root).unwrap();
    assert_eq!(ws2.recent_tags().len(), 3);
    assert!(ws2.recent_tags().contains_key(&t4));
    assert!(ws2.recent_tags().contains_key(&t5));
    assert!(ws2.recent_tags().contains_key(&t6));

    // Setting limit to 0 clears all saved recent tags and skips recording new ones.
    ws2.set_max_recent_tags(0).unwrap();
    assert!(ws2.recent_tags().is_empty());
    ws2.tag_path("a.wav", EntryKind::File, t1).unwrap();
    assert!(ws2.recent_tags().is_empty());

    drop(ws2);
    let mut ws3 = Workspace::open(root).unwrap();
    assert!(ws3.recent_tags().is_empty());

    // Raising the limit back allows recording again.
    ws3.set_max_recent_tags(4).unwrap();
    ws3.tag_path("a.wav", EntryKind::File, t2).unwrap();
    assert_eq!(ws3.recent_tags().len(), 1);
    assert!(ws3.recent_tags().contains_key(&t2));
}
