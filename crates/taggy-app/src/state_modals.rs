use std::collections::HashSet;
use std::path::PathBuf;

use gpui_kit::{App, Context, PathPromptOptions, Window};
use taggy_core::{DeleteTagMode, EntryId, EntryKind, EntryStatus, Term, path::normalize_rel_path};

use crate::model::{ConfirmAction, FlashSeverity, ItemKey, ModalKind, ViewMode};
use crate::state::TaggyApp;

fn modal_placeholder(kind: &ModalKind) -> &'static str {
    match kind {
        ModalKind::QuickTag => "tag or parent/child, another…",
        ModalKind::CommandPalette => "Filter commands…",
        ModalKind::QuickJump => "Search files, folders, or #tags…",
        ModalKind::SwitchWorkspace => "Filter recent workspaces…",
        ModalKind::NewFolder => "Folder name…",
        ModalKind::NewTag(_) => "Tag name…",
        ModalKind::RenameTag(_) => "New name…",
        ModalKind::RecolorTag(_) => "#rrggbb",
        ModalKind::MergeTag(_) => "Filter target tag…",
        ModalKind::RelinkEntry(_) => "Relative path inside workspace…",
        ModalKind::RenamePath(_) => "New file or folder name…",
        ModalKind::Confirm { .. } | ModalKind::None => "",
    }
}

impl TaggyApp {
    pub fn filtered_recent_workspaces(&self, filter: &str) -> Vec<PathBuf> {
        let lower = filter.trim().to_lowercase();
        self.recent
            .recent
            .iter()
            .filter(|p| lower.is_empty() || p.display().to_string().to_lowercase().contains(&lower))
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
        let placeholder = modal_placeholder(&kind);
        self.modal = kind;
        self.context_menu = None;
        self.modal_cursor = 0;
        self.modal_scroll
            .set_offset(gpui_kit::point(gpui_kit::px(0.0), gpui_kit::px(0.0)));
        let val = initial.to_string();
        self.modal_input.update(cx, |s, cx| {
            s.set_placeholder(placeholder, window, cx);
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
        let mut out: Vec<(bool, Option<i64>, String)> = self
            .tag_paths
            .iter()
            .filter_map(|(tid, fp)| {
                let fp_lower = fp.to_lowercase();
                if !lower.is_empty() && !fp_lower.contains(&lower) {
                    return None;
                }
                let is_exact = !lower.is_empty() && fp_lower == lower;
                let recent_ts = self.recent_tags.get(tid).copied();
                Some((is_exact, recent_ts, fp.clone()))
            })
            .collect();
        out.sort_by(|(a_exact, a_ts, a_path), (b_exact, b_ts, b_path)| {
            b_exact
                .cmp(a_exact)
                .then_with(|| match (a_ts, b_ts) {
                    (Some(at), Some(bt)) => bt.cmp(at),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                })
                .then_with(|| a_path.to_lowercase().cmp(&b_path.to_lowercase()))
        });
        out.truncate(12);
        let exact =
            !lower.is_empty() && self.tag_paths.values().any(|fp| fp.to_lowercase() == lower);
        let mut candidates: Vec<QuickTagCandidate> = out
            .into_iter()
            .map(|(_, ts, path)| QuickTagCandidate::Existing {
                path,
                recent: ts.is_some(),
            })
            .collect();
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
                    self.set_selection_anchor(Some(idx));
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
                            self.index.rename(&old_rel, &new_rel);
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
                                self.index.add(new_rel, EntryKind::Dir, None);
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

    pub fn request_delete_tag_subtree(
        &mut self,
        tag_id: taggy_core::TagId,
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

    fn count_tag_descendants(&self, root_id: taggy_core::TagId) -> usize {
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

    pub fn merge_tag(
        &mut self,
        source_id: taggy_core::TagId,
        target_id: taggy_core::TagId,
        cx: &mut Context<Self>,
    ) {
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
                self.set_undoable_flash(FlashSeverity::Info, format!("merged → {target_label}"), cx);
            }
            Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
        }
        cx.notify();
    }

    fn is_tag_or_descendant(
        &self,
        candidate_id: taggy_core::TagId,
        ancestor_id: taggy_core::TagId,
    ) -> bool {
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

    pub fn merge_candidates(
        &self,
        source_id: taggy_core::TagId,
        raw: &str,
    ) -> Vec<(taggy_core::TagId, String)> {
        let lower = raw.trim().to_lowercase();
        let mut out: Vec<(taggy_core::TagId, String)> = self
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
            CommandId::Undo => self
                .workspace
                .as_ref()
                .is_some_and(taggy_core::Workspace::can_undo),
            CommandId::Redo => self
                .workspace
                .as_ref()
                .is_some_and(taggy_core::Workspace::can_redo),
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

        #[cfg(test)]
        let path_slice: &[taggy_core::ScannedItem] = if !self.path_index.is_empty() {
            &self.path_index
        } else {
            self.index.items()
        };
        #[cfg(not(test))]
        let path_slice: &[taggy_core::ScannedItem] = self.index.items();

        if !path_slice.is_empty() {
            for s in path_slice {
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
            CommandId::Undo => self.undo_action(cx),
            CommandId::Redo => self.redo_action(cx),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandId {
    OpenWorkspace,
    SwitchWorkspace,
    InitWorkspace,
    Undo,
    Redo,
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
        label: "Switch Recent Workspace…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::OpenWorkspace,
        label: "Open Folder as Workspace…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::InitWorkspace,
        label: "Init .taggy",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::Undo,
        label: "Undo",
        shortcut: Some("⌘Z"),
    },
    CommandItem {
        id: CommandId::Redo,
        label: "Redo",
        shortcut: Some("⌘⇧Z"),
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
        label: "Relink Missing…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::PurgeMissing,
        label: "Purge Missing…",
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
        label: "Switch Recent Workspace…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::OpenWorkspace,
        label: "Open Folder as Workspace…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::InitWorkspace,
        label: "Init .taggy",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::Undo,
        label: "Undo",
        shortcut: Some("Ctrl+Z"),
    },
    CommandItem {
        id: CommandId::Redo,
        label: "Redo",
        shortcut: Some("Ctrl+Shift+Z"),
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
        label: "Relink Missing…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::PurgeMissing,
        label: "Purge Missing…",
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
    Existing { path: String, recent: bool },
    CreateNew(String),
}

impl QuickTagCandidate {
    pub fn text(&self) -> &str {
        match self {
            QuickTagCandidate::Existing { path, .. } | QuickTagCandidate::CreateNew(path) => path,
        }
    }
}

#[derive(Debug, Clone)]
pub enum QuickJumpItem {
    Path { rel_path: String, is_dir: bool },
    Tag(taggy_core::TagId),
}
