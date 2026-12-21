use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    App, AppContext, ClipboardEntry, ClipboardItem, Context, Entity, ExternalPaths, FocusHandle,
    Hsla, PathPromptOptions, Pixels, SharedString, Subscription, UniformListScrollHandle, Window,
    px,
};
use rayon::prelude::*;
use taggy_core::{
    BrowseItem, DeleteTagMode, DirScope, EntryId, EntryKind, EntryStatus, MediaDimsCache,
    MediaDimsRow, QuerySpec, ScannedItem, SortOrder, TagCounts, TagId, TagRecord, TaggyError,
    Term, WatchEvent, Workspace, WorkspaceWatcher, compute_entry_fingerprints,
    path::join_rel_path, path::normalize_rel_path, plan_reconcile_missing,
    scan_workspace_parallel, workspace_fs::is_workspace_root,
};

use crate::app_config::RecentWorkspaces;
use crate::model::{
    ConfirmAction, ContextMenuState, ContextMenuTarget, DirTreeRow, FlashSeverity, ItemKey,
    ModalKind, SidebarMode, SidebarTagRow, StatusFlash, TagFilterChip, ViewMode,
    build_dir_tree_rows, build_sidebar_tag_rows, build_tag_library_order, build_tag_paths,
    shortest_display_tag_path,
};
use crate::preview::{
    AudioPlayer, PreviewData, PreviewKind, ensure_thumbnail, ensure_video_thumbnail, fnv1a_64,
    load_preview_in_workspace, probe_image_dimensions,
};
use crate::theme::{DRAWER_DEFAULT_W, SIDEBAR_DEFAULT_W, tag_color_for};

pub struct PreviewState {
    pub open: bool,
    pub rel_path: Option<String>,
    pub data: Option<PreviewData>,
    pub thumb_paths: HashMap<String, PathBuf>,
    pub pending_thumbs: HashSet<String>,
    pub failed_thumbs: HashSet<String>,
    thumb_cancel: Arc<AtomicBool>,
    thumb_epoch: usize,
    pub audio_player: AudioPlayer,
    pub auto_audition: bool,
    play_epoch: usize,
}

impl Default for PreviewState {
    fn default() -> Self {
        Self {
            open: false,
            rel_path: None,
            data: None,
            thumb_paths: HashMap::new(),
            pending_thumbs: HashSet::new(),
            failed_thumbs: HashSet::new(),
            thumb_cancel: Arc::new(AtomicBool::new(false)),
            thumb_epoch: 0,
            audio_player: AudioPlayer::default(),
            auto_audition: false,
            play_epoch: 0,
        }
    }
}

impl PreviewState {
    pub fn reset(&mut self) {
        self.rel_path = None;
        self.data = None;
        self.thumb_paths.clear();
        self.pending_thumbs.clear();
        self.failed_thumbs.clear();
        self.thumb_cancel.store(true, Ordering::Relaxed);
        self.thumb_cancel = Arc::new(AtomicBool::new(false));
        self.thumb_epoch += 1;
        self.play_epoch += 1;
        self.audio_player.stop();
    }

    pub fn cancel_pending_thumbs(&mut self) {
        self.thumb_cancel.store(true, Ordering::Relaxed);
        self.thumb_cancel = Arc::new(AtomicBool::new(false));
        self.thumb_epoch += 1;
        self.pending_thumbs.clear();
    }
}

pub struct TaggyApp {
    pub workspace: Option<Workspace>,
    pub uninitialized_dir: Option<PathBuf>,
    pub watcher: Option<WorkspaceWatcher>,
    pub recent: RecentWorkspaces,

    pub collapsed_dividers: HashSet<TagId>,
    pub tags: Vec<TagRecord>,
    pub tag_paths: HashMap<TagId, String>,
    tag_library_order: HashMap<TagId, usize>,
    pub display_tag_names: HashMap<TagId, String>,
    pub tag_colors: HashMap<TagId, Hsla>,
    pub tag_counts: HashMap<TagId, TagCounts>,
    pub tag_rows: Vec<SidebarTagRow>,
    pub expanded_tags: HashSet<TagId>,

    pub loaded_dir_children: HashMap<String, Vec<String>>,
    pub dir_rows: Vec<DirTreeRow>,
    pub expanded_dirs: HashSet<String>,
    pub active_dir: Option<String>,
    pub dir_recursive: bool,

    pub path_index: Vec<ScannedItem>,
    path_index_pos: HashMap<String, usize>,
    pub scanning: bool,
    pub probing_media: bool,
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
    pub preview_width: Pixels,
    pub sidebar_mode: SidebarMode,
    pub view_mode: ViewMode,
    pub grid_cols: usize,
    pub preview: PreviewState,
    pub modal: ModalKind,
    pub modal_cursor: usize,
    pub context_menu: Option<ContextMenuState>,
    pub sort_order: SortOrder,

    pub focus_handle: FocusHandle,
    pub list_scroll: UniformListScrollHandle,
    pub grid_scroll: UniformListScrollHandle,
    pub tag_scroll: UniformListScrollHandle,
    pub dir_scroll: UniformListScrollHandle,
    pub status_flash: Option<StatusFlash>,
    flash_seq: u64,
    watcher_epoch: usize,
    scan_epoch: usize,
    reconcile_epoch: usize,
    search_epoch: usize,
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
                                    app.refresh_items(cx);
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    }
                    InputEvent::PressEnter { .. } => {
                        this.search_epoch += 1;
                        this.refresh_items(cx);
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
                        cx.notify();
                    }
                    InputEvent::PressEnter { shift, .. } => {
                        this.submit_modal_inner(*shift, window, cx);
                    }
                    _ => {}
                }
            });

        let mut app = Self {
            workspace: None,
            uninitialized_dir: None,
            watcher: None,
            recent: RecentWorkspaces::load(),

            collapsed_dividers: HashSet::new(),
            tags: Vec::new(),
            tag_paths: HashMap::new(),
            tag_library_order: HashMap::new(),
            display_tag_names: HashMap::new(),
            tag_colors: HashMap::new(),
            tag_counts: HashMap::new(),
            tag_rows: Vec::new(),
            expanded_tags: HashSet::new(),

            loaded_dir_children: HashMap::new(),
            dir_rows: Vec::new(),
            expanded_dirs: HashSet::new(),
            active_dir: None,
            dir_recursive: true,

            path_index: Vec::new(),
            path_index_pos: HashMap::new(),
            scanning: false,
            probing_media: false,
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
            preview_width: px(DRAWER_DEFAULT_W),
            sidebar_mode: SidebarMode::Tags,
            view_mode: ViewMode::List,
            grid_cols: 5,
            preview: PreviewState::default(),
            modal: ModalKind::None,
            modal_cursor: 0,
            context_menu: None,
            sort_order: SortOrder::NameAsc,

            focus_handle: cx.focus_handle(),
            list_scroll: UniformListScrollHandle::new(),
            grid_scroll: UniformListScrollHandle::new(),
            tag_scroll: UniformListScrollHandle::new(),
            dir_scroll: UniformListScrollHandle::new(),
            status_flash: None,
            flash_seq: 0,
            watcher_epoch: 0,
            scan_epoch: 0,
            reconcile_epoch: 0,
            search_epoch: 0,
        };

        if let Some(path) = initial_path {
            app.open_workspace_path(&path, cx);
        }
        app.focus_handle.focus(window, cx);

        app
    }

    pub fn set_flash(
        &mut self,
        severity: FlashSeverity,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.flash_seq = self.flash_seq.wrapping_add(1);
        let seq = self.flash_seq;
        self.status_flash = Some(StatusFlash {
            message: message.into(),
            severity,
            seq,
        });
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(3500))
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.status_flash.as_ref().is_some_and(|f| f.seq == seq) {
                    app.status_flash = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn clear_flash(&mut self, cx: &mut Context<Self>) {
        if self.status_flash.take().is_some() {
            cx.notify();
        }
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
        self.reconcile_epoch += 1;
        self.scanning = false;
        self.probing_media = false;
        self.probe_epoch += 1;
        self.media_dims_cache.clear();
        self.meta_cache.clear();
        self.pending_reconcile_missing = false;
        self.reconcile_include_known = false;
        self.rescan_requested = false;
        self.path_index.clear();
        self.path_index_pos.clear();
        self.search_epoch += 1;
        self.pending_clear_search = true;

        self.modal = ModalKind::None;
        self.context_menu = None;
        self.filter_chips.clear();
        self.special_terms.clear();
        self.display_tag_names.clear();
        self.tag_library_order.clear();
        self.tag_colors.clear();
        self.active_dir = None;
        self.selected_keys.clear();
        self.focused_index = None;
        self.anchor_index = None;
        self.expanded_tags.clear();
        self.collapsed_dividers.clear();
        self.expanded_dirs.clear();
        self.loaded_dir_children.clear();
        self.preview.reset();
    }

    pub fn open_workspace_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.reset_workspace_state();

        if !is_workspace_root(path) {
            if path.is_dir() {
                self.workspace = None;
                self.uninitialized_dir = Some(path.to_path_buf());
                self.items.clear();
                self.tags.clear();
                self.tag_rows.clear();
                self.dir_rows.clear();
                self.missing_count = 0;
                self.status_flash = None;
            } else {
                self.set_flash(FlashSeverity::Error, "invalid path", cx);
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
                    if t.parent_id.is_none() && !t.is_divider {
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
                self.set_flash(FlashSeverity::Error, err.to_string(), cx);
            }
        }
        cx.notify();
    }

    pub fn remove_recent_workspace(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.recent.remove(path);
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
                self.set_flash(FlashSeverity::Info, "initialized", cx);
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
                self.set_flash(FlashSeverity::Error, err.to_string(), cx);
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
        if let Some(active) = &self.active_dir {
            let mut cur = Some(active.as_str());
            while let Some(rel) = cur {
                dirs.push(join_rel_path(ws.root(), rel));
                cur = taggy_core::path::rel_parent(rel);
            }
        }
        dirs.extend(ws.managed_watch_dirs());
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
                                if let Err(err) = ws.sync_oplogs_if_needed() {
                                    app.set_flash(FlashSeverity::Error, err.to_string(), cx);
                                } else {
                                    app.set_flash(FlashSeverity::Info, "synced", cx);
                                }
                            }
                            app.refresh_all(cx);
                            app.sync_watcher_dirs();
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
                            app.refresh_items(cx);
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
        let cfg = ws.config().clone();
        let epoch = self.reconcile_epoch;
        cx.spawn(async move |this, cx| {
            let fps = cx
                .background_executor()
                .spawn(async move { compute_entry_fingerprints(&root, &cfg, &items) })
                .await;
            let _ = this.update(cx, |app, _| {
                if app.reconcile_epoch == epoch
                    && let Some(ws) = &mut app.workspace
                {
                    let _ = ws.apply_computed_fingerprints(&fps);
                }
            });
        })
        .detach();
    }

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
            let pos: HashMap<String, usize> = scanned
                .iter()
                .enumerate()
                .map(|(i, s)| (s.rel_path.clone(), i))
                .collect();
            let _ = this.update(cx, |app, cx| {
                if app.scan_epoch != epoch {
                    return;
                }
                app.scanning = false;
                app.path_index = scanned;
                app.path_index_pos = pos;

                if app.pending_reconcile_missing {
                    let include_known = app.reconcile_include_known;
                    app.pending_reconcile_missing = false;
                    app.reconcile_include_known = false;
                    let scanned_arc = Arc::new(app.path_index.clone());
                    app.spawn_background_reconcile(scanned_arc, include_known, cx);
                } else if !app.is_browse_mode(cx) {
                    app.refresh_items(cx);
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
        self.reconcile_epoch += 1;
        let epoch = self.reconcile_epoch;
        cx.spawn(async move |this, cx| {
            let plan = cx
                .background_executor()
                .spawn(async move { plan_reconcile_missing(&root, &input, &scanned) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.reconcile_epoch != epoch {
                    return;
                }
                if let Some(ws) = &mut app.workspace {
                    match ws.apply_reconcile_plan(plan) {
                        Ok(rep) => {
                            let changes = rep.moved_l2 + rep.moved_l3 + rep.marked_missing;
                            if changes > 0 {
                                app.set_flash(
                                    FlashSeverity::Info,
                                    format!("reconciled ({changes})"),
                                    cx,
                                );
                            }
                        }
                        Err(err) => {
                            app.set_flash(FlashSeverity::Error, err.to_string(), cx);
                        }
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
            self.set_flash(FlashSeverity::Info, "synced", cx);
        }
        if !verify.stale_hashes.is_empty() {
            self.spawn_fingerprint_job(verify.stale_hashes, cx);
        }
        self.reload_active_dir_children();
        self.refresh_all(cx);
        self.preview.failed_thumbs.clear();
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

        let mut to_remove = Vec::new();
        for abs in abs_paths {
            let Ok(rel) = normalize_rel_path(root, abs) else {
                continue;
            };
            self.meta_cache.remove(&rel);
            self.media_dims_cache.remove(&rel);
            let _ = ws.delete_media_meta(&rel);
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
            match (valid_kind, self.path_index_pos.get(&rel).copied()) {
                (Some(kind), None) => {
                    #[cfg(unix)]
                    let ino = meta.as_ref().map(|m| {
                        use std::os::unix::fs::MetadataExt;
                        m.ino()
                    });
                    #[cfg(not(unix))]
                    let ino = None;
                    let idx = self.path_index.len();
                    self.path_index_pos.insert(rel.clone(), idx);
                    self.path_index.push(ScannedItem {
                        rel_path: rel,
                        kind,
                        ino,
                    });
                }
                (None, Some(idx)) => {
                    to_remove.push(idx);
                }
                _ => {}
            }
        }
        to_remove.sort_unstable_by(|a, b| b.cmp(a));
        to_remove.dedup();
        for idx in to_remove {
            self.swap_remove_path_index(idx);
        }
    }

    fn swap_remove_path_index(&mut self, idx: usize) {
        let removed = self.path_index.swap_remove(idx);
        self.path_index_pos.remove(&removed.rel_path);
        if let Some(moved) = self.path_index.get(idx) {
            self.path_index_pos.insert(moved.rel_path.clone(), idx);
        }
    }

    pub fn patch_path_index_add(&mut self, rel: String, kind: EntryKind) {
        if self.path_index.is_empty() || self.path_index_pos.contains_key(&rel) {
            return;
        }
        let idx = self.path_index.len();
        self.path_index_pos.insert(rel.clone(), idx);
        self.path_index.push(ScannedItem {
            rel_path: rel,
            kind,
            ino: None,
        });
    }

    pub fn patch_path_index_rename(&mut self, old_rel: &str, new_rel: &str) {
        if self.path_index.is_empty() {
            return;
        }
        let old_prefix = format!("{old_rel}/");
        let mut updates: Vec<(usize, String, String)> = Vec::new();
        for (idx, it) in self.path_index.iter().enumerate() {
            if it.rel_path == old_rel {
                updates.push((idx, it.rel_path.clone(), new_rel.to_string()));
            } else if let Some(suffix) = it.rel_path.strip_prefix(&old_prefix) {
                updates.push((idx, it.rel_path.clone(), format!("{new_rel}/{suffix}")));
            }
        }
        for (idx, prev, next) in updates {
            self.path_index_pos.remove(&prev);
            self.path_index[idx].rel_path = next.clone();
            self.path_index_pos.insert(next, idx);
        }
    }

    pub fn patch_path_index_remove(&mut self, rel: &str) {
        if self.path_index.is_empty() {
            return;
        }
        let prefix = format!("{rel}/");
        let mut to_remove: Vec<usize> = self
            .path_index
            .iter()
            .enumerate()
            .filter_map(|(i, it)| {
                (it.rel_path == rel || it.rel_path.starts_with(&prefix)).then_some(i)
            })
            .collect();
        to_remove.sort_unstable_by(|a, b| b.cmp(a));
        for idx in to_remove {
            self.swap_remove_path_index(idx);
        }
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

    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            return;
        };
        self.tags = ws.list_tags();
        self.tag_paths = build_tag_paths(&self.tags);
        self.tag_library_order = build_tag_library_order(&self.tags);
        self.display_tag_names = self
            .tags
            .iter()
            .filter(|t| !t.is_divider)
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
            .filter(|t| !t.is_divider)
            .enumerate()
            .map(|(i, t)| (t.id, tag_color_for(t.color.as_deref(), i)))
            .collect();
        self.tag_counts = ws.tag_counts().clone();
        self.missing_count = ws.missing_count();
        self.rebuild_tag_rows();
        self.rebuild_dir_rows();
        self.refresh_items(cx);
    }

    pub fn rebuild_tag_rows(&mut self) {
        self.tag_rows = build_sidebar_tag_rows(
            &self.tags,
            &self.tag_counts,
            &self.expanded_tags,
            &self.collapsed_dividers,
        );
    }

    /// Return `tags` ordered like the tag library tree in the sidebar,
    /// independent of the order in which they were attached to an entry.
    pub fn tags_in_library_order(&self, tags: &[TagId]) -> Vec<TagId> {
        let mut ordered = tags.to_vec();
        ordered.sort_by_key(|tag_id| {
            self.tag_library_order
                .get(tag_id)
                .copied()
                .unwrap_or(usize::MAX)
        });
        ordered
    }

    pub fn rebuild_dir_rows(&mut self) {
        self.dir_rows = build_dir_tree_rows(&self.loaded_dir_children, &self.expanded_dirs);
    }

    pub fn refresh_items(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            self.items.clear();
            return;
        };
        let search_text = self.search_input.read(cx).value().trim().to_string();

        // Case 1: Pure lazy directory browse (instant single-level read_dir + DomainState tags).
        if self.filter_chips.is_empty() && self.special_terms.is_empty() && search_text.is_empty() {
            self.items = ws
                .read_dir_merged(self.active_dir.as_deref(), self.sort_order)
                .unwrap_or_default();
            self.clamp_selection();
            return;
        }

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

        const MAX_PROBE_BATCH: usize = 20_000;
        let need_dims = spec.needs_image_dims();
        let to_probe = ws.collect_unprobed_candidates(
            &spec,
            &self.path_index,
            &self.meta_cache,
            &self.media_dims_cache,
            |rel| PreviewKind::classify(rel, false) == PreviewKind::Image,
            MAX_PROBE_BATCH,
        );
        if !to_probe.is_empty() {
            if to_probe.len() <= 64 {
                self.probe_media_sync(to_probe, need_dims);
            } else {
                self.spawn_media_probe(to_probe, need_dims, cx);
            }
        }

        if let Some(ws) = &self.workspace {
            self.items =
                ws.eval_query(&spec, &self.path_index, &self.meta_cache, &self.media_dims_cache);
        }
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

    fn spawn_media_probe(&mut self, rels: Vec<String>, need_dims: bool, cx: &mut Context<Self>) {
        if self.probing_media {
            return;
        }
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
                app.refresh_items(cx);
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
        self.refresh_items(cx);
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
                Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
            }
        }
        cx.notify();
    }

    pub fn recolor_tag(&mut self, tag_id: TagId, color: Option<String>, cx: &mut Context<Self>) {
        if let Some(ws) = &mut self.workspace {
            match ws.recolor_tag(tag_id, color) {
                Ok(()) => self.refresh_all(cx),
                Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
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

    pub fn toggle_divider_collapsed(&mut self, divider_id: TagId, cx: &mut Context<Self>) {
        if !self.collapsed_dividers.remove(&divider_id) {
            self.collapsed_dividers.insert(divider_id);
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
        self.refresh_items(cx);
        cx.notify();
    }

    pub fn cycle_tag_chip(&mut self, tag_id: TagId, cx: &mut Context<Self>) {
        if let Some(chip) = self.filter_chips.iter_mut().find(|c| c.tag_id == tag_id) {
            match (chip.negated, chip.direct_only) {
                // "" -> "="
                (false, false) => chip.direct_only = true,
                // "=" -> "-"
                (false, true) => {
                    chip.direct_only = false;
                    chip.negated = true;
                }
                // "-" -> "-="
                (true, false) => chip.direct_only = true,
                // "-=" -> ""
                (true, true) => {
                    chip.negated = false;
                    chip.direct_only = false;
                }
            }
            self.refresh_items(cx);
            cx.notify();
        }
    }

    pub fn remove_tag_chip(&mut self, tag_id: TagId, cx: &mut Context<Self>) {
        self.filter_chips.retain(|c| c.tag_id != tag_id);
        self.refresh_items(cx);
        cx.notify();
    }

    pub fn toggle_special_term(&mut self, term: Term, cx: &mut Context<Self>) {
        if let Some(pos) = self.special_terms.iter().position(|t| t == &term) {
            self.special_terms.remove(pos);
        } else {
            self.special_terms.push(term);
        }
        self.refresh_items(cx);
        cx.notify();
    }

    pub fn clear_all_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_chips.clear();
        self.special_terms.clear();
        self.active_dir = None;
        self.search_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.refresh_items(cx);
        self.sync_watcher_dirs();
        cx.notify();
    }

    pub fn set_active_dir(&mut self, dir: Option<String>, cx: &mut Context<Self>) {
        if self.active_dir == dir {
            self.active_dir = None;
        } else {
            self.active_dir = dir;
        }
        self.preview.cancel_pending_thumbs();
        self.refresh_items(cx);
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
        self.preview.cancel_pending_thumbs();
        self.refresh_items(cx);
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
                    self.preview.cancel_pending_thumbs();
                    self.refresh_items(cx);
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
        self.preview.open = !self.preview.open;
        if self.preview.open {
            self.refresh_preview(cx);
        }
        cx.notify();
    }

    pub fn play_audio(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.preview.play_epoch += 1;
        let epoch = self.preview.play_epoch;
        if let Some(done_rx) = self.preview.audio_player.play(&path) {
            cx.spawn(async move |this, cx| {
                let _ = done_rx.recv().await;
                let _ = this.update(cx, |app, cx| {
                    if app.preview.play_epoch == epoch {
                        app.preview.audio_player.clear_finished(&path);
                        cx.notify();
                    }
                });
            })
            .detach();
        } else {
            self.set_flash(
                FlashSeverity::Warn,
                "audio playback unavailable (install ffplay for non-WAV formats)",
                cx,
            );
        }
        cx.notify();
    }

    pub fn stop_audio(&mut self, cx: &mut Context<Self>) {
        self.preview.play_epoch += 1;
        self.preview.audio_player.stop();
        cx.notify();
    }

    pub fn toggle_auto_audition(&mut self, cx: &mut Context<Self>) {
        self.preview.auto_audition = !self.preview.auto_audition;
        if !self.preview.auto_audition {
            self.stop_audio(cx);
        } else if let Some(PreviewData::Audio { ref path, .. }) = self.preview.data {
            let p = path.clone();
            self.play_audio(p, cx);
        } else {
            cx.notify();
        }
    }

    pub fn refresh_preview(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.focused_item().cloned() else {
            self.preview.rel_path = None;
            self.preview.data = None;
            self.preview.play_epoch += 1;
            self.preview.audio_player.stop();
            return;
        };
        let Some(ws) = &self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let abs = join_rel_path(&root, &item.rel_path);
        let is_dir = item.kind == EntryKind::Dir;
        let kind = PreviewKind::classify(&item.rel_path, is_dir);

        if self.preview.auto_audition {
            if kind == PreviewKind::Audio && item.status == EntryStatus::Present {
                self.play_audio(abs.clone(), cx);
            } else {
                self.preview.play_epoch += 1;
                self.preview.audio_player.stop();
            }
        }

        if !self.preview.open {
            return;
        }
        if self.preview.rel_path.as_deref() == Some(item.rel_path.as_str())
            && self.preview.data.is_some()
        {
            return;
        }
        self.preview.rel_path = Some(item.rel_path.clone());
        if item.status == EntryStatus::Missing {
            self.preview.data = Some(PreviewData::MetaOnly);
            return;
        }
        let rel = item.rel_path.clone();
        let rel_check = rel.clone();
        self.preview.data = Some(PreviewData::MetaOnly);
        cx.spawn(async move |this, cx| {
            let data = cx
                .background_executor()
                .spawn(async move { load_preview_in_workspace(Some(&root), &abs, &rel, is_dir) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.preview.rel_path.as_deref() == Some(rel_check.as_str()) {
                    app.preview.data = Some(data);
                    cx.notify();
                }
            });
        })
        .detach();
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
                || self.preview.thumb_paths.contains_key(&item.rel_path)
                || self.preview.pending_thumbs.contains(&item.rel_path)
                || self.preview.failed_thumbs.contains(&item.rel_path)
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
            self.preview.pending_thumbs.insert(job.rel.clone());
        }
        let cancel = self.preview.thumb_cancel.clone();
        let epoch = self.preview.thumb_epoch;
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
                        let hash = fnv1a_64(&job.rel);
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
                if app.preview.thumb_epoch != epoch {
                    return;
                }
                if app.preview.thumb_paths.len() > MAX_THUMB_CACHE {
                    app.preview.thumb_paths.clear();
                }
                let mut changed = false;
                for (rel, thumb) in results {
                    app.preview.pending_thumbs.remove(&rel);
                    if let Some(p) = thumb {
                        app.preview.thumb_paths.insert(rel, p);
                        changed = true;
                    } else {
                        app.preview.failed_thumbs.insert(rel);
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

    fn selected_or_focused_browse_items(&self) -> Vec<BrowseItem> {
        if !self.selected_keys.is_empty() {
            self.items
                .iter()
                .filter(|item| self.selected_keys.contains(&ItemKey::from_browse(item)))
                .cloned()
                .collect()
        } else if let Some(item) = self.focused_item() {
            vec![item.clone()]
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
            self.set_flash(FlashSeverity::Warn, "missing", cx);
            cx.notify();
            return;
        }
        if item.kind == EntryKind::Dir {
            self.active_dir = Some(item.rel_path);
            self.preview.cancel_pending_thumbs();
            self.refresh_items(cx);
            self.sync_watcher_dirs();
            cx.notify();
            return;
        }
        let abs = join_rel_path(ws.root(), &item.rel_path);
        if let Err(err) = open::that(&abs) {
            self.set_flash(FlashSeverity::Error, err.to_string(), cx);
            cx.notify();
        }
    }

    pub fn trash_selected_entries(&mut self, cx: &mut Context<Self>) {
        let targets = self.selected_or_focused_browse_items();
        if targets.is_empty() {
            return;
        }
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let mut trashed = 0usize;
        let mut removed_paths = Vec::new();
        let mut failed = 0usize;
        let mut last_err: Option<String> = None;
        for item in targets {
            if item.status == EntryStatus::Missing
                && let Some(eid) = item.entry_id
            {
                match ws.purge_missing(eid) {
                    Ok(()) => trashed += 1,
                    Err(err) => {
                        failed += 1;
                        last_err = Some(err.to_string());
                    }
                }
                continue;
            }
            let abs = join_rel_path(ws.root(), &item.rel_path);
            match trash::delete(&abs) {
                Ok(()) => {
                    removed_paths.push(item.rel_path);
                    trashed += 1;
                }
                Err(err) => {
                    failed += 1;
                    last_err = Some(err.to_string());
                }
            }
        }
        if trashed > 0 {
            for rel in &removed_paths {
                self.patch_path_index_remove(rel);
            }
            self.reconcile_now(cx);
        }
        if failed > 0 {
            let msg = if trashed > 0 {
                format!(
                    "trashed {trashed}, failed {failed}: {}",
                    last_err.unwrap_or_default()
                )
            } else {
                format!("trash failed: {}", last_err.unwrap_or_default())
            };
            self.set_flash(FlashSeverity::Error, msg, cx);
        } else if trashed > 0 {
            self.set_flash(
                FlashSeverity::Info,
                if trashed == 1 {
                    "trashed 1 item".to_string()
                } else {
                    format!("trashed {trashed} items")
                },
                cx,
            );
        }
        cx.notify();
    }

    pub fn copy_selected_paths(&mut self, cx: &mut Context<Self>) {
        let targets = self.selected_or_focused_browse_items();
        let Some(ws) = &self.workspace else {
            return;
        };
        let paths: Vec<PathBuf> = targets
            .into_iter()
            .filter(|i| i.status == EntryStatus::Present)
            .map(|i| join_rel_path(ws.root(), &i.rel_path))
            .collect();
        if paths.is_empty() {
            return;
        }
        let count = paths.len();
        let item = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                paths.into_iter().collect(),
            ))],
        };
        cx.write_to_clipboard(item);
        self.set_flash(
            FlashSeverity::Info,
            if count == 1 {
                "copied".to_string()
            } else {
                format!("copied {count} items")
            },
            cx,
        );
        cx.notify();
    }

    pub fn copy_plain_paths(&mut self, cx: &mut Context<Self>) {
        let targets = self.selected_or_focused_targets();
        let Some(ws) = &self.workspace else {
            return;
        };
        let paths: Vec<String> = targets
            .into_iter()
            .map(|(_, rel, _)| join_rel_path(ws.root(), &rel).display().to_string())
            .collect();
        if paths.is_empty() {
            return;
        }
        let count = paths.len();
        cx.write_to_clipboard(ClipboardItem::new_string(paths.join("\n")));
        self.set_flash(
            FlashSeverity::Info,
            if count == 1 {
                "copied path".to_string()
            } else {
                format!("copied {count} paths")
            },
            cx,
        );
        cx.notify();
    }

    pub fn reveal_selected_in_file_manager(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.focused_item().cloned() else {
            return;
        };
        let Some(ws) = &self.workspace else {
            return;
        };
        if item.status == EntryStatus::Missing {
            self.set_flash(FlashSeverity::Warn, "cannot reveal missing file", cx);
            cx.notify();
            return;
        }
        let abs = join_rel_path(ws.root(), &item.rel_path);
        if !abs.exists() {
            self.set_flash(FlashSeverity::Warn, "path does not exist on disk", cx);
            cx.notify();
            return;
        }
        #[cfg(target_os = "windows")]
        let res = {
            use std::os::windows::process::CommandExt;
            std::process::Command::new("explorer")
                .raw_arg(format!("/select,\"{}\"", abs.display()))
                .spawn()
                .map(|_| ())
        };
        #[cfg(target_os = "macos")]
        let res = std::process::Command::new("open")
            .arg("-R")
            .arg(&abs)
            .spawn()
            .map(|_| ());
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let res = open::that(abs.parent().unwrap_or(ws.root()));
        if let Err(err) = res {
            self.set_flash(FlashSeverity::Error, format!("reveal failed: {err}"), cx);
            cx.notify();
        }
    }

    // -------------------------------------------------------------------------
    // Tagging & Drag Operations (Unified Tags + Groups)
    // -------------------------------------------------------------------------

    pub fn apply_quick_tag_text(&mut self, raw: &str, cx: &mut Context<Self>) {
        let mut parts = Vec::new();
        let mut seen = HashSet::new();
        for seg in raw.split(',') {
            let p = seg.trim();
            if p.is_empty() {
                continue;
            }
            if seen.insert(p.to_lowercase()) {
                parts.push(p.to_string());
            }
        }
        if parts.is_empty() {
            return;
        }
        let targets = self.selected_or_focused_targets();
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let mut applied_tags = Vec::new();
        let mut fp_jobs = Vec::new();
        let mut fp_seen = HashSet::new();
        let mut last_err: Option<String> = None;
        let mut err_count = 0usize;

        for path in &parts {
            match ws.ensure_tag_path(path) {
                Ok(tid) => {
                    applied_tags.push(path.as_str());
                    for (eid, rel, kind) in &targets {
                        let entry_id = match eid {
                            Some(id) => match ws.tag_entry(*id, tid) {
                                Ok(()) => Some(*id),
                                Err(err) => {
                                    err_count += 1;
                                    last_err = Some(err.to_string());
                                    None
                                }
                            },
                            None => match ws.tag_path(rel, *kind, tid) {
                                Ok(id) => Some(id),
                                Err(err) => {
                                    err_count += 1;
                                    last_err = Some(err.to_string());
                                    None
                                }
                            },
                        };
                        if let Some(id) = entry_id
                            && ws.entry_needs_fingerprint(id)
                            && fp_seen.insert(id)
                        {
                            fp_jobs.push((id, *kind, rel.clone()));
                        }
                    }
                }
                Err(err) => {
                    err_count += 1;
                    last_err = Some(err.to_string());
                }
            }
        }

        if !applied_tags.is_empty() {
            self.refresh_all(cx);
            self.sync_watcher_dirs();
            if !fp_jobs.is_empty() {
                self.spawn_fingerprint_job(fp_jobs, cx);
            }
        }
        if err_count > 0 {
            let msg = if let Some(err) = last_err {
                if applied_tags.is_empty() {
                    err
                } else {
                    format!("+{} ({err_count} failed: {err})", applied_tags.join(", "))
                }
            } else {
                format!("{err_count} tag operation(s) failed")
            };
            self.set_flash(FlashSeverity::Error, msg, cx);
        } else if !applied_tags.is_empty() {
            self.set_flash(
                FlashSeverity::Info,
                format!("+{}", applied_tags.join(", ")),
                cx,
            );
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
        let mut err_count = 0usize;
        let mut last_err: Option<String> = None;
        for (eid, rel, kind) in targets {
            let entry_id = match eid {
                Some(id) => match ws.tag_entry(*id, tag_id) {
                    Ok(()) => Some(*id),
                    Err(err) => {
                        err_count += 1;
                        last_err = Some(err.to_string());
                        None
                    }
                },
                None => match ws.tag_path(rel, *kind, tag_id) {
                    Ok(id) => Some(id),
                    Err(err) => {
                        err_count += 1;
                        last_err = Some(err.to_string());
                        None
                    }
                },
            };
            if let Some(id) = entry_id
                && ws.entry_needs_fingerprint(id)
            {
                fp_jobs.push((id, *kind, rel.clone()));
            }
        }
        self.refresh_all(cx);
        self.sync_watcher_dirs();
        if !fp_jobs.is_empty() {
            self.spawn_fingerprint_job(fp_jobs, cx);
        }
        if err_count > 0 {
            self.set_flash(
                FlashSeverity::Error,
                format!(
                    "{err_count} tag failure(s): {}",
                    last_err.unwrap_or_default()
                ),
                cx,
            );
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
            if let Some(err) = last_err {
                self.set_flash(
                    FlashSeverity::Warn,
                    format!("moved ({}), some failed: {err}", moved.len()),
                    cx,
                );
            } else {
                self.set_flash(FlashSeverity::Info, format!("moved ({})", moved.len()), cx);
            }
        } else if let Some(err) = last_err {
            self.set_flash(FlashSeverity::Error, err, cx);
        }
        cx.notify();
    }

    pub fn untag_entry(&mut self, entry_id: EntryId, tag_id: TagId, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        if let Err(err) = ws.untag_entry(entry_id, tag_id) {
            self.set_flash(FlashSeverity::Error, err.to_string(), cx);
            cx.notify();
            return;
        }
        self.refresh_all(cx);
        cx.notify();
    }

    pub fn promote_entry_tag(&mut self, entry_id: EntryId, tag_id: TagId, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        if let Err(err) = ws.promote_entry_tag_to_parent(entry_id, tag_id) {
            self.set_flash(FlashSeverity::Error, err.to_string(), cx);
            cx.notify();
            return;
        }
        self.refresh_all(cx);
        cx.notify();
    }

    /// Returns `(tag_record, count_on_targets, total_targets)` in library order
    /// for all explicit tags present on at least one selected/focused entry.
    pub fn quick_tag_selection_tags(&self) -> Vec<(TagRecord, usize, usize)> {
        let targets = self.selected_or_focused_browse_items();
        let total = targets.len();
        if total == 0 {
            return Vec::new();
        }
        let mut counts: HashMap<TagId, usize> = HashMap::new();
        for item in &targets {
            if item.entry_id.is_some() {
                for &tid in &item.explicit_tags {
                    *counts.entry(tid).or_insert(0) += 1;
                }
            }
        }
        let tag_ids: Vec<TagId> = counts.keys().copied().collect();
        let ordered = self.tags_in_library_order(&tag_ids);
        ordered
            .into_iter()
            .filter_map(|tid| {
                let tag = self.tags.iter().find(|t| t.id == tid && !t.is_divider)?;
                let count = counts.get(&tid).copied().unwrap_or(0);
                Some((tag.clone(), count, total))
            })
            .collect()
    }

    pub fn untag_selected_entries(&mut self, tag_id: TagId, cx: &mut Context<Self>) {
        let targets: Vec<EntryId> = self
            .selected_or_focused_browse_items()
            .into_iter()
            .filter_map(|item| {
                item.explicit_tags
                    .contains(&tag_id)
                    .then_some(item.entry_id)
                    .flatten()
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let mut err_count = 0usize;
        let mut last_err: Option<String> = None;
        for eid in targets {
            if let Err(err) = ws.untag_entry(eid, tag_id) {
                err_count += 1;
                last_err = Some(err.to_string());
            }
        }
        self.refresh_all(cx);
        if err_count > 0 {
            self.set_flash(
                FlashSeverity::Error,
                format!("untag failed ({err_count}): {}", last_err.unwrap_or_default()),
                cx,
            );
        }
        cx.notify();
    }

    pub fn promote_selected_entries_tag(&mut self, tag_id: TagId, cx: &mut Context<Self>) {
        let targets: Vec<EntryId> = self
            .selected_or_focused_browse_items()
            .into_iter()
            .filter_map(|item| {
                item.explicit_tags
                    .contains(&tag_id)
                    .then_some(item.entry_id)
                    .flatten()
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let mut err_count = 0usize;
        let mut last_err: Option<String> = None;
        for eid in targets {
            if let Err(err) = ws.promote_entry_tag_to_parent(eid, tag_id) {
                err_count += 1;
                last_err = Some(err.to_string());
            }
        }
        self.refresh_all(cx);
        if err_count > 0 {
            self.set_flash(
                FlashSeverity::Error,
                format!(
                    "promote failed ({err_count}): {}",
                    last_err.unwrap_or_default()
                ),
                cx,
            );
        }
        cx.notify();
    }

    pub fn purge_missing(&mut self, entry_id: EntryId, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.purge_missing(entry_id) {
            Ok(()) => {
                self.refresh_all(cx);
                self.set_flash(FlashSeverity::Info, "purged missing entry", cx);
            }
            Err(err) => {
                self.set_flash(FlashSeverity::Error, err.to_string(), cx);
            }
        }
        cx.notify();
    }

    pub fn request_delete_tag_subtree(
        &mut self,
        tag_id: TagId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self
            .tag_paths
            .get(&tag_id)
            .cloned()
            .or_else(|| {
                self.tags
                    .iter()
                    .find(|t| t.id == tag_id)
                    .map(|t| t.name.clone())
            })
            .unwrap_or_else(|| "tag".to_string());
        let desc_count = self.count_tag_descendants(tag_id);
        let detail = if desc_count > 0 {
            format!("Delete \"{name}\" and {desc_count} descendant tag(s)? This cannot be undone.")
        } else {
            format!("Delete \"{name}\" and remove it from all entries?")
        };
        self.open_modal(
            ModalKind::Confirm {
                title: "Delete Tag Subtree".to_string(),
                detail,
                confirm_label: "Delete Subtree".to_string(),
                action: ConfirmAction::DeleteTagSubtree(tag_id),
            },
            "",
            window,
            cx,
        );
    }

    pub fn request_purge_missing(
        &mut self,
        entry_id: EntryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rel = self
            .items
            .iter()
            .find(|i| i.entry_id == Some(entry_id))
            .map(|i| i.rel_path.clone())
            .unwrap_or_else(|| "entry".to_string());
        self.open_modal(
            ModalKind::Confirm {
                title: "Purge Missing Entry".to_string(),
                detail: format!("Remove \"{rel}\" and its tag metadata permanently?"),
                confirm_label: "Purge".to_string(),
                action: ConfirmAction::PurgeMissing(entry_id),
            },
            "",
            window,
            cx,
        );
    }

    pub fn execute_confirm_action(
        &mut self,
        action: ConfirmAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_modal(window, cx);
        match action {
            ConfirmAction::DeleteTagSubtree(tid) => {
                self.delete_tag(tid, DeleteTagMode::Cascade, cx);
            }
            ConfirmAction::PurgeMissing(eid) => {
                self.purge_missing(eid, cx);
            }
        }
    }

    fn count_tag_descendants(&self, root_id: TagId) -> usize {
        let mut stack = vec![root_id];
        let mut visited = HashSet::new();
        visited.insert(root_id);
        let mut count = 0usize;
        while let Some(cur) = stack.pop() {
            for t in &self.tags {
                if t.parent_id == Some(cur) && visited.insert(t.id) {
                    if !t.is_divider {
                        count += 1;
                    }
                    stack.push(t.id);
                }
            }
        }
        count
    }

    pub fn create_divider(
        &mut self,
        parent_id: Option<TagId>,
        after: Option<TagId>,
        cx: &mut Context<Self>,
    ) -> Option<TagId> {
        let ws = self.workspace.as_mut()?;
        match ws.create_divider(parent_id, "") {
            Ok(did) => {
                let mut reorder_err = None;
                if let Some(after_id) = after
                    && let Err(err) = ws.reorder_tag(did, parent_id, None, Some(after_id))
                {
                    reorder_err = Some(err.to_string());
                }
                if let Some(pid) = parent_id {
                    self.expanded_tags.insert(pid);
                }
                self.refresh_all(cx);
                if let Some(err) = reorder_err {
                    self.set_flash(FlashSeverity::Warn, err, cx);
                }
                cx.notify();
                Some(did)
            }
            Err(err) => {
                self.set_flash(FlashSeverity::Error, err.to_string(), cx);
                cx.notify();
                None
            }
        }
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
                self.set_flash(FlashSeverity::Error, err.to_string(), cx);
            }
        }
        cx.notify();
    }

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
                self.set_flash(FlashSeverity::Error, err.to_string(), cx);
            }
        }
        cx.notify();
    }

    pub fn nudge_tag_order(&mut self, tag_id: TagId, delta: isize, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.nudge_tag_order(tag_id, delta) {
            Ok(()) => self.refresh_all(cx),
            Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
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
                self.collapsed_dividers.remove(&tag_id);
                self.refresh_all(cx);
            }
            Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
        }
        cx.notify();
    }

    pub fn merge_tag(&mut self, source_id: TagId, target_id: TagId, cx: &mut Context<Self>) {
        let target_label = self
            .tag_paths
            .get(&target_id)
            .cloned()
            .unwrap_or_else(|| "tag".to_string());
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.merge_tags(source_id, target_id) {
            Ok(()) => {
                self.filter_chips.retain(|c| c.tag_id != source_id);
                self.refresh_all(cx);
                self.set_flash(FlashSeverity::Info, format!("merged → {target_label}"), cx);
            }
            Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
        }
        cx.notify();
    }

    fn is_tag_or_descendant(&self, candidate_id: TagId, ancestor_id: TagId) -> bool {
        let mut cur = Some(candidate_id);
        let mut guard = 0;
        while let Some(id) = cur {
            if id == ancestor_id {
                return true;
            }
            if guard > 64 {
                break;
            }
            guard += 1;
            cur = self
                .tags
                .iter()
                .find(|t| t.id == id)
                .and_then(|t| t.parent_id);
        }
        false
    }

    pub fn merge_candidates(&self, source_id: TagId, raw: &str) -> Vec<(TagId, String)> {
        let lower = raw.trim().to_lowercase();
        let mut out: Vec<(TagId, String)> = self
            .tags
            .iter()
            .filter(|t| !t.is_divider && !self.is_tag_or_descendant(t.id, source_id))
            .filter_map(|t| {
                let path = self.tag_paths.get(&t.id)?;
                if lower.is_empty() || path.to_lowercase().contains(&lower) {
                    Some((t.id, path.clone()))
                } else {
                    None
                }
            })
            .collect();
        out.sort_by_key(|(_, path)| path.to_lowercase());
        out.truncate(12);
        out
    }

    pub fn pick_relink_target(&mut self, entry_id: EntryId, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some("Select Relink Target".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(picked) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |app, cx| {
                let rel_opt = app
                    .workspace
                    .as_ref()
                    .map(|ws| normalize_rel_path(ws.root(), &picked));
                let Some(rel_res) = rel_opt else {
                    return;
                };
                match rel_res {
                    Ok(rel) => {
                        if let Some(ws) = &mut app.workspace {
                            match ws.relink_missing(entry_id, &rel) {
                                Ok(()) => {
                                    if matches!(app.modal, ModalKind::RelinkEntry(id) if id == entry_id)
                                    {
                                        app.modal = ModalKind::None;
                                    }
                                    app.refresh_all(cx);
                                    app.sync_watcher_dirs();
                                    app.set_flash(
                                        FlashSeverity::Info,
                                        format!("relinked → {rel}"),
                                        cx,
                                    );
                                }
                                Err(err) => {
                                    app.set_flash(FlashSeverity::Error, err.to_string(), cx);
                                }
                            }
                        }
                    }
                    Err(err) => {
                        app.set_flash(
                            FlashSeverity::Error,
                            format!("target must be inside workspace: {err}"),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn filtered_recent_workspaces(&self, filter: &str) -> Vec<PathBuf> {
        let lower = filter.trim().to_lowercase();
        self.recent
            .recent
            .iter()
            .filter(|p| {
                lower.is_empty() || p.display().to_string().to_lowercase().contains(&lower)
            })
            .cloned()
            .collect()
    }

    pub fn open_workspace_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_modal(ModalKind::SwitchWorkspace, "", window, cx);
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
        let segment = raw.rsplit_once(',').map(|(_, s)| s).unwrap_or(raw);
        let trimmed = segment.trim();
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
            ModalKind::CommandPalette => self.filtered_commands(query.trim()).len(),
            ModalKind::QuickJump => self.filtered_quick_jump(query.trim()).len(),
            ModalKind::SwitchWorkspace => self.filtered_recent_workspaces(query.trim()).len() + 1,
            ModalKind::MergeTag(source_id) => self.merge_candidates(*source_id, query.trim()).len(),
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
        cx.notify();
    }

    pub fn autocomplete_quick_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal != ModalKind::QuickTag {
            return;
        }
        let query = self.modal_input.read(cx).value().to_string();
        let candidates = self.quick_tag_candidates(&query);
        if let Some(cand) = candidates.get(self.modal_cursor) {
            let text = if let Some((prefix, _)) = query.rsplit_once(',') {
                format!("{}, {}", prefix.trim_end(), cand.text())
            } else {
                cand.text().to_string()
            };
            self.modal_input.update(cx, |s, cx| {
                s.set_value(text, window, cx);
            });
            self.modal_cursor = 0;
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
            QuickJumpItem::Path { rel_path, .. } => {
                let parent = taggy_core::path::rel_parent(&rel_path).map(ToString::to_string);
                self.active_dir = parent;
                self.preview.cancel_pending_thumbs();
                self.refresh_items(cx);

                // Only clear existing filters if the target entry is excluded by them.
                let mut found = self.items.iter().position(|i| i.rel_path == rel_path);
                if found.is_none() {
                    self.filter_chips.clear();
                    self.special_terms.clear();
                    self.search_input
                        .update(cx, |s, cx| s.set_value("", window, cx));
                    self.refresh_items(cx);
                    found = self.items.iter().position(|i| i.rel_path == rel_path);
                }

                self.sync_watcher_dirs();
                if let Some(idx) = found {
                    let key = ItemKey::from_browse(&self.items[idx]);
                    self.selected_keys.clear();
                    self.selected_keys.insert(key);
                    self.focused_index = Some(idx);
                    self.anchor_index = Some(idx);
                    let offset = usize::from(self.active_dir.is_some() && self.is_browse_mode(cx));
                    match self.view_mode {
                        ViewMode::List => {
                            self.list_scroll
                                .scroll_to_item(idx + offset, gpui_kit::ScrollStrategy::Center);
                        }
                        ViewMode::Grid => {
                            let cols = self.grid_cols.max(1);
                            self.grid_scroll.scroll_to_item(
                                (idx + offset) / cols,
                                gpui_kit::ScrollStrategy::Center,
                            );
                        }
                    }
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
        self.submit_modal_inner(false, window, cx);
    }

    pub fn submit_modal_inner(
        &mut self,
        keep_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.modal_input.read(cx).value().to_string();
        let trimmed = text.trim().to_string();
        let kind = self.modal.clone();

        match kind {
            ModalKind::None => (),
            ModalKind::QuickTag => {
                if trimmed.contains(',') {
                    self.apply_quick_tag_text(&trimmed, cx);
                } else {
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
                }
                if keep_open {
                    self.modal_cursor = 0;
                    self.modal_input.update(cx, |s, cx| {
                        s.set_value("", window, cx);
                        s.focus(window, cx);
                    });
                    cx.notify();
                } else {
                    self.close_modal(window, cx);
                }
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
            ModalKind::SwitchWorkspace => {
                let recents = self.filtered_recent_workspaces(&trimmed);
                if let Some(path) = recents.get(self.modal_cursor) {
                    let path = path.clone();
                    self.close_modal(window, cx);
                    self.open_workspace_path(&path, cx);
                } else {
                    self.close_modal(window, cx);
                    self.prompt_open_workspace(cx);
                }
            }
            ModalKind::Confirm { action, .. } => {
                self.execute_confirm_action(action, window, cx);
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
                        Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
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
                            Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
                        }
                    }
                }
                self.close_modal(window, cx);
            }
            ModalKind::NewTag(parent_id) => {
                if !trimmed.is_empty()
                    && let Some(ws) = &mut self.workspace
                {
                    let res = if trimmed.contains('/') {
                        ws.ensure_tag_path_under(parent_id, &trimmed)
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
                        Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
                    }
                }
                self.close_modal(window, cx);
            }
            ModalKind::RenameTag(tag_id) => {
                let is_divider = self.tags.iter().any(|t| t.id == tag_id && t.is_divider);
                if is_divider || !trimmed.is_empty() {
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
                let cands = self.merge_candidates(source_id, &trimmed);
                if let Some((target_id, _)) = cands.get(self.modal_cursor).or_else(|| cands.first())
                {
                    let target_id = *target_id;
                    self.merge_tag(source_id, target_id, cx);
                } else if !trimmed.is_empty()
                    && let Some(ws) = &mut self.workspace
                {
                    match ws.resolve_tag_path(&trimmed) {
                        Ok(Some(target_id)) => {
                            self.merge_tag(source_id, target_id, cx);
                        }
                        Ok(None) => {
                            self.set_flash(
                                FlashSeverity::Warn,
                                format!("tag not found: {trimmed}"),
                                cx,
                            );
                        }
                        Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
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
                            self.set_flash(
                                FlashSeverity::Info,
                                format!("relinked → {trimmed}"),
                                cx,
                            );
                        }
                        Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
                    }
                }
                self.close_modal(window, cx);
            }
        }
    }

    fn command_available(&self, id: CommandId) -> bool {
        let has_ws = self.workspace.is_some();
        let focused_missing = self
            .focused_item()
            .is_some_and(|e| e.status == EntryStatus::Missing && e.entry_id.is_some());
        let focused_present = self
            .focused_item()
            .is_some_and(|e| e.status == EntryStatus::Present);
        let single_tag_filter = self.filter_chips.len() == 1;
        match id {
            CommandId::OpenWorkspace | CommandId::SwitchWorkspace => true,
            CommandId::InitWorkspace => self.uninitialized_dir.is_some(),
            CommandId::NewFolder
            | CommandId::NewTag
            | CommandId::NewDivider
            | CommandId::Reconcile
            | CommandId::FilterUntagged => has_ws,
            CommandId::FilterMissing => {
                has_ws
                    && (self.missing_count > 0
                        || self
                            .special_terms
                            .contains(&Term::Status(EntryStatus::Missing)))
            }
            CommandId::ClearFilters => {
                has_ws
                    && (!self.filter_chips.is_empty()
                        || !self.special_terms.is_empty()
                        || self.active_dir.is_some())
            }
            CommandId::RelinkMissing | CommandId::PurgeMissing => has_ws && focused_missing,
            CommandId::DeleteActiveTag | CommandId::MergeActiveTag => has_ws && single_tag_filter,
            CommandId::RevealInFileManager => has_ws && focused_present,
            CommandId::CopyPlainPaths => has_ws && !self.selected_or_focused_targets().is_empty(),
        }
    }

    pub fn filtered_commands(&self, filter: &str) -> Vec<CommandItem> {
        let f = filter.to_lowercase();
        ALL_COMMANDS
            .iter()
            .copied()
            .filter(|c| self.command_available(c.id))
            .filter(|c| f.is_empty() || c.label.to_lowercase().contains(&f))
            .collect()
    }

    /// Searches all active non-group tags (including collapsed children) via `self.tag_paths`.
    /// Path matches rank exact filename > filename prefix > filename substring > full path substring.
    pub fn filtered_quick_jump(&self, filter: &str) -> Vec<QuickJumpItem> {
        let f = filter.to_lowercase();
        let mut ranked_paths: Vec<(u8, usize, String, bool)> = Vec::new();
        let mut push_candidate = |rel_path: &str, is_dir: bool| {
            let rel_lower = rel_path.to_lowercase();
            let rank = if f.is_empty() {
                0
            } else {
                let name_lower = taggy_core::path::rel_name(&rel_lower);
                if name_lower == f {
                    0
                } else if name_lower.starts_with(&f) {
                    1
                } else if name_lower.contains(&f) {
                    2
                } else if rel_lower.contains(&f) {
                    3
                } else {
                    return;
                }
            };
            ranked_paths.push((rank, rel_path.len(), rel_path.to_string(), is_dir));
        };

        if !self.path_index.is_empty() {
            for s in &self.path_index {
                push_candidate(&s.rel_path, s.kind == EntryKind::Dir);
            }
        } else {
            for i in &self.items {
                push_candidate(&i.rel_path, i.kind == EntryKind::Dir);
            }
        }
        if !f.is_empty() {
            ranked_paths.sort_by(|a, b| {
                a.0.cmp(&b.0)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.2.to_lowercase().cmp(&b.2.to_lowercase()))
            });
        }
        let mut out: Vec<QuickJumpItem> = ranked_paths
            .into_iter()
            .take(18)
            .map(|(_, _, rel_path, is_dir)| QuickJumpItem::Path { rel_path, is_dir })
            .collect();

        for tag in &self.tags {
            if tag.is_divider {
                continue;
            }
            if let Some(full_path) = self.tag_paths.get(&tag.id)
                && (f.is_empty() || full_path.to_lowercase().contains(&f))
            {
                out.push(QuickJumpItem::Tag(tag.id));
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
            CommandId::SwitchWorkspace => self.open_workspace_switcher(window, cx),
            CommandId::InitWorkspace => self.init_current_dir(cx),
            CommandId::NewFolder => self.open_modal(ModalKind::NewFolder, "", window, cx),
            CommandId::NewTag => self.open_modal(ModalKind::NewTag(None), "", window, cx),
            CommandId::NewDivider => {
                self.create_divider(None, None, cx);
            }
            CommandId::Reconcile => self.reconcile_now(cx),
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
                {
                    self.request_purge_missing(eid, window, cx);
                }
            }
            CommandId::DeleteActiveTag => {
                if self.filter_chips.len() == 1 {
                    let tid = self.filter_chips[0].tag_id;
                    self.delete_tag(tid, DeleteTagMode::PromoteChildren, cx);
                } else {
                    self.set_flash(FlashSeverity::Warn, "select 1 tag filter", cx);
                    cx.notify();
                }
            }
            CommandId::MergeActiveTag => {
                if self.filter_chips.len() == 1 {
                    let tid = self.filter_chips[0].tag_id;
                    self.open_modal(ModalKind::MergeTag(tid), "", window, cx);
                } else {
                    self.set_flash(FlashSeverity::Warn, "select 1 tag filter", cx);
                    cx.notify();
                }
            }
            CommandId::RevealInFileManager => self.reveal_selected_in_file_manager(cx),
            CommandId::CopyPlainPaths => self.copy_plain_paths(cx),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandId {
    OpenWorkspace,
    SwitchWorkspace,
    InitWorkspace,
    NewFolder,
    NewTag,
    NewDivider,
    Reconcile,
    FilterMissing,
    FilterUntagged,
    ClearFilters,
    RelinkMissing,
    PurgeMissing,
    DeleteActiveTag,
    MergeActiveTag,
    RevealInFileManager,
    CopyPlainPaths,
}

#[derive(Debug, Clone, Copy)]
pub struct CommandItem {
    pub id: CommandId,
    pub label: &'static str,
    pub shortcut: Option<&'static str>,
}

#[cfg(target_os = "macos")]
pub const ALL_COMMANDS: &[CommandItem] = &[
    CommandItem {
        id: CommandId::SwitchWorkspace,
        label: "Switch Workspace…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::OpenWorkspace,
        label: "Open Workspace",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::InitWorkspace,
        label: "Init .taggy",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::NewFolder,
        label: "New Folder",
        shortcut: Some("⌘⇧N"),
    },
    CommandItem {
        id: CommandId::NewTag,
        label: "New Tag",
        shortcut: Some("⌘⇧T"),
    },
    CommandItem {
        id: CommandId::NewDivider,
        label: "New Divider",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::Reconcile,
        label: "Reconcile",
        shortcut: Some("⌘R"),
    },
    CommandItem {
        id: CommandId::RevealInFileManager,
        label: "Reveal in Finder",
        shortcut: Some("⌘⌥R"),
    },
    CommandItem {
        id: CommandId::CopyPlainPaths,
        label: "Copy Plain Path(s)",
        shortcut: Some("⌘⇧C"),
    },
    CommandItem {
        id: CommandId::FilterMissing,
        label: "Filter Missing",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::FilterUntagged,
        label: "Filter Untagged",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::ClearFilters,
        label: "Clear Filters",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::RelinkMissing,
        label: "Relink Missing",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::PurgeMissing,
        label: "Purge Missing",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::DeleteActiveTag,
        label: "Delete Active Tag",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::MergeActiveTag,
        label: "Merge Active Tag…",
        shortcut: None,
    },
];

#[cfg(not(target_os = "macos"))]
pub const ALL_COMMANDS: &[CommandItem] = &[
    CommandItem {
        id: CommandId::SwitchWorkspace,
        label: "Switch Workspace…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::OpenWorkspace,
        label: "Open Workspace",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::InitWorkspace,
        label: "Init .taggy",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::NewFolder,
        label: "New Folder",
        shortcut: Some("Ctrl+Shift+N"),
    },
    CommandItem {
        id: CommandId::NewTag,
        label: "New Tag",
        shortcut: Some("Ctrl+Shift+T"),
    },
    CommandItem {
        id: CommandId::NewDivider,
        label: "New Divider",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::Reconcile,
        label: "Reconcile",
        shortcut: Some("Ctrl+R"),
    },
    CommandItem {
        id: CommandId::RevealInFileManager,
        label: "Reveal in File Manager",
        shortcut: Some("Ctrl+Alt+R"),
    },
    CommandItem {
        id: CommandId::CopyPlainPaths,
        label: "Copy Plain Path(s)",
        shortcut: Some("Ctrl+Shift+C"),
    },
    CommandItem {
        id: CommandId::FilterMissing,
        label: "Filter Missing",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::FilterUntagged,
        label: "Filter Untagged",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::ClearFilters,
        label: "Clear Filters",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::RelinkMissing,
        label: "Relink Missing",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::PurgeMissing,
        label: "Purge Missing",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::DeleteActiveTag,
        label: "Delete Active Tag",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::MergeActiveTag,
        label: "Merge Active Tag…",
        shortcut: None,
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

#[derive(Debug, Clone)]
pub enum QuickJumpItem {
    Path { rel_path: String, is_dir: bool },
    Tag(TagId),
}
