use gpui_kit::{Entity, TestAppContext};
use tempfile::tempdir;

use crate::actions;
use crate::model::ItemKey;
use crate::state::TaggyApp;

fn setup(cx: &mut TestAppContext, initial: Option<std::path::PathBuf>) -> Entity<TaggyApp> {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::register_bundled_fonts(cx);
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
        let t_key = ItemKey::from_browse(
            app.items
                .iter()
                .find(|e| e.rel_path == "tagged.wav")
                .unwrap(),
        );
        app.selected_keys.clear();
        app.selected_keys.insert(t_key);
        app.apply_quick_tag_text("foo", cx);

        let c_key = ItemKey::from_browse(
            app.items
                .iter()
                .find(|e| e.rel_path == "cleared.wav")
                .unwrap(),
        );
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
                crate::state::QuickTagCandidate::Existing {
                    path: "drums/kick".into(),
                    recent: false,
                },
                crate::state::QuickTagCandidate::CreateNew("kic".into()),
            ]
        );
        let exact = app.quick_tag_candidates("drums/kick");
        assert_eq!(
            exact,
            vec![crate::state::QuickTagCandidate::Existing {
                path: "drums/kick".into(),
                recent: false,
            }]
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
            // Start inline NewTag editing (same action as clicking the Tags + button).
            app.start_inline_edit(
                crate::model::InlineEditState::NewTag { parent_id: None },
                "kick",
                window,
                cx,
            );
        });
    });

    vcx.run_until_parked();
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();

    vcx.read(|cx| {
        let app = app.read(cx);
        assert_eq!(app.inline_edit, None);
        assert_eq!(
            app.active_dir, None,
            "Enter in inline edit must not open folder"
        );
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
            vec!["D:0:+:(2)", "T:0:A", "T:0:B", "D:0:+:Misc(1)", "T:0:C",]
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
        let key =
            ItemKey::from_browse(app.items.iter().find(|e| e.rel_path == "song.wav").unwrap());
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
        assert!(
            hits.iter()
                .any(|it| matches!(it, QuickJumpItem::Tag(id) if *id == kick_id))
        );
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
        let drums = app
            .workspace
            .as_mut()
            .unwrap()
            .create_tag(None, "drums", None)
            .unwrap();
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

#[gpui_kit::test]
fn status_flash_severity_seq_and_clear(cx: &mut TestAppContext) {
    use crate::model::FlashSeverity;

    let app = setup(cx, None);
    app.update(cx, |app, cx| {
        assert!(app.status_flash.is_none());

        app.set_flash(FlashSeverity::Info, "saved", cx);
        let f1 = app.status_flash.clone().unwrap();
        assert_eq!(f1.severity, FlashSeverity::Info);
        assert_eq!(f1.message, "saved");

        app.set_flash(FlashSeverity::Warn, "careful", cx);
        let f2 = app.status_flash.clone().unwrap();
        assert_eq!(f2.severity, FlashSeverity::Warn);
        assert_eq!(f2.message, "careful");
        assert!(f2.seq > f1.seq);

        app.set_flash(FlashSeverity::Error, "boom", cx);
        let f3 = app.status_flash.clone().unwrap();
        assert_eq!(f3.severity, FlashSeverity::Error);
        assert_eq!(f3.message, "boom");
        assert!(f3.seq > f2.seq);

        app.clear_flash(cx);
        assert!(app.status_flash.is_none());
    });
}

#[gpui_kit::test]
fn confirm_modal_delete_tag_subtree_and_purge_missing(cx: &mut TestAppContext) {
    use crate::model::{ConfirmAction, ModalKind};

    let dir = tempdir().unwrap();
    let gone_path = dir.path().join("gone.wav");
    std::fs::write(&gone_path, b"audio").unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, vcx) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));

    let (drums_id, kick_id, gone_id) = vcx.update(|_, cx| {
        app.update(cx, |app, cx| {
            app.init_current_dir(cx);
            let ws = app.workspace.as_mut().unwrap();
            let drums = ws.create_tag(None, "drums", None).unwrap();
            let kick = ws.create_tag(Some(drums), "kick", None).unwrap();
            let keep = ws.create_tag(None, "keep", None).unwrap();
            let gone = ws
                .tag_path("gone.wav", taggy_core::EntryKind::File, keep)
                .unwrap();
            app.refresh_all(cx);
            (drums, kick, gone)
        })
    });

    // DeleteTagSubtree opens Confirm modal and cascades only after execution.
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.request_delete_tag_subtree(drums_id, window, cx);
            match app.modal.clone() {
                ModalKind::Confirm {
                    detail,
                    action: ConfirmAction::DeleteTagSubtree(tid),
                    ..
                } => {
                    assert_eq!(tid, drums_id);
                    assert!(
                        detail.contains("1 descendant"),
                        "expected descendant count in confirm detail, got: {detail}"
                    );
                    app.execute_confirm_action(ConfirmAction::DeleteTagSubtree(tid), window, cx);
                }
                other => panic!("expected Confirm DeleteTagSubtree modal, got {other:?}"),
            }
            assert_eq!(app.modal, ModalKind::None);
            assert!(!app.tags.iter().any(|t| t.id == drums_id));
            assert!(!app.tags.iter().any(|t| t.id == kick_id));
        });
    });

    // PurgeMissing opens Confirm modal and removes missing record after execution.
    std::fs::remove_file(&gone_path).unwrap();
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            let ws = app.workspace.as_mut().unwrap();
            let input = ws.prepare_reconcile_missing(false).unwrap();
            let plan = taggy_core::plan_reconcile_missing(ws.root(), &input, &[]);
            ws.apply_reconcile_plan(plan).unwrap();
            app.refresh_all(cx);
            assert_eq!(app.missing_count, 1);

            app.toggle_special_term(
                taggy_core::Term::Status(taggy_core::EntryStatus::Missing),
                cx,
            );
            app.request_purge_missing(gone_id, window, cx);
            match app.modal.clone() {
                ModalKind::Confirm {
                    detail,
                    action: ConfirmAction::PurgeMissing(eid),
                    ..
                } => {
                    assert_eq!(eid, gone_id);
                    assert!(
                        detail.contains("gone.wav"),
                        "expected filename in confirm detail, got: {detail}"
                    );
                    app.execute_confirm_action(ConfirmAction::PurgeMissing(eid), window, cx);
                }
                other => panic!("expected Confirm PurgeMissing modal, got {other:?}"),
            }
            assert_eq!(app.modal, ModalKind::None);
            assert_eq!(app.missing_count, 0);
            assert!(!app.items.iter().any(|i| i.entry_id == Some(gone_id)));
        });
    });
}

#[gpui_kit::test]
fn command_palette_context_filtering(cx: &mut TestAppContext) {
    use crate::state::CommandId;

    let dir = tempdir().unwrap();
    let keep_path = dir.path().join("keep.wav");
    let missing_path = dir.path().join("missing.wav");
    std::fs::write(&keep_path, b"k").unwrap();
    std::fs::write(&missing_path, b"m").unwrap();

    let cmd_ids = |app: &TaggyApp| -> Vec<CommandId> {
        app.filtered_commands("")
            .into_iter()
            .map(|c| c.id)
            .collect()
    };

    let app = setup(cx, Some(dir.path().to_path_buf()));

    // Uninitialized directory: InitWorkspace available, workspace actions hidden, no Replay Oplogs.
    app.read_with(cx, |app, _| {
        let cmds = app.filtered_commands("");
        assert!(cmds.iter().any(|c| c.id == CommandId::InitWorkspace));
        assert!(!cmds.iter().any(|c| c.id == CommandId::NewTag));
        assert!(!cmds.iter().any(|c| c.id == CommandId::FilterMissing));
        assert!(!cmds.iter().any(|c| {
            let l = c.label.to_lowercase();
            l.contains("replay") || l.contains("oplog")
        }));
    });

    // Initialized workspace with no missing entries, no filter, and no selection.
    let foo_id = app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let ws = app.workspace.as_mut().unwrap();
        let foo = ws.create_tag(None, "foo", None).unwrap();
        ws.tag_path("missing.wav", taggy_core::EntryKind::File, foo)
            .unwrap();
        app.refresh_all(cx);
        let ids = cmd_ids(app);
        assert!(!ids.contains(&CommandId::InitWorkspace));
        assert!(!ids.contains(&CommandId::FilterMissing));
        assert!(!ids.contains(&CommandId::ClearFilters));
        assert!(!ids.contains(&CommandId::RelinkMissing));
        assert!(!ids.contains(&CommandId::PurgeMissing));
        assert!(!ids.contains(&CommandId::DeleteActiveTag));
        assert!(!ids.contains(&CommandId::MergeActiveTag));
        assert!(!ids.contains(&CommandId::RevealInFileManager));
        assert!(!ids.contains(&CommandId::CopyPlainPaths));
        assert!(ids.contains(&CommandId::NewTag));
        assert!(ids.contains(&CommandId::FilterUntagged));
        assert!(!app.filtered_commands("").iter().any(|c| {
            let l = c.label.to_lowercase();
            l.contains("replay") || l.contains("oplog")
        }));
        foo
    });

    // Selecting 1 tag filter chip enables ClearFilters / DeleteActiveTag / MergeActiveTag.
    app.update(cx, |app, cx| {
        app.set_tag_filter(foo_id, false, false, cx);
        let ids = cmd_ids(app);
        assert!(ids.contains(&CommandId::ClearFilters));
        assert!(ids.contains(&CommandId::DeleteActiveTag));
        assert!(ids.contains(&CommandId::MergeActiveTag));
        app.remove_tag_chip(foo_id, cx);
    });

    // Focusing a present file enables RevealInFileManager & CopyPlainPaths.
    app.update(cx, |app, cx| {
        let keep_idx = app
            .items
            .iter()
            .position(|i| i.rel_path == "keep.wav")
            .unwrap();
        app.select_row(keep_idx, false, false, cx);
        let ids = cmd_ids(app);
        assert!(ids.contains(&CommandId::RevealInFileManager));
        assert!(ids.contains(&CommandId::CopyPlainPaths));
        assert!(!ids.contains(&CommandId::RelinkMissing));
        assert!(!ids.contains(&CommandId::PurgeMissing));
    });

    // Removing managed file makes FilterMissing, RelinkMissing, PurgeMissing visible when focused.
    std::fs::remove_file(&missing_path).unwrap();
    app.update(cx, |app, cx| {
        let ws = app.workspace.as_mut().unwrap();
        let input = ws.prepare_reconcile_missing(false).unwrap();
        let plan = taggy_core::plan_reconcile_missing(ws.root(), &input, &[]);
        ws.apply_reconcile_plan(plan).unwrap();
        app.refresh_all(cx);
        assert_eq!(app.missing_count, 1);
        assert!(cmd_ids(app).contains(&CommandId::FilterMissing));

        app.toggle_special_term(
            taggy_core::Term::Status(taggy_core::EntryStatus::Missing),
            cx,
        );
        let miss_idx = app
            .items
            .iter()
            .position(|i| i.rel_path == "missing.wav")
            .unwrap();
        app.select_row(miss_idx, false, false, cx);
        let ids = cmd_ids(app);
        assert!(ids.contains(&CommandId::FilterMissing));
        assert!(ids.contains(&CommandId::RelinkMissing));
        assert!(ids.contains(&CommandId::PurgeMissing));
        assert!(!ids.contains(&CommandId::RevealInFileManager));
    });
}

#[gpui_kit::test]
fn quick_jump_smart_filter_retention_and_ranking(cx: &mut TestAppContext) {
    use crate::state::QuickJumpItem;
    use taggy_core::{EntryKind, ScannedItem};

    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("keep.wav"), b"k").unwrap();
    std::fs::write(dir.path().join("other.wav"), b"o").unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, vcx) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));

    let foo_id = vcx.update(|_, cx| {
        app.update(cx, |app, cx| {
            app.init_current_dir(cx);
            let ws = app.workspace.as_mut().unwrap();
            let foo = ws.create_tag(None, "foo", None).unwrap();
            ws.tag_path("keep.wav", EntryKind::File, foo).unwrap();
            app.refresh_all(cx);
            app.set_tag_filter(foo, false, false, cx);
            foo
        })
    });

    // Jumping to a file that still matches the active filter keeps the filter intact.
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.search_input
                .update(cx, |s, cx| s.set_value("keep", window, cx));
            app.refresh_items(cx);
            app.jump_to_quick_item(
                QuickJumpItem::Path {
                    rel_path: "keep.wav".into(),
                    is_dir: false,
                },
                window,
                cx,
            );
            assert_eq!(app.filter_chips.len(), 1);
            assert_eq!(app.filter_chips[0].tag_id, foo_id);
            assert_eq!(app.search_input.read(cx).value().as_ref(), "keep");
            assert_eq!(
                app.focused_item().map(|i| i.rel_path.as_str()),
                Some("keep.wav")
            );
        });
    });

    // Jumping to a file excluded by the active filter clears filters and selects the target.
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.jump_to_quick_item(
                QuickJumpItem::Path {
                    rel_path: "other.wav".into(),
                    is_dir: false,
                },
                window,
                cx,
            );
            assert!(app.filter_chips.is_empty());
            assert!(app.special_terms.is_empty());
            assert!(app.search_input.read(cx).value().is_empty());
            assert_eq!(
                app.focused_item().map(|i| i.rel_path.as_str()),
                Some("other.wav")
            );
        });
    });

    // Ranking priority: exact filename > filename prefix > filename substring > full path substring.
    vcx.update(|_, cx| {
        app.update(cx, |app, _| {
            app.path_index = vec![
                ScannedItem {
                    rel_path: "deep/kick/other.txt".into(),
                    kind: EntryKind::File,
                    ino: None,
                },
                ScannedItem {
                    rel_path: "sub/my_kick_loop.wav".into(),
                    kind: EntryKind::File,
                    ino: None,
                },
                ScannedItem {
                    rel_path: "sub/kick_snare.wav".into(),
                    kind: EntryKind::File,
                    ino: None,
                },
                ScannedItem {
                    rel_path: "sub/kick".into(),
                    kind: EntryKind::Dir,
                    ino: None,
                },
            ];
            let ranked: Vec<String> = app
                .filtered_quick_jump("kick")
                .into_iter()
                .filter_map(|it| match it {
                    QuickJumpItem::Path { rel_path, .. } => Some(rel_path),
                    QuickJumpItem::Tag(_) => None,
                })
                .collect();
            assert_eq!(
                ranked,
                vec![
                    "sub/kick",
                    "sub/kick_snare.wav",
                    "sub/my_kick_loop.wav",
                    "deep/kick/other.txt",
                ]
            );
        });
    });
}

#[gpui_kit::test]
fn quick_tag_multi_select_union_counts_and_comma_batch(cx: &mut TestAppContext) {
    use crate::model::FlashSeverity;

    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.wav"), b"a").unwrap();
    std::fs::write(dir.path().join("b.wav"), b"b").unwrap();
    std::fs::write(dir.path().join("c.wav"), b"c").unwrap();

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let ws = app.workspace.as_mut().unwrap();
        let alpha = ws.create_tag(None, "alpha", None).unwrap();
        let beta = ws.create_tag(None, "beta", None).unwrap();
        let a_id = ws
            .tag_path("a.wav", taggy_core::EntryKind::File, alpha)
            .unwrap();
        ws.tag_entry(a_id, beta).unwrap();
        ws.tag_path("b.wav", taggy_core::EntryKind::File, beta)
            .unwrap();
        app.refresh_all(cx);

        app.select_all(cx);
        let summary: Vec<(String, usize, usize)> = app
            .quick_tag_selection_tags()
            .into_iter()
            .map(|(tag, count, total)| (tag.name, count, total))
            .collect();
        assert_eq!(
            summary,
            vec![("alpha".to_string(), 1, 3), ("beta".to_string(), 2, 3)]
        );

        // Comma-separated batch creation deduplicates case-insensitively and applies to all selected.
        app.apply_quick_tag_text("gamma, delta/sub, GAMMA", cx);
        let flash = app.status_flash.as_ref().unwrap();
        assert_eq!(flash.severity, FlashSeverity::Info);
        assert_eq!(flash.message, "+gamma, delta/sub");

        let ws = app.workspace.as_ref().unwrap();
        let gamma = ws.resolve_tag_path("gamma").unwrap().unwrap();
        let delta_sub = ws.resolve_tag_path("delta/sub").unwrap().unwrap();
        for item in &app.items {
            assert!(
                item.explicit_tags.contains(&gamma) && item.explicit_tags.contains(&delta_sub),
                "expected {} to have both gamma and delta/sub",
                item.rel_path
            );
        }
    });
}

#[gpui_kit::test]
fn cycle_tag_chip_covers_all_four_states(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let app = setup(cx, Some(dir.path().to_path_buf()));

    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let foo = app
            .workspace
            .as_mut()
            .unwrap()
            .create_tag(None, "foo", None)
            .unwrap();
        app.refresh_all(cx);

        let state = |app: &TaggyApp| {
            let c = app.filter_chips.iter().find(|c| c.tag_id == foo).unwrap();
            (c.negated, c.direct_only)
        };

        app.set_tag_filter(foo, false, false, cx);
        assert_eq!(state(app), (false, false)); // ""
        app.cycle_tag_chip(foo, cx);
        assert_eq!(state(app), (false, true)); // "="
        app.cycle_tag_chip(foo, cx);
        assert_eq!(state(app), (true, false)); // "-"
        app.cycle_tag_chip(foo, cx);
        assert_eq!(state(app), (true, true)); // "-="
        app.cycle_tag_chip(foo, cx);
        assert_eq!(state(app), (false, false)); // ""
    });
}

#[gpui_kit::test]
fn switch_workspace_recent_filtering(cx: &mut TestAppContext) {
    use std::path::PathBuf;

    let app = setup(cx, None);
    app.update(cx, |app, _| {
        let p1 = PathBuf::from(r"C:\Music\Drums");
        let p2 = PathBuf::from(r"C:\Photos\Travel");
        let p3 = PathBuf::from(r"C:\Work\drums_backup");
        app.recent.recent = vec![p1.clone(), p2.clone(), p3.clone()];

        assert_eq!(
            app.filtered_recent_workspaces(""),
            vec![p1.clone(), p2.clone(), p3.clone()]
        );
        assert_eq!(app.filtered_recent_workspaces("DRUMS"), vec![p1, p3]);
        assert_eq!(app.filtered_recent_workspaces("  travel  "), vec![p2]);
        assert!(app.filtered_recent_workspaces("nonexistent").is_empty());
    });
}

#[gpui_kit::test]
fn ui_prefs_clamping_and_save_syncs_state(cx: &mut TestAppContext) {
    use crate::model::{SidebarMode, ViewMode};
    use crate::state::ResizeSide;
    use crate::theme::{DRAWER_MAX_W, DRAWER_MIN_W, SIDEBAR_MAX_W, SIDEBAR_MIN_W};
    use taggy_core::SortOrder;

    let app = setup(cx, None);
    app.update(cx, |app, cx| {
        // Sidebar width resize clamping
        app.start_resize(ResizeSide::Sidebar, 100.0);
        app.update_resize(-500.0, cx);
        assert_eq!(f32::from(app.sidebar_width), SIDEBAR_MIN_W);
        app.update_resize(900.0, cx);
        assert_eq!(f32::from(app.sidebar_width), SIDEBAR_MAX_W);
        app.finish_resize(cx);
        assert_eq!(app.ui_prefs.sidebar_width, SIDEBAR_MAX_W);

        // Preview drawer width resize clamping (drag direction is inverted)
        app.start_resize(ResizeSide::Preview, 500.0);
        app.update_resize(-500.0, cx);
        assert_eq!(f32::from(app.preview_width), DRAWER_MAX_W);
        app.update_resize(1500.0, cx);
        assert_eq!(f32::from(app.preview_width), DRAWER_MIN_W);
        app.finish_resize(cx);
        assert_eq!(app.ui_prefs.preview_width, DRAWER_MIN_W);

        // Mode & visibility toggles persist into ui_prefs
        let was_sidebar_visible = app.sidebar_visible;
        let was_sidebar_mode = app.sidebar_mode;
        let was_view_mode = app.view_mode;
        let was_preview_open = app.preview.open;

        app.set_sort_order(SortOrder::ModifiedDesc, cx);
        assert_eq!(app.ui_prefs.sort_order, "date");

        app.toggle_sidebar(cx);
        assert_eq!(app.ui_prefs.sidebar_visible, !was_sidebar_visible);

        app.toggle_sidebar_mode(cx);
        assert_eq!(
            app.ui_prefs.sidebar_mode,
            match was_sidebar_mode {
                SidebarMode::Tags => "dirs",
                SidebarMode::Dirs => "tags",
            }
        );

        app.toggle_view_mode(cx);
        assert_eq!(
            app.ui_prefs.view_mode,
            match was_view_mode {
                ViewMode::List => "grid",
                ViewMode::Grid => "list",
            }
        );

        app.toggle_preview_drawer(cx);
        assert_eq!(app.ui_prefs.preview_open, !was_preview_open);
    });
}

#[gpui_kit::test]
fn keyboard_extend_selection_and_edge_page_navigation(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    for i in 0..20 {
        std::fs::write(dir.path().join(format!("f{i:02}.txt")), b"x").unwrap();
    }

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        assert_eq!(app.items.len(), 20);
        // Ensure deterministic ascending name order independent of persisted ui_prefs
        app.set_sort_order(taggy_core::SortOrder::NameAsc, cx);

        let selected_names = |app: &TaggyApp| -> Vec<String> {
            let mut names: Vec<String> = app
                .items
                .iter()
                .filter(|it| app.selected_keys.contains(&ItemKey::from_browse(it)))
                .map(|it| it.rel_path.clone())
                .collect();
            names.sort();
            names
        };

        app.select_row(2, false, false, cx);
        assert_eq!(app.focused_index, Some(2));
        assert_eq!(selected_names(app), vec!["f02.txt"]);

        // Shift+Down twice expands forward from anchor f02
        app.extend_vertical(1, cx);
        assert_eq!(app.focused_index, Some(3));
        assert_eq!(selected_names(app), vec!["f02.txt", "f03.txt"]);

        app.extend_vertical(1, cx);
        assert_eq!(app.focused_index, Some(4));
        assert_eq!(selected_names(app), vec!["f02.txt", "f03.txt", "f04.txt"]);

        // Shift+Up shrinks back to anchor and then extends upward past anchor
        app.extend_vertical(-1, cx);
        assert_eq!(app.focused_index, Some(3));
        assert_eq!(selected_names(app), vec!["f02.txt", "f03.txt"]);

        app.extend_vertical(-1, cx);
        assert_eq!(app.focused_index, Some(2));
        assert_eq!(selected_names(app), vec!["f02.txt"]);

        app.extend_vertical(-1, cx);
        assert_eq!(app.focused_index, Some(1));
        assert_eq!(selected_names(app), vec!["f01.txt", "f02.txt"]);

        // End / PageUp / Home / PageDown
        app.move_to_edge(true, cx);
        assert_eq!(app.focused_index, Some(19));
        assert_eq!(selected_names(app), vec!["f19.txt"]);

        app.move_page(-1, cx);
        assert_eq!(app.focused_index, Some(3));
        assert_eq!(selected_names(app), vec!["f03.txt"]);

        app.move_to_edge(false, cx);
        assert_eq!(app.focused_index, Some(0));
        assert_eq!(selected_names(app), vec!["f00.txt"]);

        app.move_page(1, cx);
        assert_eq!(app.focused_index, Some(16));
        assert_eq!(selected_names(app), vec!["f16.txt"]);

        app.move_page(1, cx);
        assert_eq!(app.focused_index, Some(19));
        assert_eq!(selected_names(app), vec!["f19.txt"]);
    });
}

#[gpui_kit::test]
fn query_warnings_propagate_to_status_flash(cx: &mut TestAppContext) {
    use crate::model::FlashSeverity;

    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.wav"), b"a").unwrap();
    std::fs::write(dir.path().join("b.wav"), b"b").unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, vcx) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));

    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.init_current_dir(cx);
            app.search_input
                .update(cx, |s, cx| s.set_value("-nonexistent_tag", window, cx));
            app.refresh_items(cx);

            assert_eq!(app.items.len(), 2);
            assert!(!app.query_truncated);
            assert_eq!(app.query_total_matched, 2);
            let flash1 = app.status_flash.clone().unwrap();
            assert_eq!(flash1.severity, FlashSeverity::Warn);
            assert!(
                flash1.message.contains("nonexistent_tag"),
                "expected unknown tag warning in flash, got: {}",
                flash1.message
            );

            // Invalid structured query syntax also updates warning flash.
            app.search_input
                .update(cx, |s, cx| s.set_value("size:notanumber", window, cx));
            app.refresh_items(cx);
            let flash2 = app.status_flash.clone().unwrap();
            assert_eq!(flash2.severity, FlashSeverity::Warn);
            assert!(flash2.seq > flash1.seq);

            // Clearing query resets warning & truncation state without re-warning.
            app.clear_flash(cx);
            app.search_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            app.refresh_items(cx);
            assert!(app.status_flash.is_none());
            assert!(!app.query_truncated);

            // Re-entering the same unknown tag warns again (confirming cached warning was cleared).
            app.search_input
                .update(cx, |s, cx| s.set_value("-nonexistent_tag", window, cx));
            app.refresh_items(cx);
            let flash3 = app.status_flash.clone().unwrap();
            assert_eq!(flash3.severity, FlashSeverity::Warn);
            assert!(flash3.message.contains("nonexistent_tag"));
        });
    });
}

#[gpui_kit::test]
fn space_key_behavior(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("kick.wav"), b"not-real-wav").unwrap();
    std::fs::write(dir.path().join("note.txt"), b"hello").unwrap();

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        app.preview.open = false;

        // Text / Image / Video file: Space toggles Lightbox independently of Inspector.
        let note_idx = app
            .items
            .iter()
            .position(|i| i.rel_path == "note.txt")
            .unwrap();
        app.select_row(note_idx, false, false, cx);
        app.handle_space_key(cx);
        assert!(app.lightbox.open);
        assert!(!app.preview.open);
        app.handle_space_key(cx);
        assert!(!app.lightbox.open);

        // Audio file: Space is a no-op (Enter opens externally).
        let kick_idx = app
            .items
            .iter()
            .position(|i| i.rel_path == "kick.wav")
            .unwrap();
        app.select_row(kick_idx, false, false, cx);
        app.handle_space_key(cx);
        assert!(!app.lightbox.open);
        assert!(!app.preview.open);

        // Folder: Space navigates into folder.
        let sub_idx = app.items.iter().position(|i| i.rel_path == "sub").unwrap();
        app.select_row(sub_idx, false, false, cx);
        app.handle_space_key(cx);
        assert_eq!(app.active_dir.as_deref(), Some("sub"));
    });
}

#[gpui_kit::test]
fn multi_tag_quick_tag_is_single_atomic_undo_step(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let ws = app.workspace.as_mut().unwrap();
        ws.create_tag(None, "alpha", None).unwrap();
        ws.create_tag(None, "beta", None).unwrap();
        app.refresh_all(cx);

        let idx = app
            .items
            .iter()
            .position(|i| i.rel_path == "a.txt")
            .unwrap();
        app.select_row(idx, false, false, cx);
        app.apply_quick_tag_text("alpha, beta", cx);

        let flash = app.status_flash.as_ref().unwrap();
        assert!(flash.can_undo);
        assert_eq!(app.items[idx].explicit_tags.len(), 2);

        // Single undo removes both tags atomically!
        app.undo_action(cx);
        let item_after = app.items.iter().find(|i| i.rel_path == "a.txt").unwrap();
        assert!(item_after.explicit_tags.is_empty());
    });
}

#[gpui_kit::test]
fn trash_with_missing_entries_prompts_confirmation(cx: &mut TestAppContext) {
    use crate::model::{ConfirmAction, ModalKind};

    let dir = tempdir().unwrap();
    let gone = dir.path().join("gone.txt");
    let keep = dir.path().join("keep.txt");
    std::fs::write(&gone, b"x").unwrap();
    std::fs::write(&keep, b"y").unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::actions::bind_keys(cx);
    });
    let (app, vcx) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.init_current_dir(cx);
            let ws = app.workspace.as_mut().unwrap();
            let tid = ws.create_tag(None, "t", None).unwrap();
            ws.tag_path("gone.txt", taggy_core::EntryKind::File, tid)
                .unwrap();
            std::fs::remove_file(&gone).unwrap();
            let input = ws.prepare_reconcile_missing(false).unwrap();
            let plan = taggy_core::plan_reconcile_missing(ws.root(), &input, &[]);
            ws.apply_reconcile_plan(plan).unwrap();
            app.refresh_all(cx);

            app.select_all(cx);
            app.trash_selected_entries(window, cx);
            match &app.modal {
                ModalKind::Confirm {
                    action:
                        ConfirmAction::TrashAndPurge {
                            trash_paths,
                            purge_ids,
                        },
                    detail,
                    ..
                } => {
                    assert_eq!(trash_paths.len(), 1);
                    assert_eq!(purge_ids.len(), 1);
                    assert!(detail.contains("1 file(s)"));
                    assert!(detail.contains("1 missing record(s)"));
                }
                other => panic!("expected TrashAndPurge confirm modal, got {other:?}"),
            }
        });
    });
}

#[gpui_kit::test]
fn tag_chip_mode_popover_sets_all_four_states(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let tid = app
            .workspace
            .as_mut()
            .unwrap()
            .create_tag(None, "work", None)
            .unwrap();
        app.refresh_all(cx);
        app.set_tag_filter(tid, false, false, cx);

        app.set_tag_chip_mode(tid, true, false, cx);
        assert!(app.filter_chips[0].direct_only && !app.filter_chips[0].negated);

        app.set_tag_chip_mode(tid, false, true, cx);
        assert!(!app.filter_chips[0].direct_only && app.filter_chips[0].negated);

        app.set_tag_chip_mode(tid, true, true, cx);
        assert!(app.filter_chips[0].direct_only && app.filter_chips[0].negated);

        app.set_tag_chip_mode(tid, false, false, cx);
        assert!(!app.filter_chips[0].direct_only && !app.filter_chips[0].negated);
    });
}

#[gpui_kit::test]
fn undo_redo_actions_flash_and_command_palette_visibility(cx: &mut TestAppContext) {
    use crate::model::FlashSeverity;
    use crate::state::CommandId;

    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.wav"), b"a").unwrap();
    std::fs::write(dir.path().join("b.wav"), b"b").unwrap();
    std::fs::write(dir.path().join("c.wav"), b"c").unwrap();

    let cmd_ids = |app: &TaggyApp| -> Vec<CommandId> {
        app.filtered_commands("")
            .into_iter()
            .map(|c| c.id)
            .collect()
    };

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);

        // Fresh workspace: Undo/Redo hidden from palette and flash light hints when invoked.
        assert!(!cmd_ids(app).contains(&CommandId::Undo));
        assert!(!cmd_ids(app).contains(&CommandId::Redo));

        app.undo_action(cx);
        let f = app.status_flash.as_ref().unwrap();
        assert_eq!(f.severity, FlashSeverity::Info);
        assert_eq!(f.message, "Nothing to undo");

        app.redo_action(cx);
        let f = app.status_flash.as_ref().unwrap();
        assert_eq!(f.severity, FlashSeverity::Info);
        assert_eq!(f.message, "Nothing to redo");

        // Create tag -> Undo becomes visible, Redo stays hidden.
        let rock_id = app
            .workspace
            .as_mut()
            .unwrap()
            .create_tag(None, "rock", None)
            .unwrap();
        app.refresh_all(cx);
        assert!(cmd_ids(app).contains(&CommandId::Undo));
        assert!(!cmd_ids(app).contains(&CommandId::Redo));

        // Batch drag-tag 3 items with `rock` -> single Undo step via `Workspace::tag_paths`.
        app.select_all(cx);
        let targets = app.selected_or_focused_targets();
        assert_eq!(targets.len(), 3);
        app.tag_dragged_items(&targets, rock_id, cx);
        assert!(app.items.iter().all(|i| i.explicit_tags.contains(&rock_id)));

        app.undo_action(cx);
        let f = app.status_flash.as_ref().unwrap();
        assert_eq!(f.severity, FlashSeverity::Info);
        assert!(f.message.starts_with("Undid: "), "got: {}", f.message);
        assert!(
            app.items
                .iter()
                .all(|i| !i.explicit_tags.contains(&rock_id))
        );
        assert!(cmd_ids(app).contains(&CommandId::Redo));

        app.redo_action(cx);
        let f = app.status_flash.as_ref().unwrap();
        assert_eq!(f.severity, FlashSeverity::Info);
        assert!(f.message.starts_with("Redid: "), "got: {}", f.message);
        assert!(app.items.iter().all(|i| i.explicit_tags.contains(&rock_id)));
        assert!(!cmd_ids(app).contains(&CommandId::Redo));

        // Single untag + undo/redo round-trip.
        let a_id = app
            .items
            .iter()
            .find(|i| i.rel_path == "a.wav")
            .unwrap()
            .entry_id
            .unwrap();
        app.untag_entry(a_id, rock_id, cx);
        assert!(
            !app.items
                .iter()
                .find(|i| i.rel_path == "a.wav")
                .unwrap()
                .explicit_tags
                .contains(&rock_id)
        );
        app.undo_action(cx);
        assert!(
            app.items
                .iter()
                .find(|i| i.rel_path == "a.wav")
                .unwrap()
                .explicit_tags
                .contains(&rock_id)
        );

        // Batch quick-tag on all 3 selected items -> single Undo reverts all 3.
        app.select_all(cx);
        app.apply_quick_tag_text("indie", cx);
        let indie_id = app
            .workspace
            .as_ref()
            .unwrap()
            .resolve_tag_path("indie")
            .unwrap()
            .unwrap();
        assert!(
            app.items
                .iter()
                .all(|i| i.explicit_tags.contains(&indie_id))
        );
        // Filter by `indie` then undo tagging (chip still valid since tag itself exists)
        app.undo_action(cx);
        assert!(
            app.items
                .iter()
                .all(|i| !i.explicit_tags.contains(&indie_id))
        );

        // Filter by `indie`, then undo creating `indie` -> stale filter chip is pruned!
        app.set_tag_filter(indie_id, false, false, cx);
        assert_eq!(app.filter_chips.len(), 1);
        app.undo_action(cx);
        assert!(app.filter_chips.is_empty());
        assert!(!app.tags.iter().any(|t| t.id == indie_id));
    });
}

#[gpui_kit::test]
fn video_metadata_uses_unified_media_meta_without_sidecar(cx: &mut TestAppContext) {
    use crate::preview::{PreviewData, fnv1a_64, load_preview_in_workspace};
    use taggy_core::{MediaMeta, workspace_fs::thumbs_dir};

    let dir = tempdir().unwrap();
    let rel = "clip.mp4";
    let src = dir.path().join(rel);
    std::fs::write(&src, b"not-a-real-video").unwrap();
    let fs_meta = std::fs::symlink_metadata(&src).unwrap();
    let mtime = fs_meta
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let expected = MediaMeta {
        size: fs_meta.len(),
        mtime_ms: mtime,
        width: Some(1280),
        height: Some(720),
        duration_ms: Some(12_345),
    };

    let key = format!("vpv_{}_{}_{}", fnv1a_64(rel), fs_meta.len(), mtime);
    let td = thumbs_dir(dir.path());
    std::fs::create_dir_all(&td).unwrap();
    let cached_poster = td.join(format!("{key}.jpg"));
    std::fs::write(&cached_poster, b"cached-jpg").unwrap();

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let ws = app.workspace.as_mut().unwrap();
        ws.upsert_media_meta(&[(rel.to_string(), expected)])
            .unwrap();
        app.index.upsert_media_meta_entry(rel.to_string(), expected);
    });

    // Reopening the workspace loads unified MediaMeta into both index caches.
    app.update(cx, |app, cx| {
        app.open_workspace_path(dir.path(), cx);
        assert_eq!(app.index.media_meta_cache.get(rel), Some(&expected));
        assert_eq!(
            app.index.media_dims(rel),
            Some((fs_meta.len(), mtime, Some((1280, 720))))
        );

        let ws = app.workspace.as_ref().unwrap();
        let stored = ws.get_media_meta(rel).unwrap();
        assert_eq!(stored, Some(expected));

        let loaded = load_preview_in_workspace(Some(dir.path()), &src, rel, false, stored);
        assert!(loaded.probed_meta.is_none());
        match loaded.data {
            PreviewData::Video {
                poster,
                duration_secs,
                dimensions,
                ..
            } => {
                assert_eq!(poster.as_deref(), Some(cached_poster.as_path()));
                assert_eq!(duration_secs, Some(12.345));
                assert_eq!(dimensions, Some((1280, 720)));
            }
            other => panic!("expected video preview, got {other:?}"),
        }
    });

    // Confirm no `.meta` sidecar exists anywhere in the thumbs cache directory.
    let any_meta = std::fs::read_dir(&td)
        .unwrap()
        .flatten()
        .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("meta"));
    assert!(!any_meta);
}

#[gpui_kit::test]
fn quick_tag_candidates_prioritize_recent_tags_and_persist_across_reopen(cx: &mut TestAppContext) {
    use crate::state::QuickTagCandidate;
    use taggy_core::EntryKind;

    let dir = tempdir().unwrap();
    let other_dir = tempdir().unwrap();
    std::fs::write(dir.path().join("track.wav"), b"t").unwrap();
    std::fs::write(other_dir.path().join("other.wav"), b"o").unwrap();

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let ws = app.workspace.as_mut().unwrap();
        ws.ensure_tag_path("alpha").unwrap();
        ws.ensure_tag_path("drums").unwrap();
        ws.ensure_tag_path("drums/kick").unwrap();
        let zeta = ws.ensure_tag_path("zeta").unwrap();
        let mid_kick = ws.ensure_tag_path("mid/kick").unwrap();
        app.refresh_all(cx);

        // Before any tagging, candidates are purely alphabetical and not marked recent.
        let initial = app.quick_tag_candidates("");
        assert_eq!(
            initial,
            vec![
                QuickTagCandidate::Existing {
                    path: "alpha".into(),
                    recent: false,
                },
                QuickTagCandidate::Existing {
                    path: "drums".into(),
                    recent: false,
                },
                QuickTagCandidate::Existing {
                    path: "drums/kick".into(),
                    recent: false,
                },
                QuickTagCandidate::Existing {
                    path: "mid".into(),
                    recent: false,
                },
                QuickTagCandidate::Existing {
                    path: "mid/kick".into(),
                    recent: false,
                },
                QuickTagCandidate::Existing {
                    path: "zeta".into(),
                    recent: false,
                },
            ]
        );

        // Quick-tag `drums/kick`, then drag-tag `zeta`, then drag-tag `mid/kick`.
        app.focused_index = Some(0);
        app.apply_quick_tag_text("drums/kick", cx);
        let targets = vec![(None, "track.wav".to_string(), EntryKind::File)];
        app.tag_dragged_items(&targets, zeta, cx);
        app.tag_dragged_items(&targets, mid_kick, cx);

        // Empty query puts most recently used tags first, then unused alphabetically.
        let empty = app.quick_tag_candidates("");
        assert_eq!(
            empty,
            vec![
                QuickTagCandidate::Existing {
                    path: "mid/kick".into(),
                    recent: true,
                },
                QuickTagCandidate::Existing {
                    path: "zeta".into(),
                    recent: true,
                },
                QuickTagCandidate::Existing {
                    path: "drums/kick".into(),
                    recent: true,
                },
                QuickTagCandidate::Existing {
                    path: "alpha".into(),
                    recent: false,
                },
                QuickTagCandidate::Existing {
                    path: "drums".into(),
                    recent: false,
                },
                QuickTagCandidate::Existing {
                    path: "mid".into(),
                    recent: false,
                },
            ]
        );

        // Filtered query ranks recent matches before non-recent matches.
        let filtered = app.quick_tag_candidates("kick");
        assert_eq!(
            filtered,
            vec![
                QuickTagCandidate::Existing {
                    path: "mid/kick".into(),
                    recent: true,
                },
                QuickTagCandidate::Existing {
                    path: "drums/kick".into(),
                    recent: true,
                },
                QuickTagCandidate::CreateNew("kick".into()),
            ]
        );

        // Exact match still ranks first even if a longer substring match is recent.
        let exact_parent = app.quick_tag_candidates("drums");
        assert_eq!(
            exact_parent,
            vec![
                QuickTagCandidate::Existing {
                    path: "drums".into(),
                    recent: false,
                },
                QuickTagCandidate::Existing {
                    path: "drums/kick".into(),
                    recent: true,
                },
            ]
        );

        // Promoting `drums/kick` to `drums` marks `drums` as the most recent tag.
        let entry_id = app.items[0].entry_id.unwrap();
        let kick_id = app
            .workspace
            .as_ref()
            .unwrap()
            .resolve_tag_path("drums/kick")
            .unwrap()
            .unwrap();
        app.promote_entry_tag(entry_id, kick_id, cx);
        assert_eq!(
            app.quick_tag_candidates("").first(),
            Some(&QuickTagCandidate::Existing {
                path: "drums".into(),
                recent: true,
            })
        );

        // Reopening the same workspace preserves recent tag order from SQLite.
        app.open_workspace_path(dir.path(), cx);
        assert_eq!(
            app.quick_tag_candidates("").first(),
            Some(&QuickTagCandidate::Existing {
                path: "drums".into(),
                recent: true,
            })
        );

        // Switching to a different workspace resets recent_tags cleanly.
        app.open_workspace_path(other_dir.path(), cx);
        assert!(app.recent_tags.is_empty());
    });
}

#[gpui_kit::test]
fn quick_tag_tab_autocompletes_and_keeps_focus_in_modal(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, Focusable as _, VisualTestContext};

    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("sample.png"), b"img").unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });

    let app_cell = std::rc::Rc::new(std::cell::RefCell::new(None));
    let app_cell_init = app_cell.clone();
    let dir_path = dir.path().to_path_buf();
    let window = cx.add_window(move |window, cx| {
        let view = cx.new(|cx| TaggyApp::new(Some(dir_path.clone()), window, cx));
        *app_cell_init.borrow_mut() = Some(view.clone());
        gpui_kit::base::Root::new(view, window, cx)
    });
    let app = app_cell.borrow().clone().unwrap();
    let mut vcx = VisualTestContext::from_window(window.into(), cx);

    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.init_current_dir(cx);
            app.workspace
                .as_mut()
                .unwrap()
                .ensure_tag_path("ZZZ")
                .unwrap();
            app.refresh_all(cx);
            app.select_row(0, false, false, cx);
            app.open_modal(crate::model::ModalKind::QuickTag, "", window, cx);
        });
        window.draw(cx).clear(cx);
    });

    vcx.simulate_keystrokes("tab");
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
        app.read_with(cx, |app, cx| {
            assert_eq!(app.modal_input.read(cx).value(), "ZZZ");
            assert!(
                app.modal_input.read(cx).focus_handle(cx).is_focused(window),
                "Tab must keep focus in modal input"
            );
            assert!(
                !app.search_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window),
                "Tab must not move focus to search bar"
            );
        });
    });

    // Shift+Tab must also remain trapped in the modal.
    vcx.simulate_keystrokes("shift-tab");
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
        app.read_with(cx, |app, cx| {
            assert!(app.modal_input.read(cx).focus_handle(cx).is_focused(window));
            assert!(
                !app.search_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            );
        });
    });
}

#[gpui_kit::test]
fn inline_edit_allows_typing_workspace_shortcut_keys(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, VisualTestContext};

    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"1").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"2").unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });

    let app_cell = std::rc::Rc::new(std::cell::RefCell::new(None));
    let app_cell_init = app_cell.clone();
    let dir_path = dir.path().to_path_buf();
    let window = cx.add_window(move |window, cx| {
        let view = cx.new(|cx| TaggyApp::new(Some(dir_path.clone()), window, cx));
        *app_cell_init.borrow_mut() = Some(view.clone());
        gpui_kit::base::Root::new(view, window, cx)
    });
    let app = app_cell.borrow().clone().unwrap();
    let mut vcx = VisualTestContext::from_window(window.into(), cx);

    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.init_current_dir(cx);
            app.refresh_all(cx);
            app.select_row(0, false, false, cx);
            app.start_inline_edit(
                crate::model::InlineEditState::NewTag { parent_id: None },
                "",
                window,
                cx,
            );
        });
        window.draw(cx).clear(cx);
    });

    vcx.simulate_keystrokes("j k h l t i space / [ ] shift-j shift-k");
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
        app.read_with(cx, |app, cx| {
            assert_eq!(
                app.inline_edit_input.read(cx).value(),
                "jkhlti /[]JK",
                "workspace shortcuts must not intercept or swallow keys while inline input is focused"
            );
            assert!(
                matches!(
                    app.inline_edit,
                    Some(crate::model::InlineEditState::NewTag { .. })
                ),
                "typing / or other shortcut keys must not cancel inline edit"
            );
            assert_eq!(app.focused_index, Some(0));
            assert_eq!(app.modal, crate::model::ModalKind::None);
            assert!(!app.preview.open);
        });
    });
}

#[gpui_kit::test]
fn replace_trailing_search_token_updates_only_last_token(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, vcx) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));

    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.search_input
                .update(cx, |s, cx| s.set_value("#dru", window, cx));
            app.replace_trailing_search_token("#drums", window, cx);
            assert_eq!(app.search_input.read(cx).value(), "#drums");

            app.search_input
                .update(cx, |s, cx| s.set_value("kick #dru", window, cx));
            app.replace_trailing_search_token("#drums", window, cx);
            assert_eq!(app.search_input.read(cx).value(), "kick #drums");

            app.search_input
                .update(cx, |s, cx| s.set_value("kick snare", window, cx));
            app.replace_trailing_search_token("\"snare\"", window, cx);
            assert_eq!(app.search_input.read(cx).value(), "kick \"snare\"");
        });
    });
}

#[gpui_kit::test]
fn save_workspace_config_updates_in_memory_config(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, vcx) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));

    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.init_current_dir(cx);
            app.ignore_patterns_input
                .update(cx, |s, cx| s.set_value("*.tmp, cache", window, cx));
            app.eager_hash_mb = 128;
            app.save_workspace_config(cx);

            let cfg = app.workspace.as_ref().unwrap().config();
            assert_eq!(cfg.ignore_patterns, vec!["*.tmp", "cache"]);
            assert_eq!(cfg.eager_hash_max_bytes, 128 * 1024 * 1024);
        });
    });
}

#[gpui_kit::test]
fn confirm_modal_handles_enter_key(cx: &mut TestAppContext) {
    use gpui_kit::{AppContext as _, VisualTestContext};

    let dir = tempdir().unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });

    let app_cell = std::rc::Rc::new(std::cell::RefCell::new(None));
    let app_cell_init = app_cell.clone();
    let dir_path = dir.path().to_path_buf();
    let window = cx.add_window(move |window, cx| {
        let view = cx.new(|cx| TaggyApp::new(Some(dir_path.clone()), window, cx));
        *app_cell_init.borrow_mut() = Some(view.clone());
        gpui_kit::base::Root::new(view, window, cx)
    });
    let app = app_cell.borrow().clone().unwrap();
    let mut vcx = VisualTestContext::from_window(window.into(), cx);

    let tid = vcx.update(|window, cx| {
        let tid = app.update(cx, |app, cx| {
            app.init_current_dir(cx);
            let tid = app
                .workspace
                .as_mut()
                .unwrap()
                .ensure_tag_path("TempTag")
                .unwrap();
            app.refresh_all(cx);
            app.open_modal(
                crate::model::ModalKind::Confirm {
                    title: "Delete".into(),
                    detail: "Delete tag?".into(),
                    confirm_label: "Delete".into(),
                    action: crate::model::ConfirmAction::DeleteTagSubtree(tid),
                },
                "",
                window,
                cx,
            );
            tid
        });
        window.draw(cx).clear(cx);
        tid
    });

    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    vcx.read(|cx| {
        let app = app.read(cx);
        assert_eq!(app.modal, crate::model::ModalKind::None);
        assert!(!app.tags.iter().any(|t| t.id == tid));
    });
}

#[gpui_kit::test]
fn lightbox_loads_text_preview_when_inspector_closed(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("readme.txt"), b"hello lightbox").unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, vcx) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));

    vcx.update(|_, cx| {
        app.update(cx, |app, cx| {
            app.init_current_dir(cx);
            app.refresh_all(cx);
            app.preview.open = false;
            app.select_row(0, false, false, cx);
            app.open_lightbox(cx);
        });
    });
    vcx.executor().advance_clock(crate::state::PREVIEW_DEBOUNCE);
    vcx.run_until_parked();
    vcx.read(|cx| {
        let app = app.read(cx);
        assert!(app.lightbox.open);
        assert_eq!(app.preview.rel_path.as_deref(), Some("readme.txt"));
        match &app.preview.data {
            Some(crate::preview::PreviewData::Text { snippet, .. }) => {
                assert!(snippet.contains("hello lightbox"));
            }
            other => panic!("expected Text preview data, got {other:?}"),
        }
    });
}

#[gpui_kit::test]
fn filter_change_refreshes_preview_for_subfolder_image(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let root_img = dir.path().join("cover.png");
    let sub_dir = dir.path().join("Renders");
    std::fs::create_dir_all(&sub_dir).unwrap();
    let sub_img = sub_dir.join("material_swatch.png");
    image::RgbImage::new(32, 32).save(&root_img).unwrap();
    image::RgbImage::new(48, 24).save(&sub_img).unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, vcx) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));

    vcx.update(|_, cx| {
        app.update(cx, |app, cx| {
            app.init_current_dir(cx);
            let ws = app.workspace.as_mut().unwrap();
            let visual = ws.ensure_tag_path("Visual").unwrap();
            ws.tag_paths_multi(
                &[
                    ("cover.png", taggy_core::EntryKind::File),
                    ("Renders/material_swatch.png", taggy_core::EntryKind::File),
                ],
                &[visual],
            )
            .unwrap();
            app.refresh_all(cx);
            app.preview.open = true;
            // Focus index 1 (root cover.png when browsing root alongside Renders folder).
            let cover_idx = app
                .items
                .iter()
                .position(|i| i.rel_path == "cover.png")
                .unwrap();
            app.select_row(cover_idx, false, false, cx);
        });
    });
    vcx.executor().advance_clock(crate::state::PREVIEW_DEBOUNCE);
    vcx.run_until_parked();
    vcx.read(|cx| {
        let app = app.read(cx);
        assert_eq!(app.preview.rel_path.as_deref(), Some("cover.png"));
        assert!(matches!(
            app.preview.data,
            Some(crate::preview::PreviewData::Image { .. })
        ));
    });

    // Apply Visual filter: focused index stays on slot 1, which is now Renders/material_swatch.png.
    vcx.update(|_, cx| {
        app.update(cx, |app, cx| {
            let visual = app.tags.iter().find(|t| t.name == "Visual").unwrap().id;
            app.set_tag_filter(visual, false, false, cx);
        });
    });
    vcx.executor().advance_clock(crate::state::PREVIEW_DEBOUNCE);
    vcx.run_until_parked();
    vcx.read(|cx| {
        let app = app.read(cx);
        let focused = app.focused_item().unwrap().rel_path.clone();
        assert_eq!(
            app.preview.rel_path.as_deref(),
            Some(focused.as_str()),
            "preview must sync immediately when filtering changes the item at focused_index"
        );
        assert!(
            matches!(
                app.preview.data,
                Some(crate::preview::PreviewData::Image { .. })
            ),
            "expected Image preview data after filter change, got {:?}",
            app.preview.data
        );
    });
}

#[gpui_kit::test]
fn hovering_tag_pill_and_expanded_divider_does_not_panic_prepaint(cx: &mut TestAppContext) {
    use gpui_kit::{
        AppContext as _, Context, IntoElement, Modifiers, ParentElement, Render, Styled,
        VisualTestContext, Window, div, point, px, rgb,
    };

    struct PillHarness;
    impl Render for PillHarness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .flex()
                .items_start()
                .justify_start()
                .w(px(200.0))
                .h(px(100.0))
                .child(
                    crate::views::components::tag_pill("test-pill", "sample", rgb(0x4a90e2).into())
                        .on_remove(|_, _, _| {}),
                )
        }
    }

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });

    // 1. Standalone TagPill with on_remove: hover on, hover frame, hover off, hover on again.
    let pill_window = cx.add_window(|window, cx| {
        let view = cx.new(|_| PillHarness);
        gpui_kit::base::Root::new(view, window, cx)
    });
    let mut pill_vcx = VisualTestContext::from_window(pill_window.into(), cx);
    pill_vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    for pos in [
        point(px(12.0), px(10.0)),
        point(px(180.0), px(80.0)),
        point(px(12.0), px(10.0)),
    ] {
        pill_vcx.simulate_mouse_move(pos, None, Modifiers::default());
        pill_vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        pill_vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
    }

    // 2. Real TaggyApp sidebar with an expanded divider: sweep pointer over the tag tree area.
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("sample.png"), b"img").unwrap();
    let app_cell = std::rc::Rc::new(std::cell::RefCell::new(None));
    let app_cell_init = app_cell.clone();
    let dir_path = dir.path().to_path_buf();
    let window = cx.add_window(move |window, cx| {
        let view = cx.new(|cx| TaggyApp::new(Some(dir_path.clone()), window, cx));
        *app_cell_init.borrow_mut() = Some(view.clone());
        gpui_kit::base::Root::new(view, window, cx)
    });
    let app = app_cell.borrow().clone().unwrap();
    let mut vcx = VisualTestContext::from_window(window.into(), cx);

    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.init_current_dir(cx);
            let ws = app.workspace.as_mut().unwrap();
            ws.create_divider(None, "Section").unwrap();
            ws.ensure_tag_path("alpha").unwrap();
            app.refresh_all(cx);
        });
        window.draw(cx).clear(cx);
    });

    // Sweep over the sidebar tag list rows to trigger group_hover on the expanded divider caret.
    for y in (100..360).step_by(12) {
        vcx.simulate_mouse_move(point(px(48.0), px(y as f32)), None, Modifiers::default());
        vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
    }
}

#[gpui_kit::test]
fn thumbnail_cache_validates_meta_invalidates_and_tracks_renamed_content(cx: &mut TestAppContext) {
    use crate::state::CachedThumb;

    // 1. Unit check on PreviewState::get_thumb / invalidate_path / invalidate_all_thumbs.
    let mut ps = crate::state::PreviewState::default();
    let p_old = std::path::PathBuf::from("old_thumb.png");
    ps.thumb_paths.insert(
        "2.png".into(),
        CachedThumb {
            path: p_old.clone(),
            size: 100,
            mtime_ms: 1000,
        },
    );
    assert_eq!(ps.get_thumb("2.png", Some(100), Some(1000)), Some(p_old));
    assert_eq!(ps.get_thumb("2.png", Some(200), Some(1000)), None);
    assert_eq!(ps.get_thumb("2.png", Some(100), Some(2000)), None);

    ps.invalidate_path("2.png");
    assert_eq!(ps.get_thumb("2.png", Some(100), Some(1000)), None);

    // 2. End-to-end: delete 2.png, rename 3.png -> 2.png, ensure reconcile_now invalidates stale
    //    cache and request_thumbnails_for_slice generates/reuses content-addressed thumbnail for 3.
    let dir = tempdir().unwrap();
    let img2 = dir.path().join("2.png");
    let img3 = dir.path().join("3.png");
    let mut rgb2 = image::RgbImage::new(8, 8);
    for px in rgb2.pixels_mut() {
        *px = image::Rgb([255, 0, 0]);
    }
    rgb2.save(&img2).unwrap();

    let mut rgb3 = image::RgbImage::new(16, 12);
    for (x, y, px) in rgb3.enumerate_pixels_mut() {
        *px = image::Rgb([0, (x * 10) as u8, (y * 15) as u8]);
    }
    rgb3.save(&img3).unwrap();

    let qh3 = taggy_core::compute_quick_hash(&img3).unwrap();

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        let ws = app.workspace.as_mut().unwrap();
        let t2 = ws.ensure_tag_path("two").unwrap();
        let t3 = ws.ensure_tag_path("three").unwrap();
        ws.tag_path("2.png", taggy_core::EntryKind::File, t2)
            .unwrap();
        ws.tag_path("3.png", taggy_core::EntryKind::File, t3)
            .unwrap();
        ws.reconcile().unwrap();
        app.refresh_all(cx);
        app.preview.thumb_paths.insert(
            "2.png".into(),
            CachedThumb {
                path: std::path::PathBuf::from("stale_old_2.png"),
                size: 1,
                mtime_ms: 1,
            },
        );
    });

    // Replace 2.png with renamed 3.png.
    std::fs::remove_file(&img2).unwrap();
    std::fs::rename(&img3, &img2).unwrap();

    app.update(cx, |app, cx| {
        app.reconcile_now(cx);
    });
    cx.run_until_parked();

    app.update(cx, |app, cx| {
        assert!(app.preview.get_thumb("2.png", None, None).is_none());
        let len = app.items.len();
        assert_eq!(len, 2);
        app.request_thumbnails_for_slice(0..len, cx);
    });
    cx.run_until_parked();

    app.update(cx, |app, _| {
        let present = app
            .items
            .iter()
            .find(|i| i.rel_path == "2.png" && i.status == taggy_core::EntryStatus::Present)
            .expect("present 2.png (renamed from 3.png)");
        let missing = app
            .items
            .iter()
            .find(|i| i.rel_path == "2.png" && i.status == taggy_core::EntryStatus::Missing)
            .expect("missing 2.png (original 2.png)");
        let ws = app.workspace.as_ref().unwrap();
        let t3 = ws.resolve_tag_path("three").unwrap().unwrap();
        let t2 = ws.resolve_tag_path("two").unwrap().unwrap();
        assert_eq!(present.explicit_tags, vec![t3]);
        assert_eq!(missing.explicit_tags, vec![t2]);
        let expected_thumb3 =
            taggy_core::workspace_fs::thumbs_dir(ws.root()).join(format!("th_{qh3}.png"));
        assert_eq!(
            app.preview
                .get_thumb("2.png", present.size, present.mtime_ms),
            Some(expected_thumb3.clone())
        );
        assert!(expected_thumb3.is_file());
    });
}

#[test]
fn lru_thumb_cache_preserves_recently_accessed_past_1500_and_caps_failed_thumbs() {
    use crate::state::{CachedThumb, MAX_FAILED_THUMBS, MAX_THUMB_CACHE, PreviewState};
    use std::path::PathBuf;

    let mut ps = PreviewState::default();
    for i in 0..MAX_THUMB_CACHE {
        ps.thumb_paths.insert(
            format!("img_{i:04}.png"),
            CachedThumb {
                path: PathBuf::from(format!("t_{i:04}.png")),
                size: 100,
                mtime_ms: 1000,
            },
        );
    }
    assert_eq!(ps.thumb_paths.len(), MAX_THUMB_CACHE);

    // Touch early visible entries so they become MRU.
    assert_eq!(
        ps.get_thumb("img_0000.png", Some(100), Some(1000)),
        Some(PathBuf::from("t_0000.png"))
    );
    assert_eq!(
        ps.get_thumb("img_0001.png", Some(100), Some(1000)),
        Some(PathBuf::from("t_0001.png"))
    );

    // Insert 50 more entries past capacity: size stays bounded at MAX_THUMB_CACHE,
    // touched visible entries survive, and untouched oldest entries are evicted.
    for i in MAX_THUMB_CACHE..(MAX_THUMB_CACHE + 50) {
        ps.thumb_paths.insert(
            format!("img_{i:04}.png"),
            CachedThumb {
                path: PathBuf::from(format!("t_{i:04}.png")),
                size: 100,
                mtime_ms: 1000,
            },
        );
    }
    assert_eq!(ps.thumb_paths.len(), MAX_THUMB_CACHE);
    assert!(
        ps.get_thumb("img_0000.png", Some(100), Some(1000))
            .is_some()
    );
    assert!(
        ps.get_thumb("img_0001.png", Some(100), Some(1000))
            .is_some()
    );
    assert!(
        ps.get_thumb("img_0002.png", Some(100), Some(1000))
            .is_none()
    );
    assert!(
        ps.get_thumb(
            &format!("img_{:04}.png", MAX_THUMB_CACHE + 49),
            Some(100),
            Some(1000)
        )
        .is_some()
    );

    // failed_thumbs is bounded to MAX_FAILED_THUMBS so oldest transient failures can retry.
    for i in 0..(MAX_FAILED_THUMBS + 25) {
        ps.failed_thumbs.insert(format!("bad_{i:04}.png"));
    }
    assert_eq!(ps.failed_thumbs.len(), MAX_FAILED_THUMBS);
    assert!(!ps.failed_thumbs.contains(&"bad_0000.png".to_string()));
    assert!(
        ps.failed_thumbs
            .contains(&format!("bad_{:04}.png", MAX_FAILED_THUMBS + 24))
    );
}

#[gpui_kit::test]
fn thumbnail_pool_bounds_concurrency_and_drops_stale_off_viewport_jobs(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    for i in 0..10 {
        let mut rgb = image::RgbImage::new(8, 8);
        for px in rgb.pixels_mut() {
            *px = image::Rgb([(i * 20) as u8, 50, 120]);
        }
        rgb.save(dir.path().join(format!("pic_{i:02}.png")))
            .unwrap();
    }

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        app.refresh_all(cx);
        assert_eq!(app.items.len(), 10);
        assert_eq!(app.sort_order, taggy_core::SortOrder::NameAsc);
        // Restrict pool to 2 workers to make queueing deterministic.
        app.preview.max_thumb_workers = 2;

        // Request initial slice 0..6: 2 workers start immediately, 4 remain queued.
        app.request_thumbnails_for_slice(0..6, cx);
        assert_eq!(app.preview.active_thumb_workers, 2);
        assert_eq!(app.preview.queued_thumb_rels().len(), 4);

        // Immediately jump viewport to 6..10 before workers finish:
        // stale queued jobs from 0..6 must be dropped and replaced by 6..10.
        app.request_thumbnails_for_slice(6..10, cx);
        assert!(app.preview.active_thumb_workers <= 2);
        let queued = app.preview.queued_thumb_rels();
        assert!(
            queued.iter().all(|r| r.as_str() >= "pic_06.png"),
            "stale off-viewport jobs should be dropped, got {queued:?}"
        );
        assert_eq!(queued.len(), 4);
    });

    cx.run_until_parked();

    app.update(cx, |app, _| {
        assert_eq!(app.preview.active_thumb_workers, 0);
        assert!(app.preview.queued_thumb_rels().is_empty());
        // All newer viewport items 6..10 must have generated thumbnails.
        for i in 6..10 {
            let rel = format!("pic_{i:02}.png");
            let item = app
                .items
                .iter()
                .find(|it| it.rel_path == rel)
                .unwrap()
                .clone();
            assert!(
                app.preview
                    .get_thumb(&rel, item.size, item.mtime_ms)
                    .is_some(),
                "expected thumb for prioritized viewport item {rel}"
            );
        }
    });
}

#[gpui_kit::test]
fn refresh_preview_uses_ram_media_meta_cache_first_and_debounces_rapid_navigation(
    cx: &mut TestAppContext,
) {
    use crate::preview::{PreviewData, fnv1a_64};
    use taggy_core::{MediaMeta, workspace_fs::thumbs_dir};

    let dir = tempdir().unwrap();
    let video_rel = "clip.mp4";
    let video_path = dir.path().join(video_rel);
    std::fs::write(&video_path, b"dummy-video-bytes").unwrap();
    std::fs::write(dir.path().join("first.txt"), b"first text").unwrap();
    std::fs::write(dir.path().join("second.txt"), b"second text").unwrap();

    let fs_meta = std::fs::symlink_metadata(&video_path).unwrap();
    let mtime = fs_meta
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let ram_meta = MediaMeta {
        size: fs_meta.len(),
        mtime_ms: mtime,
        width: Some(1920),
        height: Some(1080),
        duration_ms: Some(45_000),
    };
    let key = format!("vpv_{}_{}_{}", fnv1a_64(video_rel), fs_meta.len(), mtime);
    let td = thumbs_dir(dir.path());
    std::fs::create_dir_all(&td).unwrap();
    let cached_poster = td.join(format!("{key}.jpg"));
    std::fs::write(&cached_poster, b"poster").unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, vcx) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));

    vcx.update(|_, cx| {
        app.update(cx, |app, cx| {
            app.init_current_dir(cx);
            app.refresh_all(cx);
            app.preview.open = true;

            // Populate RAM media_meta_cache ONLY (SQLite has no row for clip.mp4).
            app.index
                .upsert_media_meta_entry(video_rel.to_string(), ram_meta);
            assert!(
                app.workspace
                    .as_ref()
                    .unwrap()
                    .get_media_meta(video_rel)
                    .unwrap()
                    .is_none()
            );

            // Rapidly arrow across first.txt -> second.txt -> clip.mp4 within debounce window.
            let idx_first = app
                .items
                .iter()
                .position(|i| i.rel_path == "first.txt")
                .unwrap();
            let idx_second = app
                .items
                .iter()
                .position(|i| i.rel_path == "second.txt")
                .unwrap();
            let idx_clip = app
                .items
                .iter()
                .position(|i| i.rel_path == video_rel)
                .unwrap();

            app.select_row(idx_first, false, false, cx);
            app.select_row(idx_second, false, false, cx);
            app.select_row(idx_clip, false, false, cx);
            assert!(app.preview.data.is_none());
        });
    });

    // Before debounce elapses, preview is still pending (rapid navigation debounced).
    vcx.run_until_parked();
    vcx.read(|cx| {
        let app = app.read(cx);
        assert_eq!(app.preview.rel_path.as_deref(), Some(video_rel));
        assert!(app.preview.data.is_none());
    });

    // After debounce elapses, only the final focused item loads and uses RAM MediaMeta.
    vcx.executor().advance_clock(crate::state::PREVIEW_DEBOUNCE);
    vcx.run_until_parked();
    vcx.read(|cx| {
        let app = app.read(cx);
        assert_eq!(app.preview.rel_path.as_deref(), Some(video_rel));
        match &app.preview.data {
            Some(PreviewData::Video {
                poster,
                duration_secs,
                dimensions,
                ..
            }) => {
                let expected_poster =
                    thumbs_dir(app.workspace.as_ref().unwrap().root()).join(format!("{key}.jpg"));
                assert_eq!(poster.as_deref(), Some(expected_poster.as_path()));
                assert_eq!(*duration_secs, Some(45.0));
                assert_eq!(*dimensions, Some((1920, 1080)));
            }
            other => panic!("expected Video preview from RAM media_meta_cache, got {other:?}"),
        }
    });
}

#[gpui_kit::test]
fn set_active_dir_is_idempotent_and_explicit_none_resets_to_root(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let sub = dir.path().join("vocals");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("lead.wav"), b"l").unwrap();

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
        app.set_active_dir(Some("vocals".into()), cx);
        assert_eq!(app.active_dir.as_deref(), Some("vocals"));

        // M8: Clicking an already-active folder stays in that folder instead of jumping to root.
        app.set_active_dir(Some("vocals".into()), cx);
        assert_eq!(app.active_dir.as_deref(), Some("vocals"));

        // Explicit root reset still returns to workspace root.
        app.set_active_dir(None, cx);
        assert_eq!(app.active_dir, None);
    });
}

#[gpui_kit::test]
fn move_modal_cursor_scrolls_modal_list_into_view_and_wraps(cx: &mut TestAppContext) {
    use crate::model::{LauncherMode, ModalKind};

    let dir = tempdir().unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, vcx) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));

    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.init_current_dir(cx);
            app.open_modal(ModalKind::Launcher(LauncherMode::Commands), "", window, cx);
        });
        // Render one frame so GPUI lays out `cmd-list` and computes `modal_scroll` bounds/max_offset.
        window.draw(cx).clear(cx);
    });

    vcx.update(|_, cx| {
        app.update(cx, |app, cx| {
            let count = app.modal_item_count(cx);
            assert!(
                count > 12,
                "expected >12 commands to overflow 300px viewport, got {count}"
            );
            assert_eq!(f32::from(app.modal_scroll.offset().y), 0.0);

            // Moving cursor to the last visible command (past 300px / 28px ≈ 10 rows) must scroll down.
            for _ in 0..(count - 1) {
                app.move_modal_cursor(1, cx);
            }
            assert_eq!(app.modal_cursor, count - 1);
            let scrolled_y = f32::from(app.modal_scroll.offset().y);
            assert!(
                scrolled_y < 0.0,
                "expected modal_scroll to scroll down for cursor {}, got offset y={scrolled_y}",
                count - 1
            );

            // Wrapping back to top (cursor 0) must scroll back to y == 0.
            app.move_modal_cursor(1, cx);
            assert_eq!(app.modal_cursor, 0);
            assert_eq!(f32::from(app.modal_scroll.offset().y), 0.0);
        });
    });
}

#[gpui_kit::test]
fn reconcile_now_preserves_unchanged_caches_and_invalidates_only_changed(cx: &mut TestAppContext) {
    use crate::state::CachedThumb;

    let dir = tempdir().unwrap();
    let keep = dir.path().join("keep.png");
    let changed = dir.path().join("changed.png");
    let removed = dir.path().join("removed.png");
    image::RgbImage::new(8, 8).save(&keep).unwrap();
    image::RgbImage::new(8, 8).save(&changed).unwrap();
    image::RgbImage::new(8, 8).save(&removed).unwrap();

    let stat_of = |p: &std::path::Path| -> (u64, i64) {
        let m = std::fs::symlink_metadata(p).unwrap();
        let mt = m
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        (m.len(), mt)
    };
    let (keep_sz, keep_mt) = stat_of(&keep);

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.init_current_dir(cx);
    });
    cx.run_until_parked();

    app.update(cx, |app, _| {
        app.index
            .meta_cache
            .insert("keep.png".into(), (keep_sz, keep_mt));
        app.index.meta_cache.insert("changed.png".into(), (1, 1));
        app.index.meta_cache.insert("removed.png".into(), (1, 1));

        app.preview.thumb_paths.insert(
            "keep.png".into(),
            CachedThumb {
                path: std::path::PathBuf::from("keep_thumb.png"),
                size: keep_sz,
                mtime_ms: keep_mt,
            },
        );
        app.preview.thumb_paths.insert(
            "changed.png".into(),
            CachedThumb {
                path: std::path::PathBuf::from("changed_thumb.png"),
                size: 1,
                mtime_ms: 1,
            },
        );
        app.preview.thumb_paths.insert(
            "removed.png".into(),
            CachedThumb {
                path: std::path::PathBuf::from("removed_thumb.png"),
                size: 1,
                mtime_ms: 1,
            },
        );
    });

    std::fs::remove_file(&removed).unwrap();

    app.update(cx, |app, cx| {
        app.reconcile_now(cx);
    });
    cx.run_until_parked();

    app.update(cx, |app, _| {
        // M10: Unchanged file stays warm in both meta_cache and thumb_paths.
        assert_eq!(
            app.index.meta_cache.get("keep.png"),
            Some(&(keep_sz, keep_mt))
        );
        assert_eq!(
            app.preview
                .get_thumb("keep.png", Some(keep_sz), Some(keep_mt)),
            Some(std::path::PathBuf::from("keep_thumb.png"))
        );
        // Changed and deleted entries are invalidated.
        assert!(!app.index.meta_cache.contains_key("changed.png"));
        assert!(!app.index.meta_cache.contains_key("removed.png"));
        assert!(app.preview.get_thumb("changed.png", None, None).is_none());
        assert!(app.preview.get_thumb("removed.png", None, None).is_none());
    });
}

#[gpui_kit::test]
fn undoable_mutations_emit_undo_flash_and_error_flash_lasts_8s(cx: &mut TestAppContext) {
    use crate::model::FlashSeverity;
    use crate::state::{FLASH_ERROR_DURATION, FLASH_INFO_DURATION};
    use taggy_core::{DeleteTagMode, EntryKind};

    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.wav"), b"a").unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, vcx) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));

    vcx.update(|_, cx| {
        app.update(cx, |app, cx| {
            app.init_current_dir(cx);
            let ws = app.workspace.as_mut().unwrap();
            let parent = ws.ensure_tag_path("audio").unwrap();
            let child = ws.ensure_tag_path("audio/kick").unwrap();
            let other = ws.ensure_tag_path("other").unwrap();
            app.refresh_all(cx);

            // tag_dragged_items -> undoable flash
            app.tag_dragged_items(&[(None, "a.wav".into(), EntryKind::File)], child, cx);
            assert!(app.status_flash.as_ref().is_some_and(|f| f.can_undo));

            let eid = app
                .items
                .iter()
                .find(|i| i.rel_path == "a.wav")
                .unwrap()
                .entry_id
                .unwrap();

            // promote_entry_tag -> undoable flash
            app.promote_entry_tag(eid, child, cx);
            assert!(app.status_flash.as_ref().is_some_and(|f| f.can_undo));

            // untag_entry -> undoable flash
            app.untag_entry(eid, parent, cx);
            assert!(app.status_flash.as_ref().is_some_and(|f| f.can_undo));

            // rename_tag -> undoable flash
            app.rename_tag(other, "renamed", cx);
            assert!(app.status_flash.as_ref().is_some_and(|f| f.can_undo));

            // recolor_tag -> undoable flash
            app.recolor_tag(other, Some("#ff0000".into()), cx);
            assert!(app.status_flash.as_ref().is_some_and(|f| f.can_undo));

            // create_divider -> undoable flash
            let div_id = app.create_divider(None, None, cx).unwrap();
            assert!(app.status_flash.as_ref().is_some_and(|f| f.can_undo));

            // move_tag -> undoable flash
            app.move_tag(other, Some(parent), cx);
            assert!(app.status_flash.as_ref().is_some_and(|f| f.can_undo));

            // reorder_tag -> undoable flash
            app.reorder_tag(div_id, None, Some(parent), None, cx);
            assert!(app.status_flash.as_ref().is_some_and(|f| f.can_undo));

            // delete_tag -> undoable flash
            app.delete_tag(other, DeleteTagMode::PromoteChildren, cx);
            assert!(app.status_flash.as_ref().is_some_and(|f| f.can_undo));

            // Error flash lasts 8s (survives 3.5s info timeout, clears at 8s).
            app.set_flash(FlashSeverity::Error, "critical failure", cx);
        });
    });

    vcx.executor().advance_clock(FLASH_INFO_DURATION);
    vcx.run_until_parked();
    vcx.read(|cx| {
        let flash = app.read(cx).status_flash.as_ref();
        assert!(
            flash.is_some_and(|f| f.severity == FlashSeverity::Error),
            "Error flash must still be visible after 3.5s"
        );
    });

    vcx.executor()
        .advance_clock(FLASH_ERROR_DURATION - FLASH_INFO_DURATION);
    vcx.run_until_parked();
    vcx.read(|cx| {
        assert!(
            app.read(cx).status_flash.is_none(),
            "Error flash must clear after 8s"
        );
    });
}

fn setup_with_runtime(
    cx: &mut TestAppContext,
    initial: Option<std::path::PathBuf>,
    runtime: crate::state::AppRuntimeConfig,
) -> Entity<TaggyApp> {
    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (entity, _) =
        cx.add_window_view(|window, cx| TaggyApp::new_with_runtime(initial, runtime, window, cx));
    entity
}

#[gpui_kit::test]
fn async_pipeline_open_scan_browse_watch_patch_and_reconcile(cx: &mut TestAppContext) {
    use crate::state::AppRuntimeConfig;
    use taggy_core::{EntryKind, EntryStatus, MediaMeta, WatchEvent, Workspace};

    let dir = tempdir().unwrap();
    let live_img = dir.path().join("a.png");
    image::RgbImage::new(16, 12).save(&live_img).unwrap();
    let root = {
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let tag = ws.ensure_tag_path("shots").unwrap();
        ws.tag_path("a.png", EntryKind::File, tag).unwrap();
        ws.reconcile().unwrap();
        // Seed one live media_meta row and one orphan row that scan must prune (H2).
        let live_meta = MediaMeta {
            size: std::fs::symlink_metadata(&live_img).unwrap().len(),
            mtime_ms: 1000,
            width: Some(16),
            height: Some(12),
            duration_ms: None,
        };
        let orphan_meta = MediaMeta {
            size: 123,
            mtime_ms: 999,
            width: Some(10),
            height: Some(10),
            duration_ms: None,
        };
        ws.upsert_media_meta(&[
            ("a.png".to_string(), live_meta),
            ("ghost.png".to_string(), orphan_meta),
        ])
        .unwrap();
        ws.root().to_path_buf()
    };

    // Exercise the full production async pipeline (async open, async browse, async probe)
    // with an injected deterministic WatchEvent channel.
    let runtime = AppRuntimeConfig {
        enable_watcher: false,
        auto_open_recent: false,
        persist_user_config: false,
        ..AppRuntimeConfig::production()
    };
    let app = setup_with_runtime(cx, None, runtime);

    // Async open starts in progress and completes once background executor drains.
    app.update(cx, |app, cx| {
        app.open_workspace_path(&root, cx);
        assert!(app.opening_workspace);
        assert!(app.workspace.is_none());
    });

    cx.run_until_parked();

    // After draining: workspace opened, background read_dir_raw populated items,
    // background scan populated index, and orphan media_meta was pruned while live row stayed.
    let (tx, rx) = async_channel::unbounded::<WatchEvent>();
    app.update(cx, |app, cx| {
        assert!(!app.opening_workspace);
        assert!(app.workspace.is_some());
        assert_eq!(app.items.len(), 1);
        assert_eq!(app.items[0].rel_path, "a.png");
        assert_eq!(app.index.items().len(), 1);
        let ws = app.workspace.as_ref().unwrap();
        assert!(ws.get_media_meta("a.png").unwrap().is_some());
        assert!(ws.get_media_meta("ghost.png").unwrap().is_none());
        app.attach_watch_channel(rx, cx);
    });

    // Simulate external rename on disk and emit WatchEvent::FsChanged through watcher pipeline.
    let renamed_img = root.join("renamed.png");
    std::fs::rename(root.join("a.png"), &renamed_img).unwrap();
    tx.send_blocking(WatchEvent::FsChanged(vec![
        root.join("a.png"),
        renamed_img.clone(),
    ]))
    .unwrap();
    drop(tx);

    cx.run_until_parked();

    app.read_with(cx, |app, _| {
        assert_eq!(app.items.len(), 1);
        assert_eq!(app.items[0].rel_path, "renamed.png");
        assert_eq!(app.items[0].status, EntryStatus::Present);
        assert!(
            !app.items[0].explicit_tags.is_empty(),
            "tags must follow externally renamed file via async watcher -> verify -> scan -> reconcile"
        );
        assert_eq!(app.missing_count, 0);
    });
}

#[gpui_kit::test]
fn async_open_surfaces_workspace_lock_error_and_recovers_after_unlock(cx: &mut TestAppContext) {
    use crate::model::FlashSeverity;
    use crate::state::AppRuntimeConfig;
    use taggy_core::Workspace;

    let dir = tempdir().unwrap();
    let held_ws = Workspace::init_and_open(dir.path()).unwrap();
    let root = held_ws.root().to_path_buf();

    let runtime = AppRuntimeConfig {
        enable_watcher: false,
        auto_open_recent: false,
        persist_user_config: false,
        ..AppRuntimeConfig::production()
    };
    let app = setup_with_runtime(cx, Some(root.clone()), runtime);
    cx.run_until_parked();

    // While another instance holds `.taggy/local/workspace.lock`, async open refuses with clear Error toast.
    app.read_with(cx, |app, _| {
        assert!(app.workspace.is_none());
        assert!(!app.opening_workspace);
        let flash = app
            .status_flash
            .as_ref()
            .expect("expected lock refusal error toast");
        assert_eq!(flash.severity, FlashSeverity::Error);
        assert!(
            flash
                .message
                .contains("already open in another Taggy instance"),
            "unexpected lock error message: {}",
            flash.message
        );
        assert!(
            !flash.message.contains(r"\\?\"),
            "lock error message must not leak verbatim Windows prefix: {}",
            flash.message
        );
    });

    // Once the other instance closes, opening the workspace succeeds asynchronously.
    drop(held_ws);
    app.update(cx, |app, cx| {
        app.open_workspace_path(&root, cx);
    });
    cx.run_until_parked();

    app.read_with(cx, |app, _| {
        assert!(app.workspace.is_some());
        assert!(!app.opening_workspace);
    });
}

#[gpui_kit::test]
fn watcher_rescan_needed_recovers_managed_state_and_throttles_bursts(cx: &mut TestAppContext) {
    use crate::state::AppRuntimeConfig;
    use taggy_core::{EntryKind, WatchEvent, Workspace};

    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("track.wav"), b"audio").unwrap();
    let root = {
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let tag = ws.ensure_tag_path("drums").unwrap();
        ws.tag_path("track.wav", EntryKind::File, tag).unwrap();
        ws.reconcile().unwrap();
        ws.root().to_path_buf()
    };

    let runtime = AppRuntimeConfig {
        enable_watcher: false,
        auto_open_recent: false,
        persist_user_config: false,
        ..AppRuntimeConfig::production()
    };
    let app = setup_with_runtime(cx, Some(root.clone()), runtime);
    cx.run_until_parked();

    let (tx, rx) = async_channel::unbounded::<WatchEvent>();
    app.update(cx, |app, cx| {
        assert_eq!(app.missing_count, 0);
        app.attach_watch_channel(rx, cx);
    });

    // Remove tagged file externally and emit watcher overflow RescanNeeded.
    std::fs::remove_file(root.join("track.wav")).unwrap();
    tx.send_blocking(WatchEvent::RescanNeeded {
        reason: "watcher queue overflow".to_string(),
    })
    .unwrap();
    cx.run_until_parked();

    app.read_with(cx, |app, _| {
        assert_eq!(
            app.missing_count, 1,
            "RescanNeeded must reconcile deleted managed file to Missing"
        );
    });

    // A second immediate RescanNeeded within the 4s cooldown must be throttled without re-spawning scan.
    let epoch_before = app.read_with(cx, |app, _| app.items.len());
    tx.send_blocking(WatchEvent::RescanNeeded {
        reason: "burst overflow".to_string(),
    })
    .unwrap();
    drop(tx);
    cx.run_until_parked();

    app.read_with(cx, |app, _| {
        assert_eq!(app.missing_count, 1);
        assert_eq!(app.items.len(), epoch_before);
    });
}

#[gpui_kit::test]
fn save_workspace_config_ignore_change_rescans_and_hides_ignored_files(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("keep.txt"), b"keep").unwrap();
    std::fs::write(dir.path().join("scratch.tmp"), b"tmp").unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, vcx) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));

    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.init_current_dir(cx);
            assert_eq!(app.items.len(), 2);
            app.ignore_patterns_input
                .update(cx, |s, cx| s.set_value("*.tmp", window, cx));
            app.save_workspace_config(cx);
            let flash = app.status_flash.as_ref().expect("expected config flash");
            assert!(
                flash.message.contains("rescanning"),
                "expected rescan notice, got: {}",
                flash.message
            );
        });
    });
    vcx.run_until_parked();

    vcx.read(|cx| {
        let app = app.read(cx);
        let item_paths: Vec<&str> = app.items.iter().map(|i| i.rel_path.as_str()).collect();
        assert_eq!(item_paths, vec!["keep.txt"]);
        let indexed_paths: Vec<&str> = app
            .index
            .items()
            .iter()
            .map(|i| i.rel_path.as_str())
            .collect();
        assert_eq!(indexed_paths, vec!["keep.txt"]);
    });
}

#[gpui_kit::test]
fn runtime_config_defaults_and_watcher_start_failure_surfaces_warning(cx: &mut TestAppContext) {
    use crate::model::FlashSeverity;
    use crate::state::AppRuntimeConfig;
    use taggy_core::Workspace;

    let prod = AppRuntimeConfig::production();
    assert!(prod.async_open);
    assert!(prod.async_browse);
    assert!(prod.enable_watcher);
    assert!(prod.auto_open_recent);
    assert!(prod.persist_user_config);
    assert_eq!(prod.sync_probe_threshold, 0);

    let test_cfg = AppRuntimeConfig::sync_for_tests();
    assert!(!test_cfg.async_open);
    assert!(!test_cfg.async_browse);
    assert!(!test_cfg.enable_watcher);
    assert!(!test_cfg.auto_open_recent);
    assert!(!test_cfg.persist_user_config);
    assert_eq!(test_cfg.sync_probe_threshold, 64);

    // Verify watcher startup failure surfaces a clear Warning toast instead of failing silently.
    let dir = tempdir().unwrap();
    let root = {
        let ws = Workspace::init_and_open(dir.path()).unwrap();
        ws.root().to_path_buf()
    };
    let app = setup_with_runtime(
        cx,
        Some(root.clone()),
        AppRuntimeConfig {
            enable_watcher: false,
            auto_open_recent: false,
            persist_user_config: false,
            ..AppRuntimeConfig::production()
        },
    );
    cx.run_until_parked();

    // Inject a missing path by removing the workspace directory? No, Workspace holds a lock on
    // Windows, so test `surface_watcher_unavailable` via `handle_watcher_start_error` directly.
    app.update(cx, |app, cx| {
        app.surface_watcher_start_error("inotify instance limit reached", cx);
        let flash = app
            .status_flash
            .as_ref()
            .expect("expected watcher warning toast");
        assert_eq!(flash.severity, FlashSeverity::Warn);
        assert!(flash.message.contains("File watcher unavailable"));
        assert!(flash.message.contains("inotify instance limit reached"));
    });
}

#[test]
fn wp2_header_sort_toggles_cover_all_six_orders() {
    use crate::views::file_list::list::{toggle_modified_sort, toggle_name_sort, toggle_size_sort};
    use taggy_core::SortOrder;

    assert_eq!(toggle_name_sort(SortOrder::NameAsc), SortOrder::NameDesc);
    assert_eq!(toggle_name_sort(SortOrder::NameDesc), SortOrder::NameAsc);
    assert_eq!(toggle_name_sort(SortOrder::SizeDesc), SortOrder::NameAsc);

    assert_eq!(toggle_size_sort(SortOrder::NameAsc), SortOrder::SizeDesc);
    assert_eq!(toggle_size_sort(SortOrder::SizeDesc), SortOrder::SizeAsc);
    assert_eq!(toggle_size_sort(SortOrder::SizeAsc), SortOrder::SizeDesc);

    assert_eq!(
        toggle_modified_sort(SortOrder::NameAsc),
        SortOrder::ModifiedDesc
    );
    assert_eq!(
        toggle_modified_sort(SortOrder::ModifiedDesc),
        SortOrder::ModifiedAsc
    );
    assert_eq!(
        toggle_modified_sort(SortOrder::ModifiedAsc),
        SortOrder::ModifiedDesc
    );
}

#[gpui_kit::test]
fn wp2_ui_prefs_sort_order_round_trip(cx: &mut TestAppContext) {
    use taggy_core::SortOrder;

    let app = setup(cx, None);
    let cases = [
        (SortOrder::NameAsc, "name"),
        (SortOrder::NameDesc, "name_desc"),
        (SortOrder::SizeAsc, "size_asc"),
        (SortOrder::SizeDesc, "size"),
        (SortOrder::ModifiedAsc, "modified_asc"),
        (SortOrder::ModifiedDesc, "date"),
    ];
    app.update(cx, |app, cx| {
        for (order, expected) in cases {
            app.set_sort_order(order, cx);
            assert_eq!(app.ui_prefs.sort_order, expected);
        }
    });
}

#[test]
fn wp3_lightbox_header_meta_formatting() {
    use crate::views::lightbox::format_lightbox_header_meta;

    assert_eq!(
        format_lightbox_header_meta(true, false, Some((1920, 1080)), None, None),
        Some("1920 × 1080".to_string())
    );
    assert_eq!(
        format_lightbox_header_meta(true, false, None, None, None),
        None
    );
    assert_eq!(
        format_lightbox_header_meta(true, false, Some((0, 0)), None, None),
        None
    );
    assert_eq!(
        format_lightbox_header_meta(false, true, None, Some((0, 720)), None),
        None
    );
    assert_eq!(
        format_lightbox_header_meta(false, true, None, Some((1920, 1080)), Some(84_000)),
        Some("1920 × 1080 · 01:24".to_string())
    );
    assert_eq!(
        format_lightbox_header_meta(false, true, None, None, Some(3_661_000)),
        Some("1:01:01".to_string())
    );
    assert_eq!(
        format_lightbox_header_meta(false, true, None, Some((1280, 720)), None),
        Some("1280 × 720".to_string())
    );
    assert_eq!(
        format_lightbox_header_meta(false, true, None, None, None),
        None
    );
    assert_eq!(
        format_lightbox_header_meta(false, false, Some((100, 100)), Some((100, 100)), Some(1000)),
        None
    );
}

#[test]
fn wp4_zoom_track_ratio_and_clamp() {
    use crate::state::grid_cell_w_from_track_x;
    use crate::theme::{GRID_CELL_MAX_W, GRID_CELL_MIN_W};

    let min_w = grid_cell_w_from_track_x(0.0, 100.0, 56.0);
    let max_w = grid_cell_w_from_track_x(500.0, 100.0, 56.0);
    let mid_w = grid_cell_w_from_track_x(128.0, 100.0, 56.0);
    assert!((min_w - GRID_CELL_MIN_W).abs() < 0.01);
    assert!((max_w - GRID_CELL_MAX_W).abs() < 0.01);
    let expected_mid = (GRID_CELL_MIN_W + GRID_CELL_MAX_W) * 0.5;
    assert!((mid_w - expected_mid).abs() < 0.01);
}

#[test]
fn wp5_eager_hash_options_preserves_custom_values() {
    use crate::views::statusbar::eager_hash_options;

    let presets = eager_hash_options(64);
    assert_eq!(presets.len(), 4);

    let custom_128 = eager_hash_options(128);
    assert_eq!(custom_128.len(), 5);
    assert!(custom_128.contains(&(128, "128M".to_string())));

    let custom_2g = eager_hash_options(2048);
    assert_eq!(custom_2g.len(), 5);
    assert!(custom_2g.contains(&(2048, "2G".to_string())));
}

#[test]
fn wp5_detect_external_tools_reports_expected_entries() {
    let status = crate::preview::detect_external_tools();
    assert!(status.total_count() >= 5);
    assert!(status.tools.iter().any(|t| t.name == "ffmpeg"));
    assert!(status.tools.iter().any(|t| t.name == "ffprobe"));
    assert!(status.available_count() <= status.total_count());
}

#[gpui_kit::test]
fn a1_escape_clears_selection_and_respects_overlay_priority(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"b").unwrap();
    std::fs::write(dir.path().join("c.txt"), b"c").unwrap();
    taggy_core::Workspace::init_and_open(dir.path()).unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, cx_handle) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));
    cx_handle.update(|window, cx| {
        app.update(cx, |app, cx| {
            assert_eq!(app.items.len(), 3);
            app.select_all(cx);
            assert_eq!(app.selected_keys.len(), 3);

            // Context menu takes precedence over clearing selection.
            app.open_context_menu(
                crate::model::ContextMenuTarget::CanvasEmpty,
                gpui_kit::point(gpui_kit::px(10.0), gpui_kit::px(10.0)),
                cx,
            );
            app.handle_escape(window, cx);
            assert!(app.context_menu.is_none());
            assert_eq!(app.selected_keys.len(), 3);

            // Next Escape clears selection cleanly.
            app.handle_escape(window, cx);
            assert!(app.selected_keys.is_empty());
            assert_eq!(app.focused_index, None);
            assert_eq!(app.anchor_index, None);
        });
    });
}

#[gpui_kit::test]
fn a1_extend_horizontal_in_grid_and_noop_in_list(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    for name in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"] {
        std::fs::write(dir.path().join(name), name.as_bytes()).unwrap();
    }
    taggy_core::Workspace::init_and_open(dir.path()).unwrap();

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.grid_cols = 3;
        app.set_view_mode(crate::model::ViewMode::Grid, cx);
        app.select_row(1, false, false, cx);
        assert_eq!(app.selected_keys.len(), 1);

        // Extend right twice: indices 1..=3
        app.extend_horizontal(1, cx);
        app.extend_horizontal(1, cx);
        assert_eq!(app.focused_index, Some(3));
        assert_eq!(app.selected_keys.len(), 3);

        // Extend left shrinks back toward anchor (1..=2)
        app.extend_horizontal(-1, cx);
        assert_eq!(app.focused_index, Some(2));
        assert_eq!(app.selected_keys.len(), 2);

        // Extend left past anchor flips selection range (0..=1)
        app.extend_horizontal(-1, cx);
        app.extend_horizontal(-1, cx);
        assert_eq!(app.focused_index, Some(0));
        assert_eq!(app.selected_keys.len(), 2);

        // List mode: extend_horizontal is a no-op
        app.set_view_mode(crate::model::ViewMode::List, cx);
        app.extend_horizontal(1, cx);
        assert_eq!(app.focused_index, Some(0));
        assert_eq!(app.selected_keys.len(), 2);
    });
}

#[gpui_kit::test]
fn a1_nav_history_back_forward_cap_and_reset(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let dir2 = tempdir().unwrap();
    for sub in ["a", "a/sub", "b", "c"] {
        std::fs::create_dir_all(dir.path().join(sub)).unwrap();
    }
    taggy_core::Workspace::init_and_open(dir.path()).unwrap();
    taggy_core::Workspace::init_and_open(dir2.path()).unwrap();

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        assert_eq!(app.active_dir, None);
        assert!(app.nav_back.is_empty());
        assert!(app.nav_forward.is_empty());

        app.set_active_dir(Some("a".to_string()), cx);
        app.set_active_dir(Some("a".to_string()), cx); // duplicate skipped
        assert_eq!(app.nav_back, vec![None]);

        app.set_active_dir(Some("a/sub".to_string()), cx);
        assert_eq!(app.nav_back, vec![None, Some("a".to_string())]);

        // Back twice
        app.nav_back(cx);
        assert_eq!(app.active_dir.as_deref(), Some("a"));
        assert_eq!(app.nav_forward, vec![Some("a/sub".to_string())]);

        app.nav_back(cx);
        assert_eq!(app.active_dir, None);
        assert_eq!(
            app.nav_forward,
            vec![Some("a/sub".to_string()), Some("a".to_string())]
        );

        // Forward once
        app.nav_forward(cx);
        assert_eq!(app.active_dir.as_deref(), Some("a"));

        // Fresh navigation clears forward stack
        app.set_active_dir(Some("b".to_string()), cx);
        assert!(app.nav_forward.is_empty());
        assert_eq!(app.nav_back, vec![None, Some("a".to_string())]);

        // Bounded history cap
        for i in 0..(crate::state::MAX_NAV_HISTORY + 10) {
            app.record_nav_transition(Some(format!("d{i}")));
        }
        assert_eq!(app.nav_back.len(), crate::state::MAX_NAV_HISTORY);

        // Workspace switch resets history cleanly
        app.open_workspace_path(dir2.path(), cx);
        assert!(app.nav_back.is_empty());
        assert!(app.nav_forward.is_empty());
    });
}

#[test]
fn a1_marquee_intersection_list_and_grid() {
    use crate::state::{MarqueeRect, marquee_intersecting_grid, marquee_intersecting_list};

    // List: rows of 28px height, unscrolled
    let r = MarqueeRect::from_points((10.0, 60.0), (50.0, 30.0)); // reversed drag
    assert_eq!(marquee_intersecting_list(r, 10, 28.0, 0.0), vec![1, 2]);

    // List scrolled down by 56px (2 rows)
    assert_eq!(marquee_intersecting_list(r, 10, 28.0, 56.0), vec![3, 4]);

    // List drag entirely below last row
    let below = MarqueeRect::from_points((0.0, 400.0), (100.0, 500.0));
    assert!(marquee_intersecting_list(below, 5, 28.0, 0.0).is_empty());

    // Zero-size rect returns nothing
    let empty = MarqueeRect::from_points((10.0, 10.0), (10.0, 50.0));
    assert!(marquee_intersecting_list(empty, 10, 28.0, 0.0).is_empty());

    // Grid: 3 cols, inner_w = 316 (3 cells of 100px + 2 gaps of 8px), card_h = 120, pad = 8
    // Row 0 y=[8..128], Row 1 y=[136..256]; Col 0 x=[8..108], Col 1 x=[116..216], Col 2 x=[224..324]
    let g_rect = MarqueeRect::from_points((120.0, 100.0), (260.0, 180.0));
    assert_eq!(
        marquee_intersecting_grid(g_rect, 5, 3, 316.0, 120.0, 8.0, 8.0, 8.0, 0.0),
        vec![1, 2, 4]
    );

    // Drag only inside the gap between row 0 (ends at 128) and row 1 (starts at 136)
    let gap_rect = MarqueeRect::from_points((10.0, 129.0), (300.0, 135.0));
    assert!(marquee_intersecting_grid(gap_rect, 6, 3, 316.0, 120.0, 8.0, 8.0, 8.0, 0.0).is_empty());
}

#[gpui_kit::test]
fn a1_quick_tag_for_dir_does_not_clobber_file_selection(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), b"note").unwrap();
    std::fs::create_dir_all(dir.path().join("photos")).unwrap();
    taggy_core::Workspace::init_and_open(dir.path()).unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, cx_handle) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));
    cx_handle.update(|window, cx| {
        app.update(cx, |app, cx| {
            let note_idx = app
                .items
                .iter()
                .position(|i| i.rel_path == "note.txt")
                .unwrap();
            app.select_row(note_idx, false, false, cx);
            assert_eq!(app.selected_keys.len(), 1);

            app.open_quick_tag_for_dir("photos".to_string(), window, cx);
            assert_eq!(
                app.quick_tag_targets()
                    .iter()
                    .map(|(_, r, _)| r.as_str())
                    .collect::<Vec<_>>(),
                vec!["photos"]
            );

            app.apply_quick_tag_text("album", cx);
            let ws = app.workspace.as_ref().unwrap();
            assert!(ws.state().present_path_to_entry.contains_key("photos"));
            assert!(!ws.state().present_path_to_entry.contains_key("note.txt"));

            app.close_modal(window, cx);
            assert!(app.quick_tag_dir_target.is_none());
            assert_eq!(app.selected_keys.len(), 1);
            assert_eq!(
                app.quick_tag_targets()
                    .iter()
                    .map(|(_, r, _)| r.as_str())
                    .collect::<Vec<_>>(),
                vec!["note.txt"]
            );
        });
    });
}

#[test]
fn a2_unique_dest_path_and_self_descendant_check() {
    use crate::state::{is_same_or_descendant_dir, unique_dest_path};

    let dir = tempdir().unwrap();
    let p = dir.path();

    // Non-existing stays unchanged
    assert_eq!(unique_dest_path(p, "foo.png", false), p.join("foo.png"));

    // Existing file with extension gets " (1)", then " (2)"
    std::fs::write(p.join("foo.png"), b"0").unwrap();
    assert_eq!(unique_dest_path(p, "foo.png", false), p.join("foo (1).png"));
    std::fs::write(p.join("foo (1).png"), b"1").unwrap();
    assert_eq!(unique_dest_path(p, "foo.png", false), p.join("foo (2).png"));

    // Dotfile appends suffix at end
    std::fs::write(p.join(".gitignore"), b"").unwrap();
    assert_eq!(
        unique_dest_path(p, ".gitignore", false),
        p.join(".gitignore (1)")
    );

    // Existing directory appends suffix at end even if it contains a dot
    std::fs::create_dir_all(p.join("v1.0")).unwrap();
    assert_eq!(unique_dest_path(p, "v1.0", true), p.join("v1.0 (1)"));

    // Self / descendant rejection
    let parent = p.join("album");
    let child = parent.join("sub");
    let sibling = p.join("other");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::create_dir_all(&sibling).unwrap();
    assert!(is_same_or_descendant_dir(&parent, &parent));
    assert!(is_same_or_descendant_dir(&parent, &child));
    assert!(!is_same_or_descendant_dir(&parent, &sibling));
}

#[test]
fn a2_copy_external_entries_collision_skip_and_reject_self() {
    use crate::state::copy_external_entries;

    let ws = tempdir().unwrap();
    let ext = tempdir().unwrap();
    std::fs::write(ws.path().join("photo.png"), b"existing").unwrap();
    std::fs::write(ext.path().join("photo.png"), b"new-photo").unwrap();

    // Directory with nested file and nested .taggy (must be skipped)
    let ext_dir = ext.path().join("folder");
    std::fs::create_dir_all(ext_dir.join(".taggy")).unwrap();
    std::fs::write(ext_dir.join(".taggy/config.toml"), b"ignore").unwrap();
    std::fs::write(ext_dir.join("clip.mp4"), b"video").unwrap();

    // Self-copy rejection
    let ws_dir = ws.path().join("selfdir");
    let ws_sub = ws_dir.join("nested");
    std::fs::create_dir_all(&ws_sub).unwrap();

    let sources = vec![
        ext.path().join("photo.png"),
        ext_dir,
        ws.path().join("photo.png"), // already directly in target dir -> skip
    ];
    let res = copy_external_entries(ws.path(), None, &sources);
    assert_eq!(res.skipped, 1);
    assert_eq!(res.tag_targets.len(), 2);
    assert_eq!(res.imported.len(), 3);
    assert_eq!(res.errors.len(), 0);
    assert_eq!(
        std::fs::read(ws.path().join("photo.png")).unwrap(),
        b"existing"
    );
    assert_eq!(
        std::fs::read(ws.path().join("photo (1).png")).unwrap(),
        b"new-photo"
    );
    assert!(ws.path().join("folder/clip.mp4").exists());
    assert!(!ws.path().join("folder/.taggy").exists());

    // Copying ws_dir into ws_dir/nested must error
    let self_res = copy_external_entries(ws.path(), Some("selfdir/nested"), &[ws_dir]);
    assert!(self_res.imported.is_empty());
    assert_eq!(self_res.errors.len(), 1);
}

#[gpui_kit::test]
fn a2_import_external_paths_and_tag_undoable(cx: &mut TestAppContext) {
    let ws_dir = tempdir().unwrap();
    let ext_dir = tempdir().unwrap();
    let src_file = ext_dir.path().join("sample.wav");
    std::fs::write(&src_file, b"audio").unwrap();

    let mut ws = taggy_core::Workspace::init_and_open(ws_dir.path()).unwrap();
    let tag_id = ws.create_tag(None, "fx", None).unwrap();
    drop(ws);

    let app = setup(cx, Some(ws_dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        // Import onto tag "fx" -> copies file and applies tag in one undoable batch
        app.import_external_paths(std::slice::from_ref(&src_file), Some(tag_id), cx);
        assert!(ws_dir.path().join("sample.wav").exists());
        let ws = app.workspace.as_ref().unwrap();
        let eid = ws
            .state()
            .present_path_to_entry
            .get("sample.wav")
            .copied()
            .unwrap();
        assert_eq!(ws.entry_explicit_tags(eid), vec![tag_id]);
        assert!(app.status_flash.as_ref().is_some_and(|f| f.can_undo));

        // Undo removes the tag assignment cleanly
        app.undo_action(cx);
        let ws = app.workspace.as_ref().unwrap();
        assert!(!ws.state().present_path_to_entry.contains_key("sample.wav"));
    });
}

#[test]
fn a3_lightbox_zoom_step_snap_and_clamp() {
    use crate::state::{
        LIGHTBOX_ZOOM_MAX, LIGHTBOX_ZOOM_MIN, LightboxZoom, lightbox_wheel_zoom_factor,
        next_lightbox_scale,
    };

    // From Fit, base is 1.0
    assert!((next_lightbox_scale(LightboxZoom::Fit, 1.25) - 1.25).abs() < 0.001);
    assert!((next_lightbox_scale(LightboxZoom::Fit, 0.8) - 0.8).abs() < 0.001);

    // Clamp min / max
    assert_eq!(
        next_lightbox_scale(LightboxZoom::Scale(0.3), 0.1),
        LIGHTBOX_ZOOM_MIN
    );
    assert_eq!(
        next_lightbox_scale(LightboxZoom::Scale(6.0), 5.0),
        LIGHTBOX_ZOOM_MAX
    );

    // Soft snap onto 1.0 and 1.5 presets
    assert_eq!(next_lightbox_scale(LightboxZoom::Scale(1.005), 1.0), 1.0);
    assert_eq!(next_lightbox_scale(LightboxZoom::Scale(1.505), 1.0), 1.5);

    // Wheel zoom direction: positive dy zooms in, negative zooms out
    assert!(lightbox_wheel_zoom_factor(30.0) > 1.0);
    assert!(lightbox_wheel_zoom_factor(-30.0) < 1.0);
    assert!((lightbox_wheel_zoom_factor(0.0) - 1.0).abs() < 0.0001);
}

#[gpui_kit::test]
fn a3_step_lightbox_skips_dirs_missing_and_other(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("00_folder")).unwrap();
    std::fs::write(dir.path().join("01_pic.png"), b"png").unwrap();
    std::fs::write(dir.path().join("02_archive.zip"), b"zip").unwrap();
    std::fs::write(dir.path().join("03_song.wav"), b"wav").unwrap();
    std::fs::write(dir.path().join("04_note.txt"), b"txt").unwrap();
    std::fs::write(dir.path().join("05_gone.png"), b"gone").unwrap();
    std::fs::write(dir.path().join("06_clip.mp4"), b"mp4").unwrap();
    let mut ws = taggy_core::Workspace::init_and_open(dir.path()).unwrap();
    let tag_id = ws.create_tag(None, "seen", None).unwrap();
    ws.tag_paths(&[("05_gone.png", taggy_core::EntryKind::File)], tag_id)
        .unwrap();
    std::fs::remove_file(dir.path().join("05_gone.png")).unwrap();
    ws.verify_managed().unwrap();
    drop(ws);

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        // Focus 01_pic.png and open lightbox
        let pic_idx = app
            .items
            .iter()
            .position(|i| i.rel_path == "01_pic.png")
            .unwrap();
        let note_idx = app
            .items
            .iter()
            .position(|i| i.rel_path == "04_note.txt")
            .unwrap();
        let clip_idx = app
            .items
            .iter()
            .position(|i| i.rel_path == "06_clip.mp4")
            .unwrap();

        app.select_row(pic_idx, false, false, cx);
        app.open_lightbox(cx);

        // No steppable item before 01_pic.png (00_folder is a Dir)
        assert_eq!(app.find_lightbox_neighbor(pic_idx, -1), None);
        // Step forward skips 02_archive.zip (Other) and 03_song.wav (Audio) -> 04_note.txt
        app.step_lightbox(1, cx);
        assert_eq!(app.focused_index, Some(note_idx));
        // Step forward skips 05_gone.png (Missing) -> 06_clip.mp4
        app.step_lightbox(1, cx);
        assert_eq!(app.focused_index, Some(clip_idx));
        // At edge: stays on 06_clip.mp4
        assert_eq!(app.find_lightbox_neighbor(clip_idx, 1), None);
        app.step_lightbox(1, cx);
        assert_eq!(app.focused_index, Some(clip_idx));
        // Step backward returns to 04_note.txt, then 01_pic.png
        app.step_lightbox(-1, cx);
        assert_eq!(app.focused_index, Some(note_idx));
        app.step_lightbox(-1, cx);
        assert_eq!(app.focused_index, Some(pic_idx));
    });
}

#[gpui_kit::test]
fn a4a_relink_candidates_rank_size_name_kind_and_filter(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let payload = b"exact-match-payload-1234";
    std::fs::write(dir.path().join("kick.wav"), payload).unwrap();
    std::fs::create_dir_all(dir.path().join("moved")).unwrap();
    std::fs::write(dir.path().join("moved/kick.wav"), payload).unwrap();
    std::fs::write(dir.path().join("moved/other.wav"), b"diff").unwrap();
    std::fs::write(dir.path().join("kick.txt"), b"txt").unwrap();
    std::fs::create_dir_all(dir.path().join("kick_dir")).unwrap();

    let mut ws = taggy_core::Workspace::init_and_open(dir.path()).unwrap();
    let tid = ws.create_tag(None, "drums", None).unwrap();
    let ids = ws
        .tag_paths(&[("kick.wav", taggy_core::EntryKind::File)], tid)
        .unwrap();
    let missing_id = ids[0];
    std::fs::remove_file(dir.path().join("kick.wav")).unwrap();
    ws.verify_managed().unwrap();
    drop(ws);

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, _cx| {
        app.path_index = vec![
            taggy_core::ScannedItem {
                rel_path: "moved/other.wav".to_string(),
                kind: taggy_core::EntryKind::File,
                ino: None,
            },
            taggy_core::ScannedItem {
                rel_path: "kick.txt".to_string(),
                kind: taggy_core::EntryKind::File,
                ino: None,
            },
            taggy_core::ScannedItem {
                rel_path: "kick_dir".to_string(),
                kind: taggy_core::EntryKind::Dir,
                ino: None,
            },
            taggy_core::ScannedItem {
                rel_path: "moved/kick.wav".to_string(),
                kind: taggy_core::EntryKind::File,
                ino: None,
            },
        ];
        app.index
            .meta_cache
            .insert("moved/other.wav".to_string(), (4, 0));
        app.index.meta_cache.insert("kick.txt".to_string(), (3, 0));
        app.index
            .meta_cache
            .insert("moved/kick.wav".to_string(), (payload.len() as u64, 0));

        // When filter equals original missing path, shows top ranked candidates (dirs excluded)
        let cands = app.relink_candidates(missing_id, "kick.wav");
        assert!(!cands.iter().any(|c| c.rel_path == "kick_dir"));
        assert_eq!(cands[0].rel_path, "moved/kick.wav");
        assert!(cands[0].exact_size);
        assert!(cands[0].same_name);

        // Typing a substring narrows candidates
        let filtered = app.relink_candidates(missing_id, "other");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].rel_path, "moved/other.wav");
    });
}

#[gpui_kit::test]
fn a4b_search_completions_values_aliases_and_keyboard_accept(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let mut ws = taggy_core::Workspace::init_and_open(dir.path()).unwrap();
    let drums_id = ws.create_tag(None, "drums", None).unwrap();
    ws.set_tag_aliases(drums_id, &["perc".to_string()]).unwrap();
    drop(ws);

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, cx_handle) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));
    cx_handle.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.path_index = vec![
                taggy_core::ScannedItem {
                    rel_path: "a.png".to_string(),
                    kind: taggy_core::EntryKind::File,
                    ino: None,
                },
                taggy_core::ScannedItem {
                    rel_path: "b.png".to_string(),
                    kind: taggy_core::EntryKind::File,
                    ino: None,
                },
                taggy_core::ScannedItem {
                    rel_path: "c.wav".to_string(),
                    kind: taggy_core::EntryKind::File,
                    ino: None,
                },
                taggy_core::ScannedItem {
                    rel_path: "d.pdf".to_string(),
                    kind: taggy_core::EntryKind::File,
                    ino: None,
                },
            ];

            // Value completions with and without negation
            assert_eq!(
                app.search_completions("orientation:l")
                    .into_iter()
                    .map(|c| c.insert_token)
                    .collect::<Vec<_>>(),
                vec!["orientation:landscape "]
            );
            assert_eq!(
                app.search_completions("-type:d")
                    .into_iter()
                    .map(|c| c.insert_token)
                    .collect::<Vec<_>>(),
                vec!["-type:dir "]
            );
            assert_eq!(
                app.search_completions("status:")
                    .into_iter()
                    .map(|c| c.insert_token)
                    .collect::<Vec<_>>(),
                vec!["status:present ", "status:missing "]
            );
            assert_eq!(
                app.search_completions("is:du")
                    .into_iter()
                    .map(|c| c.insert_token)
                    .collect::<Vec<_>>(),
                vec!["is:duplicate "]
            );
            // ext: ranks by frequency and filters by suffix
            assert_eq!(
                app.search_completions("ext:p")
                    .into_iter()
                    .map(|c| c.insert_token)
                    .collect::<Vec<_>>(),
                vec!["ext:png ", "ext:pdf "]
            );

            // Alias matching shows canonical tag path with alias hint and inserts canonical tag
            let alias_hits = app.search_completions("per");
            assert_eq!(alias_hits[0].insert_token, "#drums ");
            assert!(alias_hits[0].label.contains("perc"));

            // Trailing-token cursor navigation & accept
            app.search_input
                .update(cx, |s, cx| s.set_value("foo ext:p", window, cx));
            app.move_search_completion_cursor(1, cx);
            assert_eq!(app.search_completion_cursor, Some(0));
            app.move_search_completion_cursor(1, cx);
            assert_eq!(app.search_completion_cursor, Some(1));
            assert!(app.accept_search_completion(window, cx));
            assert_eq!(app.search_input.read(cx).value().as_ref(), "foo ext:pdf ");
            assert_eq!(app.search_completion_cursor, None);
        });
    });
}

#[gpui_kit::test]
fn a5_workspace_ui_state_roundtrip_and_prunes_stale_ids(cx: &mut TestAppContext) {
    use crate::app_config::WorkspaceUiState;

    let dir = tempdir().unwrap();
    let mut ws = taggy_core::Workspace::init_and_open(dir.path()).unwrap();
    let keep_tag = ws.create_tag(None, "keep", None).unwrap();
    let keep_div = ws.create_divider(None, "sec").unwrap();
    let stale_tag = taggy_core::TagId::new_v7();
    let stale_div = taggy_core::TagId::new_v7();
    drop(ws);

    let state = WorkspaceUiState {
        dir_recursive: false,
        expanded_tags: vec![
            keep_tag.to_string(),
            stale_tag.to_string(),
            keep_div.to_string(),
        ],
        expanded_dirs: vec!["photos".to_string(), String::new()],
        collapsed_dividers: vec![
            keep_div.to_string(),
            stale_div.to_string(),
            keep_tag.to_string(),
        ],
    };
    let path = WorkspaceUiState::path_for(dir.path());
    state.save_to(&path);
    let loaded = WorkspaceUiState::load_from(&path);
    assert_eq!(loaded, state);

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, _cx| {
        app.apply_workspace_ui_state(loaded);
        assert!(!app.dir_recursive);
        assert_eq!(app.expanded_tags.len(), 1);
        assert!(app.expanded_tags.contains(&keep_tag));
        assert_eq!(app.collapsed_dividers.len(), 1);
        assert!(app.collapsed_dividers.contains(&keep_div));
        assert_eq!(app.expanded_dirs.len(), 1);
        assert!(app.expanded_dirs.contains("photos"));
    });
}

#[gpui_kit::test]
fn a5_smart_counts_track_tag_untag_and_index_updates(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"b").unwrap();
    std::fs::create_dir_all(dir.path().join("sub")).unwrap();
    let mut ws = taggy_core::Workspace::init_and_open(dir.path()).unwrap();
    let tid = ws.create_tag(None, "work", None).unwrap();
    drop(ws);

    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        let items = vec![
            taggy_core::ScannedItem {
                rel_path: "a.txt".to_string(),
                kind: taggy_core::EntryKind::File,
                ino: None,
            },
            taggy_core::ScannedItem {
                rel_path: "b.txt".to_string(),
                kind: taggy_core::EntryKind::File,
                ino: None,
            },
            taggy_core::ScannedItem {
                rel_path: "sub".to_string(),
                kind: taggy_core::EntryKind::Dir,
                ino: None,
            },
        ];
        let mut pos = std::collections::HashMap::new();
        for (i, s) in items.iter().enumerate() {
            pos.insert(s.rel_path.clone(), i);
        }
        app.index.replace_scanned(items, pos);
        app.index_ready = true;
        app.recompute_smart_counts();
        assert_eq!(app.all_files_count, 2);
        assert_eq!(app.untagged_count, 2);

        // Tag a.txt -> untagged drops to 1
        app.tag_dragged_items(
            &[(None, "a.txt".to_string(), taggy_core::EntryKind::File)],
            tid,
            cx,
        );
        assert_eq!(app.all_files_count, 2);
        assert_eq!(app.untagged_count, 1);

        // Untag a.txt -> untagged returns to 2
        let eid = app
            .workspace
            .as_ref()
            .unwrap()
            .state()
            .present_path_to_entry
            .get("a.txt")
            .copied()
            .unwrap();
        app.untag_entry(eid, tid, cx);
        assert_eq!(app.all_files_count, 2);
        assert_eq!(app.untagged_count, 2);
    });
}

#[gpui_kit::test]
fn a6_saved_views_compose_create_apply_rename_delete_and_undo(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("photos")).unwrap();
    std::fs::write(dir.path().join("photos/a.png"), b"a").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"b").unwrap();

    let mut ws = taggy_core::Workspace::init_and_open(dir.path()).unwrap();
    let tid = ws.create_tag(None, "fav", None).unwrap();
    drop(ws);

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, cx_handle) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));
    cx_handle.update(|window, cx| {
        app.update(cx, |app, cx| {
            // Set up tag chip + special term + dir + search text and compose query
            app.set_tag_filter(tid, true, false, cx);
            app.toggle_special_term(taggy_core::Term::Kind(taggy_core::EntryKind::File), cx);
            app.set_active_dir(Some("photos".to_string()), cx);
            let composed = app.compose_saved_view_query("ext:png");
            assert_eq!(composed, "=#fav type:file ext:png");
            assert_eq!(app.default_saved_view_name("ext:png"), "fav");

            // Create via SaveView modal
            app.open_modal(crate::model::ModalKind::SaveView, "Fav PNGs", window, cx);
            app.submit_modal_inner(false, window, cx);
            assert_eq!(app.saved_views.len(), 1);
            let sv_id = app.saved_views[0].id;
            assert_eq!(app.saved_views[0].name, "Fav PNGs");
            assert_eq!(app.active_saved_view, Some(sv_id));

            // Clear filters and re-apply saved view
            app.clear_all_filters(window, cx);
            assert_eq!(app.active_saved_view, None);
            assert_eq!(app.active_dir, None);

            app.apply_saved_view(sv_id, window, cx);
            assert_eq!(app.active_saved_view, Some(sv_id));
            assert_eq!(app.active_dir.as_deref(), Some("photos"));
            assert_eq!(
                app.search_input.read(cx).value().as_ref(),
                "=#fav type:file"
            );

            // Rename saved view
            app.open_modal(
                crate::model::ModalKind::RenameSavedView(sv_id),
                "Best PNGs",
                window,
                cx,
            );
            app.submit_modal_inner(false, window, cx);
            assert_eq!(app.saved_views[0].name, "Best PNGs");

            // Delete saved view + Undo restores it
            app.delete_saved_view(sv_id, cx);
            assert!(app.saved_views.is_empty());
            assert_eq!(app.active_saved_view, None);

            app.undo_action(cx);
            assert_eq!(app.saved_views.len(), 1);
            assert_eq!(app.saved_views[0].name, "Best PNGs");
        });
    });
}

#[gpui_kit::test]
fn a6_tag_aliases_edit_and_match_in_quick_tag_and_quick_jump(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let mut ws = taggy_core::Workspace::init_and_open(dir.path()).unwrap();
    let tid = ws.create_tag(None, "synthesizer", None).unwrap();
    drop(ws);

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, cx_handle) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));
    cx_handle.update(|window, cx| {
        app.update(cx, |app, cx| {
            // Edit aliases via EditTagAliases modal
            app.open_modal(
                crate::model::ModalKind::EditTagAliases(tid),
                "synth, analog",
                window,
                cx,
            );
            app.submit_modal_inner(false, window, cx);
            assert_eq!(
                app.tag_aliases.get(&tid).cloned(),
                Some(vec!["synth".to_string(), "analog".to_string()])
            );

            // QuickTag matches alias -> canonical tag path
            let qt = app.quick_tag_candidates("analo");
            assert!(qt.iter().any(|c| matches!(
                c,
                crate::state::QuickTagCandidate::Existing { path, .. } if path == "synthesizer"
            )));

            // QuickJump matches alias -> canonical TagId
            let qj = app.filtered_quick_jump("synt");
            assert!(
                qj.iter()
                    .any(|item| matches!(item, crate::state::QuickJumpItem::Tag(id) if *id == tid))
            );
            let qj_alias = app.filtered_quick_jump("analog");
            assert!(
                qj_alias
                    .iter()
                    .any(|item| matches!(item, crate::state::QuickJumpItem::Tag(id) if *id == tid))
            );
        });
    });
}

#[gpui_kit::test]
fn a7_folder_to_tags_preview_confirm_apply_and_undo(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("Drums/Kicks")).unwrap();
    std::fs::write(dir.path().join("Drums/Kicks/k1.wav"), b"kick1").unwrap();
    taggy_core::Workspace::init_and_open(dir.path()).unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, cx_handle) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));
    cx_handle.update(|window, cx| {
        app.update(cx, |app, cx| {
            // Guards against incomplete index
            app.index_ready = false;
            app.request_folder_to_tags(window, cx);
            assert_eq!(app.modal, crate::model::ModalKind::None);
            assert!(app.status_flash.is_some());

            // Populate index and trigger preview confirm modal
            let items = vec![taggy_core::ScannedItem {
                rel_path: "Drums/Kicks/k1.wav".to_string(),
                kind: taggy_core::EntryKind::File,
                ino: None,
            }];
            let mut pos = std::collections::HashMap::new();
            pos.insert("Drums/Kicks/k1.wav".to_string(), 0);
            app.index.replace_scanned(items, pos);
            app.index_ready = true;

            app.request_folder_to_tags(window, cx);
            assert!(matches!(
                app.modal,
                crate::model::ModalKind::Confirm {
                    action: crate::model::ConfirmAction::ApplyFolderToTags { .. },
                    ..
                }
            ));

            // Confirm applies tags in single undo step
            app.submit_modal_inner(false, window, cx);
            assert_eq!(app.modal, crate::model::ModalKind::None);
            let ws = app.workspace.as_ref().unwrap();
            let kicks = ws.resolve_tag_path("Drums/Kicks").unwrap().unwrap();
            let eid = *ws
                .state()
                .present_path_to_entry
                .get("Drums/Kicks/k1.wav")
                .unwrap();
            assert_eq!(ws.entry_explicit_tags(eid), vec![kicks]);

            // Undo reverts cleanly
            app.undo_action(cx);
            let ws = app.workspace.as_ref().unwrap();
            assert!(ws.resolve_tag_path("Drums/Kicks").unwrap().is_none());
        });
    });
}

#[gpui_kit::test]
fn a7_export_and_import_tags_json_roundtrip_and_undo(cx: &mut TestAppContext) {
    let src_dir = tempdir().unwrap();
    let dst_dir = tempdir().unwrap();
    let mut src_ws = taggy_core::Workspace::init_and_open(src_dir.path()).unwrap();
    let parent = src_ws.create_tag(None, "audio", None).unwrap();
    src_ws
        .set_tag_aliases(parent, &["snd".to_string()])
        .unwrap();
    let json = src_ws.export_tag_tree_json().unwrap();
    drop(src_ws);

    taggy_core::Workspace::init_and_open(dst_dir.path()).unwrap();
    let app = setup(cx, Some(dst_dir.path().to_path_buf()));
    app.update(cx, |app, cx| {
        app.import_tags_json_str(&json, cx);
        let ws = app.workspace.as_ref().unwrap();
        let imported = ws.resolve_tag_path("audio").unwrap().unwrap();
        assert_eq!(ws.tag_aliases(imported), vec!["snd".to_string()]);
        assert!(app.status_flash.as_ref().is_some_and(|f| f.can_undo));

        // Second import is a clean no-op
        app.import_tags_json_str(&json, cx);
        assert_eq!(
            app.status_flash.as_ref().map(|f| f.message.as_str()),
            Some("Tags already up to date")
        );

        // Undo removes imported tag cleanly
        app.undo_action(cx);
        assert!(
            app.workspace
                .as_ref()
                .unwrap()
                .resolve_tag_path("audio")
                .unwrap()
                .is_none()
        );
    });
}

#[gpui_kit::test]
fn a7_find_duplicates_command_sets_query(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    taggy_core::Workspace::init_and_open(dir.path()).unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, cx_handle) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));
    cx_handle.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.run_command(crate::state::CommandId::FindDuplicates, window, cx);
            assert_eq!(app.search_input.read(cx).value().as_ref(), "is:duplicate");
            assert!(app.search_has_text);
            assert!(app.filter_chips.is_empty());
            assert!(app.special_terms.is_empty());
        });
    });
}

#[test]
fn a8a_i18n_locale_parsing_prefs_and_strings() {
    use crate::app_config::UiPrefs;
    use crate::i18n::{
        LanguagePreference, Locale, items_count_label, parse_locale_tag, resolve_locale,
        scanning_label, selected_count_label, t,
    };

    // Parsing locale tags
    assert_eq!(parse_locale_tag("zh_CN.UTF-8"), Some(Locale::ZhCn));
    assert_eq!(parse_locale_tag("zh-Hans"), Some(Locale::ZhCn));
    assert_eq!(parse_locale_tag("en_US.UTF-8"), Some(Locale::En));
    assert_eq!(parse_locale_tag("C"), Some(Locale::En));
    assert_eq!(parse_locale_tag(""), None);

    // Explicit resolution overrides system
    assert_eq!(resolve_locale(LanguagePreference::En), Locale::En);
    assert_eq!(resolve_locale(LanguagePreference::ZhCn), Locale::ZhCn);

    // UiPrefs round-trip and backwards-compatible default
    let decoded_empty: UiPrefs = toml::from_str("").unwrap();
    assert_eq!(decoded_empty.language, LanguagePreference::System);

    let prefs = UiPrefs {
        language: LanguagePreference::ZhCn,
        ..UiPrefs::default()
    };
    let encoded = toml::to_string_pretty(&prefs).unwrap();
    assert!(encoded.contains("language = \"zh-cn\""));
    let decoded: UiPrefs = toml::from_str(&encoded).unwrap();
    assert_eq!(decoded.language, LanguagePreference::ZhCn);

    // Strings and count formatters
    assert_eq!(t(Locale::En, "Tags", "标签"), "Tags");
    assert_eq!(t(Locale::ZhCn, "Tags", "标签"), "标签");
    assert_eq!(
        items_count_label(Locale::En, 1, 1, false, false, |n| n.to_string()),
        "1 item"
    );
    assert_eq!(
        items_count_label(Locale::ZhCn, 12, 12, false, false, |n| n.to_string()),
        "12 项"
    );
    assert_eq!(selected_count_label(Locale::ZhCn, 3), "已选 3 项");
    assert_eq!(
        scanning_label(Locale::ZhCn, 42, |n| n.to_string()),
        "正在扫描 42…"
    );
}

#[gpui_kit::test]
fn a8b_command_palette_bilingual_search_and_modal_placeholders(cx: &mut TestAppContext) {
    use crate::i18n::Locale;
    use crate::model::{LauncherMode, ModalKind};
    use crate::state_modals::modal_placeholder;

    let dir = tempdir().unwrap();
    taggy_core::Workspace::init_and_open(dir.path()).unwrap();
    let app = setup(cx, Some(dir.path().to_path_buf()));
    app.read_with(cx, |app, _| {
        // Bilingual matching in Ctrl+K: both English and Chinese queries find the same command
        let by_en = app.filtered_commands("duplicate");
        let by_zh = app.filtered_commands("重复");
        assert!(
            by_en
                .iter()
                .any(|c| c.id == crate::state::CommandId::FindDuplicates)
        );
        assert!(
            by_zh
                .iter()
                .any(|c| c.id == crate::state::CommandId::FindDuplicates)
        );

        let by_zh_settings = app.filtered_commands("设置");
        assert!(
            by_zh_settings
                .iter()
                .any(|c| c.id == crate::state::CommandId::OpenSettings)
        );
    });

    assert!(modal_placeholder(&ModalKind::QuickTag, Locale::ZhCn).contains("标签"));
    assert!(
        modal_placeholder(&ModalKind::Launcher(LauncherMode::Commands), Locale::ZhCn)
            .contains("命令")
    );
    assert!(modal_placeholder(&ModalKind::SaveView, Locale::ZhCn).contains("视图"));
    assert!(modal_placeholder(&ModalKind::QuickTag, Locale::En).contains("tag"));
}

#[gpui_kit::test]
fn reviewer_fixes_saved_view_highlight_quoting_drag_in_and_lightbox_sync(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let ext = tempdir().unwrap();
    std::fs::write(dir.path().join("a.png"), b"png").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"txt").unwrap();
    let ext_folder = ext.path().join("pack");
    std::fs::create_dir_all(&ext_folder).unwrap();
    std::fs::write(ext_folder.join("c.wav"), b"wav").unwrap();

    let mut ws = taggy_core::Workspace::init_and_open(dir.path()).unwrap();
    let spaced_tag = ws.create_tag(None, "Drum Loops", None).unwrap();
    ws.tag_paths(&[("a.png", taggy_core::EntryKind::File)], spaced_tag)
        .unwrap();
    drop(ws);

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });
    let (app, cx_handle) =
        cx.add_window_view(|window, cx| TaggyApp::new(Some(dir.path().to_path_buf()), window, cx));
    cx_handle.update(|window, cx| {
        app.update(cx, |app, cx| {
            // #1 + #2: quoted tag path with spaces round-trips and keeps active_saved_view
            app.set_tag_filter(spaced_tag, false, false, cx);
            let q = app.compose_saved_view_query("");
            assert_eq!(q, "#\"Drum Loops\"");
            app.open_modal(crate::model::ModalKind::SaveView, "Loops", window, cx);
            app.submit_modal_inner(false, window, cx);
            let sv_id = app.saved_views[0].id;
            app.clear_all_filters(window, cx);
            app.apply_saved_view(sv_id, window, cx);
            assert_eq!(app.active_saved_view, Some(sv_id));
            assert!(app.search_has_text);
            assert!(!app.suppress_saved_view_clear || app.active_saved_view == Some(sv_id));

            // #2: negated literal completion emits -("...") and trailing paren token splits cleanly
            let neg_hits = app.search_completions("-ki");
            assert_eq!(neg_hits.last().unwrap().insert_token, "-(\"ki\") ");
            assert_eq!(
                crate::state::active_search_trailing_token("(ext:p"),
                "ext:p"
            );

            // #4: non-existent descendant path is still detected as inside src_dir
            let self_dir = dir.path().join("self_test");
            std::fs::create_dir_all(&self_dir).unwrap();
            let future_nested = self_dir.join("new_sub/deep");
            assert!(crate::state::is_same_or_descendant_dir(
                &self_dir,
                &future_nested
            ));

            // #4: dropped folder indexes descendant files too
            let res = crate::state::copy_external_entries(dir.path(), None, &[ext_folder]);
            assert_eq!(res.tag_targets.len(), 1);
            assert!(
                res.imported
                    .iter()
                    .any(|(r, k)| r == "pack/c.wav" && *k == taggy_core::EntryKind::File)
            );

            // #5: Lightbox closes cleanly when focused item disappears from filtered list
            app.clear_all_filters(window, cx);
            app.set_tag_filter(spaced_tag, false, false, cx);
            assert_eq!(app.items.len(), 1);
            let a_eid = app.items[0].entry_id.unwrap();
            app.select_row(0, false, false, cx);
            app.open_lightbox(cx);
            assert!(app.lightbox.open);
            app.untag_entry(a_eid, spaced_tag, cx);
            assert!(app.items.is_empty());
            assert!(!app.lightbox.open);
        });
    });
}

#[gpui_kit::test]
fn bundled_fonts_register_and_shape_latin_and_cjk(cx: &mut TestAppContext) {
    use gpui_kit::component::ActiveTheme;
    use gpui_kit::{Font, FontFeatures, FontStyle, FontWeight, TextRun, px};

    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::register_bundled_fonts(cx);
        crate::theme::apply_theme_preference(crate::app_config::ThemePreference::Dark, None, cx);
        assert_eq!(
            cx.theme().font_family.as_ref(),
            crate::theme::UI_FONT_FAMILY
        );
        assert_eq!(
            cx.theme().mono_font_family.as_ref(),
            crate::theme::MONO_FONT_FAMILY
        );
        crate::theme::apply_theme_preference(crate::app_config::ThemePreference::Light, None, cx);
        assert_eq!(
            cx.theme().font_family.as_ref(),
            crate::theme::UI_FONT_FAMILY
        );
        assert_eq!(
            cx.theme().mono_font_family.as_ref(),
            crate::theme::MONO_FONT_FAMILY
        );
        actions::bind_keys(cx);
    });

    let (_, cx_handle) = cx.add_window_view(|window, cx| TaggyApp::new(None, window, cx));
    cx_handle.update(|window, cx| {
        let ts = cx.text_system();
        let _ = ts.resolve_font(&Font {
            family: crate::theme::UI_FONT_FAMILY.into(),
            features: FontFeatures::default(),
            fallbacks: None,
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
        });
        let _ = ts.resolve_font(&Font {
            family: crate::theme::UI_FONT_FAMILY.into(),
            features: FontFeatures::default(),
            fallbacks: None,
            weight: FontWeight::MEDIUM,
            style: FontStyle::Normal,
        });
        let _ = ts.resolve_font(&Font {
            family: crate::theme::MONO_FONT_FAMILY.into(),
            features: FontFeatures::default(),
            fallbacks: None,
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
        });

        // Note: `TestAppContext` runs with GPUI's `NoopTextSystem`, so we verify
        // registration, theme preservation, and non-empty shaping here without
        // asserting platform-specific `FontId` equality.
        let sample_ui = "IBM Plex 0123 暗房石墨 霓虹夜景";
        let line_ui = window.text_system().shape_line(
            sample_ui.into(),
            px(13.0),
            &[TextRun {
                len: sample_ui.len(),
                font: Font {
                    family: crate::theme::UI_FONT_FAMILY.into(),
                    features: FontFeatures::default(),
                    fallbacks: None,
                    weight: FontWeight::NORMAL,
                    style: FontStyle::Normal,
                },
                color: crate::theme::c(0xffffff),
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        );
        assert!(f32::from(line_ui.width) > 0.0);
        assert!(!line_ui.runs.is_empty());
        for run in &line_ui.runs {
            for glyph in &run.glyphs {
                assert_ne!(glyph.id.0, 0, "found .notdef glyph in UI sample");
            }
        }

        let line_medium = window.text_system().shape_line(
            "Medium 标题标签".into(),
            px(13.0),
            &[TextRun {
                len: "Medium 标题标签".len(),
                font: Font {
                    family: crate::theme::UI_FONT_FAMILY.into(),
                    features: FontFeatures::default(),
                    fallbacks: None,
                    weight: FontWeight::MEDIUM,
                    style: FontStyle::Normal,
                },
                color: crate::theme::c(0xffffff),
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        );
        assert!(f32::from(line_medium.width) > 0.0);
        for run in &line_medium.runs {
            for glyph in &run.glyphs {
                assert_ne!(glyph.id.0, 0, "found .notdef glyph in Medium sample");
            }
        }

        let sample_mono = "4096×2730 24.8 MB";
        let line_mono = window.text_system().shape_line(
            sample_mono.into(),
            px(12.0),
            &[TextRun {
                len: sample_mono.len(),
                font: Font {
                    family: crate::theme::MONO_FONT_FAMILY.into(),
                    features: FontFeatures::default(),
                    fallbacks: None,
                    weight: FontWeight::NORMAL,
                    style: FontStyle::Normal,
                },
                color: crate::theme::c(0xffffff),
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        );
        assert!(f32::from(line_mono.width) > 0.0);
        for run in &line_mono.runs {
            for glyph in &run.glyphs {
                assert_ne!(glyph.id.0, 0, "found .notdef glyph in mono sample");
            }
        }
    });
}

#[gpui_kit::test]
fn recent_tags_limit_setting_validates_trims_and_controls_quick_tag_display(
    cx: &mut TestAppContext,
) {
    use crate::state::QuickTagCandidate;
    use gpui_kit::AppContext as _;
    use taggy_core::EntryKind;

    assert_eq!(TaggyApp::parse_recent_tags_limit("0"), Some(0));
    assert_eq!(TaggyApp::parse_recent_tags_limit(" 50 "), Some(50));
    assert_eq!(TaggyApp::parse_recent_tags_limit("200"), Some(200));
    assert_eq!(TaggyApp::parse_recent_tags_limit(""), None);
    assert_eq!(TaggyApp::parse_recent_tags_limit("abc"), None);
    assert_eq!(TaggyApp::parse_recent_tags_limit("-5"), None);
    assert_eq!(TaggyApp::parse_recent_tags_limit("201"), None);

    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("track.wav"), b"t").unwrap();

    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
    });

    let app_cell = std::rc::Rc::new(std::cell::RefCell::new(None));
    let app_cell_init = app_cell.clone();
    let dir_path = dir.path().to_path_buf();
    let window = cx.add_window(move |window, cx| {
        let view = cx.new(|cx| TaggyApp::new(Some(dir_path.clone()), window, cx));
        *app_cell_init.borrow_mut() = Some(view.clone());
        gpui_kit::base::Root::new(view, window, cx)
    });
    let app = app_cell.borrow().clone().unwrap();

    window
        .update(cx, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.init_current_dir(cx);
                let ws = app.workspace.as_mut().unwrap();
                let mut ids = Vec::new();
                for i in 0..20 {
                    ids.push(ws.ensure_tag_path(&format!("tag-{i:02}")).unwrap());
                }
                for &tid in &ids[..18] {
                    ws.tag_path("track.wav", EntryKind::File, tid).unwrap();
                }
                app.refresh_all(cx);

                // Default limit (50) lets QuickTag display all 18 saved recent tags (> 12).
                let cands_all_recent = app.quick_tag_candidates("");
                assert_eq!(cands_all_recent.len(), 18);
                assert!(
                    cands_all_recent
                        .iter()
                        .all(|c| matches!(c, QuickTagCandidate::Existing { recent: true, .. }))
                );

                // Lowering the limit via input immediately trims memory + SQLite and QuickTag.
                app.recent_tags_limit_input
                    .update(cx, |s, cx| s.set_value("5", window, cx));
                assert!(app.commit_recent_tags_limit_input(false, window, cx));
                assert_eq!(app.recent_tags_limit, 5);
                assert_eq!(app.ui_prefs.recent_tags_limit, 5);
                assert!(!app.recent_tags_limit_error);
                assert_eq!(app.recent_tags.len(), 5);

                let cands_five = app.quick_tag_candidates("");
                assert_eq!(cands_five.len(), 12);
                let recent_shown = cands_five
                    .iter()
                    .filter(|c| matches!(c, QuickTagCandidate::Existing { recent: true, .. }))
                    .count();
                assert_eq!(recent_shown, 5);

                // Invalid value sets error on Enter and reverts on Blur/close.
                app.recent_tags_limit_input
                    .update(cx, |s, cx| s.set_value("999", window, cx));
                assert!(!app.commit_recent_tags_limit_input(false, window, cx));
                assert!(app.recent_tags_limit_error);
                assert_eq!(app.recent_tags_limit, 5);

                assert!(!app.commit_recent_tags_limit_input(true, window, cx));
                assert!(!app.recent_tags_limit_error);
                assert_eq!(app.recent_tags_limit_input.read(cx).value(), "5");

                // Setting limit to 0 clears recent tags; QuickTag still shows 12 non-recent tags.
                app.recent_tags_limit_input
                    .update(cx, |s, cx| s.set_value("0", window, cx));
                assert!(app.commit_recent_tags_limit_input(false, window, cx));
                assert_eq!(app.recent_tags_limit, 0);
                assert!(app.recent_tags.is_empty());

                let cands_zero = app.quick_tag_candidates("");
                assert_eq!(cands_zero.len(), 12);
                assert!(
                    cands_zero
                        .iter()
                        .all(|c| matches!(c, QuickTagCandidate::Existing { recent: false, .. }))
                );
            });
        })
        .unwrap();
}
