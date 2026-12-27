use std::collections::HashSet;
use std::path::PathBuf;

use gpui_kit::{App, Context, PathPromptOptions, Window};
use taggy_core::{DeleteTagMode, EntryId, EntryKind, EntryStatus, Term, path::normalize_rel_path};

use crate::i18n::{Locale, t};
use crate::model::{
    ConfirmAction, FlashSeverity, InlineEditState, ItemKey, LauncherMode, ModalKind, SidebarMode,
    ViewMode,
};
use crate::state::TaggyApp;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelinkCandidate {
    pub rel_path: String,
    pub size: Option<u64>,
    pub exact_size: bool,
    pub same_name: bool,
}

fn name_tokens(stem: &str) -> HashSet<String> {
    stem.split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() >= 2)
        .map(str::to_lowercase)
        .collect()
}

fn split_stem_ext(name_lower: &str, is_file: bool) -> (&str, Option<&str>) {
    if is_file
        && let Some((s, e)) = name_lower.rsplit_once('.')
        && !s.is_empty()
        && !e.is_empty()
    {
        (s, Some(e))
    } else {
        (name_lower, None)
    }
}

pub(crate) fn modal_placeholder(kind: &ModalKind, loc: Locale) -> &'static str {
    match kind {
        ModalKind::QuickTag => t(
            loc,
            "tag or parent/child, another…",
            "输入标签或 父/子标签，多个用逗号分隔…",
        ),
        ModalKind::Launcher(LauncherMode::Commands) => t(
            loc,
            "Commands… (@ jump, > workspaces)",
            "搜索命令…（@ 跳转，> 工作区）",
        ),
        ModalKind::Launcher(LauncherMode::QuickJump) => t(
            loc,
            "Search files, folders, or #tags…",
            "搜索文件、文件夹或 #标签…",
        ),
        ModalKind::Launcher(LauncherMode::Workspaces) => {
            t(loc, "Filter recent workspaces…", "筛选最近工作区…")
        }
        ModalKind::MergeTag(_) => t(loc, "Filter target tag…", "筛选目标标签…"),
        ModalKind::RelinkEntry(_) => t(
            loc,
            "Relative path inside workspace…",
            "工作区内的相对路径…",
        ),
        ModalKind::SaveView => t(loc, "Saved view name…", "保存的视图名称…"),
        ModalKind::RenameSavedView(_) => t(loc, "New view name…", "新视图名称…"),
        ModalKind::EditTagAliases(_) => t(loc, "Comma-separated aliases…", "逗号分隔的别名…"),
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
        self.open_modal(
            ModalKind::Launcher(LauncherMode::Workspaces),
            "",
            window,
            cx,
        );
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
        let placeholder = modal_placeholder(&kind, self.locale());
        self.modal = kind;
        self.context_menu = None;
        self.quick_tag_dir_target = None;
        self.modal_cursor = 0;
        self.modal_scroll
            .set_offset(gpui_kit::point(gpui_kit::px(0.0), gpui_kit::px(0.0)));
        let is_confirm = matches!(self.modal, ModalKind::Confirm { .. });
        let relink_id = match self.modal {
            ModalKind::RelinkEntry(eid) => Some(eid),
            _ => None,
        };
        let val = initial.to_string();
        self.modal_input.update(cx, |s, cx| {
            s.set_placeholder(placeholder, window, cx);
            s.set_value(val, window, cx);
            if !is_confirm {
                s.focus(window, cx);
            }
        });
        if is_confirm {
            self.modal_focus_handle.focus(window, cx);
        }
        if let Some(eid) = relink_id {
            self.warm_relink_candidate_sizes(eid, cx);
        }
        cx.notify();
    }

    pub fn close_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() && self.modal == ModalKind::None {
            cx.notify();
            return;
        }
        self.modal = ModalKind::None;
        self.quick_tag_dir_target = None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub fn quick_tag_candidates(&self, raw: &str) -> Vec<QuickTagCandidate> {
        let segment = raw.rsplit_once(',').map(|(_, s)| s).unwrap_or(raw);
        let trimmed = segment.trim();
        let lower = trimmed.to_lowercase();
        let mut out: Vec<(bool, Option<i64>, String)> =
            self.tag_paths
                .iter()
                .filter_map(|(tid, fp)| {
                    let fp_lower = fp.to_lowercase();
                    let matches_path = lower.is_empty() || fp_lower.contains(&lower);
                    let matches_alias = !lower.is_empty()
                        && self.tag_aliases.get(tid).is_some_and(|list| {
                            list.iter().any(|a| a.to_lowercase().contains(&lower))
                        });
                    if !matches_path && !matches_alias {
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
        const MIN_QUICK_TAG_CANDIDATES: usize = 12;
        let priority_count = out
            .iter()
            .filter(|(is_exact, recent_ts, _)| *is_exact || recent_ts.is_some())
            .count();
        out.truncate(MIN_QUICK_TAG_CANDIDATES.max(priority_count));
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
            ModalKind::Launcher(LauncherMode::Commands) => {
                self.filtered_commands(query.trim()).len()
            }
            ModalKind::Launcher(LauncherMode::QuickJump) => {
                self.filtered_quick_jump(query.trim()).len()
            }
            ModalKind::Launcher(LauncherMode::Workspaces) => {
                self.filtered_recent_workspaces(query.trim()).len() + 1
            }
            ModalKind::MergeTag(source_id) => self.merge_candidates(*source_id, query.trim()).len(),
            ModalKind::RelinkEntry(entry_id) => {
                self.relink_candidates(*entry_id, query.trim()).len()
            }
            _ => 0,
        }
    }

    fn modal_list_metrics(&self, cx: &App) -> Option<(f32, f32, usize)> {
        match &self.modal {
            ModalKind::QuickTag => Some((26.0, 260.0, self.modal_cursor)),
            ModalKind::Launcher(LauncherMode::Commands) => Some((28.0, 300.0, self.modal_cursor)),
            ModalKind::Launcher(LauncherMode::QuickJump) => Some((26.0, 300.0, self.modal_cursor)),
            ModalKind::Launcher(LauncherMode::Workspaces) => {
                let query = self.modal_input.read(cx).value().to_string();
                let recents_len = self.filtered_recent_workspaces(query.trim()).len();
                if recents_len == 0 {
                    return None;
                }
                Some((38.0, 260.0, self.modal_cursor.min(recents_len - 1)))
            }
            ModalKind::MergeTag(_) => Some((26.0, 260.0, self.modal_cursor)),
            ModalKind::RelinkEntry(_) => Some((26.0, 140.0, self.modal_cursor)),
            _ => None,
        }
    }

    fn scroll_modal_cursor_into_view(&self, cx: &App) {
        let Some((row_h, default_max_h, idx)) = self.modal_list_metrics(cx) else {
            return;
        };
        // Account for an optional 9px hairline divider between recent and non-recent tags in QuickTag.
        let (dom_idx, divider_pad) = if self.modal == ModalKind::QuickTag {
            let query = self.modal_input.read(cx).value().to_string();
            let cands = self.quick_tag_candidates(&query);
            let mut saw_recent = false;
            let mut has_divider_before = false;
            for (i, cand) in cands.iter().enumerate() {
                let (is_recent, is_create) = match cand {
                    QuickTagCandidate::Existing { recent, .. } => (*recent, false),
                    QuickTagCandidate::CreateNew(_) => (false, true),
                };
                if is_recent {
                    saw_recent = true;
                } else if saw_recent && !is_create {
                    if i <= idx {
                        has_divider_before = true;
                    }
                    break;
                }
            }
            if has_divider_before {
                (idx + 1, 9.0)
            } else {
                (idx, 0.0)
            }
        } else {
            (idx, 0.0)
        };

        self.modal_scroll.scroll_to_item(dom_idx);

        let cur_offset = self.modal_scroll.offset();
        let cur_top = (-f32::from(cur_offset.y)).max(0.0);
        let measured_h: f32 = self.modal_scroll.bounds().size.height.into();
        let viewport_h = if measured_h > 1.0 {
            measured_h
        } else {
            default_max_h
        };
        let item_top = idx as f32 * row_h + divider_pad;
        let item_bottom = item_top + row_h;
        let next_top = if item_top < cur_top {
            item_top
        } else if item_bottom > cur_top + viewport_h {
            (item_bottom - viewport_h).max(0.0)
        } else {
            return;
        };
        self.modal_scroll
            .set_offset(gpui_kit::point(gpui_kit::px(0.0), gpui_kit::px(-next_top)));
    }

    pub fn move_modal_cursor(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.modal_item_count(cx);
        if count == 0 {
            self.modal_cursor = 0;
            self.modal_scroll
                .set_offset(gpui_kit::point(gpui_kit::px(0.0), gpui_kit::px(0.0)));
            return;
        }
        let next = (self.modal_cursor as isize + delta).rem_euclid(count as isize) as usize;
        self.modal_cursor = next;
        self.scroll_modal_cursor_into_view(cx);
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
                self.record_nav_transition(parent);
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

                self.sync_watcher_dirs(cx);
                if let Some(idx) = found {
                    let key = ItemKey::from_browse(&self.items[idx]);
                    self.selected_keys.clear();
                    self.selected_keys.insert(key);
                    self.focused_index = Some(idx);
                    self.set_selection_anchor(Some(idx));
                    match self.view_mode {
                        ViewMode::List => {
                            self.list_scroll
                                .scroll_to_item(idx, gpui_kit::ScrollStrategy::Center);
                        }
                        ViewMode::Grid => {
                            let cols = self.grid_cols.max(1);
                            self.grid_scroll
                                .scroll_to_item(idx / cols, gpui_kit::ScrollStrategy::Center);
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
            ModalKind::Launcher(LauncherMode::Commands) => {
                let cmds = self.filtered_commands(&trimmed);
                if let Some(cmd) = cmds.get(self.modal_cursor).or_else(|| cmds.first()) {
                    let id = cmd.id;
                    self.close_modal(window, cx);
                    self.run_command(id, window, cx);
                } else {
                    self.close_modal(window, cx);
                }
            }
            ModalKind::Launcher(LauncherMode::QuickJump) => {
                let items = self.filtered_quick_jump(&trimmed);
                if let Some(item) = items.get(self.modal_cursor).or_else(|| items.first()) {
                    self.jump_to_quick_item(item.clone(), window, cx);
                } else {
                    self.close_modal(window, cx);
                }
            }
            ModalKind::Launcher(LauncherMode::Workspaces) => {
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
                let cands = self.relink_candidates(eid, &trimmed);
                let orig_rel = self.missing_entry_info(eid).map(|(r, _, _, _)| r);
                let manual_exists = !trimmed.is_empty()
                    && orig_rel.as_deref() != Some(trimmed.as_str())
                    && self.workspace.as_ref().is_some_and(|ws| {
                        taggy_core::path::join_rel_path(ws.root(), &trimmed).exists()
                    });
                if manual_exists {
                    self.relink_entry_to(eid, &trimmed, window, cx);
                } else if let Some(cand) = cands.get(self.modal_cursor).or_else(|| cands.first()) {
                    let target = cand.rel_path.clone();
                    self.relink_entry_to(eid, &target, window, cx);
                } else if !trimmed.is_empty() {
                    self.relink_entry_to(eid, &trimmed, window, cx);
                } else {
                    self.close_modal(window, cx);
                }
            }
            ModalKind::SaveView => {
                if !trimmed.is_empty() {
                    let search_text = self.search_input.read(cx).value().to_string();
                    let query = self.compose_saved_view_query(&search_text);
                    let sort_key = Self::sort_order_to_key(self.sort_order).to_string();
                    let dir_scope = self.active_dir.clone();
                    let dir_rec = self.dir_recursive;
                    if let Some(ws) = &mut self.workspace {
                        match ws.create_saved_view(
                            &trimmed,
                            &query,
                            Some(sort_key),
                            dir_scope,
                            dir_rec,
                        ) {
                            Ok(rec) => {
                                self.active_saved_view = Some(rec.id);
                                self.refresh_all(cx);
                                self.set_undoable_flash(
                                    FlashSeverity::Info,
                                    format!("Saved view {trimmed}"),
                                    cx,
                                );
                            }
                            Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
                        }
                    }
                }
                self.close_modal(window, cx);
            }
            ModalKind::RenameSavedView(id) => {
                if !trimmed.is_empty()
                    && let Some(ws) = &mut self.workspace
                {
                    match ws.rename_saved_view(id, &trimmed) {
                        Ok(()) => {
                            self.refresh_all(cx);
                            self.set_undoable_flash(
                                FlashSeverity::Info,
                                format!("Renamed view to {trimmed}"),
                                cx,
                            );
                        }
                        Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
                    }
                }
                self.close_modal(window, cx);
            }
            ModalKind::EditTagAliases(tid) => {
                let aliases: Vec<String> = trimmed
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect();
                if let Some(ws) = &mut self.workspace {
                    match ws.set_tag_aliases(tid, &aliases) {
                        Ok(_) => {
                            self.refresh_all(cx);
                            self.set_undoable_flash(FlashSeverity::Info, "Updated aliases", cx);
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
            format!("Delete \"{name}\" and {desc_count} descendant tag(s)? You can undo this.")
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
            ConfirmAction::TrashAndPurge {
                trash_paths,
                purge_ids,
            } => {
                self.execute_trash_and_purge(trash_paths, purge_ids, cx);
            }
            ConfirmAction::ApplyFolderToTags { scope_dir } => {
                self.apply_folder_to_tags_action(scope_dir.as_deref(), cx);
            }
        }
    }

    pub fn request_folder_to_tags(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.index_ready {
            self.set_flash(FlashSeverity::Warn, "Wait for workspace scan to finish", cx);
            cx.notify();
            return;
        }
        let preview = match self
            .workspace
            .as_ref()
            .map(|ws| ws.preview_folder_to_tags(self.active_dir.as_deref(), self.index.items()))
        {
            Some(Ok(p)) => p,
            Some(Err(err)) => {
                self.set_flash(FlashSeverity::Error, err.to_string(), cx);
                cx.notify();
                return;
            }
            None => return,
        };
        if preview.new_tag_paths.is_empty() && preview.files_to_tag == 0 {
            self.set_flash(FlashSeverity::Info, "Nothing new to tag from folders", cx);
            cx.notify();
            return;
        }
        let scope_label = preview.scope_dir.as_deref().unwrap_or("workspace root");
        let sample = if preview.new_tag_paths.is_empty() {
            String::new()
        } else {
            let shown: Vec<&str> = preview
                .new_tag_paths
                .iter()
                .take(4)
                .map(String::as_str)
                .collect();
            let suffix = if preview.new_tag_paths.len() > 4 {
                ", …"
            } else {
                ""
            };
            format!(" ({}{suffix})", shown.join(", "))
        };
        let detail = format!(
            "Create {} new tag(s){sample} and tag {} file(s) under {scope_label}? Single undo step.",
            preview.new_tag_paths.len(),
            preview.files_to_tag
        );
        self.open_modal(
            ModalKind::Confirm {
                title: "Generate Tags from Folders".to_string(),
                detail,
                confirm_label: "Apply Tags".to_string(),
                action: ConfirmAction::ApplyFolderToTags {
                    scope_dir: preview.scope_dir,
                },
            },
            "",
            window,
            cx,
        );
    }

    pub fn apply_folder_to_tags_action(&mut self, scope_dir: Option<&str>, cx: &mut Context<Self>) {
        let res = match self.workspace.as_mut() {
            Some(ws) => ws.apply_folder_to_tags(scope_dir, self.index.items()),
            None => return,
        };
        match res {
            Ok(summary) => {
                if summary.created_tags == 0 && summary.tagged_files == 0 {
                    self.set_flash(FlashSeverity::Info, "Nothing new to tag from folders", cx);
                } else {
                    let mut fp_jobs = Vec::new();
                    if let Some(ws) = &self.workspace {
                        for item in self.index.items() {
                            if item.kind != EntryKind::File {
                                continue;
                            }
                            if let Some(&eid) = ws.state().present_path_to_entry.get(&item.rel_path)
                                && ws.entry_needs_fingerprint(eid)
                            {
                                fp_jobs.push((eid, item.kind, item.rel_path.clone()));
                            }
                        }
                    }
                    self.refresh_all(cx);
                    self.sync_watcher_dirs(cx);
                    if !fp_jobs.is_empty() {
                        self.spawn_fingerprint_job(fp_jobs, cx);
                    }
                    self.set_undoable_flash(
                        FlashSeverity::Info,
                        format!(
                            "Tagged {} file(s) ({} new tag(s))",
                            summary.tagged_files, summary.created_tags
                        ),
                        cx,
                    );
                }
            }
            Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
        }
        cx.notify();
    }

    pub fn prompt_export_tags_json(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let json = match ws.export_tag_tree_json() {
            Ok(j) => j,
            Err(err) => {
                self.set_flash(FlashSeverity::Error, err.to_string(), cx);
                cx.notify();
                return;
            }
        };
        let open_epoch = self.open_epoch;
        let rx = cx.prompt_for_new_path(&root, Some("taggy-tags.json"));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(dest))) = rx.await else {
                return;
            };
            let res = cx
                .background_executor()
                .spawn(async move { taggy_core::config::atomic_write(&dest, json.as_bytes()) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.open_epoch != open_epoch {
                    return;
                }
                match res {
                    Ok(()) => app.set_flash(FlashSeverity::Info, "Exported tag tree", cx),
                    Err(err) => {
                        app.set_flash(FlashSeverity::Error, format!("Export failed: {err}"), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn import_tags_json_str(&mut self, json: &str, cx: &mut Context<Self>) {
        let res = match self.workspace.as_mut() {
            Some(ws) => ws.import_tag_tree_json(json),
            None => return,
        };
        match res {
            Ok(sum) => {
                let total_changes = sum.created_tags + sum.created_dividers + sum.added_aliases;
                if total_changes == 0 {
                    self.set_flash(FlashSeverity::Info, "Tags already up to date", cx);
                } else {
                    self.refresh_all(cx);
                    self.set_undoable_flash(
                        FlashSeverity::Info,
                        format!(
                            "Imported {} tag(s), {} alias(es)",
                            sum.created_tags + sum.created_dividers,
                            sum.added_aliases
                        ),
                        cx,
                    );
                }
            }
            Err(err) => self.set_flash(FlashSeverity::Error, format!("Import failed: {err}"), cx),
        }
        cx.notify();
    }

    pub fn prompt_import_tags_json(&mut self, cx: &mut Context<Self>) {
        if self.workspace.is_none() {
            return;
        }
        let open_epoch = self.open_epoch;
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import Tags (JSON)".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(first) = paths.into_iter().next() else {
                return;
            };
            let content = cx
                .background_executor()
                .spawn(async move { std::fs::read_to_string(&first) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.open_epoch != open_epoch {
                    return;
                }
                match content {
                    Ok(json) => app.import_tags_json_str(&json, cx),
                    Err(err) => {
                        app.set_flash(FlashSeverity::Error, format!("Read failed: {err}"), cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn find_duplicate_managed_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_chips.clear();
        self.special_terms.clear();
        self.active_saved_view = None;
        self.search_input
            .update(cx, |s, cx| s.set_value("is:duplicate", window, cx));
        self.search_has_text = true;
        self.refresh_items(cx);
        cx.notify();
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
                self.set_undoable_flash(
                    FlashSeverity::Info,
                    format!("merged → {target_label}"),
                    cx,
                );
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

    pub fn missing_entry_info(
        &self,
        entry_id: EntryId,
    ) -> Option<(String, EntryKind, Option<u64>, Option<i64>)> {
        let ws = self.workspace.as_ref()?;
        let e = ws.state().entries.get(&entry_id)?;
        Some((e.rel_path.clone(), e.kind, e.size, e.mtime_ms))
    }

    pub fn relink_candidates(&self, entry_id: EntryId, raw_filter: &str) -> Vec<RelinkCandidate> {
        let Some((orig_rel, orig_kind, orig_size, _)) = self.missing_entry_info(entry_id) else {
            return Vec::new();
        };
        let is_file = orig_kind == EntryKind::File;
        let orig_name = taggy_core::path::rel_name(&orig_rel).to_lowercase();
        let (orig_stem, orig_ext) = split_stem_ext(&orig_name, is_file);
        let orig_tokens = name_tokens(orig_stem);

        let trimmed = raw_filter.trim();
        let filter_lower = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(&orig_rel) {
            None
        } else {
            Some(trimmed.to_lowercase())
        };

        let managed_map = self
            .workspace
            .as_ref()
            .map(|ws| &ws.state().present_path_to_entry);

        #[cfg(test)]
        let pool: &[taggy_core::ScannedItem] = if !self.path_index.is_empty() {
            &self.path_index
        } else {
            self.index.items()
        };
        #[cfg(not(test))]
        let pool: &[taggy_core::ScannedItem] = self.index.items();

        let mut scored: Vec<_> = pool
            .iter()
            .filter(|s| s.kind == orig_kind && s.rel_path != orig_rel)
            .filter(|s| {
                !managed_map
                    .is_some_and(|m| m.get(&s.rel_path).is_some_and(|&owner| owner != entry_id))
            })
            .filter(|s| match filter_lower.as_deref() {
                Some(f) => s.rel_path.to_lowercase().contains(f),
                None => true,
            })
            .map(|s| {
                let cand_name = taggy_core::path::rel_name(&s.rel_path).to_lowercase();
                let (cand_stem, cand_ext) = split_stem_ext(&cand_name, is_file);
                let cand_size = is_file
                    .then(|| {
                        self.index
                            .meta_cache
                            .get(&s.rel_path)
                            .map(|&(sz, _)| sz)
                            .or_else(|| {
                                self.index.media_meta_cache.get(&s.rel_path).map(|m| m.size)
                            })
                    })
                    .flatten();
                let same_name = cand_name == orig_name;
                let same_ext = is_file && orig_ext.is_some() && cand_ext == orig_ext;
                let exact_size = is_file && orig_size.is_some() && cand_size == orig_size;
                let cand_tokens = name_tokens(cand_stem);
                let mut token_score = orig_tokens.intersection(&cand_tokens).count();
                if !orig_stem.is_empty()
                    && (cand_stem.contains(orig_stem) || orig_stem.contains(cand_stem))
                {
                    token_score += 2;
                }
                let rank = (
                    exact_size && same_ext,
                    same_name,
                    exact_size,
                    same_ext,
                    token_score,
                );
                (
                    rank,
                    s.rel_path.len(),
                    s.rel_path.to_lowercase(),
                    RelinkCandidate {
                        rel_path: s.rel_path.clone(),
                        size: cand_size,
                        exact_size,
                        same_name,
                    },
                )
            })
            .collect();

        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        scored.into_iter().take(5).map(|(_, _, _, c)| c).collect()
    }

    fn warm_relink_candidate_sizes(&mut self, entry_id: EntryId, cx: &mut Context<Self>) {
        let Some((orig_rel, orig_kind, orig_size, _)) = self.missing_entry_info(entry_id) else {
            return;
        };
        if orig_kind != EntryKind::File || orig_size.is_none() {
            return;
        }
        let Some(root) = self.workspace.as_ref().map(|ws| ws.root().to_path_buf()) else {
            return;
        };
        let orig_name = taggy_core::path::rel_name(&orig_rel).to_lowercase();
        let (_, orig_ext) = split_stem_ext(&orig_name, true);
        let to_stat: Vec<String> = self
            .index
            .items()
            .iter()
            .filter(|s| s.kind == EntryKind::File && s.rel_path != orig_rel)
            .filter(|s| !self.index.meta_cache.contains_key(&s.rel_path))
            .filter(|s| {
                let n = taggy_core::path::rel_name(&s.rel_path).to_lowercase();
                let (_, ext) = split_stem_ext(&n, true);
                n == orig_name || (orig_ext.is_some() && ext == orig_ext)
            })
            .take(512)
            .map(|s| s.rel_path.clone())
            .collect();
        if to_stat.is_empty() {
            return;
        }
        let open_epoch = self.open_epoch;
        let stat_batch = move || -> Vec<(String, (u64, i64))> {
            to_stat
                .into_iter()
                .filter_map(|rel| {
                    let abs = taggy_core::path::join_rel_path(&root, &rel);
                    let meta = std::fs::symlink_metadata(&abs).ok()?;
                    let sz = meta.len();
                    let mt = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    Some((rel, (sz, mt)))
                })
                .collect()
        };
        if !self.runtime.async_open {
            for (rel, pair) in stat_batch() {
                self.index.meta_cache.insert(rel, pair);
            }
            return;
        }
        cx.spawn(async move |this, cx| {
            let rows = cx
                .background_executor()
                .spawn(async move { stat_batch() })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.open_epoch != open_epoch {
                    return;
                }
                for (rel, pair) in rows {
                    app.index.meta_cache.insert(rel, pair);
                }
                if matches!(app.modal, ModalKind::RelinkEntry(id) if id == entry_id) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn relink_entry_to(
        &mut self,
        entry_id: EntryId,
        rel_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ws) = &mut self.workspace {
            match ws.relink_missing(entry_id, rel_path) {
                Ok(()) => {
                    self.refresh_all(cx);
                    self.sync_watcher_dirs(cx);
                    self.set_flash(FlashSeverity::Info, format!("relinked → {rel_path}"), cx);
                }
                Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
            }
        }
        self.close_modal(window, cx);
    }

    pub fn pick_relink_target(&mut self, entry_id: EntryId, cx: &mut Context<Self>) {
        let open_epoch = self.open_epoch;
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
                if app.open_epoch != open_epoch {
                    return;
                }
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
                                    app.sync_watcher_dirs(cx);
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

    pub fn delete_saved_view(&mut self, id: taggy_core::SavedViewId, cx: &mut Context<Self>) {
        if let Some(ws) = &mut self.workspace {
            match ws.delete_saved_view(id) {
                Ok(()) => {
                    if self.active_saved_view == Some(id) {
                        self.active_saved_view = None;
                    }
                    self.refresh_all(cx);
                    self.set_undoable_flash(FlashSeverity::Info, "Deleted view", cx);
                }
                Err(err) => self.set_flash(FlashSeverity::Error, err.to_string(), cx),
            }
        }
        cx.notify();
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
            CommandId::OpenWorkspace
            | CommandId::SwitchWorkspace
            | CommandId::CycleTheme
            | CommandId::OpenSettings => true,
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
            | CommandId::FilterUntagged
            | CommandId::SetListView
            | CommandId::SetGridView
            | CommandId::ToggleSidebar
            | CommandId::SetTagsSidebar
            | CommandId::SetFoldersSidebar
            | CommandId::ToggleInspector
            | CommandId::FolderToTags
            | CommandId::ExportTagsJson
            | CommandId::ImportTagsJson
            | CommandId::FindDuplicates => has_ws,
            CommandId::ToggleRecursiveFolder => has_ws && self.active_dir.is_some(),
            CommandId::ToggleGridFit
            | CommandId::GridZoomIn
            | CommandId::GridZoomOut
            | CommandId::GridZoomReset => has_ws && self.view_mode == ViewMode::Grid,
            CommandId::ToggleLightbox => has_ws && focused_present,
            CommandId::QuickTag | CommandId::TrashSelected | CommandId::CopyFiles => {
                has_ws && !self.selected_or_focused_targets().is_empty()
            }
            CommandId::RenameSelected => has_ws && self.focused_item().is_some(),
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
            CommandId::SaveCurrentView => {
                has_ws
                    && (!self.filter_chips.is_empty()
                        || !self.special_terms.is_empty()
                        || self.active_dir.is_some()
                        || self.search_has_text)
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
            .filter(|c| {
                f.is_empty()
                    || c.label.to_lowercase().contains(&f)
                    || c.label_zh.to_lowercase().contains(&f)
            })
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
            if let Some(full_path) = self.tag_paths.get(&tag.id) {
                let matches_path = f.is_empty() || full_path.to_lowercase().contains(&f);
                let matches_alias = !f.is_empty()
                    && self
                        .tag_aliases
                        .get(&tag.id)
                        .is_some_and(|list| list.iter().any(|a| a.to_lowercase().contains(&f)));
                if matches_path || matches_alias {
                    out.push(QuickJumpItem::Tag(tag.id));
                    if out.len() >= 28 {
                        break;
                    }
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
            CommandId::NewFolder => {
                let parent_dir = self.active_dir.clone().unwrap_or_default();
                self.start_inline_edit(InlineEditState::NewFolder { parent_dir }, "", window, cx);
            }
            CommandId::NewTag => {
                self.start_inline_edit(InlineEditState::NewTag { parent_id: None }, "", window, cx);
            }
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
            CommandId::SaveCurrentView => {
                let search_val = self.search_input.read(cx).value().to_string();
                let default_name = self.default_saved_view_name(&search_val);
                self.open_modal(ModalKind::SaveView, &default_name, window, cx);
            }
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
            CommandId::CopyFiles => self.copy_selected_paths(cx),
            CommandId::SetListView => self.set_view_mode(ViewMode::List, cx),
            CommandId::SetGridView => self.set_view_mode(ViewMode::Grid, cx),
            CommandId::ToggleSidebar => self.toggle_sidebar(cx),
            CommandId::SetTagsSidebar => self.set_sidebar_mode(SidebarMode::Tags, cx),
            CommandId::SetFoldersSidebar => self.set_sidebar_mode(SidebarMode::Dirs, cx),
            CommandId::ToggleInspector => self.toggle_preview_drawer(cx),
            CommandId::ToggleLightbox => {
                if self.lightbox.open {
                    self.close_lightbox(cx);
                } else {
                    self.open_lightbox(cx);
                }
            }
            CommandId::ToggleRecursiveFolder => self.toggle_dir_recursive(cx),
            CommandId::ToggleGridFit => self.toggle_grid_fit(cx),
            CommandId::GridZoomIn => self.zoom_grid(crate::theme::GRID_ZOOM_STEP, cx),
            CommandId::GridZoomOut => self.zoom_grid(-crate::theme::GRID_ZOOM_STEP, cx),
            CommandId::GridZoomReset => self.reset_grid_zoom(cx),
            CommandId::CycleTheme => self.cycle_theme_preference(Some(window), cx),
            CommandId::OpenSettings => self.open_settings(window, cx),
            CommandId::QuickTag => {
                if !self.selected_or_focused_targets().is_empty() {
                    self.open_modal(ModalKind::QuickTag, "", window, cx);
                }
            }
            CommandId::RenameSelected => {
                if let Some(item) = self.focused_item() {
                    let rel = item.rel_path.clone();
                    let name = taggy_core::path::rel_name(&rel).to_string();
                    self.start_inline_edit(InlineEditState::RenamePath(rel), &name, window, cx);
                }
            }
            CommandId::TrashSelected => self.trash_selected_entries(window, cx),
            CommandId::FolderToTags => self.request_folder_to_tags(window, cx),
            CommandId::ExportTagsJson => self.prompt_export_tags_json(cx),
            CommandId::ImportTagsJson => self.prompt_import_tags_json(cx),
            CommandId::FindDuplicates => self.find_duplicate_managed_files(window, cx),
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
    SaveCurrentView,
    RelinkMissing,
    PurgeMissing,
    DeleteActiveTag,
    MergeActiveTag,
    RevealInFileManager,
    CopyPlainPaths,
    CopyFiles,
    SetListView,
    SetGridView,
    ToggleSidebar,
    SetTagsSidebar,
    SetFoldersSidebar,
    ToggleInspector,
    ToggleLightbox,
    ToggleRecursiveFolder,
    ToggleGridFit,
    GridZoomIn,
    GridZoomOut,
    GridZoomReset,
    CycleTheme,
    OpenSettings,
    QuickTag,
    RenameSelected,
    TrashSelected,
    FolderToTags,
    ExportTagsJson,
    ImportTagsJson,
    FindDuplicates,
}

#[derive(Debug, Clone, Copy)]
pub struct CommandItem {
    pub id: CommandId,
    pub label: &'static str,
    pub label_zh: &'static str,
    pub shortcut: Option<&'static str>,
}

#[cfg(target_os = "macos")]
const K_UNDO: &str = "⌘Z";
#[cfg(not(target_os = "macos"))]
const K_UNDO: &str = "Ctrl+Z";
#[cfg(target_os = "macos")]
const K_REDO: &str = "⌘⇧Z";
#[cfg(not(target_os = "macos"))]
const K_REDO: &str = "Ctrl+Shift+Z";
#[cfg(target_os = "macos")]
const K_NEW_FOLDER: &str = "⌘⇧N";
#[cfg(not(target_os = "macos"))]
const K_NEW_FOLDER: &str = "Ctrl+Shift+N";
#[cfg(target_os = "macos")]
const K_NEW_TAG: &str = "⌘⇧T";
#[cfg(not(target_os = "macos"))]
const K_NEW_TAG: &str = "Ctrl+Shift+T";
#[cfg(target_os = "macos")]
const K_RECONCILE: &str = "⌘R";
#[cfg(not(target_os = "macos"))]
const K_RECONCILE: &str = "Ctrl+R";
#[cfg(target_os = "macos")]
const K_REVEAL: &str = "⌘⌥R";
#[cfg(not(target_os = "macos"))]
const K_REVEAL: &str = "Ctrl+Alt+R";
#[cfg(target_os = "macos")]
const K_COPY_FILE: &str = "⌘C";
#[cfg(not(target_os = "macos"))]
const K_COPY_FILE: &str = "Ctrl+C";
#[cfg(target_os = "macos")]
const K_COPY_PATH: &str = "⌘⇧C";
#[cfg(not(target_os = "macos"))]
const K_COPY_PATH: &str = "Ctrl+Shift+C";
#[cfg(target_os = "macos")]
const K_LIST: &str = "⌘1";
#[cfg(not(target_os = "macos"))]
const K_LIST: &str = "Ctrl+1";
#[cfg(target_os = "macos")]
const K_GRID: &str = "⌘2";
#[cfg(not(target_os = "macos"))]
const K_GRID: &str = "Ctrl+2";
#[cfg(target_os = "macos")]
const K_SIDEBAR: &str = "⌘B";
#[cfg(not(target_os = "macos"))]
const K_SIDEBAR: &str = "Ctrl+B";
#[cfg(target_os = "macos")]
const K_INSPECTOR: &str = "⌘I";
#[cfg(not(target_os = "macos"))]
const K_INSPECTOR: &str = "Ctrl+I";
#[cfg(target_os = "macos")]
const K_SETTINGS: &str = "⌘,";
#[cfg(not(target_os = "macos"))]
const K_SETTINGS: &str = "Ctrl+,";
#[cfg(target_os = "macos")]
const K_ZOOM_IN: &str = "⌘=";
#[cfg(not(target_os = "macos"))]
const K_ZOOM_IN: &str = "Ctrl+=";
#[cfg(target_os = "macos")]
const K_ZOOM_OUT: &str = "⌘-";
#[cfg(not(target_os = "macos"))]
const K_ZOOM_OUT: &str = "Ctrl+-";
#[cfg(target_os = "macos")]
const K_ZOOM_RESET: &str = "⌘0";
#[cfg(not(target_os = "macos"))]
const K_ZOOM_RESET: &str = "Ctrl+0";
#[cfg(target_os = "macos")]
const K_TRASH: &str = "⌘⌫";
#[cfg(not(target_os = "macos"))]
const K_TRASH: &str = "Del";
#[cfg(target_os = "macos")]
const REVEAL_LABEL: &str = "Reveal in Finder";
#[cfg(not(target_os = "macos"))]
const REVEAL_LABEL: &str = "Reveal in File Manager";

pub const ALL_COMMANDS: &[CommandItem] = &[
    CommandItem {
        id: CommandId::SwitchWorkspace,
        label: "Switch Recent Workspace…",
        label_zh: "切换最近工作区…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::OpenWorkspace,
        label: "Open Folder as Workspace…",
        label_zh: "打开文件夹为工作区…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::InitWorkspace,
        label: "Init .taggy",
        label_zh: "初始化 .taggy",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::Undo,
        label: "Undo",
        label_zh: "撤销",
        shortcut: Some(K_UNDO),
    },
    CommandItem {
        id: CommandId::Redo,
        label: "Redo",
        label_zh: "重做",
        shortcut: Some(K_REDO),
    },
    CommandItem {
        id: CommandId::SetListView,
        label: "List View",
        label_zh: "列表视图",
        shortcut: Some(K_LIST),
    },
    CommandItem {
        id: CommandId::SetGridView,
        label: "Grid View",
        label_zh: "网格视图",
        shortcut: Some(K_GRID),
    },
    CommandItem {
        id: CommandId::ToggleSidebar,
        label: "Toggle Sidebar",
        label_zh: "切换侧栏",
        shortcut: Some(K_SIDEBAR),
    },
    CommandItem {
        id: CommandId::SetTagsSidebar,
        label: "Sidebar: Tags",
        label_zh: "侧栏：标签",
        shortcut: Some("["),
    },
    CommandItem {
        id: CommandId::SetFoldersSidebar,
        label: "Sidebar: Folders",
        label_zh: "侧栏：文件夹",
        shortcut: Some("]"),
    },
    CommandItem {
        id: CommandId::ToggleInspector,
        label: "Toggle Inspector",
        label_zh: "切换检查器",
        shortcut: Some(K_INSPECTOR),
    },
    CommandItem {
        id: CommandId::ToggleLightbox,
        label: "Toggle Lightbox",
        label_zh: "切换灯箱",
        shortcut: Some("Space"),
    },
    CommandItem {
        id: CommandId::ToggleRecursiveFolder,
        label: "Toggle Recursive Folder Scope",
        label_zh: "切换递归文件夹范围",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::ToggleGridFit,
        label: "Toggle Grid Fit/Fill",
        label_zh: "切换网格适应/填充",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::GridZoomIn,
        label: "Grid Zoom In",
        label_zh: "放大缩略图",
        shortcut: Some(K_ZOOM_IN),
    },
    CommandItem {
        id: CommandId::GridZoomOut,
        label: "Grid Zoom Out",
        label_zh: "缩小缩略图",
        shortcut: Some(K_ZOOM_OUT),
    },
    CommandItem {
        id: CommandId::GridZoomReset,
        label: "Grid Zoom Reset",
        label_zh: "重置缩略图大小",
        shortcut: Some(K_ZOOM_RESET),
    },
    CommandItem {
        id: CommandId::CycleTheme,
        label: "Cycle Theme (System / Dark / Light)",
        label_zh: "切换主题（系统/深色/浅色）",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::OpenSettings,
        label: "Open Settings",
        label_zh: "打开设置",
        shortcut: Some(K_SETTINGS),
    },
    CommandItem {
        id: CommandId::QuickTag,
        label: "Quick Tag…",
        label_zh: "快速打标签…",
        shortcut: Some("T"),
    },
    CommandItem {
        id: CommandId::RenameSelected,
        label: "Rename",
        label_zh: "重命名",
        shortcut: Some("F2"),
    },
    CommandItem {
        id: CommandId::TrashSelected,
        label: "Move to Trash",
        label_zh: "移至废纸篓",
        shortcut: Some(K_TRASH),
    },
    CommandItem {
        id: CommandId::NewFolder,
        label: "New Folder",
        label_zh: "新建文件夹",
        shortcut: Some(K_NEW_FOLDER),
    },
    CommandItem {
        id: CommandId::NewTag,
        label: "New Tag",
        label_zh: "新建标签",
        shortcut: Some(K_NEW_TAG),
    },
    CommandItem {
        id: CommandId::NewDivider,
        label: "New Divider",
        label_zh: "新建分隔线",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::Reconcile,
        label: "Reconcile",
        label_zh: "校准工作区",
        shortcut: Some(K_RECONCILE),
    },
    CommandItem {
        id: CommandId::RevealInFileManager,
        label: REVEAL_LABEL,
        #[cfg(target_os = "macos")]
        label_zh: "在访达中显示",
        #[cfg(not(target_os = "macos"))]
        label_zh: "在文件管理器中显示",
        shortcut: Some(K_REVEAL),
    },
    CommandItem {
        id: CommandId::CopyFiles,
        label: "Copy File(s)",
        label_zh: "复制文件",
        shortcut: Some(K_COPY_FILE),
    },
    CommandItem {
        id: CommandId::CopyPlainPaths,
        label: "Copy Path(s)",
        label_zh: "复制路径",
        shortcut: Some(K_COPY_PATH),
    },
    CommandItem {
        id: CommandId::FilterMissing,
        label: "Filter Missing",
        label_zh: "筛选缺失文件",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::FilterUntagged,
        label: "Filter Untagged",
        label_zh: "筛选未打标签",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::ClearFilters,
        label: "Clear Filters",
        label_zh: "清除筛选",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::SaveCurrentView,
        label: "Save Current View…",
        label_zh: "保存当前视图…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::RelinkMissing,
        label: "Relink Missing…",
        label_zh: "重新链接缺失文件…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::PurgeMissing,
        label: "Purge Missing…",
        label_zh: "清除缺失记录…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::DeleteActiveTag,
        label: "Delete Active Tag",
        label_zh: "删除当前标签",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::MergeActiveTag,
        label: "Merge Active Tag…",
        label_zh: "合并当前标签…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::FolderToTags,
        label: "Generate Tags from Folders…",
        label_zh: "按文件夹生成标签…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::ExportTagsJson,
        label: "Export Tags (JSON)…",
        label_zh: "导出标签 (JSON)…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::ImportTagsJson,
        label: "Import Tags (JSON)…",
        label_zh: "导入标签 (JSON)…",
        shortcut: None,
    },
    CommandItem {
        id: CommandId::FindDuplicates,
        label: "Find Duplicate Managed Files",
        label_zh: "查找重复的已管理文件",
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
