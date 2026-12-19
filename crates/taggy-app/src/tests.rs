use gpui_kit::{Entity, TestAppContext};
use tempfile::tempdir;

use crate::actions;
use crate::model::ItemKey;
use crate::state::TaggyApp;

fn setup(cx: &mut TestAppContext, initial: Option<std::path::PathBuf>) -> Entity<TaggyApp> {
    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (entity, _) = cx.add_window_view(|window, cx| TaggyApp::new(initial, window, cx));
    entity
}

#[gpui_kit::test]
fn uninitialized_dir_does_not_create_dot_taggy(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let app = setup(cx, Some(dir.path().to_path_buf()));

    app.read_with(cx, |app, _| {
        assert!(app.workspace.is_none());
        assert_eq!(app.uninitialized_dir.as_deref(), Some(dir.path()));
    });
    assert!(!dir.path().join(".taggy").exists());
}

#[gpui_kit::test]
fn lazy_init_quick_tag_antichain_and_direct_filter(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.wav"), b"audio-a").unwrap();
    std::fs::write(dir.path().join("b.wav"), b"audio-b").unwrap();
    std::fs::create_dir_all(dir.path().join("vocals")).unwrap();
    std::fs::write(dir.path().join("vocals/lead.wav"), b"lead").unwrap();

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
    });

    // Root browse shows ONLY immediate children (3), SQLite has ZERO unmanaged entries!
    app.read_with(cx, |app, _| {
        assert!(app.workspace.is_some());
        assert!(app.uninitialized_dir.is_none());
        assert_eq!(app.items.len(), 3);
        let db_count: i64 = app
            .workspace
            .as_ref()
            .unwrap()
            .conn()
            .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(db_count, 0);
    });

    // Select a.wav and b.wav, apply "foo" -> promotes ONLY those 2 into SQLite!
    app.update(cx, |app, cx| {
        let a_key = ItemKey::from_browse(app.items.iter().find(|e| e.rel_path == "a.wav").unwrap());
        let b_key = ItemKey::from_browse(app.items.iter().find(|e| e.rel_path == "b.wav").unwrap());
        app.selected_keys.clear();
        app.selected_keys.insert(a_key);
        app.selected_keys.insert(b_key);
        app.apply_quick_tag_text("foo", cx);
    });

    // Refine b.wav with "foo/bar" -> replaces explicit foo with foo/bar (antichain)
    let foo_id = app.update(cx, |app, cx| {
        let b_key = ItemKey::from_browse(app.items.iter().find(|e| e.rel_path == "b.wav").unwrap());
        app.selected_keys.clear();
        app.selected_keys.insert(b_key);
        app.apply_quick_tag_text("foo/bar", cx);

        let ws = app.workspace.as_ref().unwrap();
        let db_count: i64 = ws
            .conn()
            .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(db_count, 2);

        let foo = ws.resolve_tag_path("foo").unwrap().unwrap();
        let bar = ws.resolve_tag_path("foo/bar").unwrap().unwrap();
        let a_id = app
            .items
            .iter()
            .find(|e| e.rel_path == "a.wav")
            .unwrap()
            .entry_id
            .unwrap();
        let b_id = app
            .items
            .iter()
            .find(|e| e.rel_path == "b.wav")
            .unwrap()
            .entry_id
            .unwrap();
        assert_eq!(ws.entry_explicit_tags(a_id).unwrap(), vec![foo]);
        assert_eq!(ws.entry_explicit_tags(b_id).unwrap(), vec![bar]);
        foo
    });

    // Subtree filter `foo` matches BOTH a.wav and b.wav
    app.update(cx, |app, cx| {
        app.set_tag_filter(foo_id, false, false, cx);
    });
    app.read_with(cx, |app, _| {
        let paths: Vec<_> = app.items.iter().map(|e| e.rel_path.as_str()).collect();
        assert_eq!(paths, vec!["a.wav", "b.wav"]);
    });

    // Direct filter `=foo` matches ONLY unrefined a.wav
    app.update(cx, |app, cx| {
        app.set_tag_filter(foo_id, true, false, cx);
    });
    app.read_with(cx, |app, _| {
        let paths: Vec<_> = app.items.iter().map(|e| e.rel_path.as_str()).collect();
        assert_eq!(paths, vec!["a.wav"]);
    });
}

#[gpui_kit::test]
fn folder_tag_does_not_inherit_to_children_in_ui(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("vocals")).unwrap();
    std::fs::write(dir.path().join("vocals/lead.wav"), b"lead").unwrap();

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let dir_key =
            ItemKey::from_browse(app.items.iter().find(|e| e.rel_path == "vocals").unwrap());
        app.selected_keys.clear();
        app.selected_keys.insert(dir_key);
        app.apply_quick_tag_text("stem", cx);
        let stem_id = app
            .workspace
            .as_ref()
            .unwrap()
            .resolve_tag_path("stem")
            .unwrap()
            .unwrap();
        app.set_tag_filter(stem_id, false, false, cx);
    });

    app.read_with(cx, |app, _| {
        let paths: Vec<_> = app.items.iter().map(|e| e.rel_path.as_str()).collect();
        assert_eq!(paths, vec!["vocals"]);
    });
}

#[gpui_kit::test]
fn negated_and_untagged_filters_include_unmanaged_and_untagged_entries(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("tagged.wav"), b"t").unwrap();
    std::fs::write(dir.path().join("plain.wav"), b"p").unwrap();
    std::fs::write(dir.path().join("cleared.wav"), b"c").unwrap();

    let app = setup(cx, Some(dir.path().to_path_buf()));
    let (foo_id, cleared_id) = app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let t_key =
            ItemKey::from_browse(app.items.iter().find(|e| e.rel_path == "tagged.wav").unwrap());
        app.selected_keys.clear();
        app.selected_keys.insert(t_key);
        app.apply_quick_tag_text("foo", cx);

        let c_key =
            ItemKey::from_browse(app.items.iter().find(|e| e.rel_path == "cleared.wav").unwrap());
        app.selected_keys.clear();
        app.selected_keys.insert(c_key);
        app.apply_quick_tag_text("foo", cx);

        let ws = app.workspace.as_ref().unwrap();
        let foo = ws.resolve_tag_path("foo").unwrap().unwrap();
        let cleared = app
            .items
            .iter()
            .find(|e| e.rel_path == "cleared.wav")
            .unwrap()
            .entry_id
            .unwrap();
        (foo, cleared)
    });

    // Remove the last tag from cleared.wav -> must become unmanaged & appear in -foo and untagged.
    app.update(cx, |app, cx| {
        app.untag_entry(cleared_id, foo_id, cx);
        app.set_tag_filter(foo_id, false, true, cx); // negated -foo
    });

    app.read_with(cx, |app, _| {
        let mut paths: Vec<&str> = app.items.iter().map(|e| e.rel_path.as_str()).collect();
        paths.sort();
        assert_eq!(paths, vec!["cleared.wav", "plain.wav"]);
    });

    app.update(cx, |app, cx| {
        app.remove_tag_chip(foo_id, cx);
        app.toggle_special_term(taggy_core::Term::Untagged, cx);
    });

    app.read_with(cx, |app, _| {
        let mut paths: Vec<&str> = app.items.iter().map(|e| e.rel_path.as_str()).collect();
        paths.sort();
        assert_eq!(paths, vec!["cleared.wav", "plain.wav"]);
    });
}

#[gpui_kit::test]
fn quick_tag_candidates_prefer_existing_and_offer_create_new(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("kick.wav"), b"k").unwrap();

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let ws = app.workspace.as_mut().unwrap();
        ws.ensure_tag_path("drums/kick").unwrap();
        app.refresh_all(cx);

        let cands = app.quick_tag_candidates("kic");
        assert_eq!(
            cands,
            vec![
                crate::state::QuickTagCandidate::Existing("drums/kick".into()),
                crate::state::QuickTagCandidate::CreateNew("kic".into()),
            ]
        );
        let exact = app.quick_tag_candidates("drums/kick");
        assert_eq!(
            exact,
            vec![crate::state::QuickTagCandidate::Existing(
                "drums/kick".into()
            )]
        );
    });
}

#[gpui_kit::test]
fn go_parent_dir_navigates_without_deleting(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let sub = dir.path().join("vocals");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("lead.wav"), b"l").unwrap();

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        app.set_active_dir(Some("vocals".into()), cx);
        assert_eq!(app.active_dir.as_deref(), Some("vocals"));
        app.go_parent_dir(cx);
        assert_eq!(app.active_dir, None);
    });
    assert!(sub.join("lead.wav").is_file());
}

#[gpui_kit::test]
fn orphan_crdt_tag_renders_at_root_and_sort_order_applies(cx: &mut TestAppContext) {
    use std::collections::{HashMap, HashSet};
    use taggy_core::{SortOrder, TagId, TagRecord};

    let missing_parent = TagId::new_v7();
    let orphan_id = TagId::new_v7();
    let tags = vec![TagRecord {
        id: orphan_id,
        parent_id: Some(missing_parent),
        group_id: None,
        name: "orphan".into(),
        color: None,
        sort_order: 0,
    }];
    let paths = crate::model::build_tag_paths(&tags);
    let rows = crate::model::build_tag_tree_rows(&tags, &paths, &HashMap::new(), &HashSet::new());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "orphan");
    assert_eq!(rows[0].depth, 0);

    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("alpha.wav"), b"1").unwrap();
    std::fs::write(dir.path().join("zeta.wav"), b"123456").unwrap();

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        assert_eq!(app.sort_order, SortOrder::NameAsc);
        let asc: Vec<_> = app.items.iter().map(|i| i.rel_path.as_str()).collect();
        assert_eq!(asc, vec!["alpha.wav", "zeta.wav"]);

        app.cycle_sort_order(cx);
        assert_eq!(app.sort_order, SortOrder::NameDesc);
        let desc: Vec<_> = app.items.iter().map(|i| i.rel_path.as_str()).collect();
        assert_eq!(desc, vec!["zeta.wav", "alpha.wav"]);

        app.cycle_sort_order(cx);
        assert_eq!(app.sort_order, SortOrder::SizeDesc);
        let by_sz: Vec<_> = app.items.iter().map(|i| i.rel_path.as_str()).collect();
        assert_eq!(by_sz, vec!["zeta.wav", "alpha.wav"]);
    });
}

#[gpui_kit::test]
fn reorder_and_nudge_tags_update_sidebar_rows(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let app = setup(cx, Some(dir.path().to_path_buf()));

    let (a, b, c) = app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let ws = app.workspace.as_mut().unwrap();
        let a = ws.create_tag(None, "alpha", None).unwrap();
        let b = ws.create_tag(None, "beta", None).unwrap();
        let c = ws.create_tag(None, "gamma", None).unwrap();
        app.refresh_all(cx);
        let names: Vec<_> = app.tag_rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "beta", "gamma"]);
        (a, b, c)
    });

    app.update(cx, |app, cx| {
        app.reorder_tag(c, None, Some(a), None, cx);
        let names: Vec<_> = app.tag_rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["gamma", "alpha", "beta"]);

        app.nudge_tag_order(b, -1, cx);
        let names: Vec<_> = app.tag_rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["gamma", "beta", "alpha"]);
    });
}

#[gpui_kit::test]
fn new_tag_modal_enter_does_not_open_selected_folder(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("drums")).unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, vcx) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));

    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.init_current_dir(cx);
            // Select the folder "drums" in the workspace list.
            app.select_row(0, false, false, cx);
            assert_eq!(
                app.focused_item().map(|i| i.rel_path.as_str()),
                Some("drums")
            );
            // Open the NewTag modal (same action as clicking the Tags + button).
            app.open_modal(crate::model::ModalKind::NewTag(None), "kick", window, cx);
        });
    });

    vcx.run_until_parked();
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();

    vcx.read(|cx| {
        let app = app.read(cx);
        assert_eq!(app.modal, crate::model::ModalKind::None);
        assert_eq!(app.active_dir, None, "Enter in modal must not open folder");
        assert!(app.tags.iter().any(|t| t.name == "kick"));
    });
}

#[gpui_kit::test]
fn unmanaged_filters_ext_size_date_res_and_orientation(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let wide = dir.path().join("wide.png");
    let tall = dir.path().join("tall.png");
    let note = dir.path().join("note.txt");
    image::RgbImage::new(64, 32).save(&wide).unwrap();
    image::RgbImage::new(16, 48).save(&tall).unwrap();
    std::fs::write(&note, vec![b'a'; 2048]).unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, vcx) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));

    let query_paths = |vcx: &mut gpui_kit::VisualTestContext, q: &str| -> Vec<String> {
        vcx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.search_input
                    .update(cx, |s, cx| s.set_value(q, window, cx));
                app.refresh_items_cx(cx);
            });
        });
        vcx.read(|cx| {
            let mut out: Vec<String> = app
                .read(cx)
                .items
                .iter()
                .map(|i| i.rel_path.clone())
                .collect();
            out.sort();
            out
        })
    };

    vcx.update(|_, cx| {
        app.update(cx, |app, cx| app.init_current_dir(cx));
    });

    assert_eq!(query_paths(vcx, "ext:png"), vec!["tall.png", "wide.png"]);
    assert_eq!(query_paths(vcx, "size:>1k"), vec!["note.txt"]);
    assert_eq!(
        query_paths(vcx, "date:today"),
        vec!["note.txt", "tall.png", "wide.png"]
    );
    assert_eq!(query_paths(vcx, "res:>=64x32"), vec!["wide.png"]);
    assert_eq!(query_paths(vcx, "orientation:landscape"), vec!["wide.png"]);
    assert_eq!(query_paths(vcx, "orientation:portrait"), vec!["tall.png"]);
}
