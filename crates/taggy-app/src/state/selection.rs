use std::collections::HashSet;

use gpui_kit::{App, Context, Pixels, Point, Window};
use taggy_core::{BrowseItem, EntryId, EntryKind, EntryStatus};

use super::{MARQUEE_DRAG_THRESHOLD, MarqueeState, TaggyApp};
use crate::model::{ActivePopover, ItemKey, ModalKind, ViewMode};
use crate::theme::{GRID_GAP, ROW_H};
use crate::views::file_list::grid_card_metrics;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarqueeRect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl MarqueeRect {
    pub fn from_points(a: (f32, f32), b: (f32, f32)) -> Self {
        Self {
            left: a.0.min(b.0),
            top: a.1.min(b.1),
            right: a.0.max(b.0),
            bottom: a.1.max(b.1),
        }
    }

    pub fn intersects(self, left: f32, top: f32, right: f32, bottom: f32) -> bool {
        self.left < right && self.right > left && self.top < bottom && self.bottom > top
    }
}

/// Returns indices of list rows whose vertical bounds intersect `rect`
/// (coordinates relative to the list canvas origin).
pub fn marquee_intersecting_list(
    rect: MarqueeRect,
    item_count: usize,
    row_h: f32,
    scroll_y: f32,
) -> Vec<usize> {
    if item_count == 0 || row_h <= 0.0 || rect.right <= rect.left || rect.bottom <= rect.top {
        return Vec::new();
    }
    let first_f = ((rect.top + scroll_y) / row_h).floor();
    let last_f = ((rect.bottom + scroll_y) / row_h).floor();
    if last_f < 0.0 || first_f >= item_count as f32 {
        return Vec::new();
    }
    let start = first_f.max(0.0) as usize;
    let end = (last_f.max(0.0) as usize).min(item_count - 1);
    (start..=end)
        .filter(|&i| {
            let y0 = i as f32 * row_h - scroll_y;
            let y1 = y0 + row_h;
            rect.top < y1 && rect.bottom > y0
        })
        .collect()
}

/// Returns indices of grid cards whose bounds intersect `rect`
/// (coordinates relative to the grid canvas origin).
#[allow(clippy::too_many_arguments)]
pub fn marquee_intersecting_grid(
    rect: MarqueeRect,
    item_count: usize,
    cols: usize,
    inner_w: f32,
    card_h: f32,
    gap: f32,
    pad_x: f32,
    pad_top: f32,
    scroll_y: f32,
) -> Vec<usize> {
    let cols = cols.max(1);
    let row_h = card_h + gap;
    if item_count == 0
        || inner_w <= 0.0
        || card_h <= 0.0
        || rect.right <= rect.left
        || rect.bottom <= rect.top
    {
        return Vec::new();
    }
    let cell_w = ((inner_w - gap * (cols as f32 - 1.0)) / cols as f32).max(1.0);
    let row_count = item_count.div_ceil(cols);
    let first_row_f = ((rect.top - pad_top + scroll_y) / row_h).floor();
    let last_row_f = ((rect.bottom - pad_top + scroll_y) / row_h).floor();
    if last_row_f < 0.0 || first_row_f >= row_count as f32 {
        return Vec::new();
    }
    let start_row = first_row_f.max(0.0) as usize;
    let end_row = (last_row_f.max(0.0) as usize).min(row_count - 1);
    let mut hits = Vec::new();
    for row in start_row..=end_row {
        let y0 = pad_top + row as f32 * row_h - scroll_y;
        let y1 = y0 + card_h;
        if !(rect.top < y1 && rect.bottom > y0) {
            continue;
        }
        for col in 0..cols {
            let idx = row * cols + col;
            if idx >= item_count {
                break;
            }
            let x0 = pad_x + col as f32 * (cell_w + gap);
            let x1 = x0 + cell_w;
            if rect.intersects(x0, y0, x1, y1) {
                hits.push(idx);
            }
        }
    }
    hits
}

impl TaggyApp {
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

    pub(super) fn clamp_selection(&mut self) {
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

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.marquee = None;
        if self.selected_keys.is_empty() && self.focused_index.is_none() {
            return;
        }
        self.selected_keys.clear();
        self.focused_index = None;
        self.set_selection_anchor(None);
        self.refresh_preview(cx);
        cx.notify();
    }

    pub fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal != ModalKind::None {
            self.close_modal(window, cx);
        } else if self.inline_edit.is_some() {
            self.cancel_inline_edit(window, cx);
        } else if self.active_popover != ActivePopover::None {
            self.close_active_popover(window, cx);
        } else if self.settings_open {
            self.close_settings(window, cx);
        } else if self.lightbox.open {
            self.close_lightbox(cx);
        } else if self.context_menu.is_some() {
            self.close_context_menu(cx);
        } else if self.marquee.is_some() {
            self.cancel_marquee(cx);
        } else if !self.selected_keys.is_empty() {
            self.clear_selection(cx);
        } else {
            self.close_modal(window, cx);
        }
    }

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

    pub(super) fn scroll_to_item_index(&self, idx: usize, _cx: &App) {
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

    fn extend_by_step(&mut self, step: isize, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            return;
        }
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

    pub fn extend_vertical(&mut self, dir: isize, cx: &mut Context<Self>) {
        let step = match self.view_mode {
            ViewMode::List => dir,
            ViewMode::Grid => dir * self.grid_cols.max(1) as isize,
        };
        self.extend_by_step(step, cx);
    }

    pub fn extend_horizontal(&mut self, dir: isize, cx: &mut Context<Self>) {
        if self.view_mode == ViewMode::Grid {
            self.extend_by_step(dir, cx);
        }
    }

    pub fn start_marquee(&mut self, pos: Point<Pixels>, additive: bool, cx: &mut Context<Self>) {
        let base_selection = if additive {
            self.selected_keys.clone()
        } else {
            HashSet::new()
        };
        self.marquee = Some(MarqueeState {
            start: pos,
            cur: pos,
            active: false,
            additive,
            base_selection,
        });
        cx.notify();
    }

    pub fn update_marquee(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(ref mut m) = self.marquee else {
            return;
        };
        m.cur = pos;
        let dx = f32::from(m.cur.x) - f32::from(m.start.x);
        let dy = f32::from(m.cur.y) - f32::from(m.start.y);
        if !m.active {
            if (dx * dx + dy * dy).sqrt() <= MARQUEE_DRAG_THRESHOLD {
                return;
            }
            m.active = true;
        }
        let (start, cur, base) = (m.start, m.cur, m.base_selection.clone());
        let Some(bounds) = self.file_canvas_bounds.get() else {
            cx.notify();
            return;
        };
        let ox: f32 = bounds.origin.x.into();
        let oy: f32 = bounds.origin.y.into();
        let cw: f32 = bounds.size.width.into();
        let rect = MarqueeRect::from_points(
            (f32::from(start.x) - ox, f32::from(start.y) - oy),
            (f32::from(cur.x) - ox, f32::from(cur.y) - oy),
        );
        let hits = match self.view_mode {
            ViewMode::List => {
                let scroll_y =
                    (-f32::from(self.list_scroll.0.borrow().base_handle.offset().y)).max(0.0);
                marquee_intersecting_list(rect, self.items.len(), ROW_H, scroll_y)
            }
            ViewMode::Grid => {
                let scroll_y =
                    (-f32::from(self.grid_scroll.0.borrow().base_handle.offset().y)).max(0.0);
                let (_, card_h, _) = grid_card_metrics(self.grid_cell_w);
                let inner_w = (cw - 2.0 * GRID_GAP).max(0.0);
                marquee_intersecting_grid(
                    rect,
                    self.items.len(),
                    self.grid_cols,
                    inner_w,
                    card_h,
                    GRID_GAP,
                    GRID_GAP,
                    GRID_GAP,
                    scroll_y,
                )
            }
        };
        self.selected_keys = base;
        for &idx in &hits {
            if let Some(item) = self.items.get(idx) {
                self.selected_keys.insert(ItemKey::from_browse(item));
            }
        }
        if let Some(&last) = hits.last() {
            self.focused_index = Some(last);
            if self.selection_anchor.is_none() {
                self.set_selection_anchor(Some(hits[0]));
            }
        } else if self.selected_keys.is_empty() {
            self.focused_index = None;
            self.set_selection_anchor(None);
        }
        cx.notify();
    }

    pub fn finish_marquee(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.marquee.take() else {
            return;
        };
        if !m.active {
            if !m.additive {
                self.clear_selection(cx);
            }
            return;
        }
        self.refresh_preview(cx);
        cx.notify();
    }

    pub fn cancel_marquee(&mut self, cx: &mut Context<Self>) {
        if self.marquee.take().is_some() {
            cx.notify();
        }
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
                    self.set_active_dir(Some(item.rel_path), cx);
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
}
