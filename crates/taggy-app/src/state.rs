use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    App, AppContext, ClipboardEntry, ClipboardItem, Context, Entity, ExternalPaths, FocusHandle,
    Hsla, PathPromptOptions, Pixels, ScrollHandle, SharedString, Subscription,
    UniformListScrollHandle, Window, px,
};
use rayon::prelude::*;
use taggy_core::{
    BrowseItem, DeleteTagMode, DirScope, EntryId, EntryKind, EntryStatus, QuerySpec, ScannedItem,
    SidebarItemId, SortOrder, TagCounts, TagGroupId, TagGroupRecord, TagId, TagRecord, TaggyError,
    Term, WatchEvent, Workspace, WorkspaceWatcher, compute_entry_fingerprints, path::join_rel_path,
    path::normalize_rel_path, plan_reconcile_missing, scan_workspace_parallel,
    workspace::MediaDimsCache, workspace::MediaDimsRow, workspace_fs::is_workspace_root,
};

use crate::app_config::RecentWorkspaces;
use crate::model::{
    ContextMenuState, ContextMenuTarget, DirTreeRow, ItemKey, ModalKind, SidebarMode,
    SidebarTagNode, SidebarTagRow, TagFilterChip, ViewMode, build_dir_tree_rows,
    build_group_paths, build_sidebar_tag_tree, build_tag_paths, flatten_sidebar_tag_tree,
    shortest_display_tag_path,
};
use crate::preview::{
    AudioPlayer, PreviewData, PreviewKind, ensure_thumbnail, ensure_video_thumbnail,
    load_preview_in_workspace, probe_image_dimensions,
};
use crate::theme::{SIDEBAR_DEFAULT_W, TAG_PALETTE, c, parse_hex_color};

pub struct TaggyApp {
    pub workspace: Option<Workspace>,
    pub uninitialized_dir: Option<PathBuf>,
    pub watcher: Option<WorkspaceWatcher>,
    pub recent: RecentWorkspaces,

    pub tag_groups: Vec<TagGroupRecord>,
    pub collapsed_tag_groups: HashSet<TagGroupId>,
    pub tags: Vec<TagRecord>,
    pub tag_paths: HashMap<TagId, String>,
    pub display_tag_names: HashMap<TagId, String>,
    pub tag_colors: HashMap<TagId, Hsla>,
    pub tag_counts: HashMap<TagId, TagCounts>,
    pub tag_tree: Vec<SidebarTagNode>,
    pub tag_rows: Vec<SidebarTagRow>,
    pub expanded_tags: HashSet<TagId>,

    pub loaded_dir_children: HashMap<String, Vec<String>>,
    pub dir_rows: Vec<DirTreeRow>,
    pub expanded_dirs: HashSet<String>,
    pub active_dir: Option<String>,
    pub dir_recursive: bool,

    pub path_index: Arc<Vec<ScannedItem>>,
    pub path_index_lower: Arc<Vec<String>>,
    pub scanning: bool,
    pub probing_media: bool,
    pending_probe: Option<(Vec<String>, bool)>,
    probe_epoch: usize,
    media_dims_cache: MediaDimsCache,
    meta_cache: HashMap<String, (u64, i64)>,
    pending_reconcile_missing: bool,
    reconcile_include_known: bool,
    rescan_requested: bool,
    scan_cancel: Arc<AtomicBool>,
    pub pending_clear_search: bool,

    pub filter_chips: Vec<TagFilterChip>,
    pub special_terms: Vec<Term>,
    pub search_input: Entity<InputState>,
    pub modal_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,

    pub items: Vec<BrowseItem>,
    pub selected_keys: HashSet<ItemKey>,
    pub focused_index: Option<usize>,
    pub anchor_index: Option<usize>,
    pub missing_count: usize,

    pub sidebar_visible: bool,
    pub sidebar_width: Pixels,
    pub sidebar_mode: SidebarMode,
    pub view_mode: ViewMode,
    pub grid_cols: usize,
    pub preview_open: bool,
    pub preview_rel_path: Option<String>,
    pub preview_data: Option<PreviewData>,
    pub thumb_paths: HashMap<String, PathBuf>,
    pub pending_thumbs: HashSet<String>,
    pub failed_thumbs: HashSet<String>,
    thumb_cancel: Arc<AtomicBool>,
    thumb_epoch: usize,
    pub audio_player: AudioPlayer,
    pub auto_audition: bool,
    pub modal: ModalKind,
    pub modal_cursor: usize,
    pub modal_cursor_moved: bool,
    pub context_menu: Option<ContextMenuState>,
    pub sort_order: SortOrder,

    pub focus_handle: FocusHandle,
    pub list_scroll: UniformListScrollHandle,
    pub grid_scroll: UniformListScrollHandle,
    pub tag_scroll: ScrollHandle,
    pub dir_scroll: UniformListScrollHandle,
    pub status_flash: Option<String>,
    watcher_epoch: usize,
    scan_epoch: usize,
    search_epoch: usize,
    play_epoch: usize,
}

impl TaggyApp {
    pub fn new(
        initial_path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx));
        let modal_input = cx.new(|cx| InputState::new(window, cx));

        let search_sub =
            cx.subscribe_in(&search_input, window, |this, _, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Change => {
                        this.search_epoch += 1;
                        let epoch = this.search_epoch;
                        cx.spawn(async move |this, cx| {
                            cx.background_executor()
                                .timer(Duration::from_millis(80))
                                .await;
                            let _ = this.update(cx, |app, cx| {
                                if app.search_epoch == epoch {
                                    app.refresh_items_cx(cx);
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    }
                    InputEvent::PressEnter { .. } => {
                        this.search_epoch += 1;
                        this.refresh_items_cx(cx);
                        this.focus_handle.focus(window, cx);
                        cx.notify();
                    }
                    _ => {}
                }
            });

        let modal_sub =
            cx.subscribe_in(&modal_input, window, |this, _, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Change => {
                        this.modal_cursor = 0;
                        this.modal_cursor_moved = false;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        this.submit_modal(window, cx);
                    }
                    _ => {}
                }
            });

        let mut app = Self {
            workspace: None,
            uninitialized_dir: None,
            watcher: None,
            recent: RecentWorkspaces::load(),

            tag_groups: Vec::new(),
            collapsed_tag_groups: HashSet::new(),
            tags: Vec::new(),
            tag_paths: HashMap::new(),
            display_tag_names: HashMap::new(),
            tag_colors: HashMap::new(),
            tag_counts: HashMap::new(),
            tag_tree: Vec::new(),
            tag_rows: Vec::new(),
            expanded_tags: HashSet::new(),

            loaded_dir_children: HashMap::new(),
            dir_rows: Vec::new(),
            expanded_dirs: HashSet::new(),
            active_dir: None,
            dir_recursive: true,

            path_index: Arc::new(Vec::new()),
            path_index_lower: Arc::new(Vec::new()),
            scanning: false,
            probing_media: false,
            pending_probe: None,
            probe_epoch: 0,
            media_dims_cache: HashMap::new(),
            meta_cache: HashMap::new(),
            pending_reconcile_missing: false,
            reconcile_include_known: false,
            rescan_requested: false,
            scan_cancel: Arc::new(AtomicBool::new(false)),
            pending_clear_search: false,

            filter_chips: Vec::new(),
            special_terms: Vec::new(),
            search_input,
            modal_input,
            _subscriptions: vec![search_sub, modal_sub],

            items: Vec::new(),
            selected_keys: HashSet::new(),
            focused_index: None,
            anchor_index: None,
            missing_count: 0,

            sidebar_visible: true,
            sidebar_width: px(SIDEBAR_DEFAULT_W),
            sidebar_mode: SidebarMode::Tags,
            view_mode: ViewMode::List,
            grid_cols: 5,
            preview_open: false,
            preview_rel_path: None,
            preview_data: None,
            thumb_paths: HashMap::new(),
            pending_thumbs: HashSet::new(),
            failed_thumbs: HashSet::new(),
            thumb_cancel: Arc::new(AtomicBool::new(false)),
            thumb_epoch: 0,
            audio_player: AudioPlayer::default(),
            auto_audition: false,
            modal: ModalKind::None,
            modal_cursor: 0,
            modal_cursor_moved: false,
            context_menu: None,
            sort_order: SortOrder::NameAsc,

            focus_handle: cx.focus_handle(),
            list_scroll: UniformListScrollHandle::new(),
            grid_scroll: UniformListScrollHandle::new(),
            tag_scroll: ScrollHandle::new(),
            dir_scroll: UniformListScrollHandle::new(),
            status_flash: None,
            watcher_epoch: 0,
            scan_epoch: 0,
            search_epoch: 0,
            play_epoch: 0,
        };

        if let Some(path) = initial_path {
            app.open_workspace_path(&path, cx);
        }
        app.focus_handle.focus(window, cx);

        app
    }

    pub fn workspace_name(&self) -> SharedString {
        if let Some(ws) = &self.workspace {
            let name = ws
                .root()
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| ws.root().display().to_string());
            name.into()
        } else {
            "taggy".into()
        }
    }

    pub fn is_browse_mode(&self, cx: &App) -> bool {
        self.filter_chips.is_empty()
            && self.special_terms.is_empty()
            && self.search_input.read(cx).value().trim().is_empty()
    }

    fn reset_workspace_state(&mut self) {
        self.watcher = None;
        self.watcher_epoch += 1;
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.scan_cancel = Arc::new(AtomicBool::new(false));
        self.scan_epoch += 1;
        self.scanning = false;
        self.probing_media = false;
        self.pending_probe = None;
        self.probe_epoch += 1;
        self.media_dims_cache.clear();
        self.meta_cache.clear();
        self.pending_reconcile_missing = false;
        self.reconcile_include_known = false;
        self.rescan_requested = false;
        self.path_index = Arc::new(Vec::new());
        self.path_index_lower = Arc::new(Vec::new());
        self.search_epoch += 1;
        self.pending_clear_search = true;

        self.modal = ModalKind::None;
        self.context_menu = None;
        self.filter_chips.clear();
        self.special_terms.clear();
        self.display_tag_names.clear();
        self.tag_colors.clear();
        self.active_dir = None;
        self.selected_keys.clear();
        self.focused_index = None;
        self.anchor_index = None;
        self.expanded_tags.clear();
        self.collapsed_tag_groups.clear();
        self.expanded_dirs.clear();
        self.loaded_dir_children.clear();
        self.preview_rel_path = None;
        self.preview_data = None;
        self.thumb_paths.clear();
        self.pending_thumbs.clear();
        self.failed_thumbs.clear();
        self.thumb_cancel.store(true, Ordering::Relaxed);
        self.thumb_cancel = Arc::new(AtomicBool::new(false));
        self.thumb_epoch += 1;
        self.play_epoch += 1;
        self.audio_player.stop();
    }

    /// Opens a workspace instantaneously: verifies ONLY managed entries (O(managed)),
    /// reads ONLY the root directory (O(root children)), starts a scoped non-recursive
    /// watcher, and kicks off a parallel `rayon` background scan for global search & L2/L3.
    pub fn open_workspace_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.reset_workspace_state();

        if !is_workspace_root(path) {
            if path.is_dir() {
                self.workspace = None;
                self.uninitialized_dir = Some(path.to_path_buf());
                self.items.clear();
                self.tag_groups.clear();
                self.tags.clear();
                self.tag_tree.clear();
                self.tag_rows.clear();
                self.dir_rows.clear();
                self.missing_count = 0;
                self.status_flash = None;
            } else {
                self.status_flash = Some("invalid path".into());
            }
            cx.notify();
            return;
        }

        match Workspace::open(path) {
            Ok(mut ws) => {
                let verify = ws.verify_managed().unwrap_or_default();
                let root = ws.root().to_path_buf();
                self.media_dims_cache = ws.load_media_dims_cache().unwrap_or_default();
                self.recent.push(&root);
                self.uninitialized_dir = None;
                self.pending_reconcile_missing = !verify.newly_missing_ids.is_empty();
                self.reconcile_include_known = false;
                self.workspace = Some(ws);
                self.status_flash = None;

                self.reload_root_dirs();
                self.refresh_all(cx);
                for t in &self.tags {
                    if t.parent_id.is_none() {
                        self.expanded_tags.insert(t.id);
                    }
                }
                self.rebuild_tag_rows();
                self.start_watcher(cx);
                if !verify.stale_hashes.is_empty() {
                    self.spawn_fingerprint_job(verify.stale_hashes, cx);
                }
                self.spawn_background_scan(cx);
            }
            Err(err) => {
                self.status_flash = Some(err.to_string());
            }
        }
        cx.notify();
    }

    pub fn init_current_dir(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.uninitialized_dir.clone() else {
            return;
        };
        match Workspace::init_and_open(&dir) {
            Ok(ws) => {
                let root = ws.root().to_path_buf();
                self.recent.push(&root);
                self.uninitialized_dir = None;
                self.pending_reconcile_missing = false;
                self.workspace = Some(ws);
                self.status_flash = Some("initialized".into());
                self.reload_root_dirs();
                self.refresh_all(cx);
                self.start_watcher(cx);
                self.spawn_background_scan(cx);
            }
            Err(TaggyError::AlreadyInitialized(_)) => {
                self.open_workspace_path(&dir, cx);
                return;
            }
            Err(err) => {
                self.status_flash = Some(err.to_string());
            }
        }
        cx.notify();
    }

    pub fn prompt_open_workspace(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open Workspace".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            if let Some(first) = paths.into_iter().next() {
                let _ = this.update(cx, |app, cx| {
                    app.open_workspace_path(&first, cx);
                });
            }
        })
        .detach();
    }

    fn desired_watch_dirs(&self) -> Vec<PathBuf> {
        let Some(ws) = &self.workspace else {
            return Vec::new();
        };
        let mut dirs = Vec::new();
        // Highest priority: active_dir and its ancestor chain so the cap never evicts it.
        if let Some(active) = &self.active_dir {
            let mut cur = Some(active.as_str());
            while let Some(rel) = cur {
                dirs.push(join_rel_path(ws.root(), rel));
                cur = taggy_core::path::rel_parent(rel);
            }
        }
        if let Ok(managed) = ws.managed_watch_dirs() {
            dirs.extend(managed);
        }
        dirs
    }

    fn sync_watcher_dirs(&mut self) {
        let dirs = self.desired_watch_dirs();
        if let Some(w) = &mut self.watcher {
            w.update_watched_dirs(dirs);
        }
    }

    fn start_watcher(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let dev = ws.device_id();
        let ignores = ws.config().ignore_patterns.clone();
        let initial_dirs = self.desired_watch_dirs();
        let Ok((watcher, rx)) =
            WorkspaceWatcher::start(root, dev, ignores, initial_dirs, Duration::from_millis(320))
        else {
            return;
        };
        self.watcher = Some(watcher);
        let epoch = self.watcher_epoch;

        // Bridge blocking std::mpsc receiver to async_channel so idle watcher uses zero CPU.
        let (atx, arx) = async_channel::unbounded::<WatchEvent>();
        std::thread::spawn(move || {
            while let Ok(ev) = rx.recv() {
                if atx.send_blocking(ev).is_err() {
                    break;
                }
            }
        });

        cx.spawn(async move |this, cx| {
            while let Ok(first) = arx.recv().await {
                let mut fs_paths = Vec::new();
                let mut saw_fs = false;
                let mut saw_oplog = false;
                for ev in std::iter::once(first).chain(std::iter::from_fn(|| arx.try_recv().ok())) {
                    match ev {
                        WatchEvent::FsChanged(paths) => {
                            saw_fs = true;
                            fs_paths.extend(paths);
                        }
                        WatchEvent::OplogChanged => saw_oplog = true,
                    }
                }
                let ok = this
                    .update(cx, |app, cx| {
                        if app.watcher_epoch != epoch {
                            return false;
                        }
                        if saw_oplog {
                            if let Some(ws) = &mut app.workspace {
                                let _ = ws.sync_oplogs_if_needed();
                            }
                            app.refresh_all(cx);
                            app.sync_watcher_dirs();
                            app.status_flash = Some("synced".into());
                        }
                        if saw_fs {
                            let (need_scan, stale_hashes) = if let Some(ws) = &mut app.workspace {
                                match ws.verify_managed() {
                                    Ok(v) => (!v.newly_missing_ids.is_empty(), v.stale_hashes),
                                    Err(_) => (false, Vec::new()),
                                }
                            } else {
                                (false, Vec::new())
                            };
                            app.patch_path_index_from_fs(&fs_paths);
                            app.reload_active_dir_children();
                            app.refresh_items_cx(cx);
                            if !stale_hashes.is_empty() {
                                app.spawn_fingerprint_job(stale_hashes, cx);
                            }
                            if need_scan {
                                app.pending_reconcile_missing = true;
                                app.spawn_background_scan(cx);
                            }
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !ok {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn spawn_fingerprint_job(
        &mut self,
        items: Vec<(EntryId, EntryKind, String)>,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let max_bytes = ws.config().eager_hash_max_bytes;
        let epoch = self.scan_epoch;
        cx.spawn(async move |this, cx| {
            let fps = cx
                .background_executor()
                .spawn(async move { compute_entry_fingerprints(&root, max_bytes, &items) })
                .await;
            let _ = this.update(cx, |app, _| {
                if app.scan_epoch == epoch
                    && let Some(ws) = &mut app.workspace
                {
                    let _ = ws.apply_computed_fingerprints(&fps);
                }
            });
        })
        .detach();
    }

    /// Runs `disktree`-inspired parallel `rayon` scan off the UI thread.
    /// Coalesces overlapping requests so sustained writes never starve scans to death.
    pub fn spawn_background_scan(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            return;
        };
        if self.scanning {
            self.rescan_requested = true;
            return;
        }
        let cancel = self.scan_cancel.clone();
        self.scan_epoch += 1;
        let epoch = self.scan_epoch;
        self.scanning = true;

        let root = ws.root().to_path_buf();
        let cfg = ws.config().clone();
        cx.spawn(async move |this, cx| {
            let scanned = cx
                .background_executor()
                .spawn(async move { scan_workspace_parallel(&root, &cfg, &cancel) })
                .await;
            let lower: Vec<String> = scanned
                .iter()
                .map(|s| s.rel_path.to_lowercase())
                .collect();
            let _ = this.update(cx, |app, cx| {
                if app.scan_epoch != epoch {
                    return;
                }
                app.scanning = false;
                let scanned_arc = Arc::new(scanned);
                app.path_index = scanned_arc.clone();
                app.path_index_lower = Arc::new(lower);

                if app.pending_reconcile_missing {
                    let include_known = app.reconcile_include_known;
                    app.pending_reconcile_missing = false;
                    app.reconcile_include_known = false;
                    app.spawn_background_reconcile(scanned_arc, include_known, cx);
                } else if !app.is_browse_mode(cx) {
                    app.refresh_items_cx(cx);
                }
                if app.rescan_requested {
                    app.rescan_requested = false;
                    app.spawn_background_scan(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn spawn_background_reconcile(
        &mut self,
        scanned: Arc<Vec<ScannedItem>>,
        include_known: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let Ok(input) = ws.prepare_reconcile_missing(include_known) else {
            return;
        };
        if input.is_empty() {
            return;
        }
        let root = ws.root().to_path_buf();
        let epoch = self.scan_epoch;
        cx.spawn(async move |this, cx| {
            let plan = cx
                .background_executor()
                .spawn(async move { plan_reconcile_missing(&root, &input, &scanned) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.scan_epoch != epoch {
                    return;
                }
                if let Some(ws) = &mut app.workspace
                    && let Ok(rep) = ws.apply_reconcile_plan(plan)
                {
                    let changes = rep.moved_l2 + rep.moved_l3 + rep.marked_missing;
                    if changes > 0 {
                        app.status_flash = Some(format!("reconciled ({changes})"));
                    }
                }
                app.refresh_all(cx);
                app.sync_watcher_dirs();
                cx.notify();
            });
        })
        .detach();
    }

    pub fn reconcile_now(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let verify = ws.verify_managed().unwrap_or_default();
        self.pending_reconcile_missing =
            !verify.newly_missing_ids.is_empty() || !verify.known_missing_ids.is_empty();
        self.reconcile_include_known = true;
        if verify.synced_oplogs {
            self.status_flash = Some("synced".into());
        }
        if !verify.stale_hashes.is_empty() {
            self.spawn_fingerprint_job(verify.stale_hashes, cx);
        }
        self.reload_active_dir_children();
        self.refresh_all(cx);
        self.failed_thumbs.clear();
        self.sync_watcher_dirs();
        self.spawn_background_scan(cx);
        cx.notify();
    }

    fn patch_path_index_from_fs(&mut self, abs_paths: &[PathBuf]) {
        if self.path_index.is_empty() || abs_paths.is_empty() {
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        let root = ws.root();
        let cfg = ws.config();
        let mut items = (*self.path_index).clone();
        let mut lowers = (*self.path_index_lower).clone();
        let mut pos_by_rel: HashMap<String, usize> = items
            .iter()
            .enumerate()
            .map(|(i, s)| (s.rel_path.clone(), i))
            .collect();
        let mut changed = false;

        for abs in abs_paths {
            let Ok(rel) = normalize_rel_path(root, abs) else {
                continue;
            };
            self.meta_cache.remove(&rel);
            self.media_dims_cache.remove(&rel);
            if rel
                .split('/')
                .any(|seg| seg == taggy_core::path::TAGGY_DIR || cfg.should_ignore_name(seg))
            {
                continue;
            }
            let meta = std::fs::symlink_metadata(abs).ok();
            let valid_kind = meta.as_ref().and_then(|m| {
                if m.file_type().is_symlink() {
                    None
                } else if m.is_dir() {
                    if taggy_core::workspace_fs::is_nested_workspace_dir(root, abs) {
                        None
                    } else {
                        Some(EntryKind::Dir)
                    }
                } else if m.is_file() {
                    Some(EntryKind::File)
                } else {
                    None
                }
            });
            match (valid_kind, pos_by_rel.get(&rel).copied()) {
                (Some(kind), None) => {
                    #[cfg(unix)]
                    let ino = meta.as_ref().map(|m| {
                        use std::os::unix::fs::MetadataExt;
                        m.ino()
                    });
                    #[cfg(not(unix))]
                    let ino = None;
                    pos_by_rel.insert(rel.clone(), items.len());
                    lowers.push(rel.to_lowercase());
                    items.push(ScannedItem {
                        rel_path: rel,
                        kind,
                        ino,
                    });
                    changed = true;
                }
                (None, Some(idx)) => {
                    // Mark removed by replacing via swap_remove later; easiest: collect removals
                    items[idx].rel_path.clear();
                    changed = true;
                }
                _ => {}
            }
        }

        if changed {
            let mut new_items = Vec::with_capacity(items.len());
            let mut new_lowers = Vec::with_capacity(lowers.len());
            for (it, lw) in items.into_iter().zip(lowers) {
                if !it.rel_path.is_empty() {
                    new_items.push(it);
                    new_lowers.push(lw);
                }
            }
            self.path_index = Arc::new(new_items);
            self.path_index_lower = Arc::new(new_lowers);
        }
    }

    pub fn patch_path_index_add(&mut self, rel: String, kind: EntryKind) {
        if self.path_index.is_empty() {
            return;
        }
        if self.path_index.iter().any(|s| s.rel_path == rel) {
            return;
        }
        let mut items = (*self.path_index).clone();
        let mut lowers = (*self.path_index_lower).clone();
        lowers.push(rel.to_lowercase());
        items.push(ScannedItem {
            rel_path: rel,
            kind,
            ino: None,
        });
        self.path_index = Arc::new(items);
        self.path_index_lower = Arc::new(lowers);
    }

    pub fn patch_path_index_rename(&mut self, old_rel: &str, new_rel: &str) {
        if self.path_index.is_empty() {
            return;
        }
        let old_prefix = format!("{old_rel}/");
        let mut items = (*self.path_index).clone();
        let mut lowers = (*self.path_index_lower).clone();
        let mut changed = false;
        for (it, lw) in items.iter_mut().zip(lowers.iter_mut()) {
            if it.rel_path == old_rel {
                it.rel_path = new_rel.to_string();
                *lw = it.rel_path.to_lowercase();
                changed = true;
            } else if let Some(suffix) = it.rel_path.strip_prefix(&old_prefix) {
                it.rel_path = format!("{new_rel}/{suffix}");
                *lw = it.rel_path.to_lowercase();
                changed = true;
            }
        }
        if changed {
            self.path_index = Arc::new(items);
            self.path_index_lower = Arc::new(lowers);
        }
    }

    pub fn patch_path_index_remove(&mut self, rel: &str) {
        if self.path_index.is_empty() {
            return;
        }
        let prefix = format!("{rel}/");
        let mut new_items = Vec::with_capacity(self.path_index.len());
        let mut new_lowers = Vec::with_capacity(self.path_index_lower.len());
        for (it, lw) in self.path_index.iter().zip(self.path_index_lower.iter()) {
            if it.rel_path != rel && !it.rel_path.starts_with(&prefix) {
                new_items.push(it.clone());
                new_lowers.push(lw.clone());
            }
        }
        self.path_index = Arc::new(new_items);
        self.path_index_lower = Arc::new(new_lowers);
    }

    pub fn reload_root_dirs(&mut self) {
        if let Some(ws) = &self.workspace {
            let kids = ws.list_child_dirs(None).unwrap_or_default();
            self.loaded_dir_children.insert(String::new(), kids);
            self.rebuild_dir_rows();
        }
    }

    fn reload_active_dir_children(&mut self) {
        if let Some(ws) = &self.workspace {
            let key = self.active_dir.clone().unwrap_or_default();
            let dir_arg = if key.is_empty() {
                None
            } else {
                Some(key.as_str())
            };
            let kids = ws.list_child_dirs(dir_arg).unwrap_or_default();
            self.loaded_dir_children.insert(key, kids);
            self.rebuild_dir_rows();
        }
    }

    pub fn refresh_all(&mut self, cx: &App) {
        let Some(ws) = &self.workspace else {
            return;
        };
        self.tag_groups = ws.list_tag_groups().unwrap_or_default();
        self.tags = ws.list_tags().unwrap_or_default();
        self.tag_paths = build_tag_paths(&self.tags);
        self.display_tag_names = self
            .tags
            .iter()
            .map(|t| {
                (
                    t.id,
                    shortest_display_tag_path(t.id, &self.tags, &self.tag_paths),
                )
            })
            .collect();
        self.tag_colors = self
            .tags
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let col = t
                    .color
                    .as_deref()
                    .and_then(parse_hex_color)
                    .unwrap_or_else(|| c(TAG_PALETTE[i % TAG_PALETTE.len()]));
                (t.id, col)
            })
            .collect();
        self.tag_counts = ws.tag_counts().unwrap_or_default();
        self.missing_count = ws.missing_count().unwrap_or(0);
        self.rebuild_tag_rows();
        self.rebuild_dir_rows();
        self.refresh_items_cx(cx);
    }

    pub fn rebuild_tag_rows(&mut self) {
        self.tag_tree = build_sidebar_tag_tree(
            &self.tag_groups,
            &self.tags,
            &self.tag_paths,
            &self.tag_counts,
            &self.expanded_tags,
            &self.collapsed_tag_groups,
        );
        self.tag_rows = flatten_sidebar_tag_tree(&self.tag_tree);
    }

    pub fn rebuild_dir_rows(&mut self) {
        self.dir_rows = build_dir_tree_rows(&self.loaded_dir_children, &self.expanded_dirs);
    }

    pub fn refresh_items_cx(&mut self, cx: &App) {
        let Some(ws) = &self.workspace else {
            self.items.clear();
            return;
        };
        let search_text = self.search_input.read(cx).value().trim().to_string();

        // Case 1: Pure lazy directory browse (instant single-level read_dir + DB tags).
        if self.filter_chips.is_empty() && self.special_terms.is_empty() && search_text.is_empty() {
            self.items = ws
                .read_dir_merged(self.active_dir.as_deref(), self.sort_order)
                .unwrap_or_default();
            self.clamp_selection();
            return;
        }

        // Build full QuerySpec from search input + filter chips + special terms.
        let mut spec = if search_text.is_empty() {
            QuerySpec::all()
        } else {
            ws.parse_query(&search_text).unwrap_or_default()
        };
        spec.sort = self.sort_order;
        for chip in &self.filter_chips {
            let term = match (chip.negated, chip.direct_only) {
                (false, false) => Term::TagSubtree(chip.tag_id),
                (false, true) => Term::TagDirect(chip.tag_id),
                (true, false) => Term::NotTagSubtree(chip.tag_id),
                (true, true) => Term::NotTagDirect(chip.tag_id),
            };
            spec.groups.push(vec![term]);
        }
        for st in &self.special_terms {
            spec.groups.push(vec![st.clone()]);
        }
        if let Some(dir) = &self.active_dir {
            spec.dir_scope = Some(DirScope {
                rel_path: dir.clone(),
                recursive: self.dir_recursive,
            });
        }

        // Case 2: If every match MUST be a managed DB entry, execute directly in SQLite.
        let need_meta = spec_needs_meta(&spec);
        let need_dims = spec_needs_image_dims(&spec);
        if spec_requires_managed(&spec) {
            if need_dims {
                let mut missing_dims = Vec::new();
                if let Ok(managed_map) = ws.explicit_tags_by_path() {
                    for rel in managed_map.keys() {
                        if PreviewKind::classify(rel, false) == PreviewKind::Image
                            && !self.media_dims_cache.contains_key(rel)
                        {
                            missing_dims.push(rel.clone());
                        }
                    }
                }
                if !missing_dims.is_empty() {
                    if missing_dims.len() <= 64 {
                        self.probe_media_sync(missing_dims, true);
                    } else {
                        self.pending_probe = Some((missing_dims, true));
                    }
                }
            }
            if let Some(ws) = &self.workspace {
                self.items = ws
                    .query(&spec)
                    .unwrap_or_default()
                    .into_iter()
                    .map(BrowseItem::from)
                    .collect();
            }
            self.clamp_selection();
            return;
        }

        // Case 3: Query can match unmanaged disk files (`-tag`, `untagged`, `ext:`, `size:`, `date:`, `res:`, `orientation:`, text, etc.).
        // Evaluate full QuerySpec in memory over `path_index` (or single-level dir before scan completes).
        let managed_map = ws.explicit_tags_by_path().unwrap_or_default();
        let closure = ws.tag_closure_ancestors().unwrap_or_default();
        let dir_filter = self.active_dir.as_deref();
        let recursive = self.dir_recursive;
        let root = ws.root().to_path_buf();

        // Pre-lowercase any text terms once outside the loop.
        let lower_groups: Vec<Vec<(Term, Option<String>)>> = spec
            .groups
            .iter()
            .map(|g| {
                g.iter()
                    .map(|t| {
                        let lc = match t {
                            Term::Text(s) => Some(s.to_lowercase()),
                            _ => None,
                        };
                        (t.clone(), lc)
                    })
                    .collect()
            })
            .collect();

        // Split groups into cheap (no filesystem I/O) vs meta/image groups so we only probe matching candidates.
        let cheap_groups: Vec<Vec<(Term, Option<String>)>> = lower_groups
            .iter()
            .filter(|g| g.iter().all(|(t, _)| !term_needs_meta(t)))
            .cloned()
            .collect();

        let mut out = Vec::new();
        let mut to_probe: Vec<String> = Vec::new();
        const MAX_PROBE_BATCH: usize = 20_000;

        if !self.path_index.is_empty() {
            let mut candidates: Vec<(ScannedItem, Option<EntryId>, Vec<TagId>, String)> = Vec::new();
            for (item, rel_lower) in self.path_index.iter().zip(self.path_index_lower.iter()) {
                if !matches_dir_scope(&item.rel_path, dir_filter, recursive) {
                    continue;
                }
                let managed = managed_map.get(&item.rel_path);
                let explicit: &[TagId] = managed
                    .map(|(_, tags)| tags.as_slice())
                    .unwrap_or(&[]);
                if !cheap_groups.is_empty()
                    && !eval_groups_in_mem(
                        &cheap_groups,
                        item.kind,
                        EntryStatus::Present,
                        rel_lower,
                        explicit,
                        &closure,
                        None,
                        None,
                        None,
                    )
                {
                    continue;
                }
                if need_meta || need_dims {
                    let has_meta = self.meta_cache.contains_key(&item.rel_path);
                    let has_dims = !need_dims
                        || PreviewKind::classify(&item.rel_path, item.kind == EntryKind::Dir)
                            != PreviewKind::Image
                        || self.media_dims_cache.contains_key(&item.rel_path);
                    if (!has_meta || !has_dims) && to_probe.len() < MAX_PROBE_BATCH {
                        to_probe.push(item.rel_path.clone());
                    }
                }
                candidates.push((
                    item.clone(),
                    managed.map(|(id, _)| *id),
                    explicit.to_vec(),
                    rel_lower.clone(),
                ));
            }

            if !to_probe.is_empty() {
                if to_probe.len() <= 64 {
                    self.probe_media_sync(to_probe, need_dims);
                } else {
                    self.pending_probe = Some((to_probe, need_dims));
                }
            }

            for (item, entry_id, explicit, rel_lower) in candidates {
                let (size, mtime_ms) = self
                    .meta_cache
                    .get(&item.rel_path)
                    .map(|&(s, m)| (Some(s), Some(m)))
                    .unwrap_or((None, None));
                let dims = if need_dims {
                    self.media_dims_cache
                        .get(&item.rel_path)
                        .and_then(|(_, _, d)| *d)
                } else {
                    None
                };
                if eval_groups_in_mem(
                    &lower_groups,
                    item.kind,
                    EntryStatus::Present,
                    &rel_lower,
                    &explicit,
                    &closure,
                    size,
                    mtime_ms,
                    dims,
                ) {
                    out.push(BrowseItem {
                        entry_id,
                        kind: item.kind,
                        rel_path: item.rel_path,
                        size,
                        mtime_ms,
                        status: EntryStatus::Present,
                        explicit_tags: explicit,
                    });
                    if out.len() >= 5_000 {
                        break;
                    }
                }
            }
        } else {
            let dir_items = ws
                .read_dir_merged(dir_filter, SortOrder::NameAsc)
                .unwrap_or_default();
            if need_dims {
                for bi in &dir_items {
                    if bi.status == EntryStatus::Present
                        && PreviewKind::classify(&bi.rel_path, bi.kind == EntryKind::Dir)
                            == PreviewKind::Image
                        && !self.media_dims_cache.contains_key(&bi.rel_path)
                        && to_probe.len() < MAX_PROBE_BATCH
                    {
                        to_probe.push(bi.rel_path.clone());
                    }
                }
                if !to_probe.is_empty() {
                    if to_probe.len() <= 64 {
                        self.probe_media_sync(to_probe, true);
                    } else {
                        self.pending_probe = Some((to_probe, true));
                    }
                }
            }
            for bi in dir_items {
                let rel_lower = bi.rel_path.to_lowercase();
                let dims = if need_dims {
                    self.media_dims_cache
                        .get(&bi.rel_path)
                        .and_then(|(_, _, d)| *d)
                        .or_else(|| {
                            if bi.status == EntryStatus::Present
                                && PreviewKind::classify(&bi.rel_path, bi.kind == EntryKind::Dir)
                                    == PreviewKind::Image
                            {
                                let abs = join_rel_path(&root, &bi.rel_path);
                                probe_image_dimensions(&abs)
                            } else {
                                None
                            }
                        })
                } else {
                    None
                };
                if eval_groups_in_mem(
                    &lower_groups,
                    bi.kind,
                    bi.status,
                    &rel_lower,
                    &bi.explicit_tags,
                    &closure,
                    bi.size,
                    bi.mtime_ms,
                    dims,
                ) {
                    out.push(bi);
                }
            }
        }

        // Also include missing managed entries if the query can match them (`status:present` absent).
        if spec.groups.iter().all(|g| {
            g.iter()
                .all(|t| !matches!(t, Term::Status(EntryStatus::Present)))
        }) {
            let missing_spec = QuerySpec {
                groups: spec
                    .groups
                    .iter()
                    .cloned()
                    .chain(std::iter::once(vec![Term::Status(EntryStatus::Missing)]))
                    .collect(),
                dir_scope: spec.dir_scope.clone(),
                sort: spec.sort,
            };
            if let Some(ws) = &self.workspace
                && let Ok(missing_recs) = ws.query(&missing_spec)
            {
                let mut seen: HashSet<String> =
                    out.iter().map(|i| i.rel_path.clone()).collect();
                for rec in missing_recs {
                    if seen.insert(rec.rel_path.clone()) {
                        out.push(BrowseItem::from(rec));
                    }
                }
            }
        }

        taggy_core::workspace::sort_browse_items(&mut out, self.sort_order);
        self.items = out;
        self.clamp_selection();
    }

    fn probe_media_sync(&mut self, rels: Vec<String>, need_dims: bool) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let rows: Vec<MediaDimsRow> = probe_media_batch(&root, &rels, need_dims);
        let mut to_persist = Vec::new();
        for (rel, sz, mt, dims) in rows {
            self.meta_cache.insert(rel.clone(), (sz, mt));
            if need_dims && PreviewKind::classify(&rel, false) == PreviewKind::Image {
                self.media_dims_cache.insert(rel.clone(), (sz, mt, dims));
                to_persist.push((rel, sz, mt, dims));
            }
        }
        if !to_persist.is_empty() {
            let _ = ws.upsert_media_dims(&to_persist);
        }
    }

    pub fn flush_pending_probe(&mut self, cx: &mut Context<Self>) {
        if self.probing_media {
            return;
        }
        let Some((rels, need_dims)) = self.pending_probe.take() else {
            return;
        };
        let Some(ws) = &self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        self.probing_media = true;
        self.probe_epoch += 1;
        let epoch = self.probe_epoch;
        cx.spawn(async move |this, cx| {
            let rows = cx
                .background_executor()
                .spawn(async move { probe_media_batch(&root, &rels, need_dims) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.probe_epoch != epoch {
                    return;
                }
                app.probing_media = false;
                let mut to_persist = Vec::new();
                for (rel, sz, mt, dims) in rows {
                    app.meta_cache.insert(rel.clone(), (sz, mt));
                    if need_dims && PreviewKind::classify(&rel, false) == PreviewKind::Image {
                        app.media_dims_cache.insert(rel.clone(), (sz, mt, dims));
                        to_persist.push((rel, sz, mt, dims));
                    }
                }
                if !to_persist.is_empty()
                    && let Some(ws) = &mut app.workspace
                {
                    let _ = ws.upsert_media_dims(&to_persist);
                }
                app.refresh_items_cx(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn cycle_sort_order(&mut self, cx: &mut Context<Self>) {
        self.sort_order = match self.sort_order {
            SortOrder::NameAsc => SortOrder::NameDesc,
            SortOrder::NameDesc => SortOrder::SizeDesc,
            SortOrder::SizeDesc => SortOrder::ModifiedDesc,
            SortOrder::ModifiedDesc => SortOrder::NameAsc,
        };
        self.refresh_items_cx(cx);
        cx.notify();
    }

    pub fn open_context_menu(
        &mut self,
        target: ContextMenuTarget,
        pos: gpui_kit::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = Some(ContextMenuState { pos, target });
        cx.notify();
    }

    pub fn close_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() {
            cx.notify();
        }
    }

    pub fn rename_tag(&mut self, tag_id: TagId, new_name: &str, cx: &mut Context<Self>) {
        if let Some(ws) = &mut self.workspace {
            match ws.rename_tag(tag_id, new_name) {
                Ok(()) => self.refresh_all(cx),
                Err(err) => self.status_flash = Some(err.to_string()),
            }
        }
        cx.notify();
    }

    pub fn recolor_tag(&mut self, tag_id: TagId, color: Option<String>, cx: &mut Context<Self>) {
        if let Some(ws) = &mut self.workspace {
            match ws.recolor_tag(tag_id, color) {
                Ok(()) => self.refresh_all(cx),
                Err(err) => self.status_flash = Some(err.to_string()),
            }
        }
        cx.notify();
    }

    fn clamp_selection(&mut self) {
        let present_keys: HashSet<ItemKey> = self.items.iter().map(ItemKey::from_browse).collect();
        self.selected_keys.retain(|k| present_keys.contains(k));
        if self.items.is_empty() {
            self.focused_index = None;
        } else if let Some(idx) = self.focused_index
            && idx >= self.items.len()
        {
            self.focused_index = Some(self.items.len() - 1);
        }
    }

    // -------------------------------------------------------------------------
    // Filter Chips & Tree Interaction
    // -------------------------------------------------------------------------

    pub fn toggle_tag_expanded(&mut self, tag_id: TagId, cx: &mut Context<Self>) {
        if !self.expanded_tags.remove(&tag_id) {
            self.expanded_tags.insert(tag_id);
        }
        self.rebuild_tag_rows();
        cx.notify();
    }

    pub fn toggle_tag_group_expanded(&mut self, group_id: TagGroupId, cx: &mut Context<Self>) {
        if !self.collapsed_tag_groups.remove(&group_id) {
            self.collapsed_tag_groups.insert(group_id);
        }
        self.rebuild_tag_rows();
        cx.notify();
    }

    pub fn toggle_dir_expanded(&mut self, rel_path: String, cx: &mut Context<Self>) {
        if !self.expanded_dirs.remove(&rel_path) {
            if !self.loaded_dir_children.contains_key(&rel_path)
                && let Some(ws) = &self.workspace
            {
                let kids = ws.list_child_dirs(Some(&rel_path)).unwrap_or_default();
                self.loaded_dir_children.insert(rel_path.clone(), kids);
            }
            self.expanded_dirs.insert(rel_path);
        }
        self.rebuild_dir_rows();
        cx.notify();
    }

    pub fn set_tag_filter(
        &mut self,
        tag_id: TagId,
        direct_only: bool,
        negated: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(pos) = self.filter_chips.iter().position(|c| c.tag_id == tag_id) {
            let existing = &self.filter_chips[pos];
            if existing.direct_only == direct_only && existing.negated == negated {
                self.filter_chips.remove(pos);
            } else {
                self.filter_chips[pos].direct_only = direct_only;
                self.filter_chips[pos].negated = negated;
            }
        } else {
            let full_path = self.tag_paths.get(&tag_id).cloned().unwrap_or_default();
            self.filter_chips.push(TagFilterChip {
                tag_id,
                full_path,
                direct_only,
                negated,
            });
        }
        self.refresh_items_cx(cx);
        cx.notify();
    }

    pub fn cycle_tag_chip(&mut self, tag_id: TagId, cx: &mut Context<Self>) {
        if let Some(chip) = self.filter_chips.iter_mut().find(|c| c.tag_id == tag_id) {
            match (chip.negated, chip.direct_only) {
                (false, false) => chip.direct_only = true,
                (false, true) => {
                    chip.direct_only = false;
                    chip.negated = true;
                }
                _ => {
                    chip.negated = false;
                    chip.direct_only = false;
                }
            }
            self.refresh_items_cx(cx);
            cx.notify();
        }
    }

    pub fn remove_tag_chip(&mut self, tag_id: TagId, cx: &mut Context<Self>) {
        self.filter_chips.retain(|c| c.tag_id != tag_id);
        self.refresh_items_cx(cx);
        cx.notify();
    }

    pub fn toggle_special_term(&mut self, term: Term, cx: &mut Context<Self>) {
        if let Some(pos) = self.special_terms.iter().position(|t| t == &term) {
            self.special_terms.remove(pos);
        } else {
            self.special_terms.push(term);
        }
        self.refresh_items_cx(cx);
        cx.notify();
    }

    pub fn clear_all_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_chips.clear();
        self.special_terms.clear();
        self.active_dir = None;
        self.search_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.refresh_items_cx(cx);
        self.sync_watcher_dirs();
        cx.notify();
    }

    pub fn set_active_dir(&mut self, dir: Option<String>, cx: &mut Context<Self>) {
        if self.active_dir == dir {
            self.active_dir = None;
        } else {
            self.active_dir = dir;
        }
        self.cancel_pending_thumbs();
        self.refresh_items_cx(cx);
        self.sync_watcher_dirs();
        cx.notify();
    }

    pub fn go_parent_dir(&mut self, cx: &mut Context<Self>) {
        let next = self
            .active_dir
            .as_deref()
            .and_then(taggy_core::path::rel_parent)
            .map(ToString::to_string);
        self.active_dir = next;
        self.cancel_pending_thumbs();
        self.refresh_items_cx(cx);
        self.sync_watcher_dirs();
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Selection, Preview & Thumbnails
    // -------------------------------------------------------------------------

    pub fn select_row(&mut self, idx: usize, shift: bool, toggle: bool, cx: &mut Context<Self>) {
        if idx >= self.items.len() {
            return;
        }
        let key = ItemKey::from_browse(&self.items[idx]);
        if shift && let Some(anchor) = self.anchor_index {
            let (lo, hi) = if anchor <= idx {
                (anchor, idx)
            } else {
                (idx, anchor)
            };
            self.selected_keys.clear();
            for item in &self.items[lo..=hi] {
                self.selected_keys.insert(ItemKey::from_browse(item));
            }
        } else if toggle {
            if !self.selected_keys.remove(&key) {
                self.selected_keys.insert(key);
            }
            self.anchor_index = Some(idx);
        } else {
            self.selected_keys.clear();
            self.selected_keys.insert(key);
            self.anchor_index = Some(idx);
        }
        self.focused_index = Some(idx);
        self.refresh_preview(cx);
        cx.notify();
    }

    pub fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            return;
        }
        let next = match self.focused_index {
            None => 0,
            Some(cur) => (cur as isize + delta).clamp(0, self.items.len() as isize - 1) as usize,
        };
        let key = ItemKey::from_browse(&self.items[next]);
        self.selected_keys.clear();
        self.selected_keys.insert(key);
        self.focused_index = Some(next);
        self.anchor_index = Some(next);
        let offset = usize::from(self.active_dir.is_some() && self.is_browse_mode(cx));
        match self.view_mode {
            ViewMode::List => {
                self.list_scroll
                    .scroll_to_item(next + offset, gpui_kit::ScrollStrategy::Nearest);
            }
            ViewMode::Grid => {
                let cols = self.grid_cols.max(1);
                self.grid_scroll
                    .scroll_to_item((next + offset) / cols, gpui_kit::ScrollStrategy::Nearest);
            }
        }
        self.refresh_preview(cx);
        cx.notify();
    }

    pub fn move_vertical(&mut self, dir: isize, cx: &mut Context<Self>) {
        let step = match self.view_mode {
            ViewMode::List => dir,
            ViewMode::Grid => dir * self.grid_cols.max(1) as isize,
        };
        self.move_selection(step, cx);
    }

    pub fn move_horizontal(&mut self, dir: isize, cx: &mut Context<Self>) {
        match self.view_mode {
            ViewMode::Grid => self.move_selection(dir, cx),
            ViewMode::List => {
                if dir < 0 {
                    if self.active_dir.is_some() {
                        self.go_parent_dir(cx);
                    }
                } else if dir > 0
                    && let Some(item) = self.focused_item().cloned()
                    && item.kind == EntryKind::Dir
                    && item.status == EntryStatus::Present
                {
                    self.active_dir = Some(item.rel_path);
                    self.cancel_pending_thumbs();
                    self.refresh_items_cx(cx);
                    self.sync_watcher_dirs();
                    cx.notify();
                }
            }
        }
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selected_keys = self.items.iter().map(ItemKey::from_browse).collect();
        if self.focused_index.is_none() && !self.items.is_empty() {
            self.focused_index = Some(0);
        }
        cx.notify();
    }

    pub fn toggle_preview_drawer(&mut self, cx: &mut Context<Self>) {
        self.preview_open = !self.preview_open;
        if self.preview_open {
            self.refresh_preview(cx);
        }
        cx.notify();
    }

    pub fn play_audio(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.play_epoch += 1;
        let epoch = self.play_epoch;
        if let Some(done_rx) = self.audio_player.play(&path) {
            cx.spawn(async move |this, cx| {
                let _ = done_rx.recv().await;
                let _ = this.update(cx, |app, cx| {
                    if app.play_epoch == epoch {
                        app.audio_player.clear_finished(&path);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub fn stop_audio(&mut self, cx: &mut Context<Self>) {
        self.play_epoch += 1;
        self.audio_player.stop();
        cx.notify();
    }

    pub fn toggle_auto_audition(&mut self, cx: &mut Context<Self>) {
        self.auto_audition = !self.auto_audition;
        if !self.auto_audition {
            self.stop_audio(cx);
        } else if let Some(PreviewData::Audio { ref path, .. }) = self.preview_data {
            let p = path.clone();
            self.play_audio(p, cx);
        } else {
            cx.notify();
        }
    }

    pub fn refresh_preview(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.focused_item().cloned() else {
            self.preview_rel_path = None;
            self.preview_data = None;
            self.play_epoch += 1;
            self.audio_player.stop();
            return;
        };
        let Some(ws) = &self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let abs = join_rel_path(&root, &item.rel_path);
        let is_dir = item.kind == EntryKind::Dir;
        let kind = PreviewKind::classify(&item.rel_path, is_dir);

        if self.auto_audition {
            if kind == PreviewKind::Audio && item.status == EntryStatus::Present {
                self.play_audio(abs.clone(), cx);
            } else {
                self.play_epoch += 1;
                self.audio_player.stop();
            }
        }

        if !self.preview_open {
            return;
        }
        if self.preview_rel_path.as_deref() == Some(item.rel_path.as_str())
            && self.preview_data.is_some()
        {
            return;
        }
        self.preview_rel_path = Some(item.rel_path.clone());
        if item.status == EntryStatus::Missing {
            self.preview_data = Some(PreviewData::MetaOnly);
            return;
        }
        let rel = item.rel_path.clone();
        let rel_check = rel.clone();
        self.preview_data = Some(PreviewData::MetaOnly);
        cx.spawn(async move |this, cx| {
            let data = cx
                .background_executor()
                .spawn(async move { load_preview_in_workspace(Some(&root), &abs, &rel, is_dir) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.preview_rel_path.as_deref() == Some(rel_check.as_str()) {
                    app.preview_data = Some(data);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn cancel_pending_thumbs(&mut self) {
        self.thumb_cancel.store(true, Ordering::Relaxed);
        self.thumb_cancel = Arc::new(AtomicBool::new(false));
        self.thumb_epoch += 1;
        self.pending_thumbs.clear();
    }

    pub fn request_thumbnails_for_slice(
        &mut self,
        indices: std::ops::Range<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &self.workspace else {
            return;
        };
        const MAX_THUMB_CACHE: usize = 1_500;
        let root = ws.root().to_path_buf();
        struct ThumbJob {
            rel: String,
            abs: PathBuf,
            kind: PreviewKind,
            size: Option<u64>,
            mtime: Option<i64>,
        }
        let mut jobs: Vec<ThumbJob> = Vec::new();
        for idx in indices {
            let Some(item) = self.items.get(idx) else {
                continue;
            };
            if item.status != EntryStatus::Present {
                continue;
            }
            let pkind = PreviewKind::classify(&item.rel_path, item.kind == EntryKind::Dir);
            if !matches!(pkind, PreviewKind::Image | PreviewKind::Video)
                || self.thumb_paths.contains_key(&item.rel_path)
                || self.pending_thumbs.contains(&item.rel_path)
                || self.failed_thumbs.contains(&item.rel_path)
            {
                continue;
            }
            let abs = join_rel_path(&root, &item.rel_path);
            jobs.push(ThumbJob {
                rel: item.rel_path.clone(),
                abs,
                kind: pkind,
                size: item.size,
                mtime: item.mtime_ms,
            });
        }
        if jobs.is_empty() {
            return;
        }
        for job in &jobs {
            self.pending_thumbs.insert(job.rel.clone());
        }
        let cancel = self.thumb_cancel.clone();
        let epoch = self.thumb_epoch;
        cx.spawn(async move |this, cx| {
            let results = cx
                .background_executor()
                .spawn(async move {
                    let mut out = Vec::with_capacity(jobs.len());
                    for job in jobs {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let (sz, mt) = match (job.size, job.mtime) {
                            (Some(s), Some(m)) => (s, m),
                            _ => match std::fs::symlink_metadata(&job.abs) {
                                Ok(meta) => {
                                    let m = meta
                                        .modified()
                                        .ok()
                                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                        .map(|d| d.as_millis() as i64)
                                        .unwrap_or(0);
                                    (job.size.unwrap_or(meta.len()), job.mtime.unwrap_or(m))
                                }
                                Err(_) => (job.size.unwrap_or(0), job.mtime.unwrap_or(0)),
                            },
                        };
                        let hash = blake3_short(&job.rel);
                        let key = format!("{hash}_{sz}_{mt}");
                        let thumb = match job.kind {
                            PreviewKind::Video => {
                                ensure_video_thumbnail(&root, &job.abs, &key, 256)
                            }
                            _ => ensure_thumbnail(&root, &job.abs, &key),
                        };
                        out.push((job.rel, thumb));
                    }
                    out
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.thumb_epoch != epoch {
                    return;
                }
                if app.thumb_paths.len() > MAX_THUMB_CACHE {
                    app.thumb_paths.clear();
                }
                let mut changed = false;
                for (rel, thumb) in results {
                    app.pending_thumbs.remove(&rel);
                    if let Some(p) = thumb {
                        app.thumb_paths.insert(rel, p);
                        changed = true;
                    } else {
                        app.failed_thumbs.insert(rel);
                    }
                }
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn focused_item(&self) -> Option<&BrowseItem> {
        self.focused_index.and_then(|i| self.items.get(i))
    }

    pub fn selected_or_focused_targets(&self) -> Vec<(Option<EntryId>, String, EntryKind)> {
        if !self.selected_keys.is_empty() {
            self.items
                .iter()
                .filter(|item| self.selected_keys.contains(&ItemKey::from_browse(item)))
                .map(|item| (item.entry_id, item.rel_path.clone(), item.kind))
                .collect()
        } else if let Some(item) = self.focused_item() {
            vec![(item.entry_id, item.rel_path.clone(), item.kind)]
        } else {
            Vec::new()
        }
    }

    pub fn open_selected_entry(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let Some(item) = self.focused_item().cloned() else {
            return;
        };
        if item.status == EntryStatus::Missing {
            self.status_flash = Some("missing".into());
            cx.notify();
            return;
        }
        if item.kind == EntryKind::Dir {
            self.active_dir = Some(item.rel_path);
            self.refresh_items_cx(cx);
            self.sync_watcher_dirs();
            cx.notify();
            return;
        }
        let abs = join_rel_path(ws.root(), &item.rel_path);
        if let Err(err) = open::that(&abs) {
            self.status_flash = Some(err.to_string());
            cx.notify();
        }
    }

    pub fn trash_selected_entries(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let targets: Vec<BrowseItem> = self
            .items
            .iter()
            .filter(|i| self.selected_keys.contains(&ItemKey::from_browse(i)))
            .cloned()
            .collect();
        if targets.is_empty() {
            return;
        }
        let mut trashed = 0;
        let mut removed_paths = Vec::new();
        for item in targets {
            if item.status == EntryStatus::Missing
                && let Some(eid) = item.entry_id
            {
                let _ = ws.purge_missing(eid);
                trashed += 1;
                continue;
            }
            let abs = join_rel_path(ws.root(), &item.rel_path);
            if trash::delete(&abs).is_ok() {
                removed_paths.push(item.rel_path);
                trashed += 1;
            }
        }
        if trashed > 0 {
            for rel in &removed_paths {
                self.patch_path_index_remove(rel);
            }
            self.reconcile_now(cx);
        }
    }

    pub fn copy_selected_paths(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let paths: Vec<PathBuf> = self
            .items
            .iter()
            .filter(|i| {
                self.selected_keys.contains(&ItemKey::from_browse(i))
                    && i.status == EntryStatus::Present
            })
            .map(|i| join_rel_path(ws.root(), &i.rel_path))
            .collect();
        if paths.is_empty() {
            return;
        }
        let item = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                paths.into_iter().collect(),
            ))],
        };
        cx.write_to_clipboard(item);
        self.status_flash = Some("copied".into());
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Tagging & Drag Operations
    // -------------------------------------------------------------------------

    pub fn apply_quick_tag_text(&mut self, raw: &str, cx: &mut Context<Self>) {
        let path = raw.trim();
        if path.is_empty() {
            return;
        }
        let targets = self.selected_or_focused_targets();
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.ensure_tag_path(path) {
            Ok(tid) => {
                let mut fp_jobs = Vec::new();
                for (eid, rel, kind) in targets {
                    let was_unmanaged = eid.is_none();
                    let entry_id = match eid {
                        Some(id) => {
                            let _ = ws.tag_entry(id, tid);
                            Some(id)
                        }
                        None => ws.tag_path(&rel, kind, tid).ok(),
                    };
                    if was_unmanaged
                        && let Some(id) = entry_id
                        && kind == EntryKind::File
                    {
                        fp_jobs.push((id, kind, rel));
                    }
                }
                self.refresh_all(cx);
                self.sync_watcher_dirs();
                if !fp_jobs.is_empty() {
                    self.spawn_fingerprint_job(fp_jobs, cx);
                }
                self.status_flash = Some(format!("+{path}"));
            }
            Err(err) => {
                self.status_flash = Some(err.to_string());
            }
        }
        cx.notify();
    }

    pub fn tag_dragged_items(
        &mut self,
        targets: &[(Option<EntryId>, String, EntryKind)],
        tag_id: TagId,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let mut fp_jobs = Vec::new();
        for (eid, rel, kind) in targets {
            let was_unmanaged = eid.is_none();
            let entry_id = match eid {
                Some(id) => {
                    let _ = ws.tag_entry(*id, tag_id);
                    Some(*id)
                }
                None => ws.tag_path(rel, *kind, tag_id).ok(),
            };
            if was_unmanaged
                && let Some(id) = entry_id
                && *kind == EntryKind::File
            {
                fp_jobs.push((id, *kind, rel.clone()));
            }
        }
        self.refresh_all(cx);
        self.sync_watcher_dirs();
        if !fp_jobs.is_empty() {
            self.spawn_fingerprint_job(fp_jobs, cx);
        }
        cx.notify();
    }

    pub fn move_dragged_items(
        &mut self,
        targets: &[(Option<EntryId>, String, EntryKind)],
        dest_dir: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let mut moved = Vec::new();
        let mut last_err = None;
        if let Some(ws) = &mut self.workspace {
            for (_, rel, _) in targets {
                match ws.move_path(rel, dest_dir) {
                    Ok(new_rel) => {
                        if new_rel != *rel {
                            moved.push((rel.clone(), new_rel));
                        }
                    }
                    Err(err) => {
                        last_err = Some(err.to_string());
                    }
                }
            }
        }
        if !moved.is_empty() {
            for (old_rel, new_rel) in &moved {
                self.patch_path_index_rename(old_rel, new_rel);
            }
            self.reload_active_dir_children();
            self.refresh_all(cx);
            self.sync_watcher_dirs();
            self.status_flash = Some(format!("moved ({})", moved.len()));
        } else if let Some(err) = last_err {
            self.status_flash = Some(err);
        }
        cx.notify();
    }

    pub fn untag_entry(&mut self, entry_id: EntryId, tag_id: TagId, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let _ = ws.untag_entry(entry_id, tag_id);
        self.refresh_all(cx);
        cx.notify();
    }

    pub fn promote_entry_tag(&mut self, entry_id: EntryId, tag_id: TagId, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let _ = ws.promote_entry_tag_to_parent(entry_id, tag_id);
        self.refresh_all(cx);
        cx.notify();
    }

    pub fn move_tag(&mut self, tag_id: TagId, new_parent: Option<TagId>, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.move_tag(tag_id, new_parent) {
            Ok(()) => {
                if let Some(pid) = new_parent {
                    self.expanded_tags.insert(pid);
                }
                self.refresh_all(cx);
            }
            Err(err) => {
                self.status_flash = Some(err.to_string());
            }
        }
        cx.notify();
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn reorder_tag(
        &mut self,
        tag_id: TagId,
        new_parent: Option<TagId>,
        before: Option<TagId>,
        after: Option<TagId>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.reorder_tag(tag_id, new_parent, before, after) {
            Ok(()) => {
                if let Some(pid) = new_parent {
                    self.expanded_tags.insert(pid);
                }
                self.refresh_all(cx);
            }
            Err(err) => {
                self.status_flash = Some(err.to_string());
            }
        }
        cx.notify();
    }

    pub fn reorder_tag_in_container(
        &mut self,
        tag_id: TagId,
        new_parent: Option<TagId>,
        new_group: Option<TagGroupId>,
        before: Option<SidebarItemId>,
        after: Option<SidebarItemId>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.reorder_tag_in_container(tag_id, new_parent, new_group, before, after) {
            Ok(()) => {
                if let Some(pid) = new_parent {
                    self.expanded_tags.insert(pid);
                }
                if let Some(gid) = new_group {
                    self.collapsed_tag_groups.remove(&gid);
                }
                self.refresh_all(cx);
            }
            Err(err) => {
                self.status_flash = Some(err.to_string());
            }
        }
        cx.notify();
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn create_tag_group(&mut self, name: &str, cx: &mut Context<Self>) -> Option<TagGroupId> {
        self.create_tag_group_in(None, None, name, cx)
    }

    pub fn create_tag_group_in(
        &mut self,
        parent_tag_id: Option<TagId>,
        parent_group_id: Option<TagGroupId>,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Option<TagGroupId> {
        let ws = self.workspace.as_mut()?;
        match ws.create_tag_group_in(parent_tag_id, parent_group_id, name) {
            Ok(gid) => {
                if let Some(pid) = parent_tag_id {
                    self.expanded_tags.insert(pid);
                }
                if let Some(pgid) = parent_group_id {
                    self.collapsed_tag_groups.remove(&pgid);
                }
                self.collapsed_tag_groups.remove(&gid);
                self.refresh_all(cx);
                cx.notify();
                Some(gid)
            }
            Err(err) => {
                self.status_flash = Some(err.to_string());
                cx.notify();
                None
            }
        }
    }

    pub fn rename_tag_group(
        &mut self,
        group_id: TagGroupId,
        new_name: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.rename_tag_group(group_id, new_name) {
            Ok(()) => self.refresh_all(cx),
            Err(err) => self.status_flash = Some(err.to_string()),
        }
        cx.notify();
    }

    pub fn delete_tag_group(&mut self, group_id: TagGroupId, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.delete_tag_group(group_id) {
            Ok(()) => {
                self.collapsed_tag_groups.remove(&group_id);
                self.refresh_all(cx);
            }
            Err(err) => self.status_flash = Some(err.to_string()),
        }
        cx.notify();
    }

    pub fn move_tag_group(
        &mut self,
        group_id: TagGroupId,
        new_parent_group_id: Option<TagGroupId>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.move_tag_group(group_id, new_parent_group_id) {
            Ok(()) => {
                if let Some(pgid) = new_parent_group_id {
                    self.collapsed_tag_groups.remove(&pgid);
                }
                self.refresh_all(cx);
            }
            Err(err) => self.status_flash = Some(err.to_string()),
        }
        cx.notify();
    }

    pub fn reorder_tag_group_in(
        &mut self,
        group_id: TagGroupId,
        new_parent_group_id: Option<TagGroupId>,
        before: Option<SidebarItemId>,
        after: Option<SidebarItemId>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.reorder_tag_group_in(group_id, new_parent_group_id, before, after) {
            Ok(()) => {
                if let Some(pgid) = new_parent_group_id {
                    self.collapsed_tag_groups.remove(&pgid);
                }
                self.refresh_all(cx);
            }
            Err(err) => self.status_flash = Some(err.to_string()),
        }
        cx.notify();
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn reorder_tag_group(
        &mut self,
        group_id: TagGroupId,
        before: Option<TagGroupId>,
        after: Option<TagGroupId>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.reorder_tag_group(group_id, before, after) {
            Ok(()) => self.refresh_all(cx),
            Err(err) => self.status_flash = Some(err.to_string()),
        }
        cx.notify();
    }

    pub fn nudge_tag_group_order(
        &mut self,
        group_id: TagGroupId,
        delta: isize,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.nudge_tag_group_order(group_id, delta) {
            Ok(()) => self.refresh_all(cx),
            Err(err) => self.status_flash = Some(err.to_string()),
        }
        cx.notify();
    }

    pub fn set_tag_group(
        &mut self,
        tag_id: TagId,
        group_id: Option<TagGroupId>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.set_tag_group(tag_id, group_id) {
            Ok(()) => {
                if let Some(gid) = group_id {
                    if let Some(g) = self.tag_groups.iter().find(|g| g.id == gid)
                        && let Some(pid) = g.parent_tag_id
                    {
                        self.expanded_tags.insert(pid);
                    }
                    self.collapsed_tag_groups.remove(&gid);
                }
                self.refresh_all(cx);
            }
            Err(err) => self.status_flash = Some(err.to_string()),
        }
        cx.notify();
    }

    pub fn assign_group_candidates(
        &self,
        tag_id: TagId,
        raw: &str,
    ) -> Vec<AssignGroupCandidate> {
        let trimmed = raw.trim();
        let lower = trimmed.to_lowercase();
        let tag_parent_id = self
            .tags
            .iter()
            .find(|t| t.id == tag_id)
            .and_then(|t| t.parent_id);
        let group_paths = build_group_paths(&self.tag_groups);
        let scoped: Vec<(&TagGroupRecord, String)> = self
            .tag_groups
            .iter()
            .filter(|g| g.parent_tag_id == tag_parent_id)
            .map(|g| {
                let path = group_paths.get(&g.id).cloned().unwrap_or_else(|| g.name.clone());
                (g, path)
            })
            .collect();
        let mut out: Vec<AssignGroupCandidate> = scoped
            .iter()
            .filter(|(g, path)| {
                lower.is_empty()
                    || g.name.to_lowercase().contains(&lower)
                    || path.to_lowercase().contains(&lower)
            })
            .map(|(g, path)| AssignGroupCandidate::Existing(g.id, path.clone()))
            .collect();
        if lower.is_empty() || "ungrouped".contains(&lower) {
            out.push(AssignGroupCandidate::Ungrouped);
        }
        let exact = !trimmed.is_empty()
            && (scoped.iter().any(|(g, path)| {
                g.name.eq_ignore_ascii_case(trimmed) || path.eq_ignore_ascii_case(trimmed)
            }) || trimmed.eq_ignore_ascii_case("ungrouped"));
        if !trimmed.is_empty() && !exact {
            out.push(AssignGroupCandidate::CreateNew(trimmed.to_string()));
        }
        out
    }

    pub fn apply_assign_group_candidate(
        &mut self,
        tag_id: TagId,
        cand: AssignGroupCandidate,
        cx: &mut Context<Self>,
    ) {
        match cand {
            AssignGroupCandidate::Existing(gid, _) => self.set_tag_group(tag_id, Some(gid), cx),
            AssignGroupCandidate::Ungrouped => self.set_tag_group(tag_id, None, cx),
            AssignGroupCandidate::CreateNew(name) => {
                let parent_tag_id = self
                    .tags
                    .iter()
                    .find(|t| t.id == tag_id)
                    .and_then(|t| t.parent_id);
                if let Some(gid) = self.create_tag_group_in(parent_tag_id, None, &name, cx) {
                    self.set_tag_group(tag_id, Some(gid), cx);
                }
            }
        }
    }

    pub fn nudge_tag_order(&mut self, tag_id: TagId, delta: isize, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.nudge_tag_order(tag_id, delta) {
            Ok(()) => {
                self.refresh_all(cx);
            }
            Err(err) => {
                self.status_flash = Some(err.to_string());
            }
        }
        cx.notify();
    }

    pub fn delete_tag(&mut self, tag_id: TagId, mode: DeleteTagMode, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.delete_tag(tag_id, mode) {
            Ok(()) => {
                self.filter_chips.retain(|c| c.tag_id != tag_id);
                self.refresh_all(cx);
            }
            Err(err) => {
                self.status_flash = Some(err.to_string());
            }
        }
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Modal Helpers
    // -------------------------------------------------------------------------

    pub fn open_modal(
        &mut self,
        kind: ModalKind,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.modal = kind;
        self.context_menu = None;
        self.modal_cursor = 0;
        self.modal_cursor_moved = false;
        let val = initial.to_string();
        self.modal_input.update(cx, |s, cx| {
            s.set_value(val, window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    pub fn close_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() && self.modal == ModalKind::None {
            cx.notify();
            return;
        }
        self.modal = ModalKind::None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub fn quick_tag_candidates(&self, raw: &str) -> Vec<QuickTagCandidate> {
        let trimmed = raw.trim();
        let lower = trimmed.to_lowercase();
        let mut out: Vec<String> = self
            .tag_paths
            .values()
            .filter(|fp| lower.is_empty() || fp.to_lowercase().contains(&lower))
            .cloned()
            .collect();
        out.sort_by_key(|s| s.to_lowercase());
        out.truncate(12);
        let exact = !trimmed.is_empty()
            && self
                .tag_paths
                .values()
                .any(|fp| fp.eq_ignore_ascii_case(trimmed));
        let mut candidates: Vec<QuickTagCandidate> =
            out.into_iter().map(QuickTagCandidate::Existing).collect();
        if !trimmed.is_empty() && !exact {
            candidates.push(QuickTagCandidate::CreateNew(trimmed.to_string()));
        }
        candidates
    }

    pub fn modal_item_count(&self, cx: &App) -> usize {
        let query = self.modal_input.read(cx).value().to_string();
        match &self.modal {
            ModalKind::QuickTag => self.quick_tag_candidates(&query).len(),
            ModalKind::AssignTagGroup(tid) => self.assign_group_candidates(*tid, &query).len(),
            ModalKind::CommandPalette => self.filtered_commands(query.trim()).len(),
            ModalKind::QuickJump => self.filtered_quick_jump(query.trim()).len(),
            _ => 0,
        }
    }

    pub fn move_modal_cursor(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.modal_item_count(cx);
        if count == 0 {
            self.modal_cursor = 0;
            return;
        }
        let next = (self.modal_cursor as isize + delta).rem_euclid(count as isize) as usize;
        self.modal_cursor = next;
        self.modal_cursor_moved = true;
        cx.notify();
    }

    pub fn autocomplete_quick_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal != ModalKind::QuickTag {
            return;
        }
        let query = self.modal_input.read(cx).value().to_string();
        let candidates = self.quick_tag_candidates(&query);
        if let Some(cand) = candidates.get(self.modal_cursor) {
            let text = cand.text().to_string();
            self.modal_input.update(cx, |s, cx| {
                s.set_value(text, window, cx);
            });
            self.modal_cursor = 0;
            self.modal_cursor_moved = false;
            cx.notify();
        }
    }

    pub fn jump_to_quick_item(
        &mut self,
        item: QuickJumpItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_modal(window, cx);
        match item {
            QuickJumpItem::Path(rel_path) => {
                let parent = taggy_core::path::rel_parent(&rel_path).map(ToString::to_string);
                self.active_dir = parent;
                self.filter_chips.clear();
                self.special_terms.clear();
                self.search_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.cancel_pending_thumbs();
                self.refresh_items_cx(cx);
                self.sync_watcher_dirs();
                if let Some(idx) = self.items.iter().position(|i| i.rel_path == rel_path) {
                    let key = ItemKey::from_browse(&self.items[idx]);
                    self.selected_keys.clear();
                    self.selected_keys.insert(key);
                    self.focused_index = Some(idx);
                    self.anchor_index = Some(idx);
                    let offset = usize::from(self.active_dir.is_some() && self.is_browse_mode(cx));
                    self.list_scroll
                        .scroll_to_item(idx + offset, gpui_kit::ScrollStrategy::Center);
                    self.refresh_preview(cx);
                }
            }
            QuickJumpItem::Tag(tid) => {
                self.set_tag_filter(tid, false, false, cx);
            }
        }
        cx.notify();
    }

    pub fn submit_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.modal_input.read(cx).value().to_string();
        let trimmed = text.trim().to_string();
        let kind = self.modal.clone();

        match kind {
            ModalKind::None => (),
            ModalKind::QuickTag => {
                let candidates = self.quick_tag_candidates(&trimmed);
                if let Some(cand) = candidates
                    .get(self.modal_cursor)
                    .or_else(|| candidates.first())
                {
                    let target = cand.text().to_string();
                    self.apply_quick_tag_text(&target, cx);
                } else if !trimmed.is_empty() {
                    self.apply_quick_tag_text(&trimmed, cx);
                }
                self.close_modal(window, cx);
            }
            ModalKind::CommandPalette => {
                let cmds = self.filtered_commands(&trimmed);
                if let Some(cmd) = cmds.get(self.modal_cursor).or_else(|| cmds.first()) {
                    let id = cmd.id;
                    self.close_modal(window, cx);
                    self.run_command(id, window, cx);
                } else {
                    self.close_modal(window, cx);
                }
            }
            ModalKind::QuickJump => {
                let items = self.filtered_quick_jump(&trimmed);
                if let Some(item) = items.get(self.modal_cursor).or_else(|| items.first()) {
                    self.jump_to_quick_item(item.clone(), window, cx);
                } else {
                    self.close_modal(window, cx);
                }
            }
            ModalKind::RenamePath(old_rel) => {
                if !trimmed.is_empty()
                    && let Some(ws) = &mut self.workspace
                {
                    match ws.rename_path(&old_rel, &trimmed) {
                        Ok(new_rel) => {
                            self.patch_path_index_rename(&old_rel, &new_rel);
                            self.reload_active_dir_children();
                            self.refresh_all(cx);
                        }
                        Err(err) => self.status_flash = Some(err.to_string()),
                    }
                }
                self.close_modal(window, cx);
            }
            ModalKind::NewFolder => {
                if !trimmed.is_empty() {
                    let parent = self.active_dir.clone();
                    if let Some(ws) = &mut self.workspace {
                        match ws.create_dir(parent.as_deref(), &trimmed) {
                            Ok(new_rel) => {
                                self.patch_path_index_add(new_rel, EntryKind::Dir);
                                self.reload_active_dir_children();
                                self.refresh_all(cx);
                            }
                            Err(err) => self.status_flash = Some(err.to_string()),
                        }
                    }
                }
                self.close_modal(window, cx);
            }
            ModalKind::NewTag(parent_id) => {
                if !trimmed.is_empty()
                    && let Some(ws) = &mut self.workspace
                {
                    let res = if trimmed.contains('/') && parent_id.is_none() {
                        ws.ensure_tag_path(&trimmed)
                    } else {
                        ws.create_tag(parent_id, &trimmed, None)
                    };
                    match res {
                        Ok(_) => {
                            if let Some(pid) = parent_id {
                                self.expanded_tags.insert(pid);
                            }
                            self.refresh_all(cx);
                        }
                        Err(err) => self.status_flash = Some(err.to_string()),
                    }
                }
                self.close_modal(window, cx);
            }
            ModalKind::NewTagGroup {
                parent_tag_id,
                parent_group_id,
            } => {
                if !trimmed.is_empty() {
                    self.create_tag_group_in(parent_tag_id, parent_group_id, &trimmed, cx);
                }
                self.close_modal(window, cx);
            }
            ModalKind::RenameTagGroup(group_id) => {
                if !trimmed.is_empty() {
                    self.rename_tag_group(group_id, &trimmed, cx);
                }
                self.close_modal(window, cx);
            }
            ModalKind::NewTagInGroup(group_id) => {
                if !trimmed.is_empty()
                    && let Some(ws) = &mut self.workspace
                {
                    let res = if trimmed.contains('/') {
                        ws.ensure_tag_path_in_group(group_id, &trimmed)
                    } else {
                        ws.create_tag_in_group(Some(group_id), &trimmed, None)
                    };
                    match res {
                        Ok(_) => {
                            if let Some(g) = self.tag_groups.iter().find(|g| g.id == group_id)
                                && let Some(pid) = g.parent_tag_id
                            {
                                self.expanded_tags.insert(pid);
                            }
                            self.collapsed_tag_groups.remove(&group_id);
                            self.refresh_all(cx);
                        }
                        Err(err) => self.status_flash = Some(err.to_string()),
                    }
                }
                self.close_modal(window, cx);
            }
            ModalKind::AssignTagGroup(tag_id) => {
                let cands = self.assign_group_candidates(tag_id, &trimmed);
                if let Some(cand) = cands.get(self.modal_cursor).or_else(|| cands.first()) {
                    self.apply_assign_group_candidate(tag_id, cand.clone(), cx);
                }
                self.close_modal(window, cx);
            }
            ModalKind::RenameTag(tag_id) => {
                if !trimmed.is_empty() {
                    self.rename_tag(tag_id, &trimmed, cx);
                }
                self.close_modal(window, cx);
            }
            ModalKind::RecolorTag(tag_id) => {
                let color = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                };
                self.recolor_tag(tag_id, color, cx);
                self.close_modal(window, cx);
            }
            ModalKind::MergeTag(source_id) => {
                if !trimmed.is_empty()
                    && let Some(ws) = &mut self.workspace
                {
                    match ws.resolve_tag_path(&trimmed) {
                        Ok(Some(target_id)) => match ws.merge_tags(source_id, target_id) {
                            Ok(()) => {
                                self.filter_chips.retain(|c| c.tag_id != source_id);
                                self.refresh_all(cx);
                                self.status_flash = Some(format!("merged → {trimmed}"));
                            }
                            Err(err) => self.status_flash = Some(err.to_string()),
                        },
                        Ok(None) => {
                            self.status_flash = Some(format!("tag not found: {trimmed}"));
                        }
                        Err(err) => self.status_flash = Some(err.to_string()),
                    }
                }
                self.close_modal(window, cx);
            }
            ModalKind::RelinkEntry(eid) => {
                if !trimmed.is_empty()
                    && let Some(ws) = &mut self.workspace
                {
                    match ws.relink_missing(eid, &trimmed) {
                        Ok(()) => {
                            self.refresh_all(cx);
                            self.sync_watcher_dirs();
                        }
                        Err(err) => self.status_flash = Some(err.to_string()),
                    }
                }
                self.close_modal(window, cx);
            }
        }
    }

    pub fn filtered_commands(&self, filter: &str) -> Vec<CommandItem> {
        let f = filter.to_lowercase();
        ALL_COMMANDS
            .iter()
            .copied()
            .filter(|c| f.is_empty() || c.label.to_lowercase().contains(&f))
            .collect()
    }

    pub fn filtered_quick_jump(&self, filter: &str) -> Vec<QuickJumpItem> {
        let f = filter.to_lowercase();
        let mut out = Vec::new();
        if !self.path_index.is_empty() {
            for s in self.path_index.iter() {
                if f.is_empty() || s.rel_path.to_lowercase().contains(&f) {
                    out.push(QuickJumpItem::Path(s.rel_path.clone()));
                    if out.len() >= 18 {
                        break;
                    }
                }
            }
        } else {
            for i in &self.items {
                if f.is_empty() || i.rel_path.to_lowercase().contains(&f) {
                    out.push(QuickJumpItem::Path(i.rel_path.clone()));
                    if out.len() >= 18 {
                        break;
                    }
                }
            }
        }
        for row in &self.tag_rows {
            if let SidebarTagRow::Tag(tag_row) = row
                && (f.is_empty() || tag_row.full_path.to_lowercase().contains(&f))
            {
                out.push(QuickJumpItem::Tag(tag_row.tag_id));
                if out.len() >= 28 {
                    break;
                }
            }
        }
        out
    }

    pub fn run_command(&mut self, id: CommandId, window: &mut Window, cx: &mut Context<Self>) {
        match id {
            CommandId::OpenWorkspace => self.prompt_open_workspace(cx),
            CommandId::InitWorkspace => self.init_current_dir(cx),
            CommandId::NewFolder => self.open_modal(ModalKind::NewFolder, "", window, cx),
            CommandId::NewTag => self.open_modal(ModalKind::NewTag(None), "", window, cx),
            CommandId::NewTagGroup => self.open_modal(
                ModalKind::NewTagGroup {
                    parent_tag_id: None,
                    parent_group_id: None,
                },
                "",
                window,
                cx,
            ),
            CommandId::Reconcile => self.reconcile_now(cx),
            CommandId::ReplayOplogs => {
                if let Some(ws) = &mut self.workspace {
                    let _ = ws.replay_oplogs();
                    self.refresh_all(cx);
                    self.sync_watcher_dirs();
                    self.status_flash = Some("replayed".into());
                    cx.notify();
                }
            }
            CommandId::FilterMissing => {
                self.toggle_special_term(Term::Status(EntryStatus::Missing), cx);
            }
            CommandId::FilterUntagged => {
                self.toggle_special_term(Term::Untagged, cx);
            }
            CommandId::ClearFilters => self.clear_all_filters(window, cx),
            CommandId::RelinkMissing => {
                if let Some(item) = self
                    .focused_item()
                    .filter(|e| e.status == EntryStatus::Missing)
                    && let Some(eid) = item.entry_id
                {
                    let rel = item.rel_path.clone();
                    self.open_modal(ModalKind::RelinkEntry(eid), &rel, window, cx);
                }
            }
            CommandId::PurgeMissing => {
                if let Some(item) = self
                    .focused_item()
                    .filter(|e| e.status == EntryStatus::Missing)
                    && let Some(eid) = item.entry_id
                    && let Some(ws) = &mut self.workspace
                {
                    let _ = ws.purge_missing(eid);
                    self.refresh_all(cx);
                    cx.notify();
                }
            }
            CommandId::DeleteActiveTag => {
                if self.filter_chips.len() == 1 {
                    let tid = self.filter_chips[0].tag_id;
                    self.delete_tag(tid, DeleteTagMode::PromoteChildren, cx);
                } else {
                    self.status_flash = Some("select 1 tag filter".into());
                    cx.notify();
                }
            }
            CommandId::MergeActiveTag => {
                if self.filter_chips.len() == 1 {
                    let tid = self.filter_chips[0].tag_id;
                    self.open_modal(ModalKind::MergeTag(tid), "", window, cx);
                } else {
                    self.status_flash = Some("select 1 tag filter".into());
                    cx.notify();
                }
            }
            CommandId::CompactSnapshot => {
                if let Some(ws) = &mut self.workspace {
                    match ws.compact_snapshot() {
                        Ok(_) => self.status_flash = Some("compacted".into()),
                        Err(err) => self.status_flash = Some(err.to_string()),
                    }
                    cx.notify();
                }
            }
        }
    }
}

fn probe_media_batch(root: &Path, rels: &[String], need_dims: bool) -> Vec<MediaDimsRow> {
    rels.par_iter()
        .filter_map(|rel| {
            let abs = join_rel_path(root, rel);
            let meta = std::fs::symlink_metadata(&abs).ok()?;
            let sz = if meta.is_file() { meta.len() } else { 0 };
            let mt = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let dims = if need_dims
                && meta.is_file()
                && PreviewKind::classify(rel, false) == PreviewKind::Image
            {
                probe_image_dimensions(&abs)
            } else {
                None
            };
            Some((rel.clone(), sz, mt, dims))
        })
        .collect()
}

fn term_needs_meta(term: &Term) -> bool {
    matches!(
        term,
        Term::Size(_)
            | Term::ModifiedMs(_)
            | Term::ImageResolution { .. }
            | Term::ImageOrientation(_)
            | Term::NotImageOrientation(_)
    )
}

fn spec_needs_meta(spec: &QuerySpec) -> bool {
    spec.groups.iter().flatten().any(term_needs_meta)
}

fn spec_needs_image_dims(spec: &QuerySpec) -> bool {
    spec.groups.iter().flatten().any(|t| {
        matches!(
            t,
            Term::ImageResolution { .. }
                | Term::ImageOrientation(_)
                | Term::NotImageOrientation(_)
        )
    })
}

fn spec_requires_managed(spec: &QuerySpec) -> bool {
    spec.groups.iter().any(|g| {
        !g.is_empty()
            && g.iter().all(|t| {
                matches!(
                    t,
                    Term::TagSubtree(_) | Term::TagDirect(_) | Term::Status(EntryStatus::Missing)
                )
            })
    })
}

#[allow(clippy::too_many_arguments)]
fn eval_groups_in_mem(
    groups: &[Vec<(Term, Option<String>)>],
    kind: EntryKind,
    status: EntryStatus,
    rel_lower: &str,
    explicit: &[TagId],
    closure: &HashMap<TagId, HashSet<TagId>>,
    size: Option<u64>,
    mtime_ms: Option<i64>,
    dims: Option<(u32, u32)>,
) -> bool {
    for group in groups {
        if group.is_empty() {
            continue;
        }
        let ok = group.iter().any(|(term, lower)| match term {
            Term::TagSubtree(tid) => explicit
                .iter()
                .any(|et| closure.get(et).is_some_and(|ancs| ancs.contains(tid))),
            Term::TagDirect(tid) => explicit.contains(tid),
            Term::NotTagSubtree(tid) => !explicit
                .iter()
                .any(|et| closure.get(et).is_some_and(|ancs| ancs.contains(tid))),
            Term::NotTagDirect(tid) => !explicit.contains(tid),
            Term::Kind(k) => kind == *k,
            Term::Untagged => explicit.is_empty(),
            Term::Status(s) => status == *s,
            Term::Ext(exts) => kind == EntryKind::File && matches_any_ext(rel_lower, exts),
            Term::NotExt(exts) => !(kind == EntryKind::File && matches_any_ext(rel_lower, exts)),
            Term::Size(range) => kind == EntryKind::File && size.is_some_and(|s| range.matches(s)),
            Term::ModifiedMs(range) => mtime_ms.is_some_and(|m| range.matches(m)),
            Term::ImageResolution { width, height } => {
                kind == EntryKind::File
                    && dims.is_some_and(|(w, h)| width.matches(w) && height.matches(h))
            }
            Term::ImageOrientation(ori) => {
                kind == EntryKind::File && dims.is_some_and(|(w, h)| ori.matches(w, h))
            }
            Term::NotImageOrientation(ori) => {
                !(kind == EntryKind::File && dims.is_some_and(|(w, h)| ori.matches(w, h)))
            }
            Term::Text(_) => lower.as_deref().is_some_and(|l| rel_lower.contains(l)),
        });
        if !ok {
            return false;
        }
    }
    true
}

fn matches_any_ext(rel_lower: &str, exts: &[String]) -> bool {
    let Some((_, file_ext)) = rel_lower.rsplit_once('.') else {
        return false;
    };
    !file_ext.contains('/') && exts.iter().any(|e| e == file_ext)
}

fn matches_dir_scope(rel_path: &str, dir_filter: Option<&str>, recursive: bool) -> bool {
    let Some(dir) = dir_filter.filter(|d| !d.is_empty()) else {
        return recursive || !rel_path.contains('/');
    };
    let prefix = format!("{dir}/");
    let Some(rest) = rel_path.strip_prefix(&prefix) else {
        return false;
    };
    recursive || !rest.contains('/')
}

fn blake3_short(s: &str) -> u64 {
    // Simple deterministic FNV-1a 64-bit hash for local thumbnail cache filenames.
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandId {
    OpenWorkspace,
    InitWorkspace,
    NewFolder,
    NewTag,
    NewTagGroup,
    Reconcile,
    ReplayOplogs,
    FilterMissing,
    FilterUntagged,
    ClearFilters,
    RelinkMissing,
    PurgeMissing,
    DeleteActiveTag,
    MergeActiveTag,
    CompactSnapshot,
}

#[derive(Debug, Clone, Copy)]
pub struct CommandItem {
    pub id: CommandId,
    pub label: &'static str,
}

pub const ALL_COMMANDS: &[CommandItem] = &[
    CommandItem {
        id: CommandId::OpenWorkspace,
        label: "Open Workspace",
    },
    CommandItem {
        id: CommandId::InitWorkspace,
        label: "Init .taggy",
    },
    CommandItem {
        id: CommandId::NewFolder,
        label: "New Folder",
    },
    CommandItem {
        id: CommandId::NewTag,
        label: "New Tag",
    },
    CommandItem {
        id: CommandId::NewTagGroup,
        label: "New Tag Group",
    },
    CommandItem {
        id: CommandId::Reconcile,
        label: "Reconcile",
    },
    CommandItem {
        id: CommandId::ReplayOplogs,
        label: "Replay Oplogs",
    },
    CommandItem {
        id: CommandId::FilterMissing,
        label: "Filter Missing",
    },
    CommandItem {
        id: CommandId::FilterUntagged,
        label: "Filter Untagged",
    },
    CommandItem {
        id: CommandId::ClearFilters,
        label: "Clear Filters",
    },
    CommandItem {
        id: CommandId::RelinkMissing,
        label: "Relink Missing",
    },
    CommandItem {
        id: CommandId::PurgeMissing,
        label: "Purge Missing",
    },
    CommandItem {
        id: CommandId::DeleteActiveTag,
        label: "Delete Active Tag",
    },
    CommandItem {
        id: CommandId::MergeActiveTag,
        label: "Merge Active Tag…",
    },
    CommandItem {
        id: CommandId::CompactSnapshot,
        label: "Compact Snapshot",
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickTagCandidate {
    Existing(String),
    CreateNew(String),
}

impl QuickTagCandidate {
    pub fn text(&self) -> &str {
        match self {
            QuickTagCandidate::Existing(s) | QuickTagCandidate::CreateNew(s) => s,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssignGroupCandidate {
    Existing(TagGroupId, String),
    Ungrouped,
    CreateNew(String),
}

#[derive(Debug, Clone)]
pub enum QuickJumpItem {
    Path(String),
    Tag(TagId),
}
