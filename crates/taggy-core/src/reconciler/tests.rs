use std::collections::HashMap;

use super::*;
use crate::db::{current_wall_ms, load_local_file_ids};
use crate::error::TaggyError;
use crate::os_id::OsFileId;
use crate::scanner::ScannedItem;
use crate::workspace::Workspace;
use tempfile::tempdir;

#[test]
fn reconcile_skips_unmanaged_files_and_fast_paths_when_intact() {
    let dir = tempdir().unwrap();
    for i in 0..50 {
        std::fs::write(dir.path().join(format!("unmanaged_{i}.wav")), b"raw").unwrap();
    }
    std::fs::write(dir.path().join("tagged.wav"), b"tagged").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t = ws.ensure_tag_path("drums").unwrap();
    ws.tag_path("tagged.wav", EntryKind::File, t).unwrap();

    let rep = ws.reconcile().unwrap();
    assert_eq!(rep.moved_l2, 0);
    assert_eq!(rep.moved_l3, 0);
    assert_eq!(rep.marked_missing, 0);
    assert_eq!(ws.state().present_path_to_entry.len(), 1);
}

#[test]
fn l2_tracks_external_rename_of_tagged_file_and_dir() {
    let dir = tempdir().unwrap();
    let f = dir.path().join("kick.wav");
    let d = dir.path().join("vocals");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(&f, b"kick audio bytes").unwrap();
    std::fs::write(d.join("lead.wav"), b"lead bytes").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t_kick = ws.ensure_tag_path("drums/kick").unwrap();
    let t_stem = ws.ensure_tag_path("stem").unwrap();
    let ef = ws.tag_path("kick.wav", EntryKind::File, t_kick).unwrap();
    let ed = ws.tag_path("vocals", EntryKind::Dir, t_stem).unwrap();
    ws.reconcile().unwrap();

    std::fs::create_dir_all(dir.path().join("sub")).unwrap();
    std::fs::rename(&f, dir.path().join("sub/kick_new.wav")).unwrap();
    std::fs::rename(&d, dir.path().join("vox_moved")).unwrap();

    let rep = ws.reconcile().unwrap();
    assert_eq!(rep.moved_l2, 2);
    assert_eq!(ws.missing_count(), 0);
    assert_eq!(ws.entry_explicit_tags(ef), vec![t_kick]);
    assert_eq!(ws.entry_explicit_tags(ed), vec![t_stem]);
}

#[test]
fn l3_tracks_copy_delete_for_file_and_dir() {
    let dir = tempdir().unwrap();
    let f = dir.path().join("pad.wav");
    let d = dir.path().join("stems");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(&f, b"unique synth pad content 123456").unwrap();
    std::fs::write(d.join("a.wav"), b"aaaa").unwrap();
    std::fs::write(d.join("b.wav"), b"bbbb").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t_synth = ws.ensure_tag_path("synth").unwrap();
    let t_pack = ws.ensure_tag_path("pack").unwrap();
    let ef = ws.tag_path("pad.wav", EntryKind::File, t_synth).unwrap();
    let ed = ws.tag_path("stems", EntryKind::Dir, t_pack).unwrap();
    ws.reconcile().unwrap();

    let f_new = dir.path().join("pad_moved.wav");
    std::fs::copy(&f, &f_new).unwrap();
    std::fs::remove_file(&f).unwrap();

    let d_new = dir.path().join("stems_moved");
    std::fs::create_dir_all(&d_new).unwrap();
    std::fs::copy(d.join("a.wav"), d_new.join("a.wav")).unwrap();
    std::fs::copy(d.join("b.wav"), d_new.join("b.wav")).unwrap();
    std::fs::remove_dir_all(&d).unwrap();

    let rep = ws.reconcile().unwrap();
    assert_eq!(rep.moved_l3, 2);
    assert_eq!(ws.missing_count(), 0);
    assert_eq!(ws.entry_explicit_tags(ef), vec![t_synth]);
    assert_eq!(ws.entry_explicit_tags(ed), vec![t_pack]);
}

#[test]
fn apply_computed_fingerprints_persists_in_sqlite() {
    let dir = tempdir().unwrap();
    let f = dir.path().join("big.bin");
    std::fs::write(&f, b"initial").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t = ws.ensure_tag_path("asset").unwrap();
    let e = ws.tag_path("big.bin", EntryKind::File, t).unwrap();

    let fp = ComputedFingerprint {
        entry_id: e,
        quick_hash: Some("qhash-updated".into()),
        content_hash: Some("chash-updated".into()),
        dir_sig: None,
        os_id: None,
    };
    let n = ws.apply_computed_fingerprints(&[fp]).unwrap();
    assert_eq!(n, 1);

    ws.reload_state().unwrap();
    let state = ws.state().entries.get(&e).unwrap();
    assert_eq!(state.quick_hash.as_deref(), Some("qhash-updated"));
    assert_eq!(state.content_hash.as_deref(), Some("chash-updated"));
}

#[test]
fn atomic_save_preserves_tags() {
    let dir = tempdir().unwrap();
    let f = dir.path().join("notes.md");
    std::fs::write(&f, b"v1").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t = ws.ensure_tag_path("doc").unwrap();
    let e = ws.tag_path("notes.md", EntryKind::File, t).unwrap();

    let tmp = dir.path().join("notes.md.tmp");
    std::fs::write(&tmp, b"v2 updated content").unwrap();
    std::fs::rename(&tmp, &f).unwrap();

    let rep = ws.reconcile().unwrap();
    assert_eq!(rep.marked_missing, 0);
    assert_eq!(ws.entry_explicit_tags(e), vec![t]);
}

#[test]
fn duplicate_identical_content_does_not_misbind() {
    let dir = tempdir().unwrap();
    let orig = dir.path().join("orig.bin");
    std::fs::write(&orig, b"identical bytes everywhere").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t = ws.ensure_tag_path("sample").unwrap();
    let e = ws.tag_path("orig.bin", EntryKind::File, t).unwrap();

    std::fs::copy(&orig, dir.path().join("copy_1.bin")).unwrap();
    std::fs::copy(&orig, dir.path().join("copy_2.bin")).unwrap();
    std::fs::remove_file(&orig).unwrap();

    let rep = ws.reconcile().unwrap();
    assert_eq!(rep.moved_l3, 0);
    assert_eq!(rep.marked_missing, 1);
    assert_eq!(ws.entry_explicit_tags(e), vec![t]);
}

#[test]
fn missing_relink_and_purge() {
    let dir = tempdir().unwrap();
    let f = dir.path().join("ref.pdf");
    std::fs::write(&f, b"pdf-1").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t = ws.ensure_tag_path("ref").unwrap();
    let e = ws.tag_path("ref.pdf", EntryKind::File, t).unwrap();

    std::fs::remove_file(&f).unwrap();
    ws.reconcile().unwrap();
    assert_eq!(ws.missing_count(), 1);
    assert_eq!(ws.entry_explicit_tags(e), vec![t]);

    let alt = dir.path().join("new_ref.pdf");
    std::fs::write(&alt, b"different content").unwrap();
    ws.relink_missing(e, "new_ref.pdf").unwrap();
    assert_eq!(ws.missing_count(), 0);
    assert_eq!(ws.entry_explicit_tags(e), vec![t]);

    std::fs::remove_file(&alt).unwrap();
    ws.reconcile().unwrap();
    assert_eq!(ws.missing_count(), 1);
    ws.purge_missing(e).unwrap();
    assert_eq!(ws.missing_count(), 0);
}

#[test]
fn nested_workspace_is_isolated() {
    let dir = tempdir().unwrap();
    let sub = dir.path().join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(dir.path().join("top.txt"), b"top").unwrap();
    std::fs::write(sub.join("inside.txt"), b"inside").unwrap();

    let _sub_ws = Workspace::init_and_open(&sub).unwrap();
    let root_ws = Workspace::init_and_open(dir.path()).unwrap();

    let browse = root_ws
        .read_dir_merged(None, crate::query::SortOrder::NameAsc)
        .unwrap();
    let paths: Vec<String> = browse.into_iter().map(|r| r.rel_path).collect();
    assert_eq!(paths, vec!["top.txt"]);
}

#[test]
fn relink_missing_merges_into_existing_managed_entry() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("old.wav"), b"old").unwrap();
    std::fs::write(dir.path().join("new.wav"), b"new").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t_a = ws.ensure_tag_path("a").unwrap();
    let t_b = ws.ensure_tag_path("a/b").unwrap();
    let e_old = ws.tag_path("old.wav", EntryKind::File, t_b).unwrap();
    let e_new = ws.tag_path("new.wav", EntryKind::File, t_a).unwrap();

    std::fs::remove_file(dir.path().join("old.wav")).unwrap();
    ws.reconcile().unwrap();
    assert_eq!(ws.missing_count(), 1);

    ws.relink_missing(e_old, "new.wav").unwrap();
    assert_eq!(ws.missing_count(), 0);
    assert_eq!(ws.entry_explicit_tags(e_new), vec![t_b]);
}

#[test]
fn verify_managed_distinguishes_newly_missing_from_known_missing() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("gone.wav"), b"gone").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t = ws.ensure_tag_path("sfx").unwrap();
    let e = ws.tag_path("gone.wav", EntryKind::File, t).unwrap();
    std::fs::remove_file(dir.path().join("gone.wav")).unwrap();

    let v1 = ws.verify_managed().unwrap();
    assert_eq!(v1.newly_missing_ids, vec![e]);
    assert!(v1.known_missing_ids.is_empty());

    ws.reconcile().unwrap();
    assert_eq!(ws.missing_count(), 1);

    let v2 = ws.verify_managed().unwrap();
    assert!(v2.newly_missing_ids.is_empty());
    assert_eq!(v2.known_missing_ids, vec![e]);
}

#[test]
fn l3_dir_match_respects_custom_ignore_patterns() {
    let dir = tempdir().unwrap();
    let d = dir.path().join("album");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("track.wav"), b"music").unwrap();
    std::fs::write(d.join("temp.scratch"), b"ignored-1").unwrap();

    crate::workspace_fs::init_workspace(dir.path()).unwrap();
    let cfg_path = crate::workspace_fs::config_path(dir.path());
    let mut cfg = WorkspaceConfig::load(&cfg_path).unwrap();
    cfg.ignore_patterns.push("*.scratch".into());
    cfg.save(&cfg_path).unwrap();

    let mut ws = Workspace::open(dir.path()).unwrap();
    let tag = ws.ensure_tag_path("music").unwrap();
    let ed = ws.tag_path("album", EntryKind::Dir, tag).unwrap();
    ws.reconcile().unwrap();

    let d_new = dir.path().join("album_moved");
    std::fs::create_dir_all(&d_new).unwrap();
    std::fs::copy(d.join("track.wav"), d_new.join("track.wav")).unwrap();
    std::fs::write(d_new.join("noise_a.scratch"), b"ignored-a").unwrap();
    std::fs::write(d_new.join("noise_b.scratch"), b"ignored-b").unwrap();
    std::fs::write(d_new.join("noise_c.scratch"), b"ignored-c").unwrap();
    std::fs::remove_dir_all(&d).unwrap();

    let rep = ws.reconcile().unwrap();
    assert_eq!(rep.moved_l3, 1);
    assert_eq!(ws.missing_count(), 0);
    assert_eq!(ws.entry_explicit_tags(ed), vec![tag]);
}

#[test]
fn verify_managed_persists_size_and_mtime_in_sqlite() {
    let dir = tempdir().unwrap();
    let f = dir.path().join("clip.wav");
    std::fs::write(&f, b"short").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t = ws.ensure_tag_path("sfx").unwrap();
    let e = ws.tag_path("clip.wav", EntryKind::File, t).unwrap();
    ws.reconcile().unwrap();
    let old_size = ws.state().entries.get(&e).unwrap().size;
    assert_eq!(old_size, Some(5));

    std::fs::write(&f, b"much longer updated audio content").unwrap();
    let expected_size = std::fs::metadata(&f).unwrap().len();

    let vr = ws.verify_managed().unwrap();
    assert_eq!(vr.metadata_updated, 1);
    assert_eq!(vr.stale_hashes.len(), 1);

    ws.reload_state().unwrap();
    let entry = ws.state().entries.get(&e).unwrap();
    assert_eq!(entry.size, Some(expected_size));
    assert_eq!(ws.entry_explicit_tags(e), vec![t]);
}

#[test]
fn prepare_reconcile_missing_from_verify_reuses_verify_ids() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("keep.wav"), b"keep").unwrap();
    std::fs::write(dir.path().join("gone.wav"), b"gone").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t = ws.ensure_tag_path("sfx").unwrap();
    ws.tag_path("keep.wav", EntryKind::File, t).unwrap();
    let e_gone = ws.tag_path("gone.wav", EntryKind::File, t).unwrap();

    std::fs::remove_file(dir.path().join("gone.wav")).unwrap();
    let vr = ws.verify_managed().unwrap();
    assert_eq!(vr.newly_missing_ids, vec![e_gone]);

    let input = ws
        .prepare_reconcile_missing_from_verify(&vr, false)
        .unwrap();
    assert!(!input.is_empty());
    assert_eq!(input.missing.len(), 1);
    assert_eq!(input.missing[0].id, e_gone);
    assert!(input.present_paths.contains("keep.wav"));
    assert!(!input.present_paths.contains("gone.wav"));

    ws.reconcile().unwrap();
    let vr2 = ws.verify_managed().unwrap();
    assert!(vr2.newly_missing_ids.is_empty());
    assert_eq!(vr2.known_missing_ids, vec![e_gone]);

    let input_skip = ws
        .prepare_reconcile_missing_from_verify(&vr2, false)
        .unwrap();
    assert!(input_skip.is_empty());

    let input_incl = ws
        .prepare_reconcile_missing_from_verify(&vr2, true)
        .unwrap();
    assert_eq!(input_incl.missing.len(), 1);
    assert_eq!(input_incl.missing[0].id, e_gone);
}

#[test]
fn delete_2_and_rename_3_to_2_tracks_3_by_identity_when_both_managed() {
    // Variant A: L2 rename
    {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("1.png"), b"content-one-111").unwrap();
        std::fs::write(dir.path().join("2.png"), b"content-two-22222").unwrap();
        std::fs::write(dir.path().join("3.png"), b"content-three-3333333").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t1 = ws.ensure_tag_path("tag1").unwrap();
        let t2 = ws.ensure_tag_path("tag2").unwrap();
        let t3 = ws.ensure_tag_path("tag3").unwrap();
        let e1 = ws.tag_path("1.png", EntryKind::File, t1).unwrap();
        let e2 = ws.tag_path("2.png", EntryKind::File, t2).unwrap();
        let e3 = ws.tag_path("3.png", EntryKind::File, t3).unwrap();
        ws.reconcile().unwrap();

        std::fs::remove_file(dir.path().join("2.png")).unwrap();
        std::fs::rename(dir.path().join("3.png"), dir.path().join("2.png")).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l2, 1);
        assert_eq!(rep.marked_missing, 1);

        assert_eq!(ws.state().entries[&e1].rel_path, "1.png");
        assert_eq!(ws.state().entries[&e1].status, EntryStatus::Present);
        assert_eq!(ws.entry_explicit_tags(e1), vec![t1]);

        assert_eq!(ws.state().entries[&e3].rel_path, "2.png");
        assert_eq!(ws.state().entries[&e3].status, EntryStatus::Present);
        assert_eq!(ws.entry_explicit_tags(e3), vec![t3]);

        assert_eq!(ws.state().entries[&e2].rel_path, "2.png");
        assert_eq!(ws.state().entries[&e2].status, EntryStatus::Missing);
        assert_eq!(ws.entry_explicit_tags(e2), vec![t2]);
    }

    // Variant B: L3 copy + delete
    {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("1.png"), b"content-one-111").unwrap();
        std::fs::write(dir.path().join("2.png"), b"content-two-22222").unwrap();
        std::fs::write(dir.path().join("3.png"), b"content-three-3333333").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t1 = ws.ensure_tag_path("tag1").unwrap();
        let t2 = ws.ensure_tag_path("tag2").unwrap();
        let t3 = ws.ensure_tag_path("tag3").unwrap();
        let _e1 = ws.tag_path("1.png", EntryKind::File, t1).unwrap();
        let e2 = ws.tag_path("2.png", EntryKind::File, t2).unwrap();
        let e3 = ws.tag_path("3.png", EntryKind::File, t3).unwrap();
        ws.reconcile().unwrap();

        std::fs::remove_file(dir.path().join("2.png")).unwrap();
        std::fs::copy(dir.path().join("3.png"), dir.path().join("2.png")).unwrap();
        std::fs::remove_file(dir.path().join("3.png")).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l3, 1);
        assert_eq!(rep.marked_missing, 1);

        assert_eq!(ws.state().entries[&e3].rel_path, "2.png");
        assert_eq!(ws.state().entries[&e3].status, EntryStatus::Present);
        assert_eq!(ws.entry_explicit_tags(e3), vec![t3]);

        assert_eq!(ws.state().entries[&e2].rel_path, "2.png");
        assert_eq!(ws.state().entries[&e2].status, EntryStatus::Missing);
        assert_eq!(ws.entry_explicit_tags(e2), vec![t2]);
    }
}

#[test]
fn delete_2_and_rename_3_to_2_when_2_was_already_missing() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("2.png"), b"old-two-bytes").unwrap();
    std::fs::write(dir.path().join("3.png"), b"three-bytes-different").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t2 = ws.ensure_tag_path("old2").unwrap();
    let t3 = ws.ensure_tag_path("keep3").unwrap();
    let e2 = ws.tag_path("2.png", EntryKind::File, t2).unwrap();
    let e3 = ws.tag_path("3.png", EntryKind::File, t3).unwrap();

    // First delete 2 and reconcile so 2 is already marked Missing.
    std::fs::remove_file(dir.path().join("2.png")).unwrap();
    let r1 = ws.reconcile().unwrap();
    assert_eq!(r1.marked_missing, 1);
    assert_eq!(ws.state().entries[&e2].status, EntryStatus::Missing);

    // Now rename 3 -> 2 and reconcile again.
    std::fs::rename(dir.path().join("3.png"), dir.path().join("2.png")).unwrap();
    let r2 = ws.reconcile().unwrap();
    assert_eq!(r2.moved_l2, 1);
    assert_eq!(r2.marked_missing, 0);

    assert_eq!(ws.state().entries[&e3].rel_path, "2.png");
    assert_eq!(ws.state().entries[&e3].status, EntryStatus::Present);
    assert_eq!(ws.entry_explicit_tags(e3), vec![t3]);

    assert_eq!(ws.state().entries[&e2].rel_path, "2.png");
    assert_eq!(ws.state().entries[&e2].status, EntryStatus::Missing);
    assert_eq!(ws.entry_explicit_tags(e2), vec![t2]);
}

#[test]
fn delete_2_and_rename_3_to_2_when_2_untagged_and_3_tagged() {
    // Rename (L2)
    {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("1.png"), b"one").unwrap();
        std::fs::write(dir.path().join("2.png"), b"two-untagged").unwrap();
        std::fs::write(dir.path().join("3.png"), b"three-tagged-payload").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t = ws.ensure_tag_path("fav").unwrap();
        let e1 = ws.tag_path("1.png", EntryKind::File, t).unwrap();
        let e3 = ws.tag_path("3.png", EntryKind::File, t).unwrap();
        ws.reconcile().unwrap();

        std::fs::remove_file(dir.path().join("2.png")).unwrap();
        std::fs::rename(dir.path().join("3.png"), dir.path().join("2.png")).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l2, 1);
        assert_eq!(rep.marked_missing, 0);
        assert_eq!(ws.missing_count(), 0);
        assert_eq!(ws.state().entries[&e1].rel_path, "1.png");
        assert_eq!(ws.state().entries[&e3].rel_path, "2.png");
        assert_eq!(ws.entry_explicit_tags(e3), vec![t]);
    }

    // Copy + delete (L3)
    {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("1.png"), b"one").unwrap();
        std::fs::write(dir.path().join("2.png"), b"two-untagged").unwrap();
        std::fs::write(dir.path().join("3.png"), b"three-tagged-payload").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t = ws.ensure_tag_path("fav").unwrap();
        let _e1 = ws.tag_path("1.png", EntryKind::File, t).unwrap();
        let e3 = ws.tag_path("3.png", EntryKind::File, t).unwrap();
        ws.reconcile().unwrap();

        std::fs::remove_file(dir.path().join("2.png")).unwrap();
        std::fs::copy(dir.path().join("3.png"), dir.path().join("2.png")).unwrap();
        std::fs::remove_file(dir.path().join("3.png")).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l3, 1);
        assert_eq!(rep.marked_missing, 0);
        assert_eq!(ws.missing_count(), 0);
        assert_eq!(ws.state().entries[&e3].rel_path, "2.png");
        assert_eq!(ws.entry_explicit_tags(e3), vec![t]);
    }
}

#[test]
fn swap_two_managed_files_preserves_each_files_tags() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("2.png"), b"payload-two-222").unwrap();
    std::fs::write(dir.path().join("3.png"), b"payload-three-333333").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t2 = ws.ensure_tag_path("two").unwrap();
    let t3 = ws.ensure_tag_path("three").unwrap();
    let e2 = ws.tag_path("2.png", EntryKind::File, t2).unwrap();
    let e3 = ws.tag_path("3.png", EntryKind::File, t3).unwrap();
    ws.reconcile().unwrap();

    ws.upsert_media_meta(&[
        (
            "2.png".into(),
            crate::db::MediaMeta {
                size: 15,
                mtime_ms: 100,
                width: Some(200),
                height: Some(100),
                duration_ms: None,
            },
        ),
        (
            "3.png".into(),
            crate::db::MediaMeta {
                size: 20,
                mtime_ms: 200,
                width: Some(300),
                height: Some(400),
                duration_ms: None,
            },
        ),
    ])
    .unwrap();

    std::fs::rename(dir.path().join("2.png"), dir.path().join("tmp.png")).unwrap();
    std::fs::rename(dir.path().join("3.png"), dir.path().join("2.png")).unwrap();
    std::fs::rename(dir.path().join("tmp.png"), dir.path().join("3.png")).unwrap();

    let rep = ws.reconcile().unwrap();
    assert_eq!(rep.moved_l2, 2);
    assert_eq!(rep.marked_missing, 0);
    assert_eq!(ws.missing_count(), 0);

    assert_eq!(ws.state().entries[&e2].rel_path, "3.png");
    assert_eq!(ws.entry_explicit_tags(e2), vec![t2]);
    assert_eq!(ws.state().entries[&e3].rel_path, "2.png");
    assert_eq!(ws.entry_explicit_tags(e3), vec![t3]);

    assert_eq!(
        ws.get_media_meta("3.png").unwrap().unwrap().width,
        Some(200)
    );
    assert_eq!(
        ws.get_media_meta("2.png").unwrap().unwrap().width,
        Some(300)
    );
}

#[test]
fn missing_entry_does_not_resurrect_onto_unrelated_file_at_same_path() {
    let dir = tempdir().unwrap();
    let original = b"original-content-alpha";
    std::fs::write(dir.path().join("2.png"), original).unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t = ws.ensure_tag_path("orig").unwrap();
    let e = ws.tag_path("2.png", EntryKind::File, t).unwrap();
    ws.reconcile().unwrap();

    std::fs::remove_file(dir.path().join("2.png")).unwrap();
    ws.reconcile().unwrap();
    assert_eq!(ws.state().entries[&e].status, EntryStatus::Missing);

    // Place a completely different file at 2.png.
    std::fs::write(dir.path().join("2.png"), b"unrelated-content-beta-xyz").unwrap();
    let vr = ws.verify_managed().unwrap();
    assert_eq!(vr.restored_present, 0);
    assert_eq!(vr.known_missing_ids, vec![e]);

    let rep = ws.reconcile().unwrap();
    assert_eq!(rep.moved_l2, 0);
    assert_eq!(rep.moved_l3, 0);
    assert_eq!(ws.state().entries[&e].status, EntryStatus::Missing);

    // Now restore the exact original content at 2.png; entry should restore cleanly.
    std::fs::write(dir.path().join("2.png"), original).unwrap();
    let vr2 = ws.verify_managed().unwrap();
    assert_eq!(vr2.restored_present, 1);
    assert_eq!(ws.state().entries[&e].status, EntryStatus::Present);
    assert_eq!(ws.entry_explicit_tags(e), vec![t]);
}

#[test]
fn read_dir_merged_and_query_keep_present_and_missing_separate_at_same_path() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("2.png"), b"old-two-content").unwrap();
    std::fs::write(dir.path().join("3.png"), b"three-content-newer").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t2 = ws.ensure_tag_path("old2").unwrap();
    let t3 = ws.ensure_tag_path("tag3").unwrap();
    let e2 = ws.tag_path("2.png", EntryKind::File, t2).unwrap();
    let e3 = ws.tag_path("3.png", EntryKind::File, t3).unwrap();
    ws.reconcile().unwrap();

    std::fs::remove_file(dir.path().join("2.png")).unwrap();
    std::fs::rename(dir.path().join("3.png"), dir.path().join("2.png")).unwrap();
    ws.reconcile().unwrap();

    // read_dir_merged must return both Present (e3) and Missing (e2) at "2.png".
    let browsed = ws
        .read_dir_merged(None, crate::query::SortOrder::NameAsc)
        .unwrap();
    assert_eq!(browsed.len(), 2);
    assert_eq!(browsed[0].rel_path, "2.png");
    assert_eq!(browsed[0].entry_id, Some(e3));
    assert_eq!(browsed[0].status, EntryStatus::Present);
    assert_eq!(browsed[0].explicit_tags, vec![t3]);
    assert_eq!(browsed[1].rel_path, "2.png");
    assert_eq!(browsed[1].entry_id, Some(e2));
    assert_eq!(browsed[1].status, EntryStatus::Missing);
    assert_eq!(browsed[1].explicit_tags, vec![t2]);

    // eval_query_output with a scanned disk list must also emit both Present and Missing.
    let scanned = vec![ScannedItem {
        rel_path: "2.png".into(),
        kind: EntryKind::File,
        ino: None,
    }];
    let q = crate::query::QuerySpec::all().with_term(crate::query::Term::Text("2.png".into()));
    let out = ws.eval_query_output(
        &q,
        &scanned,
        &HashMap::new(),
        &crate::workspace::MediaDimsCache::new(),
    );
    assert_eq!(out.items.len(), 2);
    assert_eq!(out.items[0].entry_id, Some(e3));
    assert_eq!(out.items[0].status, EntryStatus::Present);
    assert_eq!(out.items[1].entry_id, Some(e2));
    assert_eq!(out.items[1].status, EntryStatus::Missing);
}

#[test]
fn reused_os_file_id_does_not_steal_l3_content_match() {
    for target_name in ["2.png", "4.png"] {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("2.png"), b"old-two-content-bytes").unwrap();
        std::fs::write(dir.path().join("3.png"), b"three-content-newer-payload").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t2 = ws.ensure_tag_path("tag2").unwrap();
        let t3 = ws.ensure_tag_path("tag3").unwrap();
        let e2 = ws.tag_path("2.png", EntryKind::File, t2).unwrap();
        let e3 = ws.tag_path("3.png", EntryKind::File, t3).unwrap();
        ws.reconcile().unwrap();

        // Simulate Linux inode reuse: delete 2.png, copy 3.png -> target, delete 3.png,
        // and assign target's OS file ID to e2.
        std::fs::remove_file(dir.path().join("2.png")).unwrap();
        let target_abs = dir.path().join(target_name);
        std::fs::copy(dir.path().join("3.png"), &target_abs).unwrap();
        std::fs::remove_file(dir.path().join("3.png")).unwrap();

        let reused_fid = OsFileId::from_path(&target_abs).unwrap();
        crate::db::set_local_file_id(ws.conn_mut(), e2, &reused_fid, current_wall_ms()).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l2, 0, "target={target_name}");
        assert_eq!(rep.moved_l3, 1, "target={target_name}");
        assert_eq!(rep.marked_missing, 1, "target={target_name}");

        assert_eq!(ws.state().entries[&e3].rel_path, target_name);
        assert_eq!(ws.state().entries[&e3].status, EntryStatus::Present);
        assert_eq!(ws.entry_explicit_tags(e3), vec![t3]);

        assert_eq!(ws.state().entries[&e2].rel_path, "2.png");
        assert_eq!(ws.state().entries[&e2].status, EntryStatus::Missing);
        assert_eq!(ws.entry_explicit_tags(e2), vec![t2]);
    }
}

#[test]
fn atomic_reconcile_rollback_leaves_no_sentinels_or_partial_writes() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.png"), b"alpha-img-bytes").unwrap();
    std::fs::write(dir.path().join("b.png"), b"beta-img-bytes-2").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let t1 = ws.ensure_tag_path("t1").unwrap();
    let t2 = ws.ensure_tag_path("t2").unwrap();
    let ea = ws.tag_path("a.png", EntryKind::File, t1).unwrap();
    let eb = ws.tag_path("b.png", EntryKind::File, t2).unwrap();
    ws.reconcile().unwrap();

    let meta_a = crate::db::MediaMeta {
        size: 15,
        mtime_ms: 100,
        width: Some(100),
        height: Some(200),
        duration_ms: None,
    };
    let meta_b = crate::db::MediaMeta {
        size: 16,
        mtime_ms: 200,
        width: Some(300),
        height: Some(400),
        duration_ms: None,
    };
    ws.upsert_media_meta(&[("a.png".into(), meta_a), ("b.png".into(), meta_b)])
        .unwrap();

    let orig_fids = load_local_file_ids(ws.conn()).unwrap();

    // Swap a.png <-> b.png on disk.
    std::fs::rename(dir.path().join("a.png"), dir.path().join("tmp.png")).unwrap();
    std::fs::rename(dir.path().join("b.png"), dir.path().join("a.png")).unwrap();
    std::fs::rename(dir.path().join("tmp.png"), dir.path().join("b.png")).unwrap();

    // Inject a trigger that fails mid-transaction during local_media_meta rename.
    ws.conn()
        .execute_batch(
            "CREATE TRIGGER fail_on_sentinel_finalize
                 BEFORE UPDATE OF rel_path ON local_media_meta
                 WHEN NEW.rel_path = 'b.png' AND OLD.rel_path LIKE '__taggy_mv__:%'
                 BEGIN
                     SELECT RAISE(ABORT, 'simulated mid-reconcile failure');
                 END;",
        )
        .unwrap();

    let err = ws.reconcile();
    assert!(err.is_err(), "expected simulated mid-reconcile failure");

    // Zero sentinel rows remain, and entries / local_file_ids / local_media_meta are intact.
    let cache = ws.load_media_meta_cache().unwrap();
    assert!(
        !cache.keys().any(|k| k.starts_with("__taggy_mv__")),
        "leftover sentinel in local_media_meta: {cache:?}"
    );
    assert_eq!(cache.get("a.png"), Some(&meta_a));
    assert_eq!(cache.get("b.png"), Some(&meta_b));
    assert_eq!(load_local_file_ids(ws.conn()).unwrap(), orig_fids);
    assert_eq!(ws.state().entries[&ea].rel_path, "a.png");
    assert_eq!(ws.state().entries[&eb].rel_path, "b.png");
}

#[test]
fn relink_missing_validates_id_and_preserves_antichain_in_sqlite() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("old1.wav"), b"o1").unwrap();
    std::fs::write(dir.path().join("old2.wav"), b"o2").unwrap();
    std::fs::write(dir.path().join("present1.wav"), b"p1").unwrap();
    std::fs::write(dir.path().join("present2.wav"), b"p2").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let parent = ws.ensure_tag_path("audio").unwrap();
    let child = ws.ensure_tag_path("audio/kick").unwrap();

    // 1. Invalid EntryId fails before writing anything to local_file_ids.
    let bogus_id = EntryId::new_v7();
    let before_fids = load_local_file_ids(ws.conn()).unwrap();
    let err = ws.relink_missing(bogus_id, "present1.wav").unwrap_err();
    assert!(matches!(err, TaggyError::EntryNotFound(id) if id == bogus_id));
    assert_eq!(load_local_file_ids(ws.conn()).unwrap(), before_fids);

    // 2. Direction A: missing has `parent`, present target has `parent/child` -> SQLite keeps ONLY `child`.
    let e_miss_parent = ws.tag_path("old1.wav", EntryKind::File, parent).unwrap();
    let e_pres_child = ws.tag_path("present1.wav", EntryKind::File, child).unwrap();
    std::fs::remove_file(dir.path().join("old1.wav")).unwrap();
    ws.reconcile().unwrap();
    ws.relink_missing(e_miss_parent, "present1.wav").unwrap();

    let raw_tags_1: Vec<String> = {
        let mut stmt = ws
            .conn()
            .prepare("SELECT tag_id FROM entry_tags WHERE entry_id = ?1")
            .unwrap();
        stmt.query_map(rusqlite::params![e_pres_child.to_string()], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    assert_eq!(raw_tags_1, vec![child.to_string()]);

    // 3. Direction B: missing has `parent/child`, present target has `parent` -> SQLite prunes `parent` and keeps ONLY `child`.
    let e_miss_child = ws.tag_path("old2.wav", EntryKind::File, child).unwrap();
    let e_pres_parent = ws
        .tag_path("present2.wav", EntryKind::File, parent)
        .unwrap();
    std::fs::remove_file(dir.path().join("old2.wav")).unwrap();
    ws.reconcile().unwrap();
    ws.relink_missing(e_miss_child, "present2.wav").unwrap();

    let raw_tags_2: Vec<String> = {
        let mut stmt = ws
            .conn()
            .prepare("SELECT tag_id FROM entry_tags WHERE entry_id = ?1")
            .unwrap();
        stmt.query_map(rusqlite::params![e_pres_parent.to_string()], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    assert_eq!(raw_tags_2, vec![child.to_string()]);
}

#[test]
fn l3_large_file_without_content_hash_requires_corroboration() {
    let dir = tempdir().unwrap();
    let root = dir.path();

    // Lower eager_hash_max_bytes to 64 KiB so a 100 KiB file exercises the >64 MB
    // quick_hash-only path without writing 65 MB to disk in tests.
    crate::workspace_fs::init_workspace(root).unwrap();
    let cfg_path = crate::workspace_fs::config_path(root);
    let mut cfg = WorkspaceConfig::load(&cfg_path).unwrap();
    cfg.eager_hash_max_bytes = 64 * 1024;
    cfg.save(&cfg_path).unwrap();

    // Build two 100 KiB files with IDENTICAL head/mid/tail 16 KiB chunks (same quick_hash)
    // but different bytes outside the 3 sampled windows.
    let mut data_a = vec![0xAA_u8; 100 * 1024];
    let mut data_b = data_a.clone();
    data_a[20 * 1024] = 0x11;
    data_b[20 * 1024] = 0x22;

    std::fs::create_dir_all(root.join("dir_a")).unwrap();
    std::fs::create_dir_all(root.join("dir_b")).unwrap();
    std::fs::write(root.join("dir_a/original.bin"), &data_a).unwrap();

    let mut ws = Workspace::open(root).unwrap();
    let tag = ws.ensure_tag_path("large").unwrap();
    let eid = ws
        .tag_path("dir_a/original.bin", EntryKind::File, tag)
        .unwrap();
    ws.reconcile().unwrap();
    assert!(ws.state().entries[&eid].quick_hash.is_some());
    assert!(ws.state().entries[&eid].content_hash.is_none());

    // Remove original and write an unrelated file in a different directory with a different name
    // and different mtime (sleep briefly so mtime differs).
    std::fs::remove_file(root.join("dir_a/original.bin")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(root.join("dir_b/unrelated.dat"), &data_b).unwrap();

    // Must NOT falsely match solely on 48 KiB quick_hash without corroboration.
    let rep = ws.reconcile().unwrap();
    assert_eq!(rep.moved_l2, 0);
    assert_eq!(rep.moved_l3, 0);
    assert_eq!(ws.state().entries[&eid].status, EntryStatus::Missing);

    // Moving with matching basename (`dir_b/original.bin`) corroborates the L3 match.
    std::fs::rename(
        root.join("dir_b/unrelated.dat"),
        root.join("dir_b/original.bin"),
    )
    .unwrap();
    let rep2 = ws.reconcile().unwrap();
    assert_eq!(rep2.moved_l3, 1);
    assert_eq!(ws.state().entries[&eid].status, EntryStatus::Present);
    assert_eq!(ws.state().entries[&eid].rel_path, "dir_b/original.bin");
}

#[test]
fn apply_verify_plan_skips_absent_and_mismatch_for_renamed_entries() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    crate::workspace_fs::init_workspace(root).unwrap();
    std::fs::write(root.join("a.txt"), b"alpha").unwrap();
    std::fs::write(root.join("c.txt"), b"charlie").unwrap();

    let mut ws = Workspace::open(root).unwrap();
    let tag = ws.ensure_tag_path("docs").unwrap();
    let eid_a = ws.tag_path("a.txt", EntryKind::File, tag).unwrap();
    let eid_c = ws.tag_path("c.txt", EntryKind::File, tag).unwrap();
    // Populate os_id/quick_hash for c.txt so replacing c.txt triggers IdentityMismatch.
    ws.reconcile().unwrap();

    // Snapshot before in-app renames (simulating prepare_verify_managed before async I/O).
    let input = ws.prepare_verify_managed().unwrap();

    // Rename a.txt -> b.txt (leaves old path absent).
    ws.rename_path("a.txt", "b.txt").unwrap();
    // Rename c.txt -> d.txt and place an unrelated file at c.txt (triggers IdentityMismatch).
    ws.rename_path("c.txt", "d.txt").unwrap();
    std::fs::write(root.join("c.txt"), b"completely different replacement file").unwrap();

    // Off-thread plan sees old "a.txt" as Absent and old "c.txt" as IdentityMismatch.
    let plan = plan_verify_managed(&input);
    assert!(plan.entries.iter().any(|e| matches!(
        e,
        PlannedVerifyEntry::Absent { id, old_rel, was_missing: false }
            if *id == eid_a && old_rel == "a.txt"
    )));
    assert!(plan.entries.iter().any(|e| matches!(
        e,
        PlannedVerifyEntry::IdentityMismatch { id, old_rel, was_missing: false }
            if *id == eid_c && old_rel == "c.txt"
    )));

    // Committing the stale plan must skip both renamed entries.
    let report = ws.apply_verify_plan(plan).unwrap();
    assert!(report.newly_missing_ids.is_empty());
    assert!(report.identity_mismatch_ids.is_empty());
    assert_eq!(ws.state().entries[&eid_a].status, EntryStatus::Present);
    assert_eq!(ws.state().entries[&eid_a].rel_path, "b.txt");
    assert_eq!(ws.state().entries[&eid_c].status, EntryStatus::Present);
    assert_eq!(ws.state().entries[&eid_c].rel_path, "d.txt");
}

#[test]
fn reused_os_file_id_by_unrelated_unmanaged_file_does_not_steal_tags() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("dir_a")).unwrap();
    std::fs::create_dir_all(root.join("dir_b")).unwrap();
    std::fs::write(root.join("dir_a/vacation.jpg"), b"jpeg-vacation-bytes").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    let tag = ws.ensure_tag_path("photos").unwrap();
    let eid = ws
        .tag_path("dir_a/vacation.jpg", EntryKind::File, tag)
        .unwrap();
    ws.reconcile().unwrap();

    // Simulate Linux inode reuse by a brand-new unrelated unmanaged file.
    std::fs::remove_file(root.join("dir_a/vacation.jpg")).unwrap();
    let notes = root.join("dir_b/notes.txt");
    std::fs::write(&notes, b"completely unrelated text note").unwrap();
    let reused_fid = OsFileId::from_path(&notes).unwrap();
    crate::db::set_local_file_id(ws.conn_mut(), eid, &reused_fid, current_wall_ms()).unwrap();

    let rep = ws.reconcile().unwrap();
    assert_eq!(rep.moved_l2, 0);
    assert_eq!(rep.moved_l3, 0);
    assert_eq!(ws.state().entries[&eid].status, EntryStatus::Missing);
    assert_eq!(ws.state().entries[&eid].rel_path, "dir_a/vacation.jpg");
}

#[test]
fn missing_entry_does_not_resurrect_via_reused_os_file_id() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("2.png"), b"original-image-data").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    let tag = ws.ensure_tag_path("art").unwrap();
    let eid = ws.tag_path("2.png", EntryKind::File, tag).unwrap();
    ws.reconcile().unwrap();

    std::fs::remove_file(root.join("2.png")).unwrap();
    ws.reconcile().unwrap();
    assert_eq!(ws.state().entries[&eid].status, EntryStatus::Missing);

    // Place an unrelated file at the same path and assign it to the missing entry's OS ID.
    let replacement = root.join("2.png");
    std::fs::write(&replacement, b"totally-different-replacement-payload").unwrap();
    let reused_fid = OsFileId::from_path(&replacement).unwrap();
    crate::db::set_local_file_id(ws.conn_mut(), eid, &reused_fid, current_wall_ms()).unwrap();

    let rep = ws.reconcile().unwrap();
    assert_eq!(rep.moved_l2, 0);
    assert_eq!(rep.moved_l3, 0);
    assert_eq!(ws.state().entries[&eid].status, EntryStatus::Missing);
}

#[test]
fn l2_tracks_moved_large_file_and_renamed_edited_file() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    crate::workspace_fs::init_workspace(root).unwrap();
    let cfg_path = crate::workspace_fs::config_path(root);
    let mut cfg = WorkspaceConfig::load(&cfg_path).unwrap();
    cfg.eager_hash_max_bytes = 64 * 1024;
    cfg.save(&cfg_path).unwrap();

    std::fs::create_dir_all(root.join("dir_a")).unwrap();
    std::fs::create_dir_all(root.join("dir_b")).unwrap();
    let big = vec![0x55_u8; 100 * 1024];
    std::fs::write(root.join("dir_a/video.mp4"), &big).unwrap();
    std::fs::write(root.join("dir_a/draft.md"), b"initial draft text").unwrap();

    let mut ws = Workspace::open(root).unwrap();
    let t_vid = ws.ensure_tag_path("videos").unwrap();
    let t_doc = ws.ensure_tag_path("docs").unwrap();
    let eid_vid = ws
        .tag_path("dir_a/video.mp4", EntryKind::File, t_vid)
        .unwrap();
    let eid_doc = ws
        .tag_path("dir_a/draft.md", EntryKind::File, t_doc)
        .unwrap();
    ws.reconcile().unwrap();
    assert!(ws.state().entries[&eid_vid].content_hash.is_none());

    // (a) Genuine rename/move of a large file to a different dir & name preserves mtime_ms.
    std::fs::rename(root.join("dir_a/video.mp4"), root.join("dir_b/movie.mov")).unwrap();
    // (b) Rename + edit in the same dir with matching extension.
    std::fs::rename(root.join("dir_a/draft.md"), root.join("dir_a/final.md")).unwrap();
    std::fs::write(
        root.join("dir_a/final.md"),
        b"updated and expanded final document contents",
    )
    .unwrap();

    let rep = ws.reconcile().unwrap();
    assert_eq!(rep.moved_l2, 2);
    assert_eq!(rep.moved_l3, 0);
    assert_eq!(ws.state().entries[&eid_vid].status, EntryStatus::Present);
    assert_eq!(ws.state().entries[&eid_vid].rel_path, "dir_b/movie.mov");
    assert_eq!(ws.state().entries[&eid_doc].status, EntryStatus::Present);
    assert_eq!(ws.state().entries[&eid_doc].rel_path, "dir_a/final.md");
}
