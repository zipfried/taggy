use std::collections::{HashMap, HashSet};

use gpui_kit::{Context, Pixels, Window};
use taggy_core::{BrowseItem, DeleteTagMode, EntryId, EntryKind, EntryStatus, TagId, TagRecord};

use super::TaggyApp;
use crate::model::{
    ActivePopover, ContextMenuState, ContextMenuTarget, FlashSeverity, InlineEditState, ModalKind,
    SidebarMode, SidebarTagRow, ViewMode,
};

impl TaggyApp {
    pub fn open_quick_tag_for_dir(
        &mut self,
        rel_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_modal(ModalKind::QuickTag, "", window, cx);
        self.quick_tag_dir_target = Some(rel_path);
        cx.notify();
    }

    fn quick_tag_dir_browse_item(&self, rel_path: &str) -> BrowseItem {
        let entry_id = self
            .workspace
            .as_ref()
            .and_then(|ws| ws.state().present_path_to_entry.get(rel_path).copied());
        let explicit_tags = entry_id
            .zip(self.workspace.as_ref())
            .map(|(eid, ws)| ws.entry_explicit_tags(eid))
            .unwrap_or_default();
        BrowseItem {
            entry_id,
            rel_path: rel_path.to_string(),
            kind: EntryKind::Dir,
            status: EntryStatus::Present,
            size: None,
            mtime_ms: None,
            explicit_tags,
        }
    }

    pub fn quick_tag_targets(&self) -> Vec<(Option<EntryId>, String, EntryKind)> {
        if let Some(rel) = self.quick_tag_dir_target.as_deref() {
            let entry_id = self
                .workspace
                .as_ref()
                .and_then(|ws| ws.state().present_path_to_entry.get(rel).copied());
            return vec![(entry_id, rel.to_string(), EntryKind::Dir)];
        }
        self.selected_or_focused_targets()
    }

    fn quick_tag_browse_items(&self) -> Vec<BrowseItem> {
        if let Some(rel) = self.quick_tag_dir_target.as_deref() {
            return vec![self.quick_tag_dir_browse_item(rel)];
        }
        self.selected_or_focused_browse_items()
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
        self.dismiss_settings();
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
                if let Some(dir_idx) = self.dir_rows.iter().position(|r| &r.rel_path == rel) {
                    self.dir_scroll
                        .scroll_to_item(dir_idx, gpui_kit::ScrollStrategy::Nearest);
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
                            if let Some(cur) = self.active_dir.clone() {
                                if cur == old_rel {
                                    self.active_dir = Some(new_rel.clone());
                                } else if let Some(rest) = cur.strip_prefix(&old_prefix) {
                                    self.active_dir = Some(format!("{new_rel}/{rest}"));
                                }
                            }
                            let updated_expanded: HashSet<String> = self
                                .expanded_dirs
                                .drain()
                                .map(|d| {
                                    if d == old_rel {
                                        new_rel.clone()
                                    } else if let Some(rest) = d.strip_prefix(&old_prefix) {
                                        format!("{new_rel}/{rest}")
                                    } else {
                                        d
                                    }
                                })
                                .collect();
                            self.expanded_dirs = updated_expanded;
                            self.save_workspace_ui_state();
                            self.rebase_nav_history_on_rename(&old_rel, &new_rel);
                            self.reload_dir_parent_children(&old_rel, cx);
                            if self
                                .preview
                                .rel_path
                                .as_deref()
                                .is_some_and(|p| p == old_rel || p.starts_with(&old_prefix))
                            {
                                self.preview.rel_path = None;
                            }
                            self.reload_root_dirs(cx);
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
        let targets = self.quick_tag_targets();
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
        let targets = self.quick_tag_browse_items();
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
        let targets = self.quick_tag_targets();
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
            .quick_tag_browse_items()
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
            .quick_tag_browse_items()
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
                if self.collapsed_dividers.remove(&tag_id) {
                    self.save_workspace_ui_state();
                }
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
