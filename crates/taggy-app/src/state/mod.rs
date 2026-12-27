mod cache;
mod fs_ops;
mod preview;
mod query;
mod selection;
mod tagging;
mod workspace;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::{Duration, Instant};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    App, AppContext, Context, Entity, FocusHandle, Hsla, Pixels, ScrollHandle, SharedString,
    Subscription, UniformListScrollHandle, Window, px,
};
use taggy_core::{
    BrowseItem, SortOrder, TagCounts, TagId, TagRecord, TaggyError, Term, VerifyReport, Workspace,
    WorkspaceWatcher, workspace_fs::is_workspace_root,
};

#[cfg(test)]
use taggy_core::ScannedItem;

#[cfg(test)]
pub use crate::state_modals::CommandId;
pub use crate::state_modals::{QuickJumpItem, QuickTagCandidate};
#[cfg(test)]
pub(crate) use fs_ops::{copy_external_entries, is_same_or_descendant_dir, unique_dest_path};
#[cfg(test)]
pub use preview::CachedThumb;
pub use preview::PreviewState;
pub(crate) use preview::lightbox_wheel_zoom_factor;
#[cfg(test)]
pub(crate) use preview::next_lightbox_scale;
pub use query::SearchCompletionKind;
#[cfg(test)]
pub(crate) use query::active_search_trailing_token;
#[cfg(test)]
pub use selection::{MarqueeRect, marquee_intersecting_grid, marquee_intersecting_list};

use crate::app_config::{
    MAX_RECENT_TAGS_LIMIT, MIN_RECENT_TAGS_LIMIT, RecentWorkspaces, ThemePreference, UiPrefs,
    WorkspaceUiState, clamp_recent_tags_limit,
};
use crate::i18n::{LanguagePreference, Locale, resolve_locale, t};
use crate::model::{
    ActivePopover, ContextMenuState, DirTreeRow, FlashSeverity, InlineEditState, ItemKey,
    LauncherMode, ModalKind, SidebarMode, SidebarTagRow, StatusFlash, TagFilterChip, ViewMode,
};
use crate::preview::{ExternalToolsStatus, ThumbCacheUsage};
use crate::state_index::IndexStore;
use crate::theme::{
    DRAWER_MAX_W, DRAWER_MIN_W, GRID_CELL_MAX_W, GRID_CELL_MIN_W, GRID_CELL_W, SIDEBAR_MAX_W,
    SIDEBAR_MIN_W,
};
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

pub const LIGHTBOX_ZOOM_MIN: f32 = 0.25;
pub const LIGHTBOX_ZOOM_MAX: f32 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LightboxZoom {
    Fit,
    Scale(f32),
}

impl LightboxZoom {
    pub fn scale(self) -> Option<f32> {
        match self {
            Self::Fit => None,
            Self::Scale(s) => Some(s),
        }
    }

    pub fn is_pct(self, target: f32) -> bool {
        matches!(self, Self::Scale(s) if (s - target).abs() < 0.01)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct LightboxPanDrag {
    pub start_mouse: gpui_kit::Point<gpui_kit::Pixels>,
    pub start_offset: gpui_kit::Point<gpui_kit::Pixels>,
}

pub struct LightboxState {
    pub open: bool,
    pub rel_path: Option<String>,
    pub image_path: Option<PathBuf>,
    pub dimensions: Option<(u32, u32)>,
    pub zoom: LightboxZoom,
    pub loading: bool,
    pub scroll: ScrollHandle,
    pub pan_drag: Option<LightboxPanDrag>,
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
            pan_drag: None,
            epoch: 0,
        }
    }
}

pub const MAX_THUMB_CACHE: usize = 1_500;
pub const MAX_FAILED_THUMBS: usize = 512;
pub(super) const MAX_QUEUED_THUMBS: usize = 256;
pub const MAX_NAV_HISTORY: usize = 64;
pub const MARQUEE_DRAG_THRESHOLD: f32 = 4.0;

#[derive(Debug, Clone)]
pub struct MarqueeState {
    pub start: gpui_kit::Point<gpui_kit::Pixels>,
    pub cur: gpui_kit::Point<gpui_kit::Pixels>,
    pub active: bool,
    pub additive: bool,
    pub base_selection: HashSet<ItemKey>,
}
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

/// Maps a pointer x-coordinate inside the statusbar zoom track to a clamped
/// thumbnail cell width in `[GRID_CELL_MIN_W, GRID_CELL_MAX_W]`.
pub(crate) fn grid_cell_w_from_track_x(mouse_x: f32, track_left: f32, track_width: f32) -> f32 {
    let ratio = ((mouse_x - track_left) / track_width.max(1.0)).clamp(0.0, 1.0);
    GRID_CELL_MIN_W + ratio * (GRID_CELL_MAX_W - GRID_CELL_MIN_W)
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

pub struct TaggyApp {
    pub runtime: AppRuntimeConfig,
    pub workspace: Option<Workspace>,
    pub uninitialized_dir: Option<PathBuf>,
    pub opening_workspace: bool,
    pub(super) open_epoch: usize,
    pub watcher: Option<WorkspaceWatcher>,
    pub recent: RecentWorkspaces,
    pub ui_prefs: UiPrefs,
    pub(super) bounds_save_epoch: usize,

    pub collapsed_dividers: HashSet<TagId>,
    pub tags: Vec<TagRecord>,
    pub tag_paths: HashMap<TagId, String>,
    pub(super) tag_library_order: HashMap<TagId, usize>,
    pub display_tag_names: HashMap<TagId, String>,
    pub tag_colors: HashMap<TagId, Hsla>,
    pub tag_counts: HashMap<TagId, TagCounts>,
    pub recent_tags: HashMap<TagId, i64>,
    pub tag_aliases: HashMap<TagId, Vec<String>>,
    pub saved_views: Vec<taggy_core::SavedViewRecord>,
    pub active_saved_view: Option<taggy_core::SavedViewId>,
    pub(super) suppress_saved_view_clear: bool,
    pub tag_rows: Vec<SidebarTagRow>,
    pub expanded_tags: HashSet<TagId>,

    pub loaded_dir_children: HashMap<String, Vec<String>>,
    pub dir_has_children: HashMap<String, bool>,
    pub dir_rows: Vec<DirTreeRow>,
    pub expanded_dirs: HashSet<String>,
    pub active_dir: Option<String>,
    pub dir_recursive: bool,
    pub nav_back: Vec<Option<String>>,
    pub nav_forward: Vec<Option<String>>,

    pub index: IndexStore,
    pub index_ready: bool,
    pub all_files_count: usize,
    pub untagged_count: usize,
    pub(super) restored_ui_state: bool,
    /// Test-compatibility mirror for existing unit tests that write `app.path_index = vec![...]`.
    #[cfg(test)]
    pub path_index: Vec<ScannedItem>,
    pub scanning: bool,
    pub scan_progress: Arc<AtomicUsize>,
    pub probing_media: bool,
    pub(super) probe_epoch: usize,
    pub(super) pending_reconcile_missing: bool,
    pub(super) reconcile_include_known: bool,
    pub(super) last_verify: Option<VerifyReport>,
    pub(super) rescan_requested: bool,
    pub(super) scan_cancel: Arc<AtomicBool>,
    pub pending_clear_search: bool,

    pub filter_chips: Vec<TagFilterChip>,
    pub special_terms: Vec<Term>,
    pub search_input: Entity<InputState>,
    pub search_has_text: bool,
    pub search_completion_cursor: Option<usize>,
    pub modal_input: Entity<InputState>,
    pub inline_edit_input: Entity<InputState>,
    pub color_hex_input: Entity<InputState>,
    pub ignore_patterns_input: Entity<InputState>,
    pub recent_tags_limit: usize,
    pub recent_tags_limit_input: Entity<InputState>,
    pub recent_tags_limit_error: bool,
    pub eager_hash_mb: u64,
    pub inline_edit: Option<InlineEditState>,
    pub active_popover: ActivePopover,
    pub active_popover_anchor: Option<gpui_kit::Point<gpui_kit::Pixels>>,
    pub(super) _subscriptions: Vec<Subscription>,

    pub items: Vec<BrowseItem>,
    pub query_truncated: bool,
    pub query_total_matched: usize,
    pub(super) last_query_warning: Option<String>,
    pub selected_keys: HashSet<ItemKey>,
    pub focused_index: Option<usize>,
    pub anchor_index: Option<usize>,
    pub selection_anchor: Option<String>,
    pub marquee: Option<MarqueeState>,
    pub file_canvas_bounds:
        std::rc::Rc<std::cell::Cell<Option<gpui_kit::Bounds<gpui_kit::Pixels>>>>,
    pub item_mouse_down_pos:
        std::rc::Rc<std::cell::Cell<Option<gpui_kit::Point<gpui_kit::Pixels>>>>,
    pub quick_tag_dir_target: Option<String>,
    pub missing_count: usize,

    pub sidebar_visible: bool,
    pub sidebar_width: Pixels,
    pub preview_width: Pixels,
    pub active_resize: Option<ResizeDrag>,
    pub(crate) dragging_tag: bool,
    pub sidebar_mode: SidebarMode,
    pub view_mode: ViewMode,
    pub theme_pref: ThemePreference,
    pub lang_pref: LanguagePreference,
    pub narrow_overlay_pane: Option<ResizeSide>,
    pub settings_open: bool,
    pub settings_tools_expanded: bool,
    pub external_tools: Option<ExternalToolsStatus>,
    pub thumb_cache_usage: Option<ThumbCacheUsage>,
    pub clearing_thumbs_cache: bool,
    pub(super) settings_probe_epoch: usize,
    pub main_pane_width: f32,
    pub grid_cell_w: f32,
    pub zoom_dragging: bool,
    pub zoom_track_bounds: std::rc::Rc<std::cell::Cell<Option<(f32, f32)>>>,
    zoom_track_left: f32,
    zoom_track_width: f32,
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
    pub(super) flash_seq: u64,
    pub(crate) last_window_title: String,
    pub(super) watcher_epoch: usize,
    pub(super) scan_epoch: usize,
    pub(super) verify_epoch: usize,
    pub(super) reconcile_epoch: usize,
    pub(super) dir_load_epoch: usize,
    pub(super) browse_epoch: usize,
    pub(super) last_watcher_rescan: Option<Instant>,
    pub(super) last_missing_rescan: Option<Instant>,
    pub(super) watch_limit_warned: bool,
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
        let ui_prefs = if runtime.persist_user_config {
            UiPrefs::load()
        } else {
            UiPrefs::default()
        };
        let init_locale = resolve_locale(ui_prefs.language);
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(
                init_locale,
                "Search files, #tag…",
                "搜索文件、#标签…",
            ))
        });
        let modal_input = cx.new(|cx| InputState::new(window, cx));
        let inline_edit_input = cx.new(|cx| InputState::new(window, cx));
        let color_hex_input = cx.new(|cx| InputState::new(window, cx).placeholder("#rrggbb"));
        let recent_tags_limit = clamp_recent_tags_limit(ui_prefs.recent_tags_limit);
        let ignore_patterns_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(".git, node_modules, …"));
        let recent_tags_limit_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder(format!("{MIN_RECENT_TAGS_LIMIT}–{MAX_RECENT_TAGS_LIMIT}"));
            state.set_value(recent_tags_limit.to_string(), window, cx);
            state
        });

        let search_sub = cx.subscribe_in(
            &search_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.search_has_text = !this.search_input.read(cx).value().trim().is_empty();
                    this.search_completion_cursor = None;
                    if this.suppress_saved_view_clear {
                        this.suppress_saved_view_clear = false;
                    } else {
                        this.active_saved_view = None;
                    }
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
                    if this.search_completion_cursor.is_some()
                        && this.accept_search_completion(window, cx)
                    {
                        return;
                    }
                    this.search_epoch += 1;
                    this.refresh_items(cx);
                    this.focus_handle.focus(window, cx);
                    cx.notify();
                }
                InputEvent::Blur => {
                    if this.search_completion_cursor.take().is_some() {
                        cx.notify();
                    }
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

        let recent_tags_limit_sub = cx.subscribe_in(
            &recent_tags_limit_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let raw = this.recent_tags_limit_input.read(cx).value().to_string();
                    this.recent_tags_limit_error = Self::parse_recent_tags_limit(&raw).is_none();
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.commit_recent_tags_limit_input(false, window, cx);
                }
                InputEvent::Blur => {
                    this.commit_recent_tags_limit_input(true, window, cx);
                }
                _ => {}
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
            "size_asc" => SortOrder::SizeAsc,
            "size" => SortOrder::SizeDesc,
            "modified_asc" | "date_asc" => SortOrder::ModifiedAsc,
            "modified" | "date" => SortOrder::ModifiedDesc,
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
            tag_aliases: HashMap::new(),
            saved_views: Vec::new(),
            active_saved_view: None,
            suppress_saved_view_clear: false,
            tag_rows: Vec::new(),
            expanded_tags: HashSet::new(),

            loaded_dir_children: HashMap::new(),
            dir_has_children: HashMap::new(),
            dir_rows: Vec::new(),
            expanded_dirs: HashSet::new(),
            active_dir: None,
            dir_recursive: true,
            nav_back: Vec::new(),
            nav_forward: Vec::new(),

            index: IndexStore::default(),
            index_ready: false,
            all_files_count: 0,
            untagged_count: 0,
            restored_ui_state: false,
            #[cfg(test)]
            path_index: Vec::new(),
            scanning: false,
            scan_progress: Arc::new(AtomicUsize::new(0)),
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
            search_has_text: false,
            search_completion_cursor: None,
            modal_input,
            inline_edit_input,
            color_hex_input,
            ignore_patterns_input,
            recent_tags_limit,
            recent_tags_limit_input,
            recent_tags_limit_error: false,
            eager_hash_mb: 64,
            inline_edit: None,
            active_popover: ActivePopover::None,
            active_popover_anchor: None,
            _subscriptions: vec![
                search_sub,
                modal_sub,
                inline_sub,
                color_sub,
                recent_tags_limit_sub,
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
            marquee: None,
            file_canvas_bounds: std::rc::Rc::new(std::cell::Cell::new(None)),
            item_mouse_down_pos: std::rc::Rc::new(std::cell::Cell::new(None)),
            quick_tag_dir_target: None,
            missing_count: 0,

            sidebar_visible: ui_prefs.sidebar_visible,
            sidebar_width,
            preview_width,
            active_resize: None,
            dragging_tag: false,
            sidebar_mode,
            view_mode,
            theme_pref: ui_prefs.theme,
            lang_pref: ui_prefs.language,
            narrow_overlay_pane: None,
            settings_open: false,
            settings_tools_expanded: false,
            external_tools: None,
            thumb_cache_usage: None,
            clearing_thumbs_cache: false,
            settings_probe_epoch: 0,
            main_pane_width: 800.0,
            grid_cell_w: ui_prefs.grid_cell_w.clamp(GRID_CELL_MIN_W, GRID_CELL_MAX_W),
            zoom_dragging: false,
            zoom_track_bounds: std::rc::Rc::new(std::cell::Cell::new(None)),
            zoom_track_left: 0.0,
            zoom_track_width: 56.0,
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
            SortOrder::SizeAsc => "size_asc".to_string(),
            SortOrder::SizeDesc => "size".to_string(),
            SortOrder::ModifiedAsc => "modified_asc".to_string(),
            SortOrder::ModifiedDesc => "date".to_string(),
        };
        self.ui_prefs.grid_cell_w = self.grid_cell_w.clamp(GRID_CELL_MIN_W, GRID_CELL_MAX_W);
        self.ui_prefs.grid_cover = self.grid_cover;
        self.ui_prefs.theme = self.theme_pref;
        self.ui_prefs.language = self.lang_pref;
        self.ui_prefs.recent_tags_limit = clamp_recent_tags_limit(self.recent_tags_limit);
        if self.runtime.persist_user_config {
            self.ui_prefs.save();
        }
    }

    pub fn snapshot_workspace_ui_state(&self) -> WorkspaceUiState {
        let mut expanded_tags: Vec<String> =
            self.expanded_tags.iter().map(ToString::to_string).collect();
        expanded_tags.sort();
        let mut expanded_dirs: Vec<String> = self.expanded_dirs.iter().cloned().collect();
        expanded_dirs.sort();
        let mut collapsed_dividers: Vec<String> = self
            .collapsed_dividers
            .iter()
            .map(ToString::to_string)
            .collect();
        collapsed_dividers.sort();
        WorkspaceUiState {
            dir_recursive: self.dir_recursive,
            expanded_tags,
            expanded_dirs,
            collapsed_dividers,
        }
    }

    pub fn save_workspace_ui_state(&self) {
        if !self.runtime.persist_user_config {
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        let path = WorkspaceUiState::path_for(ws.root());
        self.snapshot_workspace_ui_state().save_to(&path);
    }

    pub fn apply_workspace_ui_state(&mut self, state: WorkspaceUiState) {
        self.dir_recursive = state.dir_recursive;
        let Some(ws) = &self.workspace else {
            return;
        };
        let tags = &ws.state().tags;
        self.expanded_tags = state
            .expanded_tags
            .iter()
            .filter_map(|s| s.parse::<TagId>().ok())
            .filter(|id| tags.get(id).is_some_and(|t| !t.is_divider))
            .collect();
        self.collapsed_dividers = state
            .collapsed_dividers
            .iter()
            .filter_map(|s| s.parse::<TagId>().ok())
            .filter(|id| tags.get(id).is_some_and(|t| t.is_divider))
            .collect();
        self.expanded_dirs = state
            .expanded_dirs
            .into_iter()
            .filter(|d| !d.is_empty())
            .collect();
    }

    pub fn recompute_smart_counts(&mut self) {
        let Some(ws) = &self.workspace else {
            self.all_files_count = 0;
            self.untagged_count = 0;
            return;
        };
        let state = ws.state();
        let mut total_files = 0usize;
        let mut untagged_files = 0usize;
        for item in self.index.items() {
            if item.kind != taggy_core::EntryKind::File {
                continue;
            }
            total_files += 1;
            let has_tag = state
                .present_path_to_entry
                .get(&item.rel_path)
                .is_some_and(|&eid| !ws.entry_explicit_tags(eid).is_empty());
            if !has_tag {
                untagged_files += 1;
            }
        }
        self.all_files_count = total_files;
        self.untagged_count = untagged_files;
    }

    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = true;
        self.active_popover = ActivePopover::None;
        self.active_popover_anchor = None;
        self.context_menu = None;
        self.sync_settings_inputs(window, cx);
        self.refresh_settings_diagnostics(cx);
        cx.notify();
    }

    pub fn dismiss_settings(&mut self) {
        self.settings_open = false;
        self.settings_tools_expanded = false;
        self.recent_tags_limit_error = false;
    }

    pub fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            self.close_settings(window, cx);
        } else {
            self.open_settings(window, cx);
        }
    }

    pub fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            self.commit_recent_tags_limit_input(true, window, cx);
            self.dismiss_settings();
            self.focus_handle.focus(window, cx);
            cx.notify();
        }
    }

    pub fn toggle_settings_tools(&mut self, cx: &mut Context<Self>) {
        self.settings_tools_expanded = !self.settings_tools_expanded;
        cx.notify();
    }

    /// Asynchronously probes external media CLI tools and `.taggy/local/thumbs/` usage
    /// when opening Settings so the UI thread never blocks on disk/PATH scans.
    pub fn refresh_settings_diagnostics(&mut self, cx: &mut Context<Self>) {
        self.settings_probe_epoch = self.settings_probe_epoch.wrapping_add(1);
        let epoch = self.settings_probe_epoch;
        let thumbs_path = self
            .workspace
            .as_ref()
            .map(|ws| taggy_core::workspace_fs::thumbs_dir(ws.root()));
        let need_tools = self.external_tools.is_none();

        if !self.runtime.async_open {
            if need_tools {
                self.external_tools = Some(crate::preview::detect_external_tools());
            }
            self.thumb_cache_usage = thumbs_path.map(|p| crate::preview::measure_thumbs_cache(&p));
            return;
        }

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let tools = need_tools.then(crate::preview::detect_external_tools);
            let usage = thumbs_path.map(|p| crate::preview::measure_thumbs_cache(&p));
            let _ = tx.send((tools, usage));
        });
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { rx.recv().ok() })
                .await;
            let Some((tools, usage)) = res else {
                return;
            };
            let _ = this.update(cx, |app, cx| {
                if app.settings_probe_epoch != epoch {
                    return;
                }
                if let Some(t) = tools {
                    app.external_tools = Some(t);
                }
                app.thumb_cache_usage = usage;
                cx.notify();
            });
        })
        .detach();
    }

    /// Clears files under `.taggy/local/thumbs/` on a background thread without
    /// touching `taggy.sqlite`, `config.toml`, or `workspace.lock`.
    pub fn clear_thumbs_cache_action(&mut self, cx: &mut Context<Self>) {
        if self.clearing_thumbs_cache {
            return;
        }
        let Some(root) = self.workspace.as_ref().map(|ws| ws.root().to_path_buf()) else {
            return;
        };
        let thumbs_path = taggy_core::workspace_fs::thumbs_dir(&root);
        let open_epoch = self.open_epoch;
        self.clearing_thumbs_cache = true;
        cx.notify();

        if !self.runtime.async_open {
            let remaining = crate::preview::clear_thumbs_cache(&thumbs_path);
            self.finish_clear_thumbs_cache(remaining, cx);
            return;
        }

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let remaining = crate::preview::clear_thumbs_cache(&thumbs_path);
            let _ = tx.send(remaining);
        });
        cx.spawn(async move |this, cx| {
            let remaining = cx
                .background_executor()
                .spawn(async move { rx.recv().ok() })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.open_epoch != open_epoch {
                    return;
                }
                app.finish_clear_thumbs_cache(remaining.unwrap_or_default(), cx);
            });
        })
        .detach();
    }

    fn finish_clear_thumbs_cache(&mut self, remaining: ThumbCacheUsage, cx: &mut Context<Self>) {
        self.clearing_thumbs_cache = false;
        self.thumb_cache_usage = Some(remaining);
        self.preview.cancel_pending_thumbs();
        self.preview.thumb_paths.clear();
        self.preview.failed_thumbs.clear();
        self.preview.pending_thumbs.clear();
        self.preview.data = None;
        self.refresh_preview(cx);
        self.set_flash(FlashSeverity::Info, "Cleared thumbnail cache", cx);
        cx.notify();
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
        self.recent_tags_limit_error = false;
        let limit_str = self.recent_tags_limit.to_string();
        self.recent_tags_limit_input
            .update(cx, |s, cx| s.set_value(limit_str, window, cx));
        let Some(ws) = &self.workspace else {
            return;
        };
        let cfg = ws.config();
        let joined = cfg.ignore_patterns.join(", ");
        self.eager_hash_mb = (cfg.eager_hash_max_bytes / (1024 * 1024)).max(1);
        self.ignore_patterns_input
            .update(cx, |s, cx| s.set_value(joined, window, cx));
    }

    pub fn parse_recent_tags_limit(raw: &str) -> Option<usize> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let val = trimmed.parse::<usize>().ok()?;
        (MIN_RECENT_TAGS_LIMIT..=MAX_RECENT_TAGS_LIMIT)
            .contains(&val)
            .then_some(val)
    }

    pub fn set_recent_tags_limit(&mut self, limit: usize, cx: &mut Context<Self>) {
        let clamped = clamp_recent_tags_limit(limit);
        self.recent_tags_limit = clamped;
        self.recent_tags_limit_error = false;
        if let Some(ws) = &mut self.workspace {
            if let Err(err) = ws.set_max_recent_tags(clamped) {
                crate::logging::warn(format!("failed to update recent tags limit: {err}"));
            }
            self.recent_tags = ws.recent_tags().clone();
        }
        self.save_ui_prefs();
        cx.notify();
    }

    pub fn commit_recent_tags_limit_input(
        &mut self,
        revert_on_invalid: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let raw = self.recent_tags_limit_input.read(cx).value().to_string();
        match Self::parse_recent_tags_limit(&raw) {
            Some(val) => {
                let canonical = val.to_string();
                if raw != canonical {
                    self.recent_tags_limit_input
                        .update(cx, |s, cx| s.set_value(canonical, window, cx));
                }
                if val != self.recent_tags_limit || self.recent_tags_limit_error {
                    self.set_recent_tags_limit(val, cx);
                }
                true
            }
            None => {
                if revert_on_invalid {
                    let current = self.recent_tags_limit.to_string();
                    self.recent_tags_limit_error = false;
                    self.recent_tags_limit_input
                        .update(cx, |s, cx| s.set_value(current, window, cx));
                    cx.notify();
                } else {
                    self.recent_tags_limit_error = true;
                    cx.notify();
                }
                false
            }
        }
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

    #[inline]
    pub fn locale(&self) -> Locale {
        resolve_locale(self.lang_pref)
    }

    pub fn set_language_preference(
        &mut self,
        pref: LanguagePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.lang_pref = pref;
        let loc = self.locale();
        self.search_input.update(cx, |s, cx| {
            s.set_placeholder(
                t(loc, "Search files, #tag…", "搜索文件、#标签…"),
                window,
                cx,
            );
        });
        self.save_ui_prefs();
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
            self.zoom_dragging = false;
            self.marquee = None;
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

    pub fn start_zoom_drag(
        &mut self,
        mouse_x: f32,
        track_left: f32,
        track_width: f32,
        cx: &mut Context<Self>,
    ) {
        self.zoom_dragging = true;
        self.zoom_track_left = track_left;
        self.zoom_track_width = track_width.max(1.0);
        self.grid_cell_w = grid_cell_w_from_track_x(mouse_x, track_left, self.zoom_track_width);
        cx.notify();
    }

    pub fn update_zoom_drag(&mut self, mouse_x: f32, cx: &mut Context<Self>) {
        if !self.zoom_dragging {
            return;
        }
        let next = grid_cell_w_from_track_x(mouse_x, self.zoom_track_left, self.zoom_track_width);
        if (next - self.grid_cell_w).abs() > 0.5 {
            self.grid_cell_w = next;
            cx.notify();
        }
    }

    pub fn finish_zoom_drag(&mut self, cx: &mut Context<Self>) {
        if self.zoom_dragging {
            self.zoom_dragging = false;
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
}
