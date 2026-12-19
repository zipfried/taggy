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
