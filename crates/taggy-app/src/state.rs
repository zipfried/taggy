use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    App, AppContext, ClipboardEntry, ClipboardItem, Context, Entity, ExternalPaths, FocusHandle,
    Hsla, PathPromptOptions, Pixels, ScrollHandle, SharedString, Subscription,
    UniformListScrollHandle, Window, px,
};
use rayon::prelude::*;
use taggy_core::{
    BrowseItem, DeleteTagMode, DirScope, EntryId, EntryKind, EntryStatus, MediaDimsRow, QuerySpec,
    ScannedItem, SortOrder, TagCounts, TagId, TagRecord, TaggyError, Term, VerifyReport,
    WatchEvent, Workspace, WorkspaceWatcher, compute_entry_fingerprints, compute_quick_hash,
    list_child_dirs_with_children, path::join_rel_path, plan_reconcile_missing,
    plan_verify_managed, read_dir_raw, scan_workspace_parallel, workspace_fs::is_workspace_root,
    workspace_fs::thumbs_dir,
};

use crate::app_config::{RecentWorkspaces, ThemePreference, UiPrefs};
use crate::model::{
    ActivePopover, ConfirmAction, ContextMenuState, ContextMenuTarget, DirTreeRow, FlashSeverity,
    InlineEditState, ItemKey, LauncherMode, ModalKind, SidebarMode, SidebarTagRow, StatusFlash,
    TagFilterChip, ViewMode, build_dir_tree_rows, build_sidebar_tag_rows, build_tag_library_order,
    shortest_display_tag_path,
};
use crate::preview::{
    DEFAULT_THUMBS_MAX_BYTES, DEFAULT_THUMBS_MAX_FILES, PreviewData, PreviewKind,
    ThumbEvictionCounter, ensure_thumbnail, ensure_video_thumbnail, evict_thumbs_cache_if_needed,
    fnv1a_64, load_lightbox_image_in_workspace, load_preview_in_workspace, probe_image_dimensions,
};
use crate::state_index::{IndexStore, compute_fs_patches};
use crate::theme::{
    DRAWER_MAX_W, DRAWER_MIN_W, GRID_CELL_MAX_W, GRID_CELL_MIN_W, GRID_CELL_W, SIDEBAR_MAX_W,
    SIDEBAR_MIN_W, tag_color_for,
};

#[cfg(test)]
pub use crate::state_modals::CommandId;
pub use crate::state_modals::{QuickJumpItem, QuickTagCandidate};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeSide {
    Sidebar,
    Preview,
}

#[derive(Debug, Clone, Copy)]
pub struct ResizeDrag {
    pub side: ResizeSide,
    pub start_x: f32,
    pub start_w: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LightboxZoom {
    Fit,
    Pct100,
    Pct150,
}

pub struct LightboxState {
    pub open: bool,
    pub rel_path: Option<String>,
    pub image_path: Option<PathBuf>,
    pub dimensions: Option<(u32, u32)>,
    pub zoom: LightboxZoom,
    pub loading: bool,
    pub scroll: ScrollHandle,
    epoch: usize,
}

impl Default for LightboxState {
    fn default() -> Self {
        Self {
            open: false,
            rel_path: None,
            image_path: None,
            dimensions: None,
            zoom: LightboxZoom::Fit,
            loading: false,
            scroll: ScrollHandle::new(),
            epoch: 0,
        }
    }
}

pub const MAX_THUMB_CACHE: usize = 1_500;
pub const MAX_FAILED_THUMBS: usize = 512;
const MAX_QUEUED_THUMBS: usize = 256;
pub const PREVIEW_DEBOUNCE: Duration = Duration::from_millis(60);
pub const WATCHER_RESCAN_COOLDOWN: Duration = Duration::from_secs(4);
pub const FLASH_INFO_DURATION: Duration = Duration::from_millis(3500);
pub const FLASH_ERROR_DURATION: Duration = Duration::from_millis(8000);

/// Injectable runtime pipeline configuration so production builds and async integration tests
/// run the exact same open -> scan -> browse -> watcher -> patch -> reconcile pipeline while
/// synchronous unit tests can opt into deterministic inline execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppRuntimeConfig {
    pub async_open: bool,
    pub async_browse: bool,
    pub enable_watcher: bool,
    pub auto_open_recent: bool,
    pub persist_user_config: bool,
    pub sync_probe_threshold: usize,
}

impl AppRuntimeConfig {
    pub const fn production() -> Self {
        Self {
            async_open: true,
            async_browse: true,
            enable_watcher: true,
            auto_open_recent: true,
            persist_user_config: true,
            sync_probe_threshold: 0,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub const fn sync_for_tests() -> Self {
        Self {
            async_open: false,
            async_browse: false,
            enable_watcher: false,
            auto_open_recent: false,
            persist_user_config: false,
            sync_probe_threshold: 64,
        }
    }
}

pub(crate) fn format_workspace_error(err: &TaggyError) -> String {
    match err {
        TaggyError::WorkspaceLocked(path) => format!(
            "Workspace is already open in another Taggy instance ({}). Close the other window and try again.",
            crate::platform::display_path(path).display()
        ),
        other => other.to_string(),
    }
}

/// Bounded O(log N) LRU cache backed by `HashMap` + monotonic tick `BTreeMap`.
#[derive(Debug, Clone)]
pub struct LruCache<K, V> {
    capacity: usize,
    tick: u64,
    map: HashMap<K, (V, u64)>,
    order: BTreeMap<u64, K>,
}

impl<K: Eq + Hash + Clone, V> LruCache<K, V> {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            tick: 0,
            map: HashMap::new(),
            order: BTreeMap::new(),
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn contains_key(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }

    pub fn insert(&mut self, key: K, value: V) {
        let t = self.next_tick();
        if let Some((_, old_t)) = self.map.insert(key.clone(), (value, t)) {
            self.order.remove(&old_t);
        }
        self.order.insert(t, key);
        while self.map.len() > self.capacity {
            if let Some((_, oldest)) = self.order.pop_first() {
                self.map.remove(&oldest);
            } else {
                break;
            }
        }
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        let old_t = self.map.get(key)?.1;
        let t = self.next_tick();
        if let Some(owned_k) = self.order.remove(&old_t) {
            self.order.insert(t, owned_k);
        }
        if let Some((val, entry_t)) = self.map.get_mut(key) {
            *entry_t = t;
            Some(val)
        } else {
            None
        }
    }

    pub fn retain(&mut self, mut f: impl FnMut(&K, &mut V) -> bool) {
        let mut removed_ticks = Vec::new();
        self.map.retain(|k, (v, t)| {
            if f(k, v) {
                true
            } else {
                removed_ticks.push(*t);
                false
            }
        });
        for t in removed_ticks {
            self.order.remove(&t);
        }
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.map.iter().map(|(k, (v, _))| (k, v))
    }
}

/// Bounded LRU set so transient thumbnail failures can eventually retry instead of sticking forever.
#[derive(Debug, Clone)]
pub struct LruSet<K> {
    inner: LruCache<K, ()>,
}

impl<K: Eq + Hash + Clone> LruSet<K> {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: LruCache::new(capacity),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    pub fn insert(&mut self, key: K) {
        self.inner.insert(key, ());
    }

    pub fn contains(&self, key: &K) -> bool {
        self.inner.contains_key(key)
    }

    pub fn retain(&mut self, mut f: impl FnMut(&K) -> bool) {
        self.inner.retain(|k, _| f(k));
    }

    pub fn clear(&mut self) {
        self.inner.clear();
    }
}

#[derive(Debug, Clone)]
struct ThumbJob {
    rel: String,
    abs: PathBuf,
    kind: PreviewKind,
    size: Option<u64>,
    mtime: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedThumb {
    pub path: PathBuf,
    pub size: u64,
    pub mtime_ms: i64,
}

fn default_max_thumb_workers() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 4)
}

pub struct PreviewState {
    pub open: bool,
    pub rel_path: Option<String>,
    pub data: Option<PreviewData>,
    pub thumb_paths: LruCache<String, CachedThumb>,
    pub pending_thumbs: HashSet<String>,
    in_flight_thumbs: HashSet<String>,
    thumb_queue: Vec<ThumbJob>,
    pub(crate) active_thumb_workers: usize,
    pub(crate) max_thumb_workers: usize,
    pub failed_thumbs: LruSet<String>,
    pub(crate) thumb_eviction_counter: ThumbEvictionCounter,
    thumb_cancel: Arc<AtomicBool>,
    thumb_epoch: usize,
    preview_epoch: usize,
}

impl Default for PreviewState {
    fn default() -> Self {
        Self {
            open: false,
            rel_path: None,
            data: None,
            thumb_paths: LruCache::new(MAX_THUMB_CACHE),
            pending_thumbs: HashSet::new(),
            in_flight_thumbs: HashSet::new(),
            thumb_queue: Vec::new(),
            active_thumb_workers: 0,
            max_thumb_workers: default_max_thumb_workers(),
            failed_thumbs: LruSet::new(MAX_FAILED_THUMBS),
            thumb_eviction_counter: ThumbEvictionCounter::new(),
            thumb_cancel: Arc::new(AtomicBool::new(false)),
            thumb_epoch: 0,
            preview_epoch: 0,
        }
    }
}

impl PreviewState {
    pub fn reset(&mut self) {
        self.rel_path = None;
        self.data = None;
        self.thumb_paths.clear();
        self.failed_thumbs.clear();
        self.cancel_pending_thumbs();
        self.preview_epoch = self.preview_epoch.wrapping_add(1);
    }

    pub fn cancel_pending_thumbs(&mut self) {
        self.thumb_cancel.store(true, Ordering::Relaxed);
        self.thumb_cancel = Arc::new(AtomicBool::new(false));
        self.thumb_epoch = self.thumb_epoch.wrapping_add(1);
        self.thumb_queue.clear();
        self.pending_thumbs.clear();
        self.in_flight_thumbs.clear();
    }

    pub fn get_thumb(
        &mut self,
        rel: &str,
        size: Option<u64>,
        mtime_ms: Option<i64>,
    ) -> Option<PathBuf> {
        let cached = self.thumb_paths.get(&rel.to_string())?;
        if let (Some(sz), Some(mt)) = (size, mtime_ms)
            && (cached.size != sz || cached.mtime_ms != mt)
        {
            return None;
        }
        Some(cached.path.clone())
    }

    pub fn invalidate_path(&mut self, rel: &str) {
        let prefix = format!("{rel}/");
        self.thumb_paths
            .retain(|k, _| k != rel && !k.starts_with(&prefix));
        self.pending_thumbs
            .retain(|k| k != rel && !k.starts_with(&prefix));
        self.in_flight_thumbs
            .retain(|k| k != rel && !k.starts_with(&prefix));
        self.thumb_queue
            .retain(|job| job.rel != rel && !job.rel.starts_with(&prefix));
        self.failed_thumbs
            .retain(|k| k != rel && !k.starts_with(&prefix));
        if self
            .rel_path
            .as_deref()
            .is_some_and(|p| p == rel || p.starts_with(&prefix))
        {
            self.data = None;
            self.preview_epoch = self.preview_epoch.wrapping_add(1);
        }
    }

    #[cfg(test)]
    pub(crate) fn queued_thumb_rels(&self) -> Vec<String> {
        self.thumb_queue.iter().map(|j| j.rel.clone()).collect()
    }
}

pub struct TaggyApp {
    pub runtime: AppRuntimeConfig,
    pub workspace: Option<Workspace>,
    pub uninitialized_dir: Option<PathBuf>,
    pub opening_workspace: bool,
    open_epoch: usize,
    pub watcher: Option<WorkspaceWatcher>,
    pub recent: RecentWorkspaces,
    pub ui_prefs: UiPrefs,
    bounds_save_epoch: usize,

    pub collapsed_dividers: HashSet<TagId>,
    pub tags: Vec<TagRecord>,
    pub tag_paths: HashMap<TagId, String>,
    tag_library_order: HashMap<TagId, usize>,
    pub display_tag_names: HashMap<TagId, String>,
    pub tag_colors: HashMap<TagId, Hsla>,
    pub tag_counts: HashMap<TagId, TagCounts>,
    pub recent_tags: HashMap<TagId, i64>,
    pub tag_rows: Vec<SidebarTagRow>,
    pub expanded_tags: HashSet<TagId>,

    pub loaded_dir_children: HashMap<String, Vec<String>>,
    pub dir_has_children: HashMap<String, bool>,
    pub dir_rows: Vec<DirTreeRow>,
    pub expanded_dirs: HashSet<String>,
    pub active_dir: Option<String>,
    pub dir_recursive: bool,

    pub index: IndexStore,
    /// Test-compatibility mirror for existing unit tests that write `app.path_index = vec![...]`.
    #[cfg(test)]
    pub path_index: Vec<ScannedItem>,
    pub scanning: bool,
    pub probing_media: bool,
    probe_epoch: usize,
    pending_reconcile_missing: bool,
    reconcile_include_known: bool,
    last_verify: Option<VerifyReport>,
    rescan_requested: bool,
    scan_cancel: Arc<AtomicBool>,
    pub pending_clear_search: bool,

    pub filter_chips: Vec<TagFilterChip>,
    pub special_terms: Vec<Term>,
    pub search_input: Entity<InputState>,
    pub modal_input: Entity<InputState>,
    pub inline_edit_input: Entity<InputState>,
    pub color_hex_input: Entity<InputState>,
    pub ignore_patterns_input: Entity<InputState>,
    pub eager_hash_mb: u64,
    pub inline_edit: Option<InlineEditState>,
    pub active_popover: ActivePopover,
    pub active_popover_anchor: Option<gpui_kit::Point<gpui_kit::Pixels>>,
    _subscriptions: Vec<Subscription>,

    pub items: Vec<BrowseItem>,
    pub query_truncated: bool,
    pub query_total_matched: usize,
    last_query_warning: Option<String>,
    pub selected_keys: HashSet<ItemKey>,
    pub focused_index: Option<usize>,
    pub anchor_index: Option<usize>,
    pub selection_anchor: Option<String>,
    pub missing_count: usize,

    pub sidebar_visible: bool,
    pub sidebar_width: Pixels,
    pub preview_width: Pixels,
    pub active_resize: Option<ResizeDrag>,
    pub sidebar_mode: SidebarMode,
    pub view_mode: ViewMode,
    pub theme_pref: ThemePreference,
    pub narrow_overlay_pane: Option<ResizeSide>,
    pub settings_open: bool,
    pub main_pane_width: f32,
    pub grid_cell_w: f32,
    pub grid_cover: bool,
    pub grid_cols: usize,
    pub preview: PreviewState,
    pub lightbox: LightboxState,
    pub modal: ModalKind,
    pub modal_cursor: usize,
    pub context_menu: Option<ContextMenuState>,
    pub sort_order: SortOrder,

    pub focus_handle: FocusHandle,
    pub modal_focus_handle: FocusHandle,
    pub list_scroll: UniformListScrollHandle,
    pub grid_scroll: UniformListScrollHandle,
    pub tag_scroll: UniformListScrollHandle,
    pub dir_scroll: UniformListScrollHandle,
    pub preview_scroll: ScrollHandle,
    pub modal_scroll: ScrollHandle,
    pub status_flash: Option<StatusFlash>,
    flash_seq: u64,
    pub(crate) last_window_title: String,
    watcher_epoch: usize,
    scan_epoch: usize,
    verify_epoch: usize,
    reconcile_epoch: usize,
    dir_load_epoch: usize,
    browse_epoch: usize,
    last_watcher_rescan: Option<Instant>,
    last_missing_rescan: Option<Instant>,
    watch_limit_warned: bool,
    pub(crate) search_epoch: usize,
}

impl TaggyApp {
    pub fn new(initial_path: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        #[cfg(test)]
        let runtime = AppRuntimeConfig::sync_for_tests();
        #[cfg(not(test))]
        let runtime = AppRuntimeConfig::production();
        Self::new_with_runtime(initial_path, runtime, window, cx)
    }

    pub fn new_with_runtime(
        initial_path: Option<PathBuf>,
        runtime: AppRuntimeConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search files, #tag…"));
        let modal_input = cx.new(|cx| InputState::new(window, cx));
        let inline_edit_input = cx.new(|cx| InputState::new(window, cx));
        let color_hex_input = cx.new(|cx| InputState::new(window, cx).placeholder("#rrggbb"));
        let ignore_patterns_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(".git, node_modules, …"));
        let ui_prefs = if runtime.persist_user_config {
            UiPrefs::load()
        } else {
            UiPrefs::default()
        };

        let search_sub = cx.subscribe_in(
            &search_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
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
            },
        );

        let modal_sub = cx.subscribe_in(
            &modal_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.modal_cursor = 0;
                    this.modal_scroll
                        .set_offset(gpui_kit::point(gpui_kit::px(0.0), gpui_kit::px(0.0)));
                    if let ModalKind::Launcher(cur_mode) = this.modal {
                        let val = this.modal_input.read(cx).value().to_string();
                        if val.starts_with('@') && cur_mode != LauncherMode::QuickJump {
                            this.modal = ModalKind::Launcher(LauncherMode::QuickJump);
                            this.modal_input
                                .update(cx, |s, cx| s.set_value(val[1..].to_string(), window, cx));
                        } else if val.starts_with('>') && cur_mode != LauncherMode::Workspaces {
                            this.modal = ModalKind::Launcher(LauncherMode::Workspaces);
                            this.modal_input
                                .update(cx, |s, cx| s.set_value(val[1..].to_string(), window, cx));
                        }
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { shift, .. } => {
                    this.submit_modal_inner(*shift, window, cx);
                }
                _ => {}
            },
        );

        let inline_sub = cx.subscribe_in(
            &inline_edit_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.commit_inline_edit(window, cx);
                }
                InputEvent::Blur if this.inline_edit.is_some() => {
                    this.cancel_inline_edit(window, cx);
                }
                _ => {}
            },
        );

        let color_sub = cx.subscribe_in(
            &color_hex_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event
                    && let ActivePopover::TagColor(tid) = this.active_popover
                {
                    let val = this.color_hex_input.read(cx).value().trim().to_string();
                    let color = (!val.is_empty()).then_some(val);
                    this.recolor_tag(tid, color, cx);
                    this.active_popover = ActivePopover::None;
                    this.focus_handle.focus(window, cx);
                    cx.notify();
                }
            },
        );

        let bounds_sub = cx.observe_window_bounds(window, |this, window, cx| {
            let b = window.bounds();
            let x: f32 = b.origin.x.into();
            let y: f32 = b.origin.y.into();
            let w: f32 = b.size.width.into();
            let h: f32 = b.size.height.into();
            if w < 200.0 || h < 200.0 {
                return;
            }
            this.ui_prefs.window_x = Some(x);
            this.ui_prefs.window_y = Some(y);
            this.ui_prefs.window_w = Some(w);
            this.ui_prefs.window_h = Some(h);
            this.bounds_save_epoch = this.bounds_save_epoch.wrapping_add(1);
            let epoch = this.bounds_save_epoch;
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(400))
                    .await;
                let _ = this.update(cx, |app, _| {
                    if app.bounds_save_epoch == epoch && app.runtime.persist_user_config {
                        app.ui_prefs.save();
                    }
                });
            })
            .detach();
        });

        let appearance_sub = cx.observe_window_appearance(window, |this, window, cx| {
            if this.theme_pref == ThemePreference::System {
                crate::theme::apply_theme_preference(ThemePreference::System, Some(window), cx);
                cx.notify();
            }
        });

        let sidebar_width = px(ui_prefs.sidebar_width.clamp(SIDEBAR_MIN_W, SIDEBAR_MAX_W));
        let preview_width = px(ui_prefs.preview_width.clamp(DRAWER_MIN_W, DRAWER_MAX_W));
        let sidebar_mode = match ui_prefs.sidebar_mode.as_str() {
            "dirs" => SidebarMode::Dirs,
            _ => SidebarMode::Tags,
        };
        let view_mode = match ui_prefs.view_mode.as_str() {
            "grid" => ViewMode::Grid,
            _ => ViewMode::List,
        };
        let sort_order = match ui_prefs.sort_order.as_str() {
            "name_desc" => SortOrder::NameDesc,
            "size" => SortOrder::SizeDesc,
            "date" => SortOrder::ModifiedDesc,
            _ => SortOrder::NameAsc,
        };
        let preview = PreviewState {
            open: ui_prefs.preview_open,
            ..Default::default()
        };

        let recent = if runtime.persist_user_config {
            RecentWorkspaces::load()
        } else {
            RecentWorkspaces::default()
        };
        let mut app = Self {
            runtime,
            workspace: None,
            uninitialized_dir: None,
            opening_workspace: false,
            open_epoch: 0,
            watcher: None,
            recent,
            ui_prefs: ui_prefs.clone(),
            bounds_save_epoch: 0,

            collapsed_dividers: HashSet::new(),
            tags: Vec::new(),
            tag_paths: HashMap::new(),
            tag_library_order: HashMap::new(),
            display_tag_names: HashMap::new(),
            tag_colors: HashMap::new(),
            tag_counts: HashMap::new(),
            recent_tags: HashMap::new(),
            tag_rows: Vec::new(),
            expanded_tags: HashSet::new(),

            loaded_dir_children: HashMap::new(),
            dir_has_children: HashMap::new(),
            dir_rows: Vec::new(),
            expanded_dirs: HashSet::new(),
            active_dir: None,
            dir_recursive: true,

            index: IndexStore::default(),
            #[cfg(test)]
            path_index: Vec::new(),
            scanning: false,
            probing_media: false,
            probe_epoch: 0,
            pending_reconcile_missing: false,
            reconcile_include_known: false,
            last_verify: None,
            rescan_requested: false,
            scan_cancel: Arc::new(AtomicBool::new(false)),
            pending_clear_search: false,

            filter_chips: Vec::new(),
            special_terms: Vec::new(),
            search_input,
            modal_input,
            inline_edit_input,
            color_hex_input,
            ignore_patterns_input,
            eager_hash_mb: 64,
            inline_edit: None,
            active_popover: ActivePopover::None,
            active_popover_anchor: None,
            _subscriptions: vec![
                search_sub,
                modal_sub,
                inline_sub,
                color_sub,
                bounds_sub,
                appearance_sub,
            ],

            items: Vec::new(),
            query_truncated: false,
            query_total_matched: 0,
            last_query_warning: None,
            selected_keys: HashSet::new(),
            focused_index: None,
            anchor_index: None,
            selection_anchor: None,
            missing_count: 0,

            sidebar_visible: ui_prefs.sidebar_visible,
            sidebar_width,
            preview_width,
            active_resize: None,
            sidebar_mode,
            view_mode,
            theme_pref: ui_prefs.theme,
            narrow_overlay_pane: None,
            settings_open: false,
            main_pane_width: 800.0,
            grid_cell_w: ui_prefs.grid_cell_w.clamp(GRID_CELL_MIN_W, GRID_CELL_MAX_W),
            grid_cover: ui_prefs.grid_cover,
            grid_cols: 5,
            preview,
            lightbox: LightboxState::default(),
            modal: ModalKind::None,
            modal_cursor: 0,
            context_menu: None,
            sort_order,

            focus_handle: cx.focus_handle(),
            modal_focus_handle: cx.focus_handle(),
            list_scroll: UniformListScrollHandle::new(),
            grid_scroll: UniformListScrollHandle::new(),
            tag_scroll: UniformListScrollHandle::new(),
            dir_scroll: UniformListScrollHandle::new(),
            preview_scroll: ScrollHandle::new(),
            modal_scroll: ScrollHandle::new(),
            status_flash: None,
            flash_seq: 0,
            last_window_title: "Taggy".to_string(),
            watcher_epoch: 0,
            scan_epoch: 0,
            verify_epoch: 0,
            reconcile_epoch: 0,
            dir_load_epoch: 0,
            browse_epoch: 0,
            last_watcher_rescan: None,
            last_missing_rescan: None,
            watch_limit_warned: false,
            search_epoch: 0,
        };

        if let Some(path) = initial_path {
            app.open_workspace_path(&path, cx);
        } else if app.runtime.auto_open_recent
            && let Some(auto_path) = app
                .recent
                .recent
                .iter()
                .find(|p| p.is_dir() && is_workspace_root(p))
                .cloned()
        {
            app.open_workspace_path(&auto_path, cx);
        }
        app.focus_handle.focus(window, cx);

        app
    }

    pub fn save_ui_prefs(&mut self) {
        self.ui_prefs.sidebar_visible = self.sidebar_visible;
        self.ui_prefs.sidebar_width =
            f32::from(self.sidebar_width).clamp(SIDEBAR_MIN_W, SIDEBAR_MAX_W);
        self.ui_prefs.sidebar_mode = match self.sidebar_mode {
            SidebarMode::Tags => "tags".to_string(),
            SidebarMode::Dirs => "dirs".to_string(),
        };
        self.ui_prefs.preview_open = self.preview.open;
        self.ui_prefs.preview_width =
            f32::from(self.preview_width).clamp(DRAWER_MIN_W, DRAWER_MAX_W);
        self.ui_prefs.view_mode = match self.view_mode {
            ViewMode::List => "list".to_string(),
            ViewMode::Grid => "grid".to_string(),
        };
        self.ui_prefs.sort_order = match self.sort_order {
            SortOrder::NameAsc => "name".to_string(),
            SortOrder::NameDesc => "name_desc".to_string(),
            SortOrder::SizeDesc => "size".to_string(),
            SortOrder::ModifiedDesc => "date".to_string(),
        };
        self.ui_prefs.grid_cell_w = self.grid_cell_w.clamp(GRID_CELL_MIN_W, GRID_CELL_MAX_W);
        self.ui_prefs.grid_cover = self.grid_cover;
        self.ui_prefs.theme = self.theme_pref;
        if self.runtime.persist_user_config {
            self.ui_prefs.save();
        }
    }

    pub fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = !self.settings_open;
        if self.settings_open {
            self.active_popover = ActivePopover::None;
            self.active_popover_anchor = None;
            self.context_menu = None;
            self.sync_settings_inputs(window, cx);
        } else {
            self.focus_handle.focus(window, cx);
        }
        cx.notify();
    }

    pub fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            self.settings_open = false;
            self.focus_handle.focus(window, cx);
            cx.notify();
        }
    }

    pub fn close_active_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_popover != ActivePopover::None {
            self.active_popover = ActivePopover::None;
            self.active_popover_anchor = None;
            self.focus_handle.focus(window, cx);
            cx.notify();
        }
    }

    pub fn sync_settings_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let cfg = ws.config();
        let joined = cfg.ignore_patterns.join(", ");
        self.eager_hash_mb = (cfg.eager_hash_max_bytes / (1024 * 1024)).max(1);
        self.ignore_patterns_input
            .update(cx, |s, cx| s.set_value(joined, window, cx));
    }

    pub fn save_workspace_config(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let raw = self.ignore_patterns_input.read(cx).value().to_string();
        let patterns: Vec<String> = raw
            .split([',', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        let mut cfg = ws.config().clone();
        let ignores_changed = cfg.ignore_patterns != patterns;
        cfg.ignore_patterns = patterns;
        cfg.eager_hash_max_bytes = self.eager_hash_mb.max(1) * 1024 * 1024;
        let path = taggy_core::workspace_fs::config_path(ws.root());
        match cfg.save(&path) {
            Ok(()) => {
                ws.update_config(cfg);
                if ignores_changed {
                    self.watcher = None;
                    self.watcher_epoch = self.watcher_epoch.wrapping_add(1);
                    self.watch_limit_warned = false;
                    self.loaded_dir_children.clear();
                    self.dir_has_children.clear();
                    self.start_watcher(cx);
                    self.reload_root_dirs(cx);
                    self.reload_active_dir_children(cx);
                    self.refresh_items(cx);
                    self.spawn_background_scan(cx);
                    self.set_flash(
                        FlashSeverity::Info,
                        "Saved workspace config — rescanning",
                        cx,
                    );
                } else {
                    self.set_flash(FlashSeverity::Info, "Saved workspace config", cx);
                }
            }
            Err(err) => {
                crate::logging::error(format!("failed to save workspace config: {err}"));
                self.set_flash(FlashSeverity::Error, format!("Save failed: {err}"), cx);
            }
        }
        cx.notify();
    }

    pub fn cycle_theme_preference(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let next = match self.theme_pref {
            ThemePreference::System => ThemePreference::Dark,
            ThemePreference::Dark => ThemePreference::Light,
            ThemePreference::Light => ThemePreference::System,
        };
        self.set_theme_preference(next, window, cx);
    }

    pub fn set_tag_chip_mode(
        &mut self,
        tag_id: TagId,
        direct_only: bool,
        negated: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(chip) = self.filter_chips.iter_mut().find(|c| c.tag_id == tag_id) {
            chip.direct_only = direct_only;
            chip.negated = negated;
        }
        self.active_popover = ActivePopover::None;
        self.refresh_items(cx);
        cx.notify();
    }

    pub fn open_color_popover(
        &mut self,
        tag_id: TagId,
        anchor: Option<gpui_kit::Point<gpui_kit::Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = self
            .tags
            .iter()
            .find(|t| t.id == tag_id)
            .and_then(|t| t.color.clone())
            .unwrap_or_default();
        self.context_menu = None;
        self.settings_open = false;
        self.active_popover = ActivePopover::TagColor(tag_id);
        self.active_popover_anchor = anchor;
        self.color_hex_input.update(cx, |s, cx| {
            s.set_value(existing, window, cx);
        });
        cx.notify();
    }

    pub fn start_inline_edit(
        &mut self,
        state: InlineEditState,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        self.active_popover = ActivePopover::None;
        self.active_popover_anchor = None;
        match &state {
            InlineEditState::NewTag { parent_id } => {
                if let Some(pid) = parent_id {
                    self.expanded_tags.insert(*pid);
                }
                self.sidebar_visible = true;
                self.sidebar_mode = SidebarMode::Tags;
                if !self.tag_rows.is_empty() {
                    self.tag_scroll
                        .scroll_to_item(0, gpui_kit::ScrollStrategy::Top);
                }
            }
            InlineEditState::RenameTag(tag_id) => {
                self.sidebar_visible = true;
                self.sidebar_mode = SidebarMode::Tags;
                if let Some(row_idx) = self.tag_rows.iter().position(|r| match r {
                    SidebarTagRow::Tag(t) => t.tag_id == *tag_id,
                    SidebarTagRow::Divider { divider_id, .. } => divider_id == tag_id,
                }) {
                    self.tag_scroll
                        .scroll_to_item(row_idx, gpui_kit::ScrollStrategy::Nearest);
                }
            }
            InlineEditState::RenamePath(rel) => {
                if let Some(idx) = self.items.iter().position(|i| &i.rel_path == rel) {
                    self.scroll_to_item_index(idx, cx);
                }
            }
            InlineEditState::NewFolder { .. } => {
                if !self.items.is_empty() {
                    match self.view_mode {
                        ViewMode::List => self
                            .list_scroll
                            .scroll_to_item(0, gpui_kit::ScrollStrategy::Top),
                        ViewMode::Grid => self
                            .grid_scroll
                            .scroll_to_item(0, gpui_kit::ScrollStrategy::Top),
                    }
                }
            }
        }
        self.inline_edit = Some(state);
        let val = initial.to_string();
        self.inline_edit_input.update(cx, |s, cx| {
            s.set_value(val, window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    pub fn cancel_inline_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inline_edit.take().is_some() {
            self.focus_handle.focus(window, cx);
            cx.notify();
        }
    }

    pub fn commit_inline_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.inline_edit.take() else {
            return;
        };
        let raw = self.inline_edit_input.read(cx).value().to_string();
        let trimmed = raw.trim().to_string();
        match state {
            InlineEditState::RenameTag(tag_id) => {
                let is_divider = self.tags.iter().any(|t| t.id == tag_id && t.is_divider);
                if is_divider || !trimmed.is_empty() {
                    self.rename_tag(tag_id, &trimmed, cx);
                }
            }
            InlineEditState::NewTag { parent_id } => {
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
                            self.set_undoable_flash(
                                FlashSeverity::Info,
                                format!("Created tag {trimmed}"),
                                cx,
                            );
                        }
                        Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
                    }
                }
            }
            InlineEditState::RenamePath(old_rel) => {
                if !trimmed.is_empty()
                    && let Some(ws) = &mut self.workspace
                {
                    match ws.rename_path(&old_rel, &trimmed) {
                        Ok(new_rel) => {
                            self.index.rename(&old_rel, &new_rel);
                            self.preview.invalidate_path(&old_rel);
                            self.preview.invalidate_path(&new_rel);
                            let old_prefix = format!("{old_rel}/");
                            if self
                                .preview
                                .rel_path
                                .as_deref()
                                .is_some_and(|p| p == old_rel || p.starts_with(&old_prefix))
                            {
                                self.preview.rel_path = None;
                            }
                            self.reload_active_dir_children(cx);
                            self.refresh_all(cx);
                        }
                        Err(err) => {
                            crate::logging::warn(format!("rename_path failed: {err}"));
                            self.set_flash(FlashSeverity::Error, err.to_string(), cx);
                        }
                    }
                }
            }
            InlineEditState::NewFolder { parent_dir } => {
                if !trimmed.is_empty()
                    && let Some(ws) = &mut self.workspace
                {
                    let parent = (!parent_dir.is_empty()).then_some(parent_dir.as_str());
                    match ws.create_dir(parent, &trimmed) {
                        Ok(new_rel) => {
                            self.index.add(new_rel, EntryKind::Dir, None);
                            self.reload_active_dir_children(cx);
                            self.refresh_all(cx);
                        }
                        Err(err) => {
                            crate::logging::warn(format!("create_dir failed: {err}"));
                            self.set_flash(FlashSeverity::Error, err.to_string(), cx);
                        }
                    }
                }
            }
        }
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub fn toggle_dir_recursive(&mut self, cx: &mut Context<Self>) {
        self.dir_recursive = !self.dir_recursive;
        self.refresh_items(cx);
        self.set_flash(
            FlashSeverity::Info,
            if self.dir_recursive {
                "Including subfolders"
            } else {
                "Direct folder only"
            },
            cx,
        );
        cx.notify();
    }

    pub fn append_search_token(
        &mut self,
        token: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cur = self.search_input.read(cx).value().to_string();
        let next = if cur.is_empty() || cur.ends_with(' ') {
            format!("{cur}{token}")
        } else {
            format!("{cur} {token}")
        };
        self.search_input.update(cx, |s, cx| {
            s.set_value(next, window, cx);
            s.focus(window, cx);
        });
        self.search_epoch += 1;
        self.refresh_items(cx);
        cx.notify();
    }

    pub fn replace_trailing_search_token(
        &mut self,
        token: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cur = self.search_input.read(cx).value().to_string();
        let next = if cur.is_empty() || cur.ends_with(char::is_whitespace) {
            format!("{cur}{token}")
        } else if let Some(idx) = cur.rfind(char::is_whitespace) {
            format!("{}{token}", &cur[..=idx])
        } else {
            token.to_string()
        };
        self.search_input.update(cx, |s, cx| {
            s.set_value(next, window, cx);
            s.focus(window, cx);
        });
        self.search_epoch += 1;
        self.refresh_items(cx);
        cx.notify();
    }

    pub fn set_theme_preference(
        &mut self,
        pref: ThemePreference,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.theme_pref = pref;
        self.save_ui_prefs();
        crate::theme::apply_theme_preference(pref, window, cx);
        cx.notify();
    }

    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_visible = !self.sidebar_visible;
        if self.sidebar_visible {
            self.narrow_overlay_pane = Some(ResizeSide::Sidebar);
        } else if self.narrow_overlay_pane == Some(ResizeSide::Sidebar) {
            self.narrow_overlay_pane = self.preview.open.then_some(ResizeSide::Preview);
        }
        self.save_ui_prefs();
        cx.notify();
    }

    pub fn set_sidebar_mode(&mut self, mode: SidebarMode, cx: &mut Context<Self>) {
        if self.sidebar_mode != mode {
            self.sidebar_mode = mode;
            self.save_ui_prefs();
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn toggle_sidebar_mode(&mut self, cx: &mut Context<Self>) {
        self.sidebar_mode = match self.sidebar_mode {
            SidebarMode::Tags => SidebarMode::Dirs,
            SidebarMode::Dirs => SidebarMode::Tags,
        };
        self.save_ui_prefs();
        cx.notify();
    }

    pub fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        if self.view_mode != mode {
            self.view_mode = mode;
            self.save_ui_prefs();
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn toggle_view_mode(&mut self, cx: &mut Context<Self>) {
        let next = match self.view_mode {
            ViewMode::List => ViewMode::Grid,
            ViewMode::Grid => ViewMode::List,
        };
        self.set_view_mode(next, cx);
    }

    pub fn zoom_grid(&mut self, delta: f32, cx: &mut Context<Self>) {
        let next = (self.grid_cell_w + delta).clamp(GRID_CELL_MIN_W, GRID_CELL_MAX_W);
        if (next - self.grid_cell_w).abs() > 0.5 {
            self.grid_cell_w = next;
            self.save_ui_prefs();
            cx.notify();
        }
    }

    pub fn reset_grid_zoom(&mut self, cx: &mut Context<Self>) {
        if (self.grid_cell_w - GRID_CELL_W).abs() > 0.5 {
            self.grid_cell_w = GRID_CELL_W;
            self.save_ui_prefs();
            cx.notify();
        }
    }

    pub fn toggle_grid_fit(&mut self, cx: &mut Context<Self>) {
        self.grid_cover = !self.grid_cover;
        self.save_ui_prefs();
        cx.notify();
    }

    pub fn start_resize(&mut self, side: ResizeSide, start_x: f32) {
        let start_w = match side {
            ResizeSide::Sidebar => self.sidebar_width.into(),
            ResizeSide::Preview => self.preview_width.into(),
        };
        self.active_resize = Some(ResizeDrag {
            side,
            start_x,
            start_w,
        });
    }

    pub fn update_resize(&mut self, cur_x: f32, cx: &mut Context<Self>) {
        let Some(drag) = self.active_resize else {
            return;
        };
        let delta = cur_x - drag.start_x;
        match drag.side {
            ResizeSide::Sidebar => {
                self.sidebar_width = px((drag.start_w + delta).clamp(SIDEBAR_MIN_W, SIDEBAR_MAX_W));
            }
            ResizeSide::Preview => {
                self.preview_width = px((drag.start_w - delta).clamp(DRAWER_MIN_W, DRAWER_MAX_W));
            }
        }
        cx.notify();
    }

    pub fn finish_resize(&mut self, cx: &mut Context<Self>) {
        if self.active_resize.take().is_some() {
            self.save_ui_prefs();
            cx.notify();
        }
    }

    pub fn set_flash(
        &mut self,
        severity: FlashSeverity,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.set_flash_inner(severity, message, false, cx);
    }

    pub fn set_undoable_flash(
        &mut self,
        severity: FlashSeverity,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.set_flash_inner(severity, message, true, cx);
    }

    fn set_flash_inner(
        &mut self,
        severity: FlashSeverity,
        message: impl Into<String>,
        can_undo: bool,
        cx: &mut Context<Self>,
    ) {
        self.flash_seq = self.flash_seq.wrapping_add(1);
        let seq = self.flash_seq;
        self.status_flash = Some(StatusFlash {
            message: message.into(),
            severity,
            seq,
            can_undo,
        });
        let timeout = match severity {
            FlashSeverity::Error => FLASH_ERROR_DURATION,
            FlashSeverity::Info | FlashSeverity::Warn => FLASH_INFO_DURATION,
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(timeout).await;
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
        } else if self.opening_workspace {
            "opening…".into()
        } else {
            "Open Workspace…".into()
        }
    }

    pub fn is_browse_mode(&self, cx: &App) -> bool {
        self.filter_chips.is_empty()
            && self.special_terms.is_empty()
            && self.search_input.read(cx).value().trim().is_empty()
    }

    fn reset_workspace_state(&mut self) {
        self.open_epoch = self.open_epoch.wrapping_add(1);
        self.opening_workspace = false;
        self.watcher = None;
        self.watcher_epoch = self.watcher_epoch.wrapping_add(1);
        self.watch_limit_warned = false;
        self.last_watcher_rescan = None;
        self.last_missing_rescan = None;
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.scan_cancel = Arc::new(AtomicBool::new(false));
        self.scan_epoch = self.scan_epoch.wrapping_add(1);
        self.verify_epoch = self.verify_epoch.wrapping_add(1);
        self.reconcile_epoch = self.reconcile_epoch.wrapping_add(1);
        self.dir_load_epoch = self.dir_load_epoch.wrapping_add(1);
        self.browse_epoch = self.browse_epoch.wrapping_add(1);
        self.scanning = false;
        self.probing_media = false;
        self.probe_epoch += 1;
        self.index.clear();
        #[cfg(test)]
        self.path_index.clear();
        self.pending_reconcile_missing = false;
        self.reconcile_include_known = false;
        self.last_verify = None;
        self.rescan_requested = false;
        self.search_epoch += 1;
        self.pending_clear_search = true;

        self.modal = ModalKind::None;
        self.context_menu = None;
        self.filter_chips.clear();
        self.special_terms.clear();
        self.display_tag_names.clear();
        self.tag_library_order.clear();
        self.tag_colors.clear();
        self.recent_tags.clear();
        self.active_dir = None;
        self.selected_keys.clear();
        self.focused_index = None;
        self.anchor_index = None;
        self.selection_anchor = None;
        self.query_truncated = false;
        self.query_total_matched = 0;
        self.last_query_warning = None;
        self.expanded_tags.clear();
        self.collapsed_dividers.clear();
        self.expanded_dirs.clear();
        self.loaded_dir_children.clear();
        self.dir_has_children.clear();
        self.preview.reset();
    }

    fn spawn_thumbs_eviction(&self, root: PathBuf, cx: &mut Context<Self>) {
        let dir = thumbs_dir(&root);
        cx.background_executor()
            .spawn(async move {
                evict_thumbs_cache_if_needed(
                    &dir,
                    DEFAULT_THUMBS_MAX_BYTES,
                    DEFAULT_THUMBS_MAX_FILES,
                );
            })
            .detach();
    }

    fn finish_open_workspace(
        &mut self,
        ws: Workspace,
        verify: VerifyReport,
        media_meta_cache: taggy_core::MediaMetaCache,
        cx: &mut Context<Self>,
    ) {
        let root = ws.root().to_path_buf();
        self.opening_workspace = false;
        self.index.set_media_meta_cache(media_meta_cache);
        self.recent
            .push_with_save(&root, self.runtime.persist_user_config);
        self.uninitialized_dir = None;
        self.pending_reconcile_missing = verify.needs_reconcile(false);
        self.reconcile_include_known = false;
        let stale_hashes = verify.stale_hashes.clone();
        self.last_verify = if self.pending_reconcile_missing {
            Some(verify)
        } else {
            None
        };
        self.workspace = Some(ws);
        self.status_flash = None;

        self.reload_root_dirs(cx);
        self.refresh_all(cx);
        for t in &self.tags {
            if t.parent_id.is_none() && !t.is_divider {
                self.expanded_tags.insert(t.id);
            }
        }
        self.rebuild_tag_rows();
        self.start_watcher(cx);
        if !stale_hashes.is_empty() {
            self.spawn_fingerprint_job(stale_hashes, cx);
        }
        self.spawn_thumbs_eviction(root, cx);
        self.spawn_background_scan(cx);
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

        if !self.runtime.async_open {
            self.workspace = None;
            match Workspace::open(path) {
                Ok(mut ws) => {
                    let verify = match ws.verify_managed() {
                        Ok(v) => v,
                        Err(err) => {
                            crate::logging::warn(format!("verify_managed on open failed: {err}"));
                            VerifyReport::default()
                        }
                    };
                    let meta = match ws.load_media_meta_cache() {
                        Ok(m) => m,
                        Err(err) => {
                            crate::logging::warn(format!(
                                "load_media_meta_cache on open failed: {err}"
                            ));
                            Default::default()
                        }
                    };
                    self.finish_open_workspace(ws, verify, meta, cx);
                }
                Err(err) => {
                    let msg = format_workspace_error(&err);
                    crate::logging::error(format!("open_workspace_path failed: {msg}"));
                    self.set_flash(FlashSeverity::Error, msg, cx);
                }
            }
            cx.notify();
        } else {
            let target = path.to_path_buf();
            let epoch = self.open_epoch;
            self.workspace = None;
            self.uninitialized_dir = None;
            self.opening_workspace = true;
            cx.spawn(async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let mut ws = Workspace::open(&target)?;
                        let verify = match ws.verify_managed() {
                            Ok(v) => v,
                            Err(err) => {
                                crate::logging::warn(format!(
                                    "verify_managed on open failed: {err}"
                                ));
                                VerifyReport::default()
                            }
                        };
                        let meta = match ws.load_media_meta_cache() {
                            Ok(m) => m,
                            Err(err) => {
                                crate::logging::warn(format!(
                                    "load_media_meta_cache on open failed: {err}"
                                ));
                                Default::default()
                            }
                        };
                        Ok::<_, TaggyError>((ws, verify, meta))
                    })
                    .await;
                let _ = this.update(cx, |app, cx| {
                    if app.open_epoch != epoch {
                        return;
                    }
                    match res {
                        Ok((ws, verify, meta)) => {
                            app.finish_open_workspace(ws, verify, meta, cx);
                        }
                        Err(err) => {
                            app.opening_workspace = false;
                            let msg = format_workspace_error(&err);
                            crate::logging::error(format!("open_workspace_path failed: {msg}"));
                            app.set_flash(FlashSeverity::Error, msg, cx);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
        }
    }

    pub fn remove_recent_workspace(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.recent
            .remove_with_save(path, self.runtime.persist_user_config);
        cx.notify();
    }

    pub fn init_current_dir(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.uninitialized_dir.clone() else {
            return;
        };
        match Workspace::init_and_open(&dir) {
            Ok(ws) => {
                let root = ws.root().to_path_buf();
                self.recent
                    .push_with_save(&root, self.runtime.persist_user_config);
                self.uninitialized_dir = None;
                self.pending_reconcile_missing = false;
                self.last_verify = None;
                self.workspace = Some(ws);
                self.set_flash(FlashSeverity::Info, "initialized", cx);
                self.reload_root_dirs(cx);
                self.refresh_all(cx);
                self.start_watcher(cx);
                self.spawn_thumbs_eviction(root, cx);
                self.spawn_background_scan(cx);
            }
            Err(TaggyError::AlreadyInitialized(_)) => {
                self.open_workspace_path(&dir, cx);
                return;
            }
            Err(err) => {
                let msg = format_workspace_error(&err);
                crate::logging::error(format!("init_current_dir failed: {msg}"));
                self.set_flash(FlashSeverity::Error, msg, cx);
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

    pub(crate) fn sync_watcher_dirs(&mut self, cx: &mut Context<Self>) {
        let dirs = self.desired_watch_dirs();
        let mut hit_limit = false;
        if let Some(w) = &mut self.watcher {
            w.update_watched_dirs(dirs);
            hit_limit = w.watch_limit_reached();
        }
        if hit_limit && !self.watch_limit_warned {
            self.watch_limit_warned = true;
            crate::logging::warn(
                "workspace watcher hit OS directory watch limit; some external changes may require manual rescan",
            );
            self.set_flash(
                FlashSeverity::Warn,
                "Folder watch limit reached; some external changes may require Rescan",
                cx,
            );
        }
    }

    pub(crate) fn handle_watch_rescan_needed(&mut self, reason: &str, cx: &mut Context<Self>) {
        crate::logging::warn(format!("watcher requested rescan: {reason}"));
        let now = Instant::now();
        if self
            .last_watcher_rescan
            .is_some_and(|prev| now.duration_since(prev) < WATCHER_RESCAN_COOLDOWN)
        {
            self.pending_reconcile_missing = true;
            return;
        }
        self.last_watcher_rescan = Some(now);
        self.pending_reconcile_missing = true;
        self.reconcile_include_known = true;
        self.spawn_background_verify(true, false, cx);
    }

    fn spawn_background_verify(
        &mut self,
        include_known: bool,
        always_scan: bool,
        cx: &mut Context<Self>,
    ) {
        self.spawn_background_verify_with_cache_diff(include_known, always_scan, None, cx);
    }

    fn spawn_background_verify_with_cache_diff(
        &mut self,
        include_known: bool,
        always_scan: bool,
        cache_diff: Option<Vec<CachedDiskKey>>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let input = match ws.prepare_verify_managed() {
            Ok(i) => i,
            Err(err) => {
                crate::logging::warn(format!("prepare_verify_managed failed: {err}"));
                self.set_flash(FlashSeverity::Error, format!("Verify failed: {err}"), cx);
                return;
            }
        };
        self.verify_epoch = self.verify_epoch.wrapping_add(1);
        let epoch = self.verify_epoch;
        cx.spawn(async move |this, cx| {
            let (plan, stale_meta, stale_thumbs) = cx
                .background_executor()
                .spawn(async move {
                    let plan = plan_verify_managed(&input);
                    let (stale_meta, stale_thumbs) = match cache_diff {
                        Some(entries) => diff_cached_entries_on_disk(&root, &entries),
                        None => (Vec::new(), Vec::new()),
                    };
                    (plan, stale_meta, stale_thumbs)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.verify_epoch != epoch {
                    return;
                }
                for rel in stale_meta {
                    app.index.meta_cache.remove(&rel);
                    app.index.media_meta_cache.remove(&rel);
                }
                for rel in stale_thumbs {
                    app.preview.invalidate_path(&rel);
                }
                let verify = match app.workspace.as_mut() {
                    Some(ws) => match ws.apply_verify_plan(plan) {
                        Ok(v) => v,
                        Err(err) => {
                            crate::logging::warn(format!("apply_verify_plan failed: {err}"));
                            app.set_flash(
                                FlashSeverity::Error,
                                format!("Verify failed: {err}"),
                                cx,
                            );
                            cx.notify();
                            return;
                        }
                    },
                    None => return,
                };
                for (_, _, rel) in &verify.stale_hashes {
                    app.index.invalidate_media_caches(rel);
                    app.preview.invalidate_path(rel);
                }
                let need_reconcile = verify.needs_reconcile(include_known);
                let stale_hashes = verify.stale_hashes.clone();
                if need_reconcile {
                    app.pending_reconcile_missing = true;
                    app.reconcile_include_known |= include_known;
                    app.last_verify = if app.scanning { None } else { Some(verify) };
                }
                if !stale_hashes.is_empty() {
                    app.spawn_fingerprint_job(stale_hashes, cx);
                }
                app.reload_active_dir_children(cx);
                app.refresh_all(cx);
                app.sync_watcher_dirs(cx);
                if always_scan || need_reconcile {
                    app.spawn_background_scan(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn surface_watcher_start_error(&mut self, err: &str, cx: &mut Context<Self>) {
        crate::logging::warn(format!("workspace watcher failed to start: {err}"));
        self.set_flash(
            FlashSeverity::Warn,
            format!("File watcher unavailable: {err}"),
            cx,
        );
    }

    fn start_watcher(&mut self, cx: &mut Context<Self>) {
        if !self.runtime.enable_watcher {
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let ignores = ws.config().ignore_patterns.clone();
        let initial_dirs = self.desired_watch_dirs();
        let (watcher, rx) = match WorkspaceWatcher::start(
            root,
            ignores,
            initial_dirs,
            Duration::from_millis(320),
        ) {
            Ok(pair) => pair,
            Err(err) => {
                self.surface_watcher_start_error(&err.to_string(), cx);
                return;
            }
        };
        let hit_limit = watcher.watch_limit_reached();
        self.watcher = Some(watcher);
        if hit_limit && !self.watch_limit_warned {
            self.watch_limit_warned = true;
            crate::logging::warn(
                "workspace watcher hit OS directory watch limit; some external changes may require manual rescan",
            );
            self.set_flash(
                FlashSeverity::Warn,
                "Folder watch limit reached; some external changes may require Rescan",
                cx,
            );
        }

        let (atx, arx) = async_channel::unbounded::<WatchEvent>();
        std::thread::spawn(move || {
            while let Ok(ev) = rx.recv() {
                if atx.send_blocking(ev).is_err() {
                    break;
                }
            }
        });

        self.attach_watch_channel(arx, cx);
    }

    pub(crate) fn attach_watch_channel(
        &mut self,
        arx: async_channel::Receiver<WatchEvent>,
        cx: &mut Context<Self>,
    ) {
        let epoch = self.watcher_epoch;
        cx.spawn(async move |this, cx| {
            while let Ok(first) = arx.recv().await {
                let mut fs_paths = Vec::new();
                let mut rescan_reason: Option<String> = None;
                for ev in std::iter::once(first).chain(std::iter::from_fn(|| arx.try_recv().ok())) {
                    match ev {
                        WatchEvent::FsChanged(paths) => {
                            fs_paths.extend(paths);
                        }
                        WatchEvent::RescanNeeded { reason } => {
                            rescan_reason = Some(reason);
                        }
                    }
                }

                if let Some(reason) = rescan_reason {
                    let keep_going = this
                        .update(cx, |app, cx| {
                            if app.watcher_epoch != epoch {
                                return false;
                            }
                            app.handle_watch_rescan_needed(&reason, cx);
                            cx.notify();
                            true
                        })
                        .unwrap_or(false);
                    if !keep_going {
                        break;
                    }
                    continue;
                }

                // Extract root/config snapshot to stat changed paths off the UI thread.
                let snapshot = this
                    .update(cx, |app, _| {
                        if app.watcher_epoch != epoch {
                            return None;
                        }
                        if fs_paths.is_empty() {
                            return Some(None);
                        }
                        let ws = app.workspace.as_ref()?;
                        Some(Some((ws.root().to_path_buf(), ws.config().clone())))
                    })
                    .unwrap_or(None);

                let Some(maybe_fs) = snapshot else {
                    break;
                };
                let Some((root, cfg)) = maybe_fs else {
                    continue;
                };

                // Stat changed paths in background executor so UI thread never blocks on disk I/O.
                let patches = cx
                    .background_executor()
                    .spawn(async move { compute_fs_patches(&root, &cfg, &fs_paths) })
                    .await;

                let ok = this
                    .update(cx, |app, cx| {
                        if app.watcher_epoch != epoch {
                            return false;
                        }
                        let mut has_missing_entries = false;
                        let mut touched_managed = false;
                        if let Some(ws) = &app.workspace {
                            has_missing_entries = ws.missing_count() > 0;
                            let managed = &ws.state().present_path_to_entry;
                            touched_managed = patches.iter().any(|p| {
                                let rel = match p {
                                    crate::state_index::FsPatch::Upsert { rel_path, .. }
                                    | crate::state_index::FsPatch::Remove { rel_path } => rel_path,
                                };
                                managed.contains_key(rel)
                            });
                        }
                        let has_upsert = patches
                            .iter()
                            .any(|p| matches!(p, crate::state_index::FsPatch::Upsert { .. }));
                        for p in &patches {
                            let rel = match p {
                                crate::state_index::FsPatch::Upsert { rel_path, .. }
                                | crate::state_index::FsPatch::Remove { rel_path } => rel_path,
                            };
                            app.preview.invalidate_path(rel);
                        }
                        let invalidated = app.index.apply_fs_patches(patches);
                        let mut need_verify = touched_managed;
                        if let Some(ws) = &app.workspace {
                            let managed = &ws.state().present_path_to_entry;
                            for rel in &invalidated {
                                if let Err(err) = ws.delete_media_meta(rel) {
                                    crate::logging::warn(format!(
                                        "delete_media_meta failed for {rel}: {err}"
                                    ));
                                }
                                app.preview.invalidate_path(rel);
                                if managed.contains_key(rel) {
                                    need_verify = true;
                                }
                            }
                        }
                        let missing_upsert_trigger = has_missing_entries && has_upsert;
                        let mut allow_missing_rescan = false;
                        if missing_upsert_trigger {
                            let now = Instant::now();
                            if app.last_missing_rescan.is_none_or(|prev| {
                                now.duration_since(prev) >= WATCHER_RESCAN_COOLDOWN
                            }) {
                                app.last_missing_rescan = Some(now);
                                allow_missing_rescan = true;
                                need_verify = true;
                            }
                        }
                        app.reload_active_dir_children(cx);
                        app.refresh_items(cx);
                        if need_verify {
                            app.spawn_background_verify(allow_missing_rescan, false, cx);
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
                    && let Err(err) = ws.apply_computed_fingerprints(&fps)
                {
                    crate::logging::warn(format!("apply_computed_fingerprints failed: {err}"));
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
        let cancel_check = cancel.clone();
        self.scan_epoch += 1;
        let epoch = self.scan_epoch;
        self.scanning = true;

        let root = ws.root().to_path_buf();
        let cfg = ws.config().clone();
        cx.spawn(async move |this, cx| {
            let (scanned, pos, live_paths) = cx
                .background_executor()
                .spawn(async move {
                    let scanned = scan_workspace_parallel(&root, &cfg, &cancel);
                    let mut pos: HashMap<String, usize> = HashMap::with_capacity(scanned.len());
                    let mut live_paths: HashSet<String> = HashSet::with_capacity(scanned.len());
                    for (i, s) in scanned.iter().enumerate() {
                        pos.insert(s.rel_path.clone(), i);
                        live_paths.insert(s.rel_path.clone());
                    }
                    (scanned, pos, live_paths)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.scan_epoch != epoch {
                    return;
                }
                app.scanning = false;
                app.index.replace_scanned(scanned, pos);

                if !cancel_check.load(Ordering::Relaxed)
                    && let Some(ws) = &mut app.workspace
                {
                    match ws.prune_orphan_media_meta(&live_paths) {
                        Ok(pruned) if pruned > 0 => {
                            app.index
                                .media_meta_cache
                                .retain(|k, _| live_paths.contains(k));
                            app.index.meta_cache.retain(|k, _| live_paths.contains(k));
                        }
                        Ok(_) => {}
                        Err(err) => {
                            crate::logging::warn(format!("prune_orphan_media_meta failed: {err}"));
                        }
                    }
                }

                if app.rescan_requested {
                    app.rescan_requested = false;
                    app.last_verify = None;
                    app.spawn_background_scan(cx);
                } else if app.pending_reconcile_missing {
                    let include_known = app.reconcile_include_known;
                    let verify = app.last_verify.take();
                    app.pending_reconcile_missing = false;
                    app.reconcile_include_known = false;
                    let scanned_arc = app.index.arc();
                    app.spawn_background_reconcile(scanned_arc, include_known, verify, cx);
                } else if !app.is_browse_mode(cx) {
                    app.refresh_items(cx);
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
        verify: Option<VerifyReport>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let input_res = match &verify {
            Some(v) => ws.prepare_reconcile_missing_from_verify(v, include_known),
            None => ws.prepare_reconcile_missing(include_known),
        };
        let input = match input_res {
            Ok(i) => i,
            Err(err) => {
                crate::logging::warn(format!("prepare_reconcile_missing failed: {err}"));
                self.set_flash(FlashSeverity::Error, format!("Reconcile failed: {err}"), cx);
                return;
            }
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
                .spawn(async move {
                    let plan = plan_reconcile_missing(&root, &input, &scanned);
                    drop(scanned);
                    plan
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.index.flush_pending_patches();
                if app.reconcile_epoch != epoch {
                    return;
                }
                let mut stale_hashes = Vec::new();
                if let Some(ws) = &mut app.workspace {
                    match ws.apply_reconcile_plan(plan) {
                        Ok(rep) => {
                            for (old_rel, new_rel) in &rep.moved_paths {
                                app.preview.invalidate_path(old_rel);
                                app.preview.invalidate_path(new_rel);
                                app.index.invalidate_media_caches(old_rel);
                                app.index.invalidate_media_caches(new_rel);
                            }
                            for rel in &rep.in_place_paths {
                                app.preview.invalidate_path(rel);
                                app.index.invalidate_media_caches(rel);
                            }
                            stale_hashes = rep.stale_hashes;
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
                            crate::logging::error(format!("apply_reconcile_plan failed: {err}"));
                            app.set_flash(FlashSeverity::Error, err.to_string(), cx);
                        }
                    }
                }
                if !stale_hashes.is_empty() {
                    app.spawn_fingerprint_job(stale_hashes, cx);
                }
                app.reload_active_dir_children(cx);
                app.refresh_all(cx);
                app.sync_watcher_dirs(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn reconcile_now(&mut self, cx: &mut Context<Self>) {
        if self.workspace.is_none() {
            return;
        }
        let mut cached_entries: HashMap<String, CachedDiskMetaPair> = HashMap::new();
        for (rel, &(sz, mt)) in &self.index.meta_cache {
            cached_entries.entry(rel.clone()).or_insert((None, None)).0 = Some((sz, mt));
        }
        for (rel, thumb) in self.preview.thumb_paths.iter() {
            cached_entries.entry(rel.clone()).or_insert((None, None)).1 =
                Some((thumb.size, thumb.mtime_ms));
        }
        let check_list: Vec<CachedDiskKey> = cached_entries
            .into_iter()
            .map(|(rel, (m, t))| (rel, m, t))
            .collect();
        self.spawn_background_verify_with_cache_diff(true, true, Some(check_list), cx);
        cx.notify();
    }

    fn store_dir_children_with_flags(
        &mut self,
        parent_key: String,
        kids_with_flags: Vec<(String, bool)>,
    ) {
        let mut kids = Vec::with_capacity(kids_with_flags.len());
        for (kid, has) in kids_with_flags {
            self.dir_has_children.insert(kid.clone(), has);
            kids.push(kid);
        }
        if !parent_key.is_empty() {
            self.dir_has_children
                .insert(parent_key.clone(), !kids.is_empty());
        }
        self.loaded_dir_children.insert(parent_key, kids);
        self.rebuild_dir_rows();
    }

    fn spawn_load_dir_children(&mut self, parent_key: String, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let cfg = ws.config().clone();
        let epoch = self.dir_load_epoch;
        let parent_for_bg = (!parent_key.is_empty()).then(|| parent_key.clone());
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    list_child_dirs_with_children(&root, &cfg, parent_for_bg.as_deref())
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.dir_load_epoch != epoch {
                    return;
                }
                match res {
                    Ok(kids) => {
                        app.store_dir_children_with_flags(parent_key, kids);
                        cx.notify();
                    }
                    Err(err) => {
                        crate::logging::warn(format!("list_child_dirs failed: {err}"));
                    }
                }
            });
        })
        .detach();
    }

    pub fn reload_root_dirs(&mut self, cx: &mut Context<Self>) {
        self.spawn_load_dir_children(String::new(), cx);
    }

    pub(crate) fn reload_active_dir_children(&mut self, cx: &mut Context<Self>) {
        let key = self.active_dir.clone().unwrap_or_default();
        self.spawn_load_dir_children(key, cx);
    }

    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            return;
        };
        self.tags = ws.list_tags();
        self.tag_paths = ws.state().tag_paths.clone();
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
        self.recent_tags = ws.recent_tags().clone();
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
        self.dir_rows = build_dir_tree_rows(
            &self.loaded_dir_children,
            &self.dir_has_children,
            &self.expanded_dirs,
        );
    }

    pub fn refresh_items(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            self.items.clear();
            self.query_truncated = false;
            self.query_total_matched = 0;
            return;
        };
        let search_text = self.search_input.read(cx).value().trim().to_string();

        // Case 1: Pure lazy directory browse (single-level read_dir + DomainState tags).
        if self.filter_chips.is_empty() && self.special_terms.is_empty() && search_text.is_empty() {
            self.browse_epoch = self.browse_epoch.wrapping_add(1);
            let browse_epoch = self.browse_epoch;
            if !self.runtime.async_browse {
                match ws.read_dir_merged(self.active_dir.as_deref(), self.sort_order) {
                    Ok(items) => {
                        self.items = items;
                    }
                    Err(err) => {
                        crate::logging::warn(format!("read_dir_merged failed: {err}"));
                        self.items.clear();
                    }
                }
                self.query_truncated = false;
                self.query_total_matched = self.items.len();
                self.last_query_warning = None;
                self.clamp_selection();
                self.sync_preview_with_focus(cx);
                return;
            }
            let root = ws.root().to_path_buf();
            let cfg = ws.config().clone();
            let active_dir = self.active_dir.clone();
            let sort_order = self.sort_order;
            self.query_truncated = false;
            self.last_query_warning = None;
            cx.spawn(async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move { read_dir_raw(&root, &cfg, active_dir.as_deref()) })
                    .await;
                let _ = this.update(cx, |app, cx| {
                    if app.browse_epoch != browse_epoch || !app.is_browse_mode(cx) {
                        return;
                    }
                    match res {
                        Ok((norm_dir, raw)) => {
                            if let Some(ws) = &app.workspace {
                                app.items =
                                    ws.merge_dir_entries(norm_dir.as_deref(), raw, sort_order);
                                app.query_truncated = false;
                                app.query_total_matched = app.items.len();
                                app.clamp_selection();
                                app.sync_preview_with_focus(cx);
                                cx.notify();
                            }
                        }
                        Err(err) => {
                            crate::logging::warn(format!("read_dir_raw failed: {err}"));
                            app.set_flash(
                                FlashSeverity::Warn,
                                format!("Failed to read folder: {err}"),
                                cx,
                            );
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
            return;
        }
        self.browse_epoch = self.browse_epoch.wrapping_add(1);

        let (mut spec, warnings) = if search_text.is_empty() {
            (QuerySpec::all(), Vec::new())
        } else {
            ws.parse_query_with_warnings(&search_text)
                .unwrap_or_else(|e| (QuerySpec::default(), vec![e.to_string()]))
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
            self.index.items(),
            &self.index.meta_cache,
            &self.index.media_meta_cache,
            |rel| PreviewKind::classify(rel, false) == PreviewKind::Image,
            MAX_PROBE_BATCH,
        );
        if !to_probe.is_empty() {
            if to_probe.len() <= self.runtime.sync_probe_threshold {
                self.probe_media_sync(to_probe, need_dims);
            } else {
                self.spawn_media_probe(to_probe, need_dims, cx);
            }
        }

        let mut all_warnings = warnings;
        if let Some(ws) = &self.workspace {
            let output = ws.eval_query_output(
                &spec,
                self.index.items(),
                &self.index.meta_cache,
                &self.index.media_meta_cache,
            );
            self.items = output.items;
            self.query_truncated = output.truncated;
            self.query_total_matched = output.total_matched;
            for w in output.warnings {
                if !all_warnings.contains(&w) {
                    all_warnings.push(w);
                }
            }
        }

        let warning_msg = if all_warnings.is_empty() {
            None
        } else {
            Some(all_warnings.join(" · "))
        };
        if warning_msg != self.last_query_warning {
            if let Some(msg) = &warning_msg {
                self.set_flash(FlashSeverity::Warn, msg.clone(), cx);
            }
            self.last_query_warning = warning_msg;
        }
        self.clamp_selection();
        self.sync_preview_with_focus(cx);
    }

    fn sync_preview_with_focus(&mut self, cx: &mut Context<Self>) {
        if !self.preview.open && !self.lightbox.open {
            return;
        }
        let focused_rel = self.focused_item().map(|i| i.rel_path.as_str());
        if self.preview.rel_path.as_deref() != focused_rel || self.preview.data.is_none() {
            self.refresh_preview(cx);
        }
    }

    fn probe_media_sync(&mut self, rels: Vec<String>, need_dims: bool) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let rows: Vec<MediaDimsRow> = probe_media_batch(&root, &rels, need_dims);
        let to_persist = self.index.apply_probed_rows(rows, need_dims);
        if !to_persist.is_empty()
            && let Err(err) = ws.upsert_media_dims(&to_persist)
        {
            crate::logging::warn(format!("upsert_media_dims failed: {err}"));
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
                let to_persist = app.index.apply_probed_rows(rows, need_dims);
                if !to_persist.is_empty()
                    && let Some(ws) = &mut app.workspace
                    && let Err(err) = ws.upsert_media_dims(&to_persist)
                {
                    crate::logging::warn(format!("upsert_media_dims failed: {err}"));
                }
                app.refresh_items(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_sort_order(&mut self, order: SortOrder, cx: &mut Context<Self>) {
        if self.sort_order != order {
            self.sort_order = order;
            self.save_ui_prefs();
            self.refresh_items(cx);
            cx.notify();
        }
    }

    pub fn cycle_sort_order(&mut self, cx: &mut Context<Self>) {
        self.sort_order = match self.sort_order {
            SortOrder::NameAsc => SortOrder::NameDesc,
            SortOrder::NameDesc => SortOrder::SizeDesc,
            SortOrder::SizeDesc => SortOrder::ModifiedDesc,
            SortOrder::ModifiedDesc => SortOrder::NameAsc,
        };
        self.save_ui_prefs();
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
        let is_divider = self.tags.iter().any(|t| t.id == tag_id && t.is_divider);
        if let Some(ws) = &mut self.workspace {
            match ws.rename_tag(tag_id, new_name) {
                Ok(()) => {
                    self.refresh_all(cx);
                    let msg = if is_divider {
                        if new_name.trim().is_empty() {
                            "Cleared divider label".to_string()
                        } else {
                            format!("Renamed divider to {}", new_name.trim())
                        }
                    } else {
                        format!("Renamed tag to {}", new_name.trim())
                    };
                    self.set_undoable_flash(FlashSeverity::Info, msg, cx);
                }
                Err(err) => {
                    crate::logging::warn(format!("rename_tag failed: {err}"));
                    self.set_flash(FlashSeverity::Error, err.to_string(), cx);
                }
            }
        }
        cx.notify();
    }

    pub fn recolor_tag(&mut self, tag_id: TagId, color: Option<String>, cx: &mut Context<Self>) {
        let cleared = color.is_none();
        if let Some(ws) = &mut self.workspace {
            match ws.recolor_tag(tag_id, color) {
                Ok(()) => {
                    self.refresh_all(cx);
                    self.set_undoable_flash(
                        FlashSeverity::Info,
                        if cleared {
                            "Cleared tag color"
                        } else {
                            "Updated tag color"
                        },
                        cx,
                    );
                }
                Err(err) => {
                    crate::logging::warn(format!("recolor_tag failed: {err}"));
                    self.set_flash(FlashSeverity::Error, err.to_string(), cx);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn set_selection_anchor(&mut self, idx: Option<usize>) {
        self.anchor_index = idx;
        self.selection_anchor = idx
            .and_then(|i| self.items.get(i))
            .map(|item| item.rel_path.clone());
    }

    fn resolved_anchor_index(&mut self) -> Option<usize> {
        if let Some(rel) = self.selection_anchor.as_deref()
            && let Some(pos) = self.items.iter().position(|i| i.rel_path == rel)
        {
            self.anchor_index = Some(pos);
            return Some(pos);
        }
        self.anchor_index.filter(|&i| i < self.items.len())
    }

    fn clamp_selection(&mut self) {
        let present_keys: HashSet<ItemKey> = self.items.iter().map(ItemKey::from_browse).collect();
        self.selected_keys.retain(|k| present_keys.contains(k));
        if self.items.is_empty() {
            self.focused_index = None;
            self.anchor_index = None;
            self.selection_anchor = None;
        } else {
            if let Some(idx) = self.focused_index
                && idx >= self.items.len()
            {
                self.focused_index = Some(self.items.len() - 1);
            }
            if let Some(rel) = self.selection_anchor.as_deref() {
                self.anchor_index = self.items.iter().position(|i| i.rel_path == rel);
            }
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
            if !self.loaded_dir_children.contains_key(&rel_path) {
                self.spawn_load_dir_children(rel_path.clone(), cx);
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

    #[cfg(test)]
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
        self.last_query_warning = None;
        self.search_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.refresh_items(cx);
        self.sync_watcher_dirs(cx);
        cx.notify();
    }

    pub fn set_active_dir(&mut self, dir: Option<String>, cx: &mut Context<Self>) {
        if self.active_dir == dir {
            return;
        }
        self.active_dir = dir;
        self.preview.cancel_pending_thumbs();
        self.refresh_items(cx);
        self.sync_watcher_dirs(cx);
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
        self.sync_watcher_dirs(cx);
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
        if shift && let Some(anchor) = self.resolved_anchor_index() {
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
            self.set_selection_anchor(Some(idx));
        } else {
            self.selected_keys.clear();
            self.selected_keys.insert(key);
            self.set_selection_anchor(Some(idx));
        }
        self.focused_index = Some(idx);
        self.refresh_preview(cx);
        cx.notify();
    }

    fn scroll_to_item_index(&self, idx: usize, _cx: &App) {
        match self.view_mode {
            ViewMode::List => {
                self.list_scroll
                    .scroll_to_item(idx, gpui_kit::ScrollStrategy::Nearest);
            }
            ViewMode::Grid => {
                let cols = self.grid_cols.max(1);
                self.grid_scroll
                    .scroll_to_item(idx / cols, gpui_kit::ScrollStrategy::Nearest);
            }
        }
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
        self.set_selection_anchor(Some(next));
        self.scroll_to_item_index(next, cx);
        self.refresh_preview(cx);
        cx.notify();
    }

    pub fn extend_vertical(&mut self, dir: isize, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            return;
        }
        let step = match self.view_mode {
            ViewMode::List => dir,
            ViewMode::Grid => dir * self.grid_cols.max(1) as isize,
        };
        let anchor = self
            .resolved_anchor_index()
            .or(self.focused_index)
            .unwrap_or(0);
        if self.selection_anchor.is_none() {
            self.set_selection_anchor(Some(anchor));
        }
        let cur = self.focused_index.unwrap_or(anchor);
        let next = (cur as isize + step).clamp(0, self.items.len() as isize - 1) as usize;
        let (lo, hi) = if anchor <= next {
            (anchor, next)
        } else {
            (next, anchor)
        };
        self.selected_keys.clear();
        for item in &self.items[lo..=hi] {
            self.selected_keys.insert(ItemKey::from_browse(item));
        }
        self.focused_index = Some(next);
        self.scroll_to_item_index(next, cx);
        self.refresh_preview(cx);
        cx.notify();
    }

    pub fn move_to_edge(&mut self, end: bool, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            return;
        }
        let next = if end { self.items.len() - 1 } else { 0 };
        let key = ItemKey::from_browse(&self.items[next]);
        self.selected_keys.clear();
        self.selected_keys.insert(key);
        self.focused_index = Some(next);
        self.set_selection_anchor(Some(next));
        self.scroll_to_item_index(next, cx);
        self.refresh_preview(cx);
        cx.notify();
    }

    pub fn move_page(&mut self, dir: isize, cx: &mut Context<Self>) {
        let page = match self.view_mode {
            ViewMode::List => 16isize,
            ViewMode::Grid => (self.grid_cols.max(1) * 4) as isize,
        };
        self.move_selection(dir * page, cx);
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
                    self.sync_watcher_dirs(cx);
                    cx.notify();
                }
            }
        }
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selected_keys = self.items.iter().map(ItemKey::from_browse).collect();
        if self.focused_index.is_none() && !self.items.is_empty() {
            self.focused_index = Some(0);
            self.set_selection_anchor(Some(0));
        }
        cx.notify();
    }

    pub fn open_lightbox(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.focused_item().cloned() else {
            return;
        };
        if item.status == EntryStatus::Missing {
            return;
        }
        self.lightbox.open = true;
        self.lightbox.zoom = LightboxZoom::Fit;
        self.lightbox.rel_path = Some(item.rel_path.clone());
        self.lightbox.image_path = None;
        self.lightbox.dimensions = None;
        self.load_lightbox_asset(&item, cx);
        if !self.preview.open || self.preview.rel_path.as_deref() != Some(item.rel_path.as_str()) {
            self.refresh_preview(cx);
        }
        cx.notify();
    }

    pub fn close_lightbox(&mut self, cx: &mut Context<Self>) {
        if self.lightbox.open {
            self.lightbox.open = false;
            self.lightbox.epoch += 1;
            self.lightbox.loading = false;
            cx.notify();
        }
    }

    pub fn set_lightbox_zoom(&mut self, zoom: LightboxZoom, cx: &mut Context<Self>) {
        self.lightbox.zoom = zoom;
        cx.notify();
    }

    pub fn step_lightbox(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.lightbox.open || self.items.is_empty() || delta == 0 {
            return;
        }
        let step = delta.signum();
        let mut idx = self.focused_index.unwrap_or(0) as isize;
        let max = self.items.len().saturating_sub(1) as isize;
        let mut target = None;
        loop {
            idx += step;
            if idx < 0 || idx > max {
                break;
            }
            let cand = idx as usize;
            if self.items[cand].status != EntryStatus::Missing {
                target = Some(cand);
                break;
            }
        }
        let Some(next) = target else {
            return;
        };
        self.select_row(next, false, false, cx);
        if let Some(item) = self.items.get(next).cloned() {
            self.lightbox.rel_path = Some(item.rel_path.clone());
            self.lightbox.image_path = None;
            self.lightbox.dimensions = None;
            self.lightbox.zoom = LightboxZoom::Fit;
            self.load_lightbox_asset(&item, cx);
            self.refresh_preview(cx);
        }
        cx.notify();
    }

    fn load_lightbox_asset(&mut self, item: &BrowseItem, cx: &mut Context<Self>) {
        self.lightbox.epoch = self.lightbox.epoch.wrapping_add(1);
        let epoch = self.lightbox.epoch;
        if item.kind != EntryKind::File
            || PreviewKind::classify(&item.rel_path, false) != PreviewKind::Image
        {
            self.lightbox.loading = false;
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let rel = item.rel_path.clone();
        let abs = join_rel_path(&root, &rel);
        self.lightbox.loading = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREVIEW_DEBOUNCE).await;
            let still_current = this
                .update(cx, |app, _| {
                    app.lightbox.epoch == epoch && app.lightbox.open
                })
                .unwrap_or(false);
            if !still_current {
                return;
            }
            let (display_path, dims) = cx
                .background_executor()
                .spawn(async move { load_lightbox_image_in_workspace(Some(&root), &abs, &rel) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.lightbox.epoch == epoch && app.lightbox.open {
                    app.lightbox.image_path = Some(display_path);
                    app.lightbox.dimensions = dims;
                    app.lightbox.loading = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn toggle_preview_drawer(&mut self, cx: &mut Context<Self>) {
        self.preview.open = !self.preview.open;
        if self.preview.open {
            self.narrow_overlay_pane = Some(ResizeSide::Preview);
        } else if self.narrow_overlay_pane == Some(ResizeSide::Preview) {
            self.narrow_overlay_pane = self.sidebar_visible.then_some(ResizeSide::Sidebar);
        }
        self.save_ui_prefs();
        if self.preview.open {
            self.refresh_preview(cx);
        }
        cx.notify();
    }

    /// Decoupled Space key:
    /// - Image / Video / Text: toggle in-app Lightbox.
    /// - Folder: navigate inside.
    /// - Audio / Other: no-op (use Enter to open externally).
    pub fn handle_space_key(&mut self, cx: &mut Context<Self>) {
        if self.lightbox.open {
            self.close_lightbox(cx);
            return;
        }
        let Some(item) = self.focused_item().cloned() else {
            return;
        };
        if item.status == EntryStatus::Missing {
            return;
        }
        if item.kind == EntryKind::Dir {
            self.set_active_dir(Some(item.rel_path), cx);
            return;
        }
        match PreviewKind::classify(&item.rel_path, false) {
            PreviewKind::Image | PreviewKind::Video | PreviewKind::Text => {
                self.open_lightbox(cx);
            }
            PreviewKind::Audio | PreviewKind::Dir | PreviewKind::Other => {}
        }
    }

    pub fn refresh_preview(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.focused_item().cloned() else {
            self.preview.preview_epoch = self.preview.preview_epoch.wrapping_add(1);
            self.preview.rel_path = None;
            self.preview.data = None;
            return;
        };
        let Some(ws) = &self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let open_epoch = self.open_epoch;
        let abs = join_rel_path(&root, &item.rel_path);
        let is_dir = item.kind == EntryKind::Dir;
        let kind = PreviewKind::classify(&item.rel_path, is_dir);

        if !self.preview.open && !self.lightbox.open {
            return;
        }
        if self.preview.rel_path.as_deref() == Some(item.rel_path.as_str())
            && self.preview.data.is_some()
        {
            return;
        }
        self.preview.preview_epoch = self.preview.preview_epoch.wrapping_add(1);
        let epoch = self.preview.preview_epoch;
        self.preview.rel_path = Some(item.rel_path.clone());
        if item.status == EntryStatus::Missing {
            self.preview.data = Some(PreviewData::MetaOnly);
            return;
        }
        let rel = item.rel_path.clone();
        let rel_check = rel.clone();
        // Check RAM `media_meta_cache` first; fall back to SQLite only on cache miss.
        let cached_meta = if kind == PreviewKind::Video {
            if let Some(meta) = self.index.media_meta_cache.get(&rel).copied() {
                Some(meta)
            } else {
                let db_meta = self
                    .workspace
                    .as_ref()
                    .and_then(|ws| ws.get_media_meta(&rel).ok().flatten());
                if let Some(meta) = db_meta {
                    self.index.upsert_media_meta_entry(rel.clone(), meta);
                }
                db_meta
            }
        } else {
            None
        };
        // Clear previous preview so preview_drawer renders its loading state while loading async.
        self.preview.data = None;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREVIEW_DEBOUNCE).await;
            let still_current = this
                .update(cx, |app, _| {
                    app.preview.preview_epoch == epoch
                        && (app.preview.open || app.lightbox.open)
                        && app.preview.rel_path.as_deref() == Some(rel_check.as_str())
                })
                .unwrap_or(false);
            if !still_current {
                return;
            }
            let result = cx
                .background_executor()
                .spawn(async move {
                    load_preview_in_workspace(Some(&root), &abs, &rel, is_dir, cached_meta)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.open_epoch == open_epoch
                    && let Some(meta) = result.probed_meta
                {
                    app.index.upsert_media_meta_entry(rel_check.clone(), meta);
                    if let Some(ws) = &mut app.workspace
                        && let Err(err) = ws.upsert_media_meta(&[(rel_check.clone(), meta)])
                    {
                        crate::logging::warn(format!("upsert_media_meta failed: {err}"));
                    }
                }
                if app.open_epoch == open_epoch
                    && app.preview.preview_epoch == epoch
                    && app.preview.rel_path.as_deref() == Some(rel_check.as_str())
                {
                    app.preview.data = Some(result.data);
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
        let root = ws.root().to_path_buf();

        let mut viewport_rels: HashSet<String> = HashSet::with_capacity(indices.len());
        let mut jobs: Vec<ThumbJob> = Vec::new();
        for idx in indices {
            let Some(item) = self.items.get(idx) else {
                continue;
            };
            if item.status != EntryStatus::Present {
                continue;
            }
            let pkind = PreviewKind::classify(&item.rel_path, item.kind == EntryKind::Dir);
            if !matches!(pkind, PreviewKind::Image | PreviewKind::Video) {
                continue;
            }
            viewport_rels.insert(item.rel_path.clone());
            // Calling `get_thumb` refreshes LRU recency for already-cached visible thumbnails.
            if self
                .preview
                .get_thumb(&item.rel_path, item.size, item.mtime_ms)
                .is_some()
                || self.preview.in_flight_thumbs.contains(&item.rel_path)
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

        // Drop stale off-viewport queued jobs when a newer viewport slice arrives.
        let mut dropped = Vec::new();
        self.preview.thumb_queue.retain(|job| {
            if viewport_rels.contains(&job.rel) {
                true
            } else {
                dropped.push(job.rel.clone());
                false
            }
        });
        for rel in dropped {
            if !self.preview.in_flight_thumbs.contains(&rel) {
                self.preview.pending_thumbs.remove(&rel);
            }
        }

        if !jobs.is_empty() {
            let new_rels: HashSet<&str> = jobs.iter().map(|j| j.rel.as_str()).collect();
            self.preview
                .thumb_queue
                .retain(|job| !new_rels.contains(job.rel.as_str()));
            // Push in reverse order so LIFO `pop()` processes top-of-viewport items first.
            for job in jobs.into_iter().rev() {
                self.preview.pending_thumbs.insert(job.rel.clone());
                self.preview.thumb_queue.push(job);
            }
            if self.preview.thumb_queue.len() > MAX_QUEUED_THUMBS {
                let excess = self.preview.thumb_queue.len() - MAX_QUEUED_THUMBS;
                for evicted in self.preview.thumb_queue.drain(0..excess) {
                    if !self.preview.in_flight_thumbs.contains(&evicted.rel) {
                        self.preview.pending_thumbs.remove(&evicted.rel);
                    }
                }
            }
        }

        self.pump_thumb_workers(cx);
    }

    fn pump_thumb_workers(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();

        while self.preview.active_thumb_workers < self.preview.max_thumb_workers {
            let Some(job) = self.preview.thumb_queue.pop() else {
                break;
            };
            if self.preview.in_flight_thumbs.contains(&job.rel)
                || self
                    .preview
                    .get_thumb(&job.rel, job.size, job.mtime)
                    .is_some()
                || self.preview.failed_thumbs.contains(&job.rel)
            {
                if !self.preview.in_flight_thumbs.contains(&job.rel) {
                    self.preview.pending_thumbs.remove(&job.rel);
                }
                continue;
            }
            self.preview.active_thumb_workers += 1;
            self.preview.in_flight_thumbs.insert(job.rel.clone());
            self.preview.pending_thumbs.insert(job.rel.clone());

            let worker_root = root.clone();
            let evict_root = root.clone();
            let cancel = self.preview.thumb_cancel.clone();
            let epoch = self.preview.thumb_epoch;
            let rel_for_done = job.rel.clone();

            cx.spawn(async move |this, cx| {
                let outcome = cx
                    .background_executor()
                    .spawn(async move {
                        if cancel.load(Ordering::Relaxed) {
                            return None;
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
                        let key = match compute_quick_hash(&job.abs) {
                            Ok(qh) => match job.kind {
                                PreviewKind::Video => format!("vt_{qh}"),
                                _ => format!("th_{qh}"),
                            },
                            Err(_) => {
                                let hash = fnv1a_64(&job.rel);
                                format!("{hash}_{sz}_{mt}")
                            }
                        };
                        let thumb = match job.kind {
                            PreviewKind::Video => {
                                ensure_video_thumbnail(&worker_root, &job.abs, &key, 256)
                            }
                            _ => ensure_thumbnail(&worker_root, &job.abs, &key),
                        };
                        Some((sz, mt, thumb, cancel.load(Ordering::Relaxed)))
                    })
                    .await;

                let _ = this.update(cx, |app, cx| {
                    app.preview.active_thumb_workers =
                        app.preview.active_thumb_workers.saturating_sub(1);

                    if app.preview.thumb_epoch == epoch {
                        app.preview.in_flight_thumbs.remove(&rel_for_done);
                        app.preview.pending_thumbs.remove(&rel_for_done);
                        if let Some((sz, mt, thumb, cancelled)) = outcome {
                            if let Some(p) = thumb {
                                app.preview.thumb_paths.insert(
                                    rel_for_done,
                                    CachedThumb {
                                        path: p,
                                        size: sz,
                                        mtime_ms: mt,
                                    },
                                );
                                if app.preview.thumb_eviction_counter.record_and_should_evict() {
                                    app.spawn_thumbs_eviction(evict_root, cx);
                                }
                                cx.notify();
                            } else if !cancelled {
                                app.preview.failed_thumbs.insert(rel_for_done);
                            }
                        }
                    }

                    app.pump_thumb_workers(cx);
                });
            })
            .detach();
        }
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

    pub fn selected_or_focused_browse_items(&self) -> Vec<BrowseItem> {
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
            self.sync_watcher_dirs(cx);
            cx.notify();
            return;
        }
        let abs = crate::platform::display_path(&join_rel_path(ws.root(), &item.rel_path));
        if let Err(err) = open::that(&abs) {
            crate::logging::warn(format!("open::that failed for {}: {err}", abs.display()));
            self.set_flash(FlashSeverity::Error, err.to_string(), cx);
            cx.notify();
        }
    }

    pub fn trash_selected_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let targets = self.selected_or_focused_browse_items();
        if targets.is_empty() {
            return;
        }
        let mut trash_paths = Vec::new();
        let mut purge_ids = Vec::new();
        for item in targets {
            if item.status == EntryStatus::Missing {
                if let Some(eid) = item.entry_id {
                    purge_ids.push(eid);
                }
            } else {
                trash_paths.push(item.rel_path);
            }
        }
        if !purge_ids.is_empty() {
            let detail = if trash_paths.is_empty() {
                if purge_ids.len() == 1 {
                    "Purge 1 missing record and its tag metadata permanently?".to_string()
                } else {
                    format!(
                        "Purge {} missing records and their tag metadata permanently?",
                        purge_ids.len()
                    )
                }
            } else {
                format!(
                    "Move {} file(s) to trash and purge {} missing record(s)?",
                    trash_paths.len(),
                    purge_ids.len()
                )
            };
            let confirm_label = if trash_paths.is_empty() {
                "Purge"
            } else {
                "Trash & Purge"
            };
            self.open_modal(
                ModalKind::Confirm {
                    title: if trash_paths.is_empty() {
                        "Purge Missing".to_string()
                    } else {
                        "Confirm Delete".to_string()
                    },
                    detail,
                    confirm_label: confirm_label.to_string(),
                    action: ConfirmAction::TrashAndPurge {
                        trash_paths,
                        purge_ids,
                    },
                },
                "",
                window,
                cx,
            );
            return;
        }
        self.execute_trash_and_purge(trash_paths, Vec::new(), cx);
    }

    pub fn execute_trash_and_purge(
        &mut self,
        trash_paths: Vec<String>,
        purge_ids: Vec<EntryId>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let mut purged = 0usize;
        let mut purge_failed = 0usize;
        let mut last_purge_err: Option<String> = None;
        for eid in purge_ids {
            match ws.purge_missing(eid) {
                Ok(()) => purged += 1,
                Err(err) => {
                    crate::logging::warn(format!("purge_missing({eid}) failed: {err}"));
                    purge_failed += 1;
                    last_purge_err = Some(err.to_string());
                }
            }
        }

        if trash_paths.is_empty() {
            if purged > 0 {
                self.reconcile_now(cx);
                self.refresh_all(cx);
            }
            if purge_failed > 0 {
                let msg = format!(
                    "completed {purged}, failed {purge_failed}: {}",
                    last_purge_err.unwrap_or_default()
                );
                self.set_flash(FlashSeverity::Error, msg, cx);
            } else if purged > 0 {
                self.set_undoable_flash(
                    FlashSeverity::Info,
                    if purged == 1 {
                        "purged 1 missing record".to_string()
                    } else {
                        format!("purged {purged} missing records")
                    },
                    cx,
                );
            }
            cx.notify();
            return;
        }

        let epoch = self.open_epoch;
        cx.spawn(async move |this, cx| {
            let (removed_paths, trash_failed, last_trash_err) = cx
                .background_executor()
                .spawn(async move {
                    let mut removed = Vec::new();
                    let mut failed = 0usize;
                    let mut last_err = None;
                    for rel in trash_paths {
                        let abs = join_rel_path(&root, &rel);
                        match trash::delete(&abs) {
                            Ok(()) => removed.push(rel),
                            Err(err) => {
                                crate::logging::warn(format!(
                                    "trash::delete failed for {}: {err}",
                                    abs.display()
                                ));
                                failed += 1;
                                last_err = Some(err.to_string());
                            }
                        }
                    }
                    (removed, failed, last_err)
                })
                .await;

            let _ = this.update(cx, |app, cx| {
                if app.open_epoch != epoch {
                    return;
                }
                let trashed = removed_paths.len();
                let failed = purge_failed + trash_failed;
                let last_err = last_trash_err.or(last_purge_err);
                if trashed > 0 || purged > 0 {
                    for rel in &removed_paths {
                        app.index.remove(rel);
                        app.index.invalidate_media_caches(rel);
                        app.preview.invalidate_path(rel);
                    }
                    app.reconcile_now(cx);
                    app.refresh_all(cx);
                }
                if failed > 0 {
                    let msg = format!(
                        "completed {}, failed {failed}: {}",
                        trashed + purged,
                        last_err.unwrap_or_default()
                    );
                    app.set_flash(FlashSeverity::Error, msg, cx);
                } else if trashed > 0 && purged > 0 {
                    app.set_flash(
                        FlashSeverity::Info,
                        format!("trashed {trashed}, purged {purged}"),
                        cx,
                    );
                } else if purged > 0 {
                    app.set_undoable_flash(
                        FlashSeverity::Info,
                        if purged == 1 {
                            "purged 1 missing record".to_string()
                        } else {
                            format!("purged {purged} missing records")
                        },
                        cx,
                    );
                } else if trashed > 0 {
                    app.set_flash(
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
            });
        })
        .detach();
    }

    pub fn copy_selected_paths(&mut self, cx: &mut Context<Self>) {
        let targets = self.selected_or_focused_browse_items();
        let Some(ws) = &self.workspace else {
            return;
        };
        let paths: Vec<PathBuf> = targets
            .into_iter()
            .filter(|i| i.status == EntryStatus::Present)
            .map(|i| crate::platform::display_path(&join_rel_path(ws.root(), &i.rel_path)))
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
            .map(|(_, rel, _)| {
                crate::platform::display_path(&join_rel_path(ws.root(), &rel))
                    .display()
                    .to_string()
            })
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

    pub fn reveal_path_in_file_manager(&mut self, abs: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { crate::platform::reveal_path_on_disk(&abs) })
                .await;
            if let Err(err) = res {
                crate::logging::warn(format!("reveal in file manager failed: {err}"));
                let _ = this.update(cx, |app, cx| {
                    app.set_flash(FlashSeverity::Error, err, cx);
                    cx.notify();
                });
            }
        })
        .detach();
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
        self.reveal_path_in_file_manager(abs, cx);
    }

    // -------------------------------------------------------------------------
    // Undo / Redo
    // -------------------------------------------------------------------------

    fn prune_stale_tag_ui_state(&mut self) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let state = ws.state();
        self.filter_chips
            .retain(|c| state.tags.get(&c.tag_id).is_some_and(|t| !t.is_divider));
        self.collapsed_dividers
            .retain(|id| state.tags.get(id).is_some_and(|t| t.is_divider));
        self.expanded_tags
            .retain(|id| state.tags.get(id).is_some_and(|t| !t.is_divider));
    }

    pub fn undo_action(&mut self, cx: &mut Context<Self>) {
        let res = match &mut self.workspace {
            Some(ws) => ws.undo(),
            None => return,
        };
        match res {
            Ok(Some(label)) => {
                self.prune_stale_tag_ui_state();
                self.refresh_all(cx);
                self.refresh_preview(cx);
                self.sync_watcher_dirs(cx);
                self.set_flash(FlashSeverity::Info, format!("Undid: {label}"), cx);
            }
            Ok(None) => {
                self.set_flash(FlashSeverity::Info, "Nothing to undo", cx);
            }
            Err(err) => {
                crate::logging::warn(format!("undo failed: {err}"));
                self.set_flash(FlashSeverity::Error, err.to_string(), cx);
            }
        }
        cx.notify();
    }

    pub fn redo_action(&mut self, cx: &mut Context<Self>) {
        let res = match &mut self.workspace {
            Some(ws) => ws.redo(),
            None => return,
        };
        match res {
            Ok(Some(label)) => {
                self.prune_stale_tag_ui_state();
                self.refresh_all(cx);
                self.refresh_preview(cx);
                self.sync_watcher_dirs(cx);
                self.set_flash(FlashSeverity::Info, format!("Redid: {label}"), cx);
            }
            Ok(None) => {
                self.set_flash(FlashSeverity::Info, "Nothing to redo", cx);
            }
            Err(err) => {
                crate::logging::warn(format!("redo failed: {err}"));
                self.set_flash(FlashSeverity::Error, err.to_string(), cx);
            }
        }
        cx.notify();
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
        let mut applied_ids = Vec::new();
        let mut fp_jobs = Vec::new();
        let mut fp_seen = HashSet::new();
        let mut last_err: Option<String> = None;
        let mut err_count = 0usize;

        for path in &parts {
            match ws.ensure_tag_path(path) {
                Ok(tid) => {
                    applied_tags.push(path.as_str());
                    applied_ids.push(tid);
                }
                Err(err) => {
                    err_count += 1;
                    last_err = Some(err.to_string());
                }
            }
        }

        if !applied_ids.is_empty() {
            let mut present_batch: Vec<(&str, EntryKind)> = Vec::new();
            let mut present_meta: Vec<(EntryKind, &str)> = Vec::new();
            let mut missing_targets: Vec<(EntryId, EntryKind, &str)> = Vec::new();
            for (eid, rel, kind) in &targets {
                let is_missing =
                    eid.is_some_and(|id| ws.state().entry_status(id) == Some(EntryStatus::Missing));
                if is_missing && let Some(id) = *eid {
                    missing_targets.push((id, *kind, rel.as_str()));
                } else {
                    present_batch.push((rel.as_str(), *kind));
                    present_meta.push((*kind, rel.as_str()));
                }
            }

            if !present_batch.is_empty() {
                match ws.tag_paths_multi(&present_batch, &applied_ids) {
                    Ok(ids) => {
                        for (id, (kind, rel)) in ids.into_iter().zip(present_meta) {
                            if ws.entry_needs_fingerprint(id) && fp_seen.insert(id) {
                                fp_jobs.push((id, kind, rel.to_string()));
                            }
                        }
                    }
                    Err(err) => {
                        err_count += 1;
                        last_err = Some(err.to_string());
                    }
                }
            }
            for (id, kind, rel) in missing_targets {
                for &tid in &applied_ids {
                    match ws.tag_entry(id, tid) {
                        Ok(()) => {
                            if ws.entry_needs_fingerprint(id) && fp_seen.insert(id) {
                                fp_jobs.push((id, kind, rel.to_string()));
                            }
                        }
                        Err(err) => {
                            err_count += 1;
                            last_err = Some(err.to_string());
                        }
                    }
                }
            }
        }

        if !applied_tags.is_empty() {
            self.refresh_all(cx);
            self.sync_watcher_dirs(cx);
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
            self.set_undoable_flash(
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
        let mut fp_seen = HashSet::new();
        let mut err_count = 0usize;
        let mut last_err: Option<String> = None;

        let mut present_batch: Vec<(&str, EntryKind)> = Vec::new();
        let mut present_meta: Vec<(EntryKind, &str)> = Vec::new();
        let mut missing_targets: Vec<(EntryId, EntryKind, &str)> = Vec::new();
        for (eid, rel, kind) in targets {
            let is_missing =
                eid.is_some_and(|id| ws.state().entry_status(id) == Some(EntryStatus::Missing));
            if is_missing && let Some(id) = *eid {
                missing_targets.push((id, *kind, rel.as_str()));
            } else {
                present_batch.push((rel.as_str(), *kind));
                present_meta.push((*kind, rel.as_str()));
            }
        }

        if !present_batch.is_empty() {
            match ws.tag_paths(&present_batch, tag_id) {
                Ok(ids) => {
                    for (id, (kind, rel)) in ids.into_iter().zip(present_meta) {
                        if ws.entry_needs_fingerprint(id) && fp_seen.insert(id) {
                            fp_jobs.push((id, kind, rel.to_string()));
                        }
                    }
                }
                Err(err) => {
                    err_count += 1;
                    last_err = Some(err.to_string());
                }
            }
        }
        for (id, kind, rel) in missing_targets {
            match ws.tag_entry(id, tag_id) {
                Ok(()) => {
                    if ws.entry_needs_fingerprint(id) && fp_seen.insert(id) {
                        fp_jobs.push((id, kind, rel.to_string()));
                    }
                }
                Err(err) => {
                    err_count += 1;
                    last_err = Some(err.to_string());
                }
            }
        }
        let tag_label = self
            .display_tag_names
            .get(&tag_id)
            .cloned()
            .unwrap_or_else(|| "tag".to_string());
        self.refresh_all(cx);
        self.sync_watcher_dirs(cx);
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
        } else if !targets.is_empty() {
            self.set_undoable_flash(FlashSeverity::Info, format!("+{tag_label}"), cx);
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
                self.index.rename(old_rel, new_rel);
                self.preview.invalidate_path(old_rel);
                self.preview.invalidate_path(new_rel);
                let old_prefix = format!("{old_rel}/");
                if self
                    .preview
                    .rel_path
                    .as_deref()
                    .is_some_and(|p| p == old_rel || p.starts_with(&old_prefix))
                {
                    self.preview.rel_path = None;
                }
            }
            self.reload_active_dir_children(cx);
            self.refresh_all(cx);
            self.sync_watcher_dirs(cx);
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
        let tag_label = self
            .display_tag_names
            .get(&tag_id)
            .cloned()
            .unwrap_or_else(|| "tag".to_string());
        let Some(ws) = &mut self.workspace else {
            return;
        };
        if let Err(err) = ws.untag_entry(entry_id, tag_id) {
            crate::logging::warn(format!("untag_entry failed: {err}"));
            self.set_flash(FlashSeverity::Error, err.to_string(), cx);
            cx.notify();
            return;
        }
        self.refresh_all(cx);
        self.set_undoable_flash(FlashSeverity::Info, format!("Removed {tag_label}"), cx);
        cx.notify();
    }

    pub fn promote_entry_tag(&mut self, entry_id: EntryId, tag_id: TagId, cx: &mut Context<Self>) {
        let tag_label = self
            .display_tag_names
            .get(&tag_id)
            .cloned()
            .unwrap_or_else(|| "tag".to_string());
        let Some(ws) = &mut self.workspace else {
            return;
        };
        if let Err(err) = ws.promote_entry_tag_to_parent(entry_id, tag_id) {
            crate::logging::warn(format!("promote_entry_tag failed: {err}"));
            self.set_flash(FlashSeverity::Error, err.to_string(), cx);
            cx.notify();
            return;
        }
        self.refresh_all(cx);
        self.set_undoable_flash(FlashSeverity::Info, format!("Promoted {tag_label}"), cx);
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

    pub fn apply_tag_to_selected(&mut self, tag_id: TagId, cx: &mut Context<Self>) {
        let targets = self.selected_or_focused_targets();
        if targets.is_empty() {
            return;
        }
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let mut present_batch: Vec<(&str, EntryKind)> = Vec::new();
        let mut missing_ids: Vec<(EntryId, EntryKind, String)> = Vec::new();
        for (eid, rel, kind) in &targets {
            let is_missing =
                eid.is_some_and(|id| ws.state().entry_status(id) == Some(EntryStatus::Missing));
            if is_missing && let Some(id) = *eid {
                missing_ids.push((id, *kind, rel.clone()));
            } else {
                present_batch.push((rel.as_str(), *kind));
            }
        }
        let tag_label = self
            .display_tag_names
            .get(&tag_id)
            .cloned()
            .unwrap_or_else(|| "tag".to_string());
        let mut err: Option<String> = None;
        let mut fp_seen: HashSet<EntryId> = HashSet::new();
        let mut fp_jobs: Vec<(EntryId, EntryKind, String)> = Vec::new();
        if !present_batch.is_empty() {
            match ws.tag_paths_multi(&present_batch, &[tag_id]) {
                Ok(ids) => {
                    for (id, (rel, kind)) in ids.into_iter().zip(present_batch.iter()) {
                        if ws.entry_needs_fingerprint(id) && fp_seen.insert(id) {
                            fp_jobs.push((id, *kind, (*rel).to_string()));
                        }
                    }
                }
                Err(e) => {
                    err = Some(e.to_string());
                }
            }
        }
        for (id, kind, rel) in missing_ids {
            match ws.tag_entry(id, tag_id) {
                Ok(()) => {
                    if ws.entry_needs_fingerprint(id) && fp_seen.insert(id) {
                        fp_jobs.push((id, kind, rel));
                    }
                }
                Err(e) => {
                    err = Some(e.to_string());
                }
            }
        }
        self.refresh_all(cx);
        self.sync_watcher_dirs(cx);
        if !fp_jobs.is_empty() {
            self.spawn_fingerprint_job(fp_jobs, cx);
        }
        if let Some(msg) = err {
            self.set_flash(FlashSeverity::Error, msg, cx);
        } else {
            self.set_undoable_flash(FlashSeverity::Info, format!("+{tag_label}"), cx);
        }
        cx.notify();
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
        let tag_label = self
            .display_tag_names
            .get(&tag_id)
            .cloned()
            .unwrap_or_else(|| "tag".to_string());
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let res = ws.untag_entries_batch(&targets, tag_id);
        self.refresh_all(cx);
        match res {
            Ok(n) if n > 0 => {
                self.set_undoable_flash(
                    FlashSeverity::Info,
                    if n == 1 {
                        format!("Removed {tag_label}")
                    } else {
                        format!("Removed {tag_label} from {n} items")
                    },
                    cx,
                );
            }
            Ok(_) => {}
            Err(err) => {
                self.set_flash(FlashSeverity::Error, format!("untag failed: {err}"), cx);
            }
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
        let tag_label = self
            .display_tag_names
            .get(&tag_id)
            .cloned()
            .unwrap_or_else(|| "tag".to_string());
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let res = ws.promote_entries_tag_batch(&targets, tag_id);
        self.refresh_all(cx);
        match res {
            Ok(n) if n > 0 => {
                self.set_undoable_flash(
                    FlashSeverity::Info,
                    if n == 1 {
                        format!("Promoted {tag_label}")
                    } else {
                        format!("Promoted {tag_label} on {n} items")
                    },
                    cx,
                );
            }
            Ok(_) => {}
            Err(err) => {
                self.set_flash(FlashSeverity::Error, format!("promote failed: {err}"), cx);
            }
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
                self.set_undoable_flash(FlashSeverity::Info, "purged missing entry", cx);
            }
            Err(err) => {
                self.set_flash(FlashSeverity::Error, err.to_string(), cx);
            }
        }
        cx.notify();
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
                } else {
                    self.set_undoable_flash(FlashSeverity::Info, "Created divider", cx);
                }
                cx.notify();
                Some(did)
            }
            Err(err) => {
                crate::logging::warn(format!("create_divider failed: {err}"));
                self.set_flash(FlashSeverity::Error, err.to_string(), cx);
                cx.notify();
                None
            }
        }
    }

    pub fn move_tag(&mut self, tag_id: TagId, new_parent: Option<TagId>, cx: &mut Context<Self>) {
        let label = self
            .display_tag_names
            .get(&tag_id)
            .cloned()
            .or_else(|| {
                self.tags.iter().find(|t| t.id == tag_id).map(|t| {
                    if t.is_divider {
                        "divider".to_string()
                    } else {
                        t.name.clone()
                    }
                })
            })
            .unwrap_or_else(|| "tag".to_string());
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.move_tag(tag_id, new_parent) {
            Ok(()) => {
                if let Some(pid) = new_parent {
                    self.expanded_tags.insert(pid);
                }
                self.refresh_all(cx);
                self.set_undoable_flash(FlashSeverity::Info, format!("Moved {label}"), cx);
            }
            Err(err) => {
                crate::logging::warn(format!("move_tag failed: {err}"));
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
        let label = self
            .display_tag_names
            .get(&tag_id)
            .cloned()
            .or_else(|| {
                self.tags.iter().find(|t| t.id == tag_id).map(|t| {
                    if t.is_divider {
                        "divider".to_string()
                    } else {
                        t.name.clone()
                    }
                })
            })
            .unwrap_or_else(|| "tag".to_string());
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.reorder_tag(tag_id, new_parent, before, after) {
            Ok(()) => {
                if let Some(pid) = new_parent {
                    self.expanded_tags.insert(pid);
                }
                self.refresh_all(cx);
                self.set_undoable_flash(FlashSeverity::Info, format!("Reordered {label}"), cx);
            }
            Err(err) => {
                crate::logging::warn(format!("reorder_tag failed: {err}"));
                self.set_flash(FlashSeverity::Error, err.to_string(), cx);
            }
        }
        cx.notify();
    }

    #[cfg(test)]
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
        let label = self
            .display_tag_names
            .get(&tag_id)
            .cloned()
            .or_else(|| {
                self.tags.iter().find(|t| t.id == tag_id).map(|t| {
                    if t.is_divider {
                        "divider".to_string()
                    } else {
                        t.name.clone()
                    }
                })
            })
            .unwrap_or_else(|| "tag".to_string());
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.delete_tag(tag_id, mode) {
            Ok(()) => {
                self.filter_chips.retain(|c| c.tag_id != tag_id);
                self.collapsed_dividers.remove(&tag_id);
                self.refresh_all(cx);
                self.set_undoable_flash(FlashSeverity::Info, format!("Deleted {label}"), cx);
            }
            Err(err) => {
                crate::logging::warn(format!("delete_tag failed: {err}"));
                self.set_flash(FlashSeverity::Error, err.to_string(), cx);
            }
        }
        cx.notify();
    }
}

type CachedDiskMetaPair = (Option<(u64, i64)>, Option<(u64, i64)>);
type CachedDiskKey = (String, Option<(u64, i64)>, Option<(u64, i64)>);

fn diff_cached_entries_on_disk(
    root: &Path,
    entries: &[CachedDiskKey],
) -> (Vec<String>, Vec<String>) {
    let mut stale_meta = Vec::new();
    let mut stale_thumbs = Vec::new();
    for (rel, cached_meta, cached_thumb) in entries {
        let abs = join_rel_path(root, rel);
        let disk = std::fs::symlink_metadata(&abs).ok().map(|m| {
            let sz = if m.is_file() { m.len() } else { 0 };
            let mt = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            (sz, mt)
        });
        if let Some(cm) = cached_meta
            && disk != Some(*cm)
        {
            stale_meta.push(rel.clone());
        }
        if let Some(ct) = cached_thumb
            && disk != Some(*ct)
        {
            stale_thumbs.push(rel.clone());
        }
    }
    (stale_meta, stale_thumbs)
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
