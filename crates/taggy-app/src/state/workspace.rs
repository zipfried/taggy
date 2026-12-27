use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::{Context, PathPromptOptions};
use taggy_core::{
    EntryId, EntryKind, ScannedItem, TaggyError, VerifyReport, WatchEvent, Workspace,
    WorkspaceWatcher, compute_entry_fingerprints,
    path::join_rel_path,
    plan_reconcile_missing, plan_verify_managed, scan_workspace_parallel_with_controls,
    workspace_fs::{is_workspace_root, thumbs_dir},
};

use super::{TaggyApp, WATCHER_RESCAN_COOLDOWN, format_workspace_error};
use crate::app_config::WorkspaceUiState;
use crate::model::{FlashSeverity, ModalKind};
use crate::preview::{
    DEFAULT_THUMBS_MAX_BYTES, DEFAULT_THUMBS_MAX_FILES, evict_thumbs_cache_if_needed,
};
use crate::state_index::compute_fs_patches;

impl TaggyApp {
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
        self.scan_progress = Arc::new(AtomicUsize::new(0));
        self.index_ready = false;
        self.all_files_count = 0;
        self.untagged_count = 0;
        self.restored_ui_state = false;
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
        self.dismiss_settings();
        self.settings_probe_epoch = self.settings_probe_epoch.wrapping_add(1);
        self.zoom_dragging = false;
        self.thumb_cache_usage = None;
        self.clearing_thumbs_cache = false;
        self.filter_chips.clear();
        self.special_terms.clear();
        self.display_tag_names.clear();
        self.tag_library_order.clear();
        self.tag_colors.clear();
        self.recent_tags.clear();
        self.tag_aliases.clear();
        self.saved_views.clear();
        self.active_saved_view = None;
        self.search_has_text = false;
        self.active_dir = None;
        self.nav_back.clear();
        self.nav_forward.clear();
        self.marquee = None;
        self.quick_tag_dir_target = None;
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

    pub(super) fn spawn_thumbs_eviction(&self, root: PathBuf, cx: &mut Context<Self>) {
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
        mut ws: Workspace,
        verify: VerifyReport,
        media_meta_cache: taggy_core::MediaMetaCache,
        cx: &mut Context<Self>,
    ) {
        let root = ws.root().to_path_buf();
        if let Err(err) = ws.set_max_recent_tags(self.recent_tags_limit) {
            crate::logging::warn(format!("failed to apply recent tags limit: {err}"));
        }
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

        let ui_state_path = WorkspaceUiState::path_for(&root);
        let restored = if self.runtime.persist_user_config && ui_state_path.exists() {
            let st = WorkspaceUiState::load_from(&ui_state_path);
            self.apply_workspace_ui_state(st);
            self.restored_ui_state = true;
            self.expanded_dirs.iter().cloned().collect::<Vec<_>>()
        } else {
            Vec::new()
        };

        self.reload_root_dirs(cx);
        for d in restored {
            self.spawn_load_dir_children(d, cx);
        }
        self.refresh_all(cx);
        if !self.restored_ui_state {
            for t in &self.tags {
                if t.parent_id.is_none() && !t.is_divider {
                    self.expanded_tags.insert(t.id);
                }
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
            Ok(mut ws) => {
                if let Err(err) = ws.set_max_recent_tags(self.recent_tags_limit) {
                    crate::logging::warn(format!("failed to apply recent tags limit: {err}"));
                }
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

    pub(super) fn start_watcher(&mut self, cx: &mut Context<Self>) {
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
                        if app.index_ready {
                            app.recompute_smart_counts();
                        }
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
        let progress = Arc::new(AtomicUsize::new(0));
        let progress_bg = progress.clone();
        self.scan_progress = progress;
        self.scan_epoch += 1;
        let epoch = self.scan_epoch;
        let open_epoch = self.open_epoch;
        self.scanning = true;

        // Lightweight statusbar refresh ticker (~120ms) while scanning is active.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let keep_going = this
                    .update(cx, |app, cx| {
                        if app.open_epoch != open_epoch || app.scan_epoch != epoch || !app.scanning
                        {
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();

        let cancel = self.scan_cancel.clone();
        let cancel_check = cancel.clone();
        let root = ws.root().to_path_buf();
        let cfg = ws.config().clone();
        cx.spawn(async move |this, cx| {
            let (scanned, pos, live_paths) = cx
                .background_executor()
                .spawn(async move {
                    let scanned = scan_workspace_parallel_with_controls(
                        &root,
                        &cfg,
                        Some(&progress_bg),
                        Some(&cancel),
                    )
                    .unwrap_or_default();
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
                app.index_ready = true;
                app.recompute_smart_counts();

                if !cancel_check.load(Ordering::Relaxed)
                    && app.open_epoch == open_epoch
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
