use std::collections::HashMap;
use std::path::Path;

use gpui_kit::{App, Context, Focusable, Window};
use rayon::prelude::*;
use taggy_core::{
    DirScope, EntryKind, EntryStatus, MediaDimsRow, MediaMeta, QuerySpec, SavedViewId, SortOrder,
    TagId, Term, list_child_dirs_with_children, path::join_rel_path, read_dir_raw,
};

use super::{MAX_NAV_HISTORY, TaggyApp};
use crate::model::{
    ActivePopover, FlashSeverity, ModalKind, TagFilterChip, build_dir_tree_rows,
    build_sidebar_tag_rows, build_tag_library_order, shortest_display_tag_path,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchCompletionKind {
    Value,
    Tag,
    Literal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchCompletion {
    pub label: String,
    pub insert_token: String,
    pub kind: SearchCompletionKind,
    pub color_tag_id: Option<TagId>,
}

pub(crate) fn format_tag_token(prefix: &str, path: &str) -> String {
    if path
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '(' | ')' | '|' | '"'))
    {
        format!("{prefix}\"{}\"", path.replace('"', "\\\""))
    } else {
        format!("{prefix}{path}")
    }
}

pub(crate) fn trailing_token_start(query: &str) -> usize {
    if query.is_empty() || query.ends_with(char::is_whitespace) {
        return query.len();
    }
    let mut in_quotes = false;
    let mut escaped = false;
    let mut token_start = 0usize;
    let mut quote_token_start = 0usize;
    for (idx, ch) in query.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
            continue;
        }
        if ch == '"' {
            in_quotes = true;
            quote_token_start = token_start;
        } else if ch.is_whitespace() || ch == '(' {
            token_start = idx + ch.len_utf8();
        }
    }
    if in_quotes {
        quote_token_start
    } else {
        token_start
    }
}

pub(crate) fn active_search_trailing_token(query: &str) -> &str {
    &query[trailing_token_start(query)..]
}
use crate::preview::{PreviewKind, probe_image_dimensions, probe_video_meta, tool_available};
use crate::theme::tag_color_for;

impl TaggyApp {
    pub fn toggle_dir_recursive(&mut self, cx: &mut Context<Self>) {
        self.dir_recursive = !self.dir_recursive;
        self.save_workspace_ui_state();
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
        self.search_completion_cursor = None;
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
        let start = trailing_token_start(&cur);
        let next = format!("{}{token}", &cur[..start]);
        self.search_has_text = !next.trim().is_empty();
        self.search_input.update(cx, |s, cx| {
            s.set_value(next, window, cx);
            s.focus(window, cx);
        });
        self.search_completion_cursor = None;
        self.search_epoch += 1;
        self.refresh_items(cx);
        cx.notify();
    }

    pub fn search_completion_popover_open(&self, window: &Window, cx: &App) -> bool {
        self.workspace.is_some()
            && self.active_popover == ActivePopover::None
            && !self.settings_open
            && !self.lightbox.open
            && self.modal == ModalKind::None
            && self.context_menu.is_none()
            && self
                .search_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
    }

    pub fn search_completions(&self, raw_query: &str) -> Vec<SearchCompletion> {
        let trailing = active_search_trailing_token(raw_query);
        let (neg, body) = match trailing.strip_prefix('-') {
            Some(rest) => ("-", rest),
            None => ("", trailing),
        };
        let lower_body = body.to_lowercase();

        for (prefix, values) in [
            ("orientation:", &["landscape", "portrait", "square"][..]),
            ("type:", &["file", "dir"][..]),
            ("status:", &["present", "missing"][..]),
            ("is:", &["duplicate", "landscape", "portrait", "square"][..]),
        ] {
            if let Some(suffix) = lower_body.strip_prefix(prefix) {
                return values
                    .iter()
                    .filter(|v| suffix.is_empty() || v.starts_with(suffix))
                    .map(|v| SearchCompletion {
                        label: format!("{neg}{prefix}{v}"),
                        insert_token: format!("{neg}{prefix}{v} "),
                        kind: SearchCompletionKind::Value,
                        color_tag_id: None,
                    })
                    .collect();
            }
        }

        if let Some(suffix) = lower_body.strip_prefix("ext:") {
            let mut counts: HashMap<String, usize> = HashMap::new();
            let mut tally = |rel: &str, kind: EntryKind| {
                if kind != EntryKind::File {
                    return;
                }
                let name = taggy_core::path::rel_name(rel);
                if let Some((_, ext)) = name.rsplit_once('.') {
                    let ext_l = ext.to_lowercase();
                    if !ext_l.is_empty() && (suffix.is_empty() || ext_l.starts_with(suffix)) {
                        *counts.entry(ext_l).or_insert(0) += 1;
                    }
                }
            };
            #[cfg(test)]
            let pool = if !self.path_index.is_empty() {
                &self.path_index
            } else {
                self.index.items()
            };
            #[cfg(not(test))]
            let pool = self.index.items();
            if !pool.is_empty() {
                for s in pool {
                    tally(&s.rel_path, s.kind);
                }
            } else {
                for i in &self.items {
                    tally(&i.rel_path, i.kind);
                }
            }
            let mut exts: Vec<(String, usize)> = counts.into_iter().collect();
            exts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            return exts
                .into_iter()
                .take(6)
                .map(|(ext, _)| SearchCompletion {
                    label: format!("{neg}ext:{ext}"),
                    insert_token: format!("{neg}ext:{ext} "),
                    kind: SearchCompletionKind::Value,
                    color_tag_id: None,
                })
                .collect();
        }

        let tag_needle = body.trim_start_matches('#').to_lowercase();
        let aliases = &self.tag_aliases;

        let mut out: Vec<SearchCompletion> = self
            .tags
            .iter()
            .filter(|t| !t.is_divider)
            .filter_map(|t| {
                let path = self.tag_paths.get(&t.id)?;
                if tag_needle.is_empty() || path.to_lowercase().contains(&tag_needle) {
                    let prefix = format!("{neg}#");
                    let tok = format_tag_token(&prefix, path);
                    return Some(SearchCompletion {
                        label: tok.clone(),
                        insert_token: format!("{tok} "),
                        kind: SearchCompletionKind::Tag,
                        color_tag_id: Some(t.id),
                    });
                }
                let matched_alias = aliases.get(&t.id).and_then(|list| {
                    list.iter().find(|a| a.to_lowercase().contains(&tag_needle))
                })?;
                let prefix = format!("{neg}#");
                let tok = format_tag_token(&prefix, path);
                Some(SearchCompletion {
                    label: format!("{tok} ({matched_alias})"),
                    insert_token: format!("{tok} "),
                    kind: SearchCompletionKind::Tag,
                    color_tag_id: Some(t.id),
                })
            })
            .take(6)
            .collect();

        if !tag_needle.is_empty() {
            let escaped = tag_needle.replace('"', "\\\"");
            let insert_token = if neg.is_empty() {
                format!("\"{escaped}\" ")
            } else {
                format!("-(\"{escaped}\") ")
            };
            out.push(SearchCompletion {
                label: format!("Filename contains \"{tag_needle}\""),
                insert_token,
                kind: SearchCompletionKind::Literal,
                color_tag_id: None,
            });
        }
        out
    }

    pub fn move_search_completion_cursor(&mut self, delta: isize, cx: &mut Context<Self>) {
        let query = self.search_input.read(cx).value().to_string();
        let count = self.search_completions(&query).len();
        if count == 0 {
            self.search_completion_cursor = None;
            return;
        }
        self.search_completion_cursor = Some(match self.search_completion_cursor {
            None if delta >= 0 => 0,
            None => count - 1,
            Some(i) => (i as isize + delta).rem_euclid(count as isize) as usize,
        });
        cx.notify();
    }

    pub fn accept_search_completion(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let query = self.search_input.read(cx).value().to_string();
        let items = self.search_completions(&query);
        let idx = self.search_completion_cursor.unwrap_or(0);
        let Some(chosen) = items.get(idx) else {
            return false;
        };
        let token = chosen.insert_token.clone();
        self.search_completion_cursor = None;
        self.replace_trailing_search_token(&token, window, cx);
        true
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

    pub(crate) fn spawn_load_dir_children(&mut self, parent_key: String, cx: &mut Context<Self>) {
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

    pub(crate) fn reload_dir_parent_children(&mut self, rel: &str, cx: &mut Context<Self>) {
        let parent = taggy_core::path::rel_parent(rel).unwrap_or("").to_string();
        self.spawn_load_dir_children(parent, cx);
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
        self.tag_aliases = ws.all_tag_aliases();
        self.saved_views = ws.list_saved_views();
        if self
            .active_saved_view
            .is_some_and(|id| !self.saved_views.iter().any(|v| v.id == id))
        {
            self.active_saved_view = None;
        }
        self.missing_count = ws.missing_count();
        if self.index_ready {
            self.recompute_smart_counts();
        }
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
        let has_ffprobe = spec.needs_duration() && tool_available("ffprobe");
        let need_duration = has_ffprobe;
        let to_probe = ws.collect_unprobed_candidates_with_videos(
            &spec,
            self.index.items(),
            &self.index.meta_cache,
            &self.index.media_meta_cache,
            |rel| PreviewKind::classify(rel, false) == PreviewKind::Image,
            |rel| has_ffprobe && PreviewKind::classify(rel, false) == PreviewKind::Video,
            MAX_PROBE_BATCH,
        );
        if !to_probe.is_empty() {
            if to_probe.len() <= self.runtime.sync_probe_threshold {
                self.probe_media_sync(to_probe, need_dims, need_duration);
            } else {
                self.spawn_media_probe(to_probe, need_dims, need_duration, cx);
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
        let focused_item = self.focused_item().cloned();
        let focused_rel = focused_item.as_ref().map(|i| i.rel_path.as_str());
        if self.lightbox.open {
            match focused_item.as_ref() {
                None => {
                    self.close_lightbox(cx);
                }
                Some(item) if self.lightbox.rel_path.as_deref() != Some(item.rel_path.as_str()) => {
                    self.sync_lightbox_to_item(item, cx);
                }
                _ => {}
            }
        }
        if self.preview.rel_path.as_deref() != focused_rel || self.preview.data.is_none() {
            self.refresh_preview(cx);
        }
    }

    fn probe_media_sync(&mut self, rels: Vec<String>, need_dims: bool, need_duration: bool) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let (dim_rows, video_rows) = probe_media_batch(&root, &rels, need_dims, need_duration);
        let to_persist = self.index.apply_probed_rows(dim_rows, need_dims);
        if !to_persist.is_empty()
            && let Err(err) = ws.upsert_media_dims(&to_persist)
        {
            crate::logging::warn(format!("upsert_media_dims failed: {err}"));
        }
        let video_persist = self.index.apply_probed_media_meta(video_rows);
        if !video_persist.is_empty()
            && let Err(err) = ws.upsert_media_meta(&video_persist)
        {
            crate::logging::warn(format!("upsert_media_meta failed: {err}"));
        }
    }

    fn spawn_media_probe(
        &mut self,
        rels: Vec<String>,
        need_dims: bool,
        need_duration: bool,
        cx: &mut Context<Self>,
    ) {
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
            let (dim_rows, video_rows) = cx
                .background_executor()
                .spawn(async move { probe_media_batch(&root, &rels, need_dims, need_duration) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.probe_epoch != epoch {
                    return;
                }
                app.probing_media = false;
                let to_persist = app.index.apply_probed_rows(dim_rows, need_dims);
                if !to_persist.is_empty()
                    && let Some(ws) = &mut app.workspace
                    && let Err(err) = ws.upsert_media_dims(&to_persist)
                {
                    crate::logging::warn(format!("upsert_media_dims failed: {err}"));
                }
                let video_persist = app.index.apply_probed_media_meta(video_rows);
                if !video_persist.is_empty()
                    && let Some(ws) = &mut app.workspace
                    && let Err(err) = ws.upsert_media_meta(&video_persist)
                {
                    crate::logging::warn(format!("upsert_media_meta failed: {err}"));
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

    #[cfg(test)]
    pub fn cycle_sort_order(&mut self, cx: &mut Context<Self>) {
        self.sort_order = match self.sort_order {
            SortOrder::NameAsc => SortOrder::NameDesc,
            SortOrder::NameDesc => SortOrder::SizeDesc,
            SortOrder::SizeDesc => SortOrder::SizeAsc,
            SortOrder::SizeAsc => SortOrder::ModifiedDesc,
            SortOrder::ModifiedDesc => SortOrder::ModifiedAsc,
            SortOrder::ModifiedAsc => SortOrder::NameAsc,
        };
        self.save_ui_prefs();
        self.refresh_items(cx);
        cx.notify();
    }

    pub fn toggle_tag_expanded(&mut self, tag_id: TagId, cx: &mut Context<Self>) {
        if !self.expanded_tags.remove(&tag_id) {
            self.expanded_tags.insert(tag_id);
        }
        self.save_workspace_ui_state();
        self.rebuild_tag_rows();
        cx.notify();
    }

    pub fn toggle_divider_collapsed(&mut self, divider_id: TagId, cx: &mut Context<Self>) {
        if !self.collapsed_dividers.remove(&divider_id) {
            self.collapsed_dividers.insert(divider_id);
        }
        self.save_workspace_ui_state();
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
        self.save_workspace_ui_state();
        self.rebuild_dir_rows();
        cx.notify();
    }

    pub fn sort_order_to_key(order: SortOrder) -> &'static str {
        match order {
            SortOrder::NameAsc => "name",
            SortOrder::NameDesc => "name_desc",
            SortOrder::SizeAsc => "size_asc",
            SortOrder::SizeDesc => "size",
            SortOrder::ModifiedAsc => "modified_asc",
            SortOrder::ModifiedDesc => "date",
        }
    }

    pub fn parse_sort_order_key(key: &str) -> SortOrder {
        match key {
            "name_desc" => SortOrder::NameDesc,
            "size_asc" => SortOrder::SizeAsc,
            "size" => SortOrder::SizeDesc,
            "modified_asc" | "date_asc" => SortOrder::ModifiedAsc,
            "modified" | "date" => SortOrder::ModifiedDesc,
            _ => SortOrder::NameAsc,
        }
    }

    pub fn compose_saved_view_query(&self, search_text: &str) -> String {
        let mut parts: Vec<String> = Vec::new();
        for chip in &self.filter_chips {
            let prefix = match (chip.negated, chip.direct_only) {
                (false, false) => "#",
                (false, true) => "=#",
                (true, false) => "-#",
                (true, true) => "-=#",
            };
            parts.push(format_tag_token(prefix, &chip.full_path));
        }
        for term in &self.special_terms {
            match term {
                Term::Untagged => parts.push("untagged".to_string()),
                Term::Status(EntryStatus::Missing) => parts.push("status:missing".to_string()),
                Term::Status(EntryStatus::Present) => parts.push("status:present".to_string()),
                Term::Kind(EntryKind::File) => parts.push("type:file".to_string()),
                Term::Kind(EntryKind::Dir) => parts.push("type:dir".to_string()),
                _ => {}
            }
        }
        let s = search_text.trim();
        if !s.is_empty() {
            parts.push(s.to_string());
        }
        parts.join(" ")
    }

    pub fn default_saved_view_name(&self, search_text: &str) -> String {
        if let Some(chip) = self.filter_chips.first() {
            return chip
                .full_path
                .rsplit_once('/')
                .map(|(_, leaf)| leaf)
                .unwrap_or(&chip.full_path)
                .to_string();
        }
        if let Some(dir) = self.active_dir.as_deref() {
            return taggy_core::path::rel_name(dir).to_string();
        }
        let s = search_text.trim();
        if !s.is_empty() {
            return s.chars().take(24).collect();
        }
        if self.special_terms.contains(&Term::Untagged) {
            return "Untagged".to_string();
        }
        if self
            .special_terms
            .contains(&Term::Status(EntryStatus::Missing))
        {
            return "Missing".to_string();
        }
        "Saved View".to_string()
    }

    pub fn apply_saved_view(
        &mut self,
        view_id: SavedViewId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.saved_views.iter().find(|v| v.id == view_id).cloned() else {
            return;
        };
        self.filter_chips.clear();
        self.special_terms.clear();
        self.dir_recursive = view.dir_recursive;
        if let Some(sort_key) = view.sort_order.as_deref() {
            self.sort_order = Self::parse_sort_order_key(sort_key);
        }
        self.record_nav_transition(view.dir_scope);
        self.suppress_saved_view_clear = true;
        self.search_has_text = !view.query.trim().is_empty();
        self.search_input
            .update(cx, |s, cx| s.set_value(view.query, window, cx));
        self.active_saved_view = Some(view.id);
        self.preview.cancel_pending_thumbs();
        self.refresh_items(cx);
        self.sync_watcher_dirs(cx);
        cx.notify();
    }

    pub fn set_tag_filter(
        &mut self,
        tag_id: TagId,
        direct_only: bool,
        negated: bool,
        cx: &mut Context<Self>,
    ) {
        self.active_saved_view = None;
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
        self.active_saved_view = None;
        self.filter_chips.retain(|c| c.tag_id != tag_id);
        self.refresh_items(cx);
        cx.notify();
    }

    pub fn toggle_special_term(&mut self, term: Term, cx: &mut Context<Self>) {
        self.active_saved_view = None;
        if let Some(pos) = self.special_terms.iter().position(|t| t == &term) {
            self.special_terms.remove(pos);
        } else {
            self.special_terms.push(term);
        }
        self.refresh_items(cx);
        cx.notify();
    }

    pub fn clear_all_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_saved_view = None;
        self.search_has_text = false;
        self.filter_chips.clear();
        self.special_terms.clear();
        self.record_nav_transition(None);
        self.last_query_warning = None;
        self.search_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.refresh_items(cx);
        self.sync_watcher_dirs(cx);
        cx.notify();
    }

    pub(crate) fn record_nav_transition(&mut self, next: Option<String>) {
        if self.active_dir == next {
            return;
        }
        if self.nav_back.len() >= MAX_NAV_HISTORY {
            self.nav_back.remove(0);
        }
        self.nav_back.push(self.active_dir.clone());
        self.nav_forward.clear();
        self.active_dir = next;
        self.marquee = None;
    }

    pub fn set_active_dir(&mut self, dir: Option<String>, cx: &mut Context<Self>) {
        if self.active_dir == dir {
            return;
        }
        self.active_saved_view = None;
        self.record_nav_transition(dir);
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
        self.set_active_dir(next, cx);
    }

    fn nav_dir_exists(&self, dir: &Option<String>) -> bool {
        match dir {
            None => true,
            Some(rel) => self
                .workspace
                .as_ref()
                .is_some_and(|ws| join_rel_path(ws.root(), rel).is_dir()),
        }
    }

    pub(crate) fn rebase_nav_history_on_rename(&mut self, old_rel: &str, new_rel: &str) {
        let old_prefix = format!("{old_rel}/");
        let rebase = |entry: &mut Option<String>| {
            if let Some(cur) = entry.as_deref() {
                if cur == old_rel {
                    *entry = Some(new_rel.to_string());
                } else if let Some(rest) = cur.strip_prefix(&old_prefix) {
                    *entry = Some(format!("{new_rel}/{rest}"));
                }
            }
        };
        for entry in &mut self.nav_back {
            rebase(entry);
        }
        for entry in &mut self.nav_forward {
            rebase(entry);
        }
    }

    pub(crate) fn prune_nav_history_on_remove(&mut self, rel: &str) {
        let prefix = format!("{rel}/");
        let keep = |entry: &Option<String>| match entry.as_deref() {
            None => true,
            Some(cur) => cur != rel && !cur.starts_with(&prefix),
        };
        self.nav_back.retain(keep);
        self.nav_forward.retain(keep);
    }

    pub fn nav_back(&mut self, cx: &mut Context<Self>) {
        let target = loop {
            let Some(cand) = self.nav_back.pop() else {
                return;
            };
            if self.nav_dir_exists(&cand) {
                break cand;
            }
        };
        if self.nav_dir_exists(&self.active_dir) {
            if self.nav_forward.len() >= MAX_NAV_HISTORY {
                self.nav_forward.remove(0);
            }
            self.nav_forward.push(self.active_dir.clone());
        }
        self.active_saved_view = None;
        self.active_dir = target;
        self.marquee = None;
        self.preview.cancel_pending_thumbs();
        self.refresh_items(cx);
        self.sync_watcher_dirs(cx);
        cx.notify();
    }

    pub fn nav_forward(&mut self, cx: &mut Context<Self>) {
        let target = loop {
            let Some(cand) = self.nav_forward.pop() else {
                return;
            };
            if self.nav_dir_exists(&cand) {
                break cand;
            }
        };
        if self.nav_dir_exists(&self.active_dir) {
            if self.nav_back.len() >= MAX_NAV_HISTORY {
                self.nav_back.remove(0);
            }
            self.nav_back.push(self.active_dir.clone());
        }
        self.active_saved_view = None;
        self.active_dir = target;
        self.marquee = None;
        self.preview.cancel_pending_thumbs();
        self.refresh_items(cx);
        self.sync_watcher_dirs(cx);
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Selection, Preview & Thumbnails
    // -------------------------------------------------------------------------
}

fn probe_media_batch(
    root: &Path,
    rels: &[String],
    need_dims: bool,
    need_duration: bool,
) -> (Vec<MediaDimsRow>, Vec<(String, MediaMeta)>) {
    enum ProbeOut {
        Dim(MediaDimsRow),
        Video((String, MediaMeta)),
    }
    let items: Vec<ProbeOut> = rels
        .par_iter()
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
            let kind = PreviewKind::classify(rel, false);
            if need_duration && meta.is_file() && kind == PreviewKind::Video {
                let probed = probe_video_meta(&abs);
                let duration_ms = probed
                    .and_then(|v| v.duration_secs)
                    .filter(|d| d.is_finite() && *d >= 0.0)
                    .map(|d| (d as f64 * 1000.0).round() as u64);
                let dims = probed
                    .and_then(|v| v.dimensions)
                    .filter(|&(w, h)| w > 0 && h > 0);
                return Some(ProbeOut::Video((
                    rel.clone(),
                    MediaMeta {
                        size: sz,
                        mtime_ms: mt,
                        width: dims.map(|(w, _)| w),
                        height: dims.map(|(_, h)| h),
                        duration_ms,
                    },
                )));
            }
            let dims = if need_dims && meta.is_file() && kind == PreviewKind::Image {
                probe_image_dimensions(&abs)
            } else {
                None
            };
            Some(ProbeOut::Dim((rel.clone(), sz, mt, dims)))
        })
        .collect();
    let mut dim_rows = Vec::new();
    let mut video_rows = Vec::new();
    for out in items {
        match out {
            ProbeOut::Dim(r) => dim_rows.push(r),
            ProbeOut::Video(v) => video_rows.push(v),
        }
    }
    (dim_rows, video_rows)
}
