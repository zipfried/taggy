use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::{Context, Pixels, Point, point, px};
use taggy_core::{BrowseItem, EntryKind, EntryStatus, compute_quick_hash, path::join_rel_path};

use super::cache::{LruCache, LruSet};
use super::{
    LIGHTBOX_ZOOM_MAX, LIGHTBOX_ZOOM_MIN, LightboxPanDrag, LightboxZoom, MAX_FAILED_THUMBS,
    MAX_QUEUED_THUMBS, MAX_THUMB_CACHE, PREVIEW_DEBOUNCE, ResizeSide, TaggyApp,
};
use crate::preview::{
    PreviewData, PreviewKind, ThumbEvictionCounter, ensure_thumbnail, ensure_video_thumbnail,
    fnv1a_64, load_lightbox_image_in_workspace, load_preview_in_workspace,
};
pub(super) struct ThumbJob {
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

pub(super) fn default_max_thumb_workers() -> usize {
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
    pub(super) in_flight_thumbs: HashSet<String>,
    pub(super) thumb_queue: Vec<ThumbJob>,
    pub(crate) active_thumb_workers: usize,
    pub(crate) max_thumb_workers: usize,
    pub failed_thumbs: LruSet<String>,
    pub(crate) thumb_eviction_counter: ThumbEvictionCounter,
    pub(super) thumb_cancel: Arc<AtomicBool>,
    pub(super) thumb_epoch: usize,
    pub(super) preview_epoch: usize,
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

/// Returns true if an entry is previewable in the lightbox (`Image`, `Video`, or `Text`).
pub(crate) fn is_lightbox_steppable(item: &BrowseItem) -> bool {
    if item.status == EntryStatus::Missing || item.kind == EntryKind::Dir {
        return false;
    }
    matches!(
        PreviewKind::classify(&item.rel_path, false),
        PreviewKind::Image | PreviewKind::Video | PreviewKind::Text
    )
}

/// Computes the next clamped lightbox zoom scale after multiplying by `factor`,
/// snapping softly onto `1.0` and `1.5` presets when very close.
pub(crate) fn next_lightbox_scale(current: LightboxZoom, factor: f32) -> f32 {
    let base = current.scale().unwrap_or(1.0);
    let raw = (base * factor).clamp(LIGHTBOX_ZOOM_MIN, LIGHTBOX_ZOOM_MAX);
    if (raw - 1.0).abs() < 0.015 {
        1.0
    } else if (raw - 1.5).abs() < 0.015 {
        1.5
    } else {
        raw
    }
}

/// Converts a vertical scroll-wheel delta (positive = wheel up) into a zoom multiplier.
pub(crate) fn lightbox_wheel_zoom_factor(dy: f32) -> f32 {
    1.18_f32.powf((dy / 30.0).clamp(-3.0, 3.0))
}

impl TaggyApp {
    pub fn open_lightbox(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.focused_item().cloned() else {
            return;
        };
        if item.status == EntryStatus::Missing {
            return;
        }
        self.lightbox.open = true;
        self.lightbox.zoom = LightboxZoom::Fit;
        self.lightbox.pan_drag = None;
        self.lightbox.scroll.set_offset(point(px(0.0), px(0.0)));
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
            self.lightbox.pan_drag = None;
            self.lightbox.epoch += 1;
            self.lightbox.loading = false;
            cx.notify();
        }
    }

    pub fn set_lightbox_zoom(&mut self, zoom: LightboxZoom, cx: &mut Context<Self>) {
        self.lightbox.pan_drag = None;
        self.lightbox.zoom = match zoom {
            LightboxZoom::Fit => {
                self.lightbox.scroll.set_offset(point(px(0.0), px(0.0)));
                LightboxZoom::Fit
            }
            LightboxZoom::Scale(s) => {
                LightboxZoom::Scale(s.clamp(LIGHTBOX_ZOOM_MIN, LIGHTBOX_ZOOM_MAX))
            }
        };
        cx.notify();
    }

    pub fn zoom_lightbox_by(&mut self, factor: f32, cx: &mut Context<Self>) {
        if !self.lightbox.open || !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let next = next_lightbox_scale(self.lightbox.zoom, factor);
        self.lightbox.zoom = LightboxZoom::Scale(next);
        cx.notify();
    }

    pub fn start_lightbox_pan(&mut self, pos: Point<Pixels>) {
        if !self.lightbox.open || !matches!(self.lightbox.zoom, LightboxZoom::Scale(_)) {
            return;
        }
        self.lightbox.pan_drag = Some(LightboxPanDrag {
            start_mouse: pos,
            start_offset: self.lightbox.scroll.offset(),
        });
    }

    pub fn update_lightbox_pan(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(drag) = self.lightbox.pan_drag else {
            return;
        };
        if !self.lightbox.open || !matches!(self.lightbox.zoom, LightboxZoom::Scale(_)) {
            self.lightbox.pan_drag = None;
            return;
        }
        let dx = pos.x - drag.start_mouse.x;
        let dy = pos.y - drag.start_mouse.y;
        let max_off = self.lightbox.scroll.max_offset();
        let next_x = (drag.start_offset.x + dx).clamp(-max_off.x, px(0.0));
        let next_y = (drag.start_offset.y + dy).clamp(-max_off.y, px(0.0));
        self.lightbox.scroll.set_offset(point(next_x, next_y));
        cx.notify();
    }

    pub(crate) fn sync_lightbox_to_item(&mut self, item: &BrowseItem, cx: &mut Context<Self>) {
        self.lightbox.rel_path = Some(item.rel_path.clone());
        self.lightbox.image_path = None;
        self.lightbox.dimensions = None;
        self.lightbox.zoom = LightboxZoom::Fit;
        self.lightbox.pan_drag = None;
        self.lightbox.scroll.set_offset(point(px(0.0), px(0.0)));
        self.load_lightbox_asset(item, cx);
    }

    pub fn finish_lightbox_pan(&mut self) {
        self.lightbox.pan_drag = None;
    }

    pub(crate) fn find_lightbox_neighbor(&self, from_idx: usize, delta: isize) -> Option<usize> {
        if self.items.is_empty() || delta == 0 {
            return None;
        }
        let step = delta.signum();
        let mut idx = from_idx as isize;
        let max = self.items.len().saturating_sub(1) as isize;
        loop {
            idx += step;
            if idx < 0 || idx > max {
                return None;
            }
            let cand = idx as usize;
            if is_lightbox_steppable(&self.items[cand]) {
                return Some(cand);
            }
        }
    }

    pub fn step_lightbox(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.lightbox.open || self.items.is_empty() || delta == 0 {
            return;
        }
        let cur = self.focused_index.unwrap_or(0);
        let Some(next) = self.find_lightbox_neighbor(cur, delta) else {
            return;
        };
        self.select_row(next, false, false, cx);
        if let Some(item) = self.items.get(next).cloned() {
            self.lightbox.rel_path = Some(item.rel_path.clone());
            self.lightbox.image_path = None;
            self.lightbox.dimensions = None;
            self.lightbox.zoom = LightboxZoom::Fit;
            self.lightbox.pan_drag = None;
            self.lightbox.scroll.set_offset(point(px(0.0), px(0.0)));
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
}
