use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    App, AppContext, ClipboardEntry, ClipboardItem, Context, Entity, ExternalPaths, FocusHandle,
    PathPromptOptions, Pixels, SharedString, Subscription, UniformListScrollHandle, Window, px,
};
use taggy_core::{
    DeleteTagMode, DirScope, EntryId, EntryKind, EntryRecord, EntryStatus, QuerySpec, TagCounts,
    TagId, TagRecord, TaggyError, Term, WatchEvent, Workspace, WorkspaceWatcher,
    workspace_fs::is_workspace_root,
};

use crate::app_config::RecentWorkspaces;
use crate::model::{
    DirTreeRow, ModalKind, SidebarMode, TagFilterChip, TagTreeRow, ViewMode,
    build_dir_tree_rows, build_tag_paths, build_tag_tree_rows,
};
use crate::preview::{AudioPlayer, PreviewData, PreviewKind, ensure_thumbnail, load_preview};
use crate::theme::SIDEBAR_DEFAULT_W;

pub struct TaggyApp {
    pub workspace: Option<Workspace>,
    pub uninitialized_dir: Option<PathBuf>,
    pub watcher: Option<WorkspaceWatcher>,
    pub recent: RecentWorkspaces,

    pub tags: Vec<TagRecord>,
    pub tag_paths: HashMap<TagId, String>,
    pub tag_counts: HashMap<TagId, TagCounts>,
    pub tag_rows: Vec<TagTreeRow>,
    pub expanded_tags: HashSet<TagId>,

    pub dirs: Vec<String>,
    pub dir_rows: Vec<DirTreeRow>,
    pub expanded_dirs: HashSet<String>,
    pub active_dir: Option<String>,
    pub dir_recursive: bool,

    pub filter_chips: Vec<TagFilterChip>,
    pub special_terms: Vec<Term>,
    pub search_input: Entity<InputState>,
    pub modal_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,

    pub entries: Vec<EntryRecord>,
    pub selected_ids: HashSet<EntryId>,
    pub focused_index: Option<usize>,
    pub anchor_index: Option<usize>,
    pub missing_count: usize,

    pub sidebar_visible: bool,
    pub sidebar_width: Pixels,
    pub sidebar_mode: SidebarMode,
    pub view_mode: ViewMode,
    pub preview_open: bool,
    pub preview_entry_id: Option<EntryId>,
    pub preview_data: Option<PreviewData>,
    pub thumb_paths: HashMap<EntryId, PathBuf>,
    pub pending_thumbs: HashSet<EntryId>,
    pub audio_player: AudioPlayer,
    pub auto_audition: bool,
    pub modal: ModalKind,
    pub modal_cursor: usize,

    pub focus_handle: FocusHandle,
    pub list_scroll: UniformListScrollHandle,
    pub status_flash: Option<String>,
    watcher_epoch: usize,
}

impl TaggyApp {
    pub fn new(
        initial_path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx));
        let modal_input = cx.new(|cx| InputState::new(window, cx));

        let search_sub = cx.subscribe_in(&search_input, window, |this, _, event: &InputEvent, window, cx| {
            match event {
                InputEvent::Change => {
                    this.refresh_entries_cx(cx);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.focus_handle.focus(window, cx);
                    cx.notify();
                }
                _ => {}
            }
        });

        let modal_sub = cx.subscribe_in(&modal_input, window, |this, _, event: &InputEvent, window, cx| {
            match event {
                InputEvent::Change => {
                    this.modal_cursor = 0;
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

            tags: Vec::new(),
            tag_paths: HashMap::new(),
            tag_counts: HashMap::new(),
            tag_rows: Vec::new(),
            expanded_tags: HashSet::new(),

            dirs: Vec::new(),
            dir_rows: Vec::new(),
            expanded_dirs: HashSet::new(),
            active_dir: None,
            dir_recursive: true,

            filter_chips: Vec::new(),
            special_terms: Vec::new(),
            search_input,
            modal_input,
            _subscriptions: vec![search_sub, modal_sub],

            entries: Vec::new(),
            selected_ids: HashSet::new(),
            focused_index: None,
            anchor_index: None,
            missing_count: 0,

            sidebar_visible: true,
            sidebar_width: px(SIDEBAR_DEFAULT_W),
            sidebar_mode: SidebarMode::Tags,
            view_mode: ViewMode::List,
            preview_open: false,
            preview_entry_id: None,
            preview_data: None,
            thumb_paths: HashMap::new(),
            pending_thumbs: HashSet::new(),
            audio_player: AudioPlayer::default(),
            auto_audition: false,
            modal: ModalKind::None,
            modal_cursor: 0,

            focus_handle: cx.focus_handle(),
            list_scroll: UniformListScrollHandle::new(),
            status_flash: None,
            watcher_epoch: 0,
        };

        if let Some(path) = initial_path {
            app.open_workspace_path(&path, cx);
        }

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

    pub fn open_workspace_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.watcher = None;
        self.watcher_epoch += 1;
        self.modal = ModalKind::None;
        self.filter_chips.clear();
        self.special_terms.clear();
        self.active_dir = None;
        self.selected_ids.clear();
        self.focused_index = None;
        self.anchor_index = None;
        self.expanded_tags.clear();
        self.expanded_dirs.clear();
        self.preview_entry_id = None;
        self.preview_data = None;
        self.thumb_paths.clear();
        self.pending_thumbs.clear();
        self.audio_player.stop();

        if !is_workspace_root(path) {
            if path.is_dir() {
                self.workspace = None;
                self.uninitialized_dir = Some(path.to_path_buf());
                self.entries.clear();
                self.tags.clear();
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
                let _ = ws.reconcile();
                let root = ws.root().to_path_buf();
                self.recent.push(&root);
                self.uninitialized_dir = None;
                self.workspace = Some(ws);
                self.status_flash = None;
                self.refresh_all(cx);
                // Expand root-level tags by default for immediate clarity.
                for t in &self.tags {
                    if t.parent_id.is_none() {
                        self.expanded_tags.insert(t.id);
                    }
                }
                self.rebuild_tag_rows();
                self.start_watcher(cx);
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
            Ok(mut ws) => {
                let _ = ws.reconcile();
                let root = ws.root().to_path_buf();
                self.recent.push(&root);
                self.uninitialized_dir = None;
                self.workspace = Some(ws);
                self.status_flash = Some("initialized".into());
                self.refresh_all(cx);
                self.start_watcher(cx);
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

    fn start_watcher(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let dev = ws.device_id();
        let ignores = ws.config().ignore_patterns.clone();
        let Ok((watcher, rx)) =
            WorkspaceWatcher::start(root, dev, ignores, Duration::from_millis(320))
        else {
            return;
        };
        self.watcher = Some(watcher);
        let epoch = self.watcher_epoch;

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let mut saw_any = false;
                while let Ok(ev) = rx.try_recv() {
                    match ev {
                        WatchEvent::FsChanged(_) | WatchEvent::OplogChanged => saw_any = true,
                    }
                }
                if !saw_any {
                    let still_alive = this
                        .update(cx, |app, _| app.watcher_epoch == epoch)
                        .unwrap_or(false);
                    if !still_alive {
                        break;
                    }
                    continue;
                }
                let ok = this
                    .update(cx, |app, cx| {
                        if app.watcher_epoch != epoch {
                            return false;
                        }
                        app.reconcile_now(cx);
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

    pub fn reconcile_now(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.reconcile() {
            Ok(rep) => {
                self.refresh_all(cx);
                let changes = rep.moved_l2 + rep.moved_l3 + rep.marked_missing + rep.added_local;
                if rep.synced_oplogs {
                    self.status_flash = Some("synced".into());
                } else if changes > 0 {
                    self.status_flash = Some(format!("reconciled ({changes})"));
                }
            }
            Err(err) => {
                self.status_flash = Some(err.to_string());
            }
        }
        cx.notify();
    }

    pub fn refresh_all(&mut self, cx: &App) {
        let Some(ws) = &self.workspace else {
            return;
        };
        self.tags = ws.list_tags().unwrap_or_default();
        self.tag_paths = build_tag_paths(&self.tags);
        self.tag_counts = ws.tag_counts().unwrap_or_default();
        self.dirs = ws.list_directories().unwrap_or_default();
        self.missing_count = ws.missing_count().unwrap_or(0);
        self.rebuild_tag_rows();
        self.rebuild_dir_rows();
        self.refresh_entries_cx(cx);
    }

    pub fn rebuild_tag_rows(&mut self) {
        self.tag_rows =
            build_tag_tree_rows(&self.tags, &self.tag_paths, &self.tag_counts, &self.expanded_tags);
    }

    pub fn rebuild_dir_rows(&mut self) {
        self.dir_rows = build_dir_tree_rows(&self.dirs, &self.expanded_dirs);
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

    pub fn toggle_dir_expanded(&mut self, rel_path: String, cx: &mut Context<Self>) {
        if !self.expanded_dirs.remove(&rel_path) {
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
            let full_path = self
                .tag_paths
                .get(&tag_id)
                .cloned()
                .unwrap_or_default();
            self.filter_chips.push(TagFilterChip {
                tag_id,
                full_path,
                direct_only,
                negated,
            });
        }
        self.refresh_entries_cx(cx);
        cx.notify();
    }

    pub fn cycle_tag_chip(&mut self, tag_id: TagId, cx: &mut Context<Self>) {
        if let Some(chip) = self.filter_chips.iter_mut().find(|c| c.tag_id == tag_id) {
            match (chip.negated, chip.direct_only) {
                (false, false) => {
                    chip.direct_only = true;
                }
                (false, true) => {
                    chip.direct_only = false;
                    chip.negated = true;
                }
                _ => {
                    chip.negated = false;
                    chip.direct_only = false;
                }
            }
            self.refresh_entries_cx(cx);
            cx.notify();
        }
    }

    pub fn remove_tag_chip(&mut self, tag_id: TagId, cx: &mut Context<Self>) {
        self.filter_chips.retain(|c| c.tag_id != tag_id);
        self.refresh_entries_cx(cx);
        cx.notify();
    }

    pub fn toggle_special_term(&mut self, term: Term, cx: &mut Context<Self>) {
        if let Some(pos) = self.special_terms.iter().position(|t| t == &term) {
            self.special_terms.remove(pos);
        } else {
            self.special_terms.push(term);
        }
        self.refresh_entries_cx(cx);
        cx.notify();
    }

    pub fn clear_all_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_chips.clear();
        self.special_terms.clear();
        self.active_dir = None;
        self.search_input.update(cx, |s, cx| s.set_value("", window, cx));
        self.refresh_entries_cx(cx);
        cx.notify();
    }

    pub fn set_active_dir(&mut self, dir: Option<String>, cx: &mut Context<Self>) {
        if self.active_dir == dir {
            self.active_dir = None;
        } else {
            self.active_dir = dir;
        }
        self.refresh_entries_cx(cx);
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Selection & Entry Actions
    // -------------------------------------------------------------------------

    pub fn select_row(&mut self, idx: usize, shift: bool, toggle: bool, cx: &mut Context<Self>) {
        if idx >= self.entries.len() {
            return;
        }
        let id = self.entries[idx].id;
        if shift && let Some(anchor) = self.anchor_index {
            let (lo, hi) = if anchor <= idx { (anchor, idx) } else { (idx, anchor) };
            self.selected_ids.clear();
            for e in &self.entries[lo..=hi] {
                self.selected_ids.insert(e.id);
            }
        } else if toggle {
            if !self.selected_ids.remove(&id) {
                self.selected_ids.insert(id);
            }
            self.anchor_index = Some(idx);
        } else {
            self.selected_ids.clear();
            self.selected_ids.insert(id);
            self.anchor_index = Some(idx);
        }
        self.focused_index = Some(idx);
        self.refresh_preview(cx);
        cx.notify();
    }

    pub fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.entries.is_empty() {
            return;
        }
        let next = match self.focused_index {
            None => 0,
            Some(cur) => (cur as isize + delta).clamp(0, self.entries.len() as isize - 1) as usize,
        };
        let id = self.entries[next].id;
        self.selected_ids.clear();
        self.selected_ids.insert(id);
        self.focused_index = Some(next);
        self.anchor_index = Some(next);
        self.list_scroll
            .scroll_to_item(next, gpui_kit::ScrollStrategy::Nearest);
        self.refresh_preview(cx);
        cx.notify();
    }

    pub fn toggle_preview_drawer(&mut self, cx: &mut Context<Self>) {
        self.preview_open = !self.preview_open;
        if self.preview_open {
            self.refresh_preview(cx);
        }
        cx.notify();
    }

    pub fn toggle_auto_audition(&mut self, cx: &mut Context<Self>) {
        self.auto_audition = !self.auto_audition;
        if !self.auto_audition {
            self.audio_player.stop();
        } else if let Some(PreviewData::Audio { ref path, .. }) = self.preview_data {
            let p = path.clone();
            self.audio_player.play(&p);
        }
        cx.notify();
    }

    pub fn refresh_preview(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.focused_entry().cloned() else {
            self.preview_entry_id = None;
            self.preview_data = None;
            self.audio_player.stop();
            return;
        };
        let Some(ws) = &self.workspace else {
            return;
        };
        let abs = taggy_core::path::join_rel_path(ws.root(), &entry.rel_path);
        let is_dir = entry.kind == EntryKind::Dir;
        let kind = PreviewKind::classify(&entry.rel_path, is_dir);

        if self.auto_audition {
            if kind == PreviewKind::Audio && entry.status == EntryStatus::Present {
                self.audio_player.play(&abs);
            } else {
                self.audio_player.stop();
            }
        }

        if !self.preview_open {
            return;
        }
        if self.preview_entry_id == Some(entry.id) && self.preview_data.is_some() {
            return;
        }
        self.preview_entry_id = Some(entry.id);
        if entry.status == EntryStatus::Missing {
            self.preview_data = Some(PreviewData::MetaOnly);
            return;
        }
        let eid = entry.id;
        let rel = entry.rel_path.clone();
        self.preview_data = Some(PreviewData::MetaOnly);
        cx.spawn(async move |this, cx| {
            let data = cx
                .background_executor()
                .spawn(async move { load_preview(&abs, &rel, is_dir) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.preview_entry_id == Some(eid) {
                    app.preview_data = Some(data);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn request_thumbnails(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let jobs: Vec<(EntryId, PathBuf, String)> = self
            .entries
            .iter()
            .filter(|e| {
                e.status == EntryStatus::Present
                    && PreviewKind::classify(&e.rel_path, e.kind == EntryKind::Dir)
                        == PreviewKind::Image
                    && !self.thumb_paths.contains_key(&e.id)
                    && !self.pending_thumbs.contains(&e.id)
            })
            .take(64)
            .map(|e| {
                let abs = taggy_core::path::join_rel_path(&root, &e.rel_path);
                let key = format!(
                    "{}_{}_{}",
                    e.id,
                    e.size.unwrap_or(0),
                    e.mtime_ms.unwrap_or(0)
                );
                (e.id, abs, key)
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        for (eid, _, _) in &jobs {
            self.pending_thumbs.insert(*eid);
        }
        cx.spawn(async move |this, cx| {
            let results = cx
                .background_executor()
                .spawn(async move {
                    let mut out = Vec::with_capacity(jobs.len());
                    for (eid, abs, key) in jobs {
                        let thumb = ensure_thumbnail(&root, &abs, &key);
                        out.push((eid, thumb));
                    }
                    out
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                let mut changed = false;
                for (eid, thumb) in results {
                    app.pending_thumbs.remove(&eid);
                    if let Some(p) = thumb {
                        app.thumb_paths.insert(eid, p);
                        changed = true;
                    }
                }
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn focused_entry(&self) -> Option<&EntryRecord> {
        self.focused_index.and_then(|i| self.entries.get(i))
    }

    pub fn selected_or_focused_ids(&self) -> Vec<EntryId> {
        if !self.selected_ids.is_empty() {
            self.entries
                .iter()
                .filter(|e| self.selected_ids.contains(&e.id))
                .map(|e| e.id)
                .collect()
        } else if let Some(e) = self.focused_entry() {
            vec![e.id]
        } else {
            Vec::new()
        }
    }

    pub fn open_selected_entry(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let Some(entry) = self.focused_entry().cloned() else {
            return;
        };
        if entry.status == EntryStatus::Missing {
            self.status_flash = Some("missing".into());
            cx.notify();
            return;
        }
        if entry.kind == EntryKind::Dir {
            self.active_dir = Some(entry.rel_path);
            self.refresh_entries_cx(cx);
            cx.notify();
            return;
        }
        let abs = taggy_core::path::join_rel_path(ws.root(), &entry.rel_path);
        if let Err(err) = open::that(&abs) {
            self.status_flash = Some(err.to_string());
            cx.notify();
        }
    }

    pub fn trash_selected_entries(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let targets: Vec<EntryRecord> = self
            .entries
            .iter()
            .filter(|e| self.selected_ids.contains(&e.id))
            .cloned()
            .collect();
        if targets.is_empty() {
            return;
        }
        let mut trashed = 0;
        for entry in targets {
            if entry.status == EntryStatus::Missing {
                let _ = ws.purge_missing(entry.id);
                trashed += 1;
                continue;
            }
            let abs = taggy_core::path::join_rel_path(ws.root(), &entry.rel_path);
            if trash::delete(&abs).is_ok() {
                trashed += 1;
            }
        }
        if trashed > 0 {
            self.reconcile_now(cx);
        }
    }

    pub fn copy_selected_paths(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let paths: Vec<PathBuf> = self
            .entries
            .iter()
            .filter(|e| self.selected_ids.contains(&e.id) && e.status == EntryStatus::Present)
            .map(|e| taggy_core::path::join_rel_path(ws.root(), &e.rel_path))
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
        let target_ids = self.selected_or_focused_ids();
        let Some(ws) = &mut self.workspace else {
            return;
        };
        match ws.ensure_tag_path(path) {
            Ok(tid) => {
                for eid in target_ids {
                    let _ = ws.tag_entry(eid, tid);
                }
                self.refresh_all(cx);
                self.status_flash = Some(format!("+{path}"));
            }
            Err(err) => {
                self.status_flash = Some(err.to_string());
            }
        }
        cx.notify();
    }

    pub fn tag_entries_with(&mut self, entry_ids: &[EntryId], tag_id: TagId, cx: &mut Context<Self>) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        for &eid in entry_ids {
            let _ = ws.tag_entry(eid, tag_id);
        }
        self.refresh_all(cx);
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

    pub fn open_modal(&mut self, kind: ModalKind, initial: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.modal = kind;
        self.modal_cursor = 0;
        let val = initial.to_string();
        self.modal_input.update(cx, |s, cx| {
            s.set_value(val, window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    pub fn close_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.modal = ModalKind::None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub fn submit_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.modal_input.read(cx).value().to_string();
        let trimmed = text.trim().to_string();
        let kind = self.modal.clone();

        match kind {
            ModalKind::None => (),
            ModalKind::QuickTag => {
                if !trimmed.is_empty() {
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
                    let item = item.clone();
                    self.close_modal(window, cx);
                    match item {
                        QuickJumpItem::Entry(idx, eid) => {
                            self.selected_ids.clear();
                            self.selected_ids.insert(eid);
                            self.focused_index = Some(idx);
                            self.list_scroll
                                .scroll_to_item(idx, gpui_kit::ScrollStrategy::Center);
                        }
                        QuickJumpItem::Tag(tid) => {
                            self.set_tag_filter(tid, false, false, cx);
                        }
                    }
                    cx.notify();
                } else {
                    self.close_modal(window, cx);
                }
            }
            ModalKind::RenameEntry(eid) => {
                if !trimmed.is_empty()
                    && let Some(ws) = &mut self.workspace
                {
                    match ws.rename_entry(eid, &trimmed) {
                        Ok(_) => self.refresh_all(cx),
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
                            Ok(_) => self.refresh_all(cx),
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
                        Ok(()) => self.refresh_all(cx),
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
        for (idx, e) in self.entries.iter().enumerate() {
            if f.is_empty() || e.rel_path.to_lowercase().contains(&f) {
                out.push(QuickJumpItem::Entry(idx, e.id));
                if out.len() >= 18 {
                    break;
                }
            }
        }
        for row in &self.tag_rows {
            if f.is_empty() || row.full_path.to_lowercase().contains(&f) {
                out.push(QuickJumpItem::Tag(row.tag_id));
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
            CommandId::Reconcile => self.reconcile_now(cx),
            CommandId::ReplayOplogs => {
                if let Some(ws) = &mut self.workspace {
                    let _ = ws.replay_oplogs();
                    self.refresh_all(cx);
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
                if let Some(e) = self.focused_entry().filter(|e| e.status == EntryStatus::Missing) {
                    let id = e.id;
                    let rel = e.rel_path.clone();
                    self.open_modal(ModalKind::RelinkEntry(id), &rel, window, cx);
                }
            }
            CommandId::PurgeMissing => {
                if let Some(e) = self.focused_entry().filter(|e| e.status == EntryStatus::Missing) {
                    let id = e.id;
                    if let Some(ws) = &mut self.workspace {
                        let _ = ws.purge_missing(id);
                        self.refresh_all(cx);
                        cx.notify();
                    }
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

impl TaggyApp {
    pub fn refresh_entries_cx(&mut self, cx: &App) {
        let Some(ws) = &self.workspace else {
            self.entries.clear();
            return;
        };
        let search_text = self.search_input.read(cx).value().to_string();
        let mut spec = if search_text.trim().is_empty() {
            QuerySpec::all()
        } else {
            ws.parse_query(&search_text).unwrap_or_default()
        };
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
        self.entries = ws.query(&spec).unwrap_or_default();
        let present_ids: HashSet<EntryId> = self.entries.iter().map(|e| e.id).collect();
        self.selected_ids.retain(|id| present_ids.contains(id));
        if self.entries.is_empty() {
            self.focused_index = None;
        } else if let Some(idx) = self.focused_index
            && idx >= self.entries.len()
        {
            self.focused_index = Some(self.entries.len() - 1);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandId {
    OpenWorkspace,
    InitWorkspace,
    NewFolder,
    NewTag,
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

#[derive(Debug, Clone)]
pub enum QuickJumpItem {
    Entry(usize, EntryId),
    Tag(TagId),
}
