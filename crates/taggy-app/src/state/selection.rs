use std::collections::HashSet;

use gpui_kit::{App, Context};
use taggy_core::{BrowseItem, EntryId, EntryKind, EntryStatus};

use super::TaggyApp;
use crate::model::{ItemKey, ViewMode};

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
