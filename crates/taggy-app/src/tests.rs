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
fn removing_recent_workspace_updates_history(cx: &mut TestAppContext) {
    let app = setup(cx, None);
    app.update(cx, |app, cx| {
        let keep = std::path::PathBuf::from("keep-workspace");
        let remove = std::path::PathBuf::from("remove-workspace");
        app.recent.recent = vec![keep.clone(), remove.clone()];

        app.remove_recent_workspace(&remove, cx);
        assert_eq!(app.recent.recent, vec![keep]);
    });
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
        let db_count = app
            .workspace
            .as_ref()
            .unwrap()
            .state()
            .present_path_to_entry
            .len();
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
        let db_count = ws.state().present_path_to_entry.len();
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
        assert_eq!(ws.entry_explicit_tags(a_id), vec![foo]);
        assert_eq!(ws.entry_explicit_tags(b_id), vec![bar]);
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
        is_divider: false,
        name: "orphan".into(),
        color: None,
        sort_order: 0,
    }];
    let rows = crate::model::build_sidebar_tag_rows(
        &tags,
        &HashMap::new(),
        &HashSet::new(),
        &HashSet::new(),
    );
    assert_eq!(rows.len(), 1);
    assert!(matches!(
        &rows[0],
        crate::model::SidebarTagRow::Tag(row) if row.name == "orphan" && row.parent_id.is_none()
    ));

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

    let top_names = |rows: &[crate::model::SidebarTagRow]| -> Vec<String> {
        rows.iter()
            .filter_map(|n| match n {
                crate::model::SidebarTagRow::Tag(row) => Some(row.name.clone()),
                _ => None,
            })
            .collect()
    };

    let (a, b, c) = app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let ws = app.workspace.as_mut().unwrap();
        let a = ws.create_tag(None, "alpha", None).unwrap();
        let b = ws.create_tag(None, "beta", None).unwrap();
        let c = ws.create_tag(None, "gamma", None).unwrap();
        app.refresh_all(cx);
        assert_eq!(top_names(&app.tag_rows), vec!["alpha", "beta", "gamma"]);
        (a, b, c)
    });

    app.update(cx, |app, cx| {
        app.reorder_tag(c, None, Some(a), None, cx);
        assert_eq!(top_names(&app.tag_rows), vec!["gamma", "alpha", "beta"]);

        app.nudge_tag_order(b, -1, cx);
        assert_eq!(top_names(&app.tag_rows), vec!["gamma", "beta", "alpha"]);
    });
}

#[gpui_kit::test]
fn file_entry_tags_follow_tag_library_order(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("song.wav"), b"audio").unwrap();
    let app = setup(cx, Some(dir.path().to_path_buf()));

    let (alpha, beta, gamma) = app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let ws = app.workspace.as_mut().unwrap();
        let alpha = ws.create_tag(None, "alpha", None).unwrap();
        let beta = ws.create_tag(None, "beta", None).unwrap();
        let gamma = ws.create_tag(None, "gamma", None).unwrap();
        // Attach in beta, gamma, alpha order; the library order will differ
        // from both the attachment order and the core's alphabetical order.
        let entry = ws
            .tag_path("song.wav", taggy_core::EntryKind::File, beta)
            .unwrap();
        ws.tag_entry(entry, gamma).unwrap();
        ws.tag_entry(entry, alpha).unwrap();
        app.refresh_all(cx);
        (alpha, beta, gamma)
    });

    app.update(cx, |app, cx| {
        // Reorder the library to gamma, beta, alpha.
        app.reorder_tag(gamma, None, Some(alpha), None, cx);
        app.reorder_tag(beta, None, Some(alpha), None, cx);
    });

    app.read_with(cx, |app, _| {
        let sidebar_names: Vec<_> = app
            .tag_rows
            .iter()
            .filter_map(|row| match row {
                crate::model::SidebarTagRow::Tag(tag) => Some(tag.name.as_str()),
                crate::model::SidebarTagRow::Divider { .. } => None,
            })
            .collect();
        assert_eq!(sidebar_names, vec!["gamma", "beta", "alpha"]);

        let item = app
            .items
            .iter()
            .find(|item| item.rel_path == "song.wav")
            .unwrap();
        assert_eq!(item.explicit_tags, vec![alpha, beta, gamma]);
        assert_eq!(
            app.tags_in_library_order(&item.explicit_tags),
            vec![gamma, beta, alpha]
        );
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
                app.refresh_items(cx);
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

#[gpui_kit::test]
fn dividers_organize_collapse_rename_reorder_and_delete_safely(cx: &mut TestAppContext) {
    use crate::model::SidebarTagRow;

    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("song.wav"), b"audio").unwrap();

    let summarize = |rows: &[SidebarTagRow]| -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                SidebarTagRow::Divider {
                    depth,
                    name,
                    collapsed,
                    section_count,
                    ..
                } => {
                    let flag = if *collapsed { "-" } else { "+" };
                    format!("D:{depth}:{flag}:{name}({section_count})")
                }
                SidebarTagRow::Tag(t) => format!("T:{}:{}", t.depth, t.name),
            })
            .collect()
    };

    let app = setup(cx, Some(dir.path().to_path_buf()));
    let (d1, d2, t_a, t_c) = app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let d1 = app.create_divider(None, None, cx).unwrap();
        let ws = app.workspace.as_mut().unwrap();
        let t_a = ws.create_tag(None, "A", None).unwrap();
        let _t_b = ws.create_tag(None, "B", None).unwrap();
        let d2 = ws.create_divider(None, "Misc").unwrap();
        let t_c = ws.create_tag(None, "C", None).unwrap();
        app.refresh_all(cx);
        (d1, d2, t_a, t_c)
    });

    app.read_with(cx, |app, _| {
        assert_eq!(
            summarize(&app.tag_rows),
            vec![
                "D:0:+:(2)",
                "T:0:A",
                "T:0:B",
                "D:0:+:Misc(1)",
                "T:0:C",
            ]
        );
    });

    // Collapsing unnamed d1 hides A and B until next divider d2 (section_count stays 2)
    app.update(cx, |app, cx| {
        app.toggle_divider_collapsed(d1, cx);
    });
    app.read_with(cx, |app, _| {
        assert_eq!(
            summarize(&app.tag_rows),
            vec!["D:0:-:(2)", "D:0:+:Misc(1)", "T:0:C"]
        );
    });

    // Expanding d1 restores A and B; renaming d2 to "" clears optional label
    app.update(cx, |app, cx| {
        app.toggle_divider_collapsed(d1, cx);
        let ws = app.workspace.as_mut().unwrap();
        ws.rename_tag(d2, "").unwrap();
        app.refresh_all(cx);
    });
    app.read_with(cx, |app, _| {
        assert_eq!(
            summarize(&app.tag_rows),
            vec!["D:0:+:(2)", "T:0:A", "T:0:B", "D:0:+:(1)", "T:0:C"]
        );
    });

    // Move C before d2 (across divider boundary) and nudge d2 up
    app.update(cx, |app, cx| {
        app.reorder_tag(t_c, None, Some(d2), None, cx);
    });
    app.read_with(cx, |app, _| {
        assert_eq!(
            summarize(&app.tag_rows),
            vec!["D:0:+:(3)", "T:0:A", "T:0:B", "T:0:C", "D:0:+:(0)"]
        );
    });

    // Tagging song.wav and deleting d1 keeps A intact and filterable
    app.update(cx, |app, cx| {
        let key = ItemKey::from_browse(app.items.iter().find(|e| e.rel_path == "song.wav").unwrap());
        app.selected_keys.clear();
        app.selected_keys.insert(key);
        app.apply_quick_tag_text("A", cx);
        app.delete_tag(d1, taggy_core::DeleteTagMode::PromoteChildren, cx);
        app.set_tag_filter(t_a, false, false, cx);
    });
    app.read_with(cx, |app, _| {
        let paths: Vec<_> = app.items.iter().map(|i| i.rel_path.as_str()).collect();
        assert_eq!(paths, vec!["song.wav"]);
        assert!(app.tags.iter().any(|t| t.id == t_a && !t.is_divider));
    });
}

#[gpui_kit::test]
fn quick_jump_matches_collapsed_child_tags_and_skips_dividers(cx: &mut TestAppContext) {
    use crate::state::QuickJumpItem;

    let dir = tempdir().unwrap();
    let app = setup(cx, Some(dir.path().to_path_buf()));

    let kick_id = app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let div_id = app.create_divider(None, None, cx).unwrap();
        let ws = app.workspace.as_mut().unwrap();
        ws.rename_tag(div_id, "Acoustic").unwrap();
        let drums = ws.create_tag(None, "drums", None).unwrap();
        let kick = ws.create_tag(Some(drums), "kick", None).unwrap();
        app.expanded_tags.remove(&drums);
        app.refresh_all(cx);
        kick
    });

    app.read_with(cx, |app, _| {
        let hits = app.filtered_quick_jump("kick");
        assert!(hits.iter().any(|it| matches!(it, QuickJumpItem::Tag(id) if *id == kick_id)));
        let divider_hits = app.filtered_quick_jump("acoustic");
        assert!(divider_hits.is_empty());
    });
}

#[gpui_kit::test]
fn media_cache_invalidates_when_image_file_changes(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let img_path = dir.path().join("photo.png");
    image::RgbImage::new(64, 32).save(&img_path).unwrap();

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
                app.refresh_items(cx);
            });
        });
        vcx.read(|cx| {
            app.read(cx)
                .items
                .iter()
                .map(|i| i.rel_path.clone())
                .collect()
        })
    };

    vcx.update(|_, cx| {
        app.update(cx, |app, cx| app.init_current_dir(cx));
    });

    assert_eq!(query_paths(vcx, "orientation:landscape"), vec!["photo.png"]);
    assert_eq!(query_paths(vcx, "res:>=64x32"), vec!["photo.png"]);

    // Overwrite file with a different-sized portrait image (different byte size + dimensions).
    let mut portrait = image::RgbImage::new(16, 48);
    for (x, y, px) in portrait.enumerate_pixels_mut() {
        *px = image::Rgb([(x * 13) as u8, (y * 5) as u8, ((x + y) * 7) as u8]);
    }
    portrait.save(&img_path).unwrap();

    assert!(query_paths(vcx, "orientation:landscape").is_empty());
    assert!(query_paths(vcx, "res:>=64x32").is_empty());
    assert_eq!(query_paths(vcx, "orientation:portrait"), vec!["photo.png"]);
}

#[gpui_kit::test]
fn child_dividers_promote_when_parent_deleted(cx: &mut TestAppContext) {
    use crate::model::SidebarTagRow;

    let dir = tempdir().unwrap();
    let app = setup(cx, Some(dir.path().to_path_buf()));

    let (drums, div_id, kick) = app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let drums = app.workspace.as_mut().unwrap().create_tag(None, "drums", None).unwrap();
        let div_id = app.create_divider(Some(drums), None, cx).unwrap();
        let ws = app.workspace.as_mut().unwrap();
        ws.rename_tag(div_id, "Acoustic").unwrap();
        let kick = ws.create_tag(Some(drums), "kick", None).unwrap();
        app.expanded_tags.insert(drums);
        app.refresh_all(cx);
        (drums, div_id, kick)
    });

    app.read_with(cx, |app, _| {
        assert!(app.tag_rows.iter().any(|r| matches!(
            r,
            SidebarTagRow::Divider { divider_id, parent_id, depth: 1, name, section_count: 1, .. }
                if *divider_id == div_id && *parent_id == Some(drums) && name == "Acoustic"
        )));
        assert_eq!(
            app.tag_paths.get(&kick).map(String::as_str),
            Some("drums/kick")
        );
    });

    // Deleting drums with PromoteChildren promotes both the divider and kick to root
    app.update(cx, |app, cx| {
        app.delete_tag(drums, taggy_core::DeleteTagMode::PromoteChildren, cx);
    });
    app.read_with(cx, |app, _| {
        assert!(
            app.tags
                .iter()
                .any(|t| t.id == div_id && t.is_divider && t.parent_id.is_none())
        );
        assert_eq!(app.tag_paths.get(&kick).map(String::as_str), Some("kick"));
    });
}
