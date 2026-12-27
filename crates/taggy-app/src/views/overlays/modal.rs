use crate::i18n::{Locale, t};
use crate::model::{LauncherMode, ModalKind, format_bytes, format_mtime_local};
use crate::state::{QuickJumpItem, QuickTagCandidate, TaggyApp};
use crate::theme::{ThemePalette, palette, tag_color_for};
use crate::views::components::{shortcut_text, tag_pill};
use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    Context, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};

use super::empty_list_row;
pub fn render_overlay(
    app: &mut TaggyApp,
    cx: &mut Context<TaggyApp>,
) -> Option<gpui_kit::AnyElement> {
    let modal = app.modal.clone();
    if modal == ModalKind::None {
        return None;
    }

    let p = palette(cx);
    let loc = app.locale();
    let query = app.modal_input.read(cx).value().to_string();
    let trimmed = query.trim().to_lowercase();
    let cursor = app.modal_cursor;
    let mono_font = cx.theme().mono_font_family.clone();
    let is_launcher = matches!(modal, ModalKind::Launcher(_));

    let (modal_width, title, badge, prefix, has_input): (
        f32,
        String,
        Option<String>,
        gpui_kit::AnyElement,
        bool,
    ) = match &modal {
        ModalKind::QuickTag => {
            let targets = app.quick_tag_targets();
            let count = targets.len();
            let (title, item_badge) = if count == 1 {
                let name = taggy_core::path::rel_name(&targets[0].1).to_string();
                (t(loc, "Tag item", "为项目打标签").to_string(), Some(name))
            } else if count == 0 {
                (t(loc, "Tag item", "为项目打标签").to_string(), None)
            } else {
                let lbl = match loc {
                    Locale::En => format!("Tag {count} items"),
                    Locale::ZhCn => format!("为 {count} 项打标签"),
                };
                (lbl, None)
            };
            (
                440.0,
                title,
                item_badge,
                div()
                    .text_xs()
                    .text_color(p.accent)
                    .child("#")
                    .into_any_element(),
                true,
            )
        }
        ModalKind::Launcher(mode) => {
            let glyph = match mode {
                LauncherMode::Commands => div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.accent)
                    .child(">")
                    .into_any_element(),
                LauncherMode::QuickJump => Icon::new(IconName::Search)
                    .with_size(Size::Small)
                    .text_color(p.text_muted)
                    .into_any_element(),
                LauncherMode::Workspaces => Icon::new(IconName::Folder)
                    .with_size(Size::XSmall)
                    .text_color(p.accent)
                    .into_any_element(),
            };
            (480.0, String::new(), None, glyph, true)
        }
        ModalKind::MergeTag(tid) => {
            let src_name = app
                .tag_paths
                .get(tid)
                .cloned()
                .or_else(|| {
                    app.tags
                        .iter()
                        .find(|t| t.id == *tid)
                        .map(|t| t.name.clone())
                })
                .unwrap_or_else(|| "tag".to_string());
            (
                400.0,
                match loc {
                    Locale::En => format!("Merge \"{src_name}\" into…"),
                    Locale::ZhCn => format!("将“{src_name}”合并至…"),
                },
                None,
                div()
                    .text_xs()
                    .text_color(p.accent)
                    .child("→")
                    .into_any_element(),
                true,
            )
        }
        ModalKind::RelinkEntry(_) => (
            440.0,
            t(loc, "Relink Missing Entry", "重新链接缺失文件").to_string(),
            None,
            div()
                .text_xs()
                .text_color(p.accent)
                .child("→")
                .into_any_element(),
            true,
        ),
        ModalKind::SaveView => (
            380.0,
            t(loc, "Save View", "保存视图").to_string(),
            None,
            Icon::default()
                .data(crate::views::icons::BOOKMARK_ICON_SVG)
                .with_size(Size::XSmall)
                .text_color(p.accent)
                .into_any_element(),
            true,
        ),
        ModalKind::RenameSavedView(_) => (
            380.0,
            t(loc, "Rename View", "重命名视图").to_string(),
            None,
            Icon::default()
                .data(crate::views::icons::BOOKMARK_ICON_SVG)
                .with_size(Size::XSmall)
                .text_color(p.accent)
                .into_any_element(),
            true,
        ),
        ModalKind::EditTagAliases(tid) => {
            let tag_name = app
                .tag_paths
                .get(tid)
                .cloned()
                .or_else(|| {
                    app.tags
                        .iter()
                        .find(|t| t.id == *tid)
                        .map(|t| t.name.clone())
                })
                .unwrap_or_else(|| "tag".to_string());
            (
                400.0,
                t(loc, "Edit Aliases", "编辑别名").to_string(),
                Some(tag_name),
                div()
                    .text_xs()
                    .text_color(p.accent)
                    .child("#")
                    .into_any_element(),
                true,
            )
        }
        ModalKind::Confirm { title, .. } => (
            400.0,
            title.clone(),
            None,
            Icon::new(IconName::TriangleAlert)
                .with_size(Size::XSmall)
                .text_color(p.danger)
                .into_any_element(),
            false,
        ),
        ModalKind::None => return None,
    };

    let body: Option<gpui_kit::AnyElement> = match modal.clone() {
        ModalKind::None => return None,
        ModalKind::QuickTag => {
            let candidates = app.quick_tag_candidates(&query);
            let selection_tags = app.quick_tag_selection_tags();
            let applied_all: std::collections::HashSet<taggy_core::TagId> = selection_tags
                .iter()
                .filter(|(_, count, total)| *total > 0 && count == total)
                .map(|(tag, _, _)| tag.id)
                .collect();
            let path_to_meta: std::collections::HashMap<
                String,
                (taggy_core::TagId, gpui_kit::Hsla),
            > = app
                .tag_paths
                .iter()
                .enumerate()
                .map(|(idx, (&tid, path))| {
                    let color = app
                        .tag_colors
                        .get(&tid)
                        .copied()
                        .unwrap_or_else(|| tag_color_for(None, idx));
                    (path.clone(), (tid, color))
                })
                .collect();

            // Render a single hairline divider separating recent tags from the rest.
            let mut saw_recent = false;
            let mut divider_inserted = false;
            let mut list_children: Vec<gpui_kit::AnyElement> = Vec::new();
            if candidates.is_empty() {
                list_children
                    .push(empty_list_row(t(loc, "No matches", "无匹配项"), p).into_any_element());
            } else {
                for (i, cand) in candidates.into_iter().enumerate() {
                    let target = cand.text().to_string();
                    let (label, is_create, is_recent, dot_color, is_applied) = match cand {
                        QuickTagCandidate::Existing { path, recent } => {
                            let meta = path_to_meta.get(&path).copied();
                            let color = meta.map(|(_, col)| p.tag_display_color(col));
                            let applied = meta.is_some_and(|(tid, _)| applied_all.contains(&tid));
                            (path, false, recent, color, applied)
                        }
                        QuickTagCandidate::CreateNew(s) => {
                            (format!("+ {s}"), true, false, None, false)
                        }
                    };
                    if is_recent {
                        saw_recent = true;
                    } else if saw_recent && !divider_inserted && !is_create {
                        divider_inserted = true;
                        list_children.push(
                            div()
                                .w_full()
                                .h(px(1.0))
                                .my_1()
                                .bg(p.border_hairline)
                                .into_any_element(),
                        );
                    }
                    let is_cur = i == cursor;
                    list_children.push(
                        div()
                            .id(SharedString::from(format!("qt-item-{i}")))
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .h(px(26.0))
                            .pl_2()
                            .pr(px(10.0))
                            .cursor_pointer()
                            .bg(if is_cur { p.selected } else { p.overlay })
                            .when(!is_cur, |el| el.hover(move |s| s.bg(p.control_hover)))
                            .text_size(px(12.5))
                            .text_color(if is_create { p.accent } else { p.text_primary })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_1()
                                    .min_w_0()
                                    .when_some(dot_color, |el, col| {
                                        el.child(
                                            div()
                                                .w(px(6.0))
                                                .h(px(6.0))
                                                .rounded_full()
                                                .flex_shrink_0()
                                                .bg(col),
                                        )
                                    })
                                    .child(div().min_w_0().truncate().child(label)),
                            )
                            .when(is_applied, |el| {
                                el.child(
                                    Icon::new(IconName::Check)
                                        .with_size(Size::XSmall)
                                        .text_color(p.accent),
                                )
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.apply_quick_tag_text(&target, cx);
                                this.close_modal(window, cx);
                            }))
                            .into_any_element(),
                    );
                }
            }

            Some(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .border_t_1()
                            .border_color(p.border_hairline)
                            .child(
                                div()
                                    .id("qt-list")
                                    .flex()
                                    .flex_col()
                                    .max_h(px(260.0))
                                    .overflow_y_scroll()
                                    .track_scroll(&app.modal_scroll)
                                    .children(list_children),
                            )
                            .vertical_scrollbar(&app.modal_scroll),
                    )
                    .when(!selection_tags.is_empty(), |el| {
                        let entity = cx.entity().clone();
                        el.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_1()
                                .px_2()
                                .py_1()
                                .border_t_1()
                                .border_color(p.border_hairline)
                                .children(selection_tags.into_iter().enumerate().map(
                                    |(idx, (tag, count, total))| {
                                        let tid = tag.id;
                                        let full = app
                                            .tag_paths
                                            .get(&tid)
                                            .cloned()
                                            .unwrap_or_else(|| tag.name.clone());
                                        let color =
                                            app.tag_colors.get(&tid).copied().unwrap_or_else(
                                                || tag_color_for(tag.color.as_deref(), idx),
                                            );
                                        let e_promote = entity.clone();
                                        let e_remove = entity.clone();
                                        let mut pill = tag_pill(
                                            SharedString::from(format!("qt-cur-{tid}")),
                                            full,
                                            color,
                                        )
                                        .has_parent(tag.parent_id.is_some())
                                        .on_promote(move |_, _, cx| {
                                            e_promote.update(cx, |this, cx| {
                                                this.promote_selected_entries_tag(tid, cx);
                                            });
                                        })
                                        .on_remove(move |_, _, cx| {
                                            e_remove.update(cx, |this, cx| {
                                                this.untag_selected_entries(tid, cx);
                                            });
                                        });
                                        if total > 1 {
                                            pill = pill.count_label(format!("{count}/{total}"));
                                        }
                                        pill
                                    },
                                )),
                        )
                    })
                    .into_any_element(),
            )
        }
        ModalKind::Launcher(mode) => {
            let mode_tabs = div()
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_1()
                .bg(p.chrome)
                .border_b_1()
                .border_color(p.border_hairline)
                .children(
                    [
                        (LauncherMode::Commands, t(loc, "Commands", "命令")),
                        (LauncherMode::QuickJump, t(loc, "Jump @", "跳转 @")),
                        (LauncherMode::Workspaces, t(loc, "Workspaces >", "工作区 >")),
                    ]
                    .into_iter()
                    .map(|(m, label)| {
                        let active = mode == m;
                        div()
                            .id(SharedString::from(format!("launch-tab-{label}")))
                            .px_2()
                            .h(px(20.0))
                            .flex()
                            .items_center()
                            .rounded(px(3.0))
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .bg(if active { p.control } else { p.chrome })
                            .text_color(if active { p.text_primary } else { p.text_muted })
                            .hover(move |s| s.text_color(p.text_primary))
                            .child(label)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_modal(ModalKind::Launcher(m), "", window, cx);
                            }))
                    }),
                );

            let content: gpui_kit::AnyElement = match mode {
                LauncherMode::Commands => {
                    let cmds = app.filtered_commands(&trimmed);
                    div()
                        .id("cmd-list")
                        .flex()
                        .flex_col()
                        .max_h(px(300.0))
                        .overflow_y_scroll()
                        .track_scroll(&app.modal_scroll)
                        .when(cmds.is_empty(), |el| {
                            el.child(empty_list_row(t(loc, "No matches", "无匹配项"), p))
                        })
                        .children(cmds.into_iter().enumerate().map(|(i, cmd)| {
                            let id = cmd.id;
                            let is_cur = i == cursor;
                            div()
                                .id(SharedString::from(format!("cmd-{i}")))
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .h(px(28.0))
                                .pl_2()
                                .pr(px(10.0))
                                .cursor_pointer()
                                .bg(if is_cur { p.selected } else { p.overlay })
                                .when(!is_cur, |el| el.hover(move |s| s.bg(p.control_hover)))
                                .text_size(px(12.5))
                                .text_color(p.text_primary)
                                .child(div().min_w_0().truncate().child(t(
                                    loc,
                                    cmd.label,
                                    cmd.label_zh,
                                )))
                                .when_some(cmd.shortcut, |el, sc| {
                                    el.child(shortcut_text(sc, mono_font.clone(), p))
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.close_modal(window, cx);
                                    this.run_command(id, window, cx);
                                }))
                        }))
                        .into_any_element()
                }
                LauncherMode::QuickJump => {
                    let items = app.filtered_quick_jump(&trimmed);
                    div()
                        .id("qj-list")
                        .flex()
                        .flex_col()
                        .max_h(px(300.0))
                        .overflow_y_scroll()
                        .track_scroll(&app.modal_scroll)
                        .when(items.is_empty(), |el| {
                            el.child(empty_list_row(t(loc, "No matches", "无匹配项"), p))
                        })
                        .children(items.into_iter().enumerate().map(|(i, item)| {
                            let is_cur = i == cursor;
                            let (label, icon_el): (String, gpui_kit::AnyElement) = match &item {
                                QuickJumpItem::Path { rel_path, is_dir } => (
                                    rel_path.clone(),
                                    Icon::new(if *is_dir {
                                        IconName::Folder
                                    } else {
                                        IconName::File
                                    })
                                    .with_size(Size::XSmall)
                                    .flex_shrink_0()
                                    .text_color(if *is_dir { p.accent } else { p.text_muted })
                                    .into_any_element(),
                                ),
                                QuickJumpItem::Tag(tid) => (
                                    app.tag_paths.get(tid).cloned().unwrap_or_default(),
                                    div()
                                        .flex_shrink_0()
                                        .w(px(14.0))
                                        .text_center()
                                        .text_color(p.accent)
                                        .child("#")
                                        .into_any_element(),
                                ),
                            };
                            div()
                                .id(SharedString::from(format!("qj-{i}")))
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .h(px(26.0))
                                .pl_2()
                                .pr(px(10.0))
                                .gap_2()
                                .cursor_pointer()
                                .bg(if is_cur { p.selected } else { p.overlay })
                                .when(!is_cur, |el| el.hover(move |s| s.bg(p.control_hover)))
                                .text_size(px(12.5))
                                .child(icon_el)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(p.text_primary)
                                        .child(label),
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.jump_to_quick_item(item.clone(), window, cx);
                                }))
                        }))
                        .into_any_element()
                }
                LauncherMode::Workspaces => {
                    let recents = app.filtered_recent_workspaces(&query);
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .id("ws-list")
                                .flex()
                                .flex_col()
                                .max_h(px(260.0))
                                .overflow_y_scroll()
                                .track_scroll(&app.modal_scroll)
                                .when(recents.is_empty(), |el| {
                                    el.child(empty_list_row("No recent workspaces", p))
                                })
                                .children(recents.into_iter().enumerate().map(|(i, path)| {
                                    let is_cur = i == cursor;
                                    let exists = path.exists();
                                    let name = path
                                        .file_name()
                                        .and_then(|n| n.to_str())
                                        .unwrap_or("workspace")
                                        .to_string();
                                    let display = path.display().to_string();
                                    let path_click = path.clone();
                                    div()
                                        .id(SharedString::from(format!("ws-item-{i}")))
                                        .flex()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap_2()
                                        .h(px(38.0))
                                        .pl_2()
                                        .pr(px(10.0))
                                        .cursor_pointer()
                                        .bg(if is_cur { p.selected } else { p.overlay })
                                        .when(!is_cur, |el| {
                                            el.hover(move |s| s.bg(p.control_hover))
                                        })
                                        .child(
                                            Icon::new(IconName::Folder)
                                                .with_size(Size::XSmall)
                                                .flex_shrink_0()
                                                .text_color(if exists {
                                                    p.text_muted
                                                } else {
                                                    p.text_muted.opacity(0.5)
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .flex_1()
                                                .min_w_0()
                                                .child(
                                                    div()
                                                        .text_size(px(12.5))
                                                        .text_color(if exists {
                                                            p.text_primary
                                                        } else {
                                                            p.text_muted
                                                        })
                                                        .when(!exists, |s| s.line_through())
                                                        .truncate()
                                                        .child(name),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.0))
                                                        .text_color(p.text_muted)
                                                        .truncate()
                                                        .child(display),
                                                ),
                                        )
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.close_modal(window, cx);
                                            this.open_workspace_path(&path_click, cx);
                                        }))
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_2()
                                .py_1()
                                .border_t_1()
                                .border_color(p.border_hairline)
                                .child(
                                    div()
                                        .id("ws-open-folder")
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .px_2()
                                        .h(px(24.0))
                                        .rounded(px(4.0))
                                        .cursor_pointer()
                                        .bg(p.control)
                                        .border_1()
                                        .border_color(p.border_control)
                                        .text_size(px(12.0))
                                        .text_color(p.text_primary)
                                        .hover(move |s| {
                                            s.bg(p.control_hover).border_color(p.accent)
                                        })
                                        .child(
                                            Icon::new(IconName::FolderOpen).with_size(Size::XSmall),
                                        )
                                        .child("Open Folder…")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.close_modal(window, cx);
                                            this.prompt_open_workspace(cx);
                                        })),
                                ),
                        )
                        .into_any_element()
                }
            };

            Some(
                div()
                    .flex()
                    .flex_col()
                    .child(mode_tabs)
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .child(content)
                            .vertical_scrollbar(&app.modal_scroll),
                    )
                    .into_any_element(),
            )
        }
        ModalKind::MergeTag(source_id) => {
            let cands = app.merge_candidates(source_id, &query);
            Some(
                div()
                    .relative()
                    .w_full()
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .child(
                        div()
                            .id("merge-list")
                            .flex()
                            .flex_col()
                            .max_h(px(260.0))
                            .overflow_y_scroll()
                            .track_scroll(&app.modal_scroll)
                            .when(cands.is_empty(), |el| {
                                el.child(empty_list_row(t(loc, "No matches", "无匹配项"), p))
                            })
                            .children(cands.into_iter().enumerate().map(
                                |(i, (target_id, path))| {
                                    let is_cur = i == cursor;
                                    let dot_color = p.tag_display_color(
                                        app.tag_colors
                                            .get(&target_id)
                                            .copied()
                                            .unwrap_or_else(|| tag_color_for(None, i)),
                                    );
                                    div()
                                        .id(SharedString::from(format!("merge-item-{i}")))
                                        .flex()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap_2()
                                        .h(px(26.0))
                                        .pl_2()
                                        .pr(px(10.0))
                                        .cursor_pointer()
                                        .bg(if is_cur { p.selected } else { p.overlay })
                                        .when(!is_cur, |el| {
                                            el.hover(move |s| s.bg(p.control_hover))
                                        })
                                        .text_size(px(12.5))
                                        .text_color(p.text_primary)
                                        .child(
                                            div()
                                                .w(px(6.0))
                                                .h(px(6.0))
                                                .rounded_full()
                                                .flex_shrink_0()
                                                .bg(dot_color),
                                        )
                                        .child(div().min_w_0().truncate().child(path))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.merge_tag(source_id, target_id, cx);
                                            this.close_modal(window, cx);
                                        }))
                                },
                            )),
                    )
                    .vertical_scrollbar(&app.modal_scroll)
                    .into_any_element(),
            )
        }
        ModalKind::RelinkEntry(entry_id) => {
            let info = app.missing_entry_info(entry_id);
            let cands = app.relink_candidates(entry_id, &query);
            Some(
                div()
                    .flex()
                    .flex_col()
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .when_some(info, |el, (orig_rel, kind, orig_size, orig_mtime)| {
                        let mut meta_parts = Vec::new();
                        if kind == taggy_core::EntryKind::File
                            && let Some(sz) = orig_size
                        {
                            meta_parts.push(format_bytes(sz));
                        }
                        if let Some(mt) = orig_mtime {
                            meta_parts.push(format_mtime_local(mt));
                        }
                        let meta_line = meta_parts.join(" · ");
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .px_2()
                                .py(px(5.0))
                                .bg(p.chrome)
                                .border_b_1()
                                .border_color(p.border_hairline)
                                .text_size(px(11.0))
                                .text_color(p.text_muted)
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(mono_font.clone())
                                        .child(orig_rel),
                                )
                                .when(!meta_line.is_empty(), |el| {
                                    el.child(div().flex_shrink_0().child(meta_line))
                                }),
                        )
                    })
                    .when(!cands.is_empty(), |el| {
                        el.child(div().flex().flex_col().py_1().children(
                            cands.into_iter().enumerate().map(|(i, cand)| {
                                let is_cur = i == cursor;
                                let name = taggy_core::path::rel_name(&cand.rel_path).to_string();
                                let parent =
                                    cand.rel_path.rsplit_once('/').map(|(d, _)| format!("{d}/"));
                                let target_rel = cand.rel_path.clone();
                                let size_label = cand.size.map(format_bytes);
                                div()
                                    .id(SharedString::from(format!("relink-cand-{i}")))
                                    .flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .h(px(26.0))
                                    .px_2()
                                    .cursor_pointer()
                                    .bg(if is_cur { p.selected } else { p.overlay })
                                    .when(!is_cur, |el| el.hover(move |s| s.bg(p.control_hover)))
                                    .text_size(px(12.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .min_w_0()
                                            .flex_1()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .flex_shrink(0.5)
                                                    .truncate()
                                                    .text_color(p.text_primary)
                                                    .child(name),
                                            )
                                            .when_some(parent, |el, dp| {
                                                el.child(
                                                    div()
                                                        .min_w_0()
                                                        .flex_shrink(1.0)
                                                        .truncate()
                                                        .text_size(px(11.0))
                                                        .text_color(p.text_muted)
                                                        .child(dp),
                                                )
                                            }),
                                    )
                                    .when_some(size_label, |el, sz| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .font_family(mono_font.clone())
                                                .text_size(px(11.0))
                                                .text_color(if cand.exact_size {
                                                    p.accent
                                                } else {
                                                    p.text_muted
                                                })
                                                .child(sz),
                                        )
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.relink_entry_to(entry_id, &target_rel, window, cx);
                                    }))
                            }),
                        ))
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .px_2()
                            .py_2()
                            .border_t_1()
                            .border_color(p.border_hairline)
                            .child(
                                div()
                                    .id("relink-browse")
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .h(px(24.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .bg(p.control)
                                    .border_1()
                                    .border_color(p.border_control)
                                    .text_size(px(12.0))
                                    .text_color(p.text_primary)
                                    .hover(move |s| s.bg(p.control_hover).border_color(p.accent))
                                    .child(Icon::new(IconName::FolderOpen).with_size(Size::XSmall))
                                    .child(t(loc, "Browse…", "浏览…"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.pick_relink_target(entry_id, cx);
                                    })),
                            ),
                    )
                    .into_any_element(),
            )
        }
        ModalKind::SaveView | ModalKind::RenameSavedView(_) | ModalKind::EditTagAliases(_) => None,
        ModalKind::Confirm {
            detail,
            confirm_label,
            action,
            ..
        } => Some(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .p_3()
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(p.text_secondary)
                        .child(detail),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .child(
                            div()
                                .id("confirm-cancel")
                                .px_3()
                                .h(px(26.0))
                                .flex()
                                .items_center()
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .bg(p.control)
                                .border_1()
                                .border_color(p.border_control)
                                .text_size(px(12.0))
                                .text_color(p.text_primary)
                                .hover(move |s| s.bg(p.control_hover))
                                .child(t(loc, "Cancel", "取消"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_modal(window, cx);
                                })),
                        )
                        .child(
                            div()
                                .id("confirm-ok")
                                .px_3()
                                .h(px(26.0))
                                .flex()
                                .items_center()
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .bg(p.danger_subtle)
                                .border_1()
                                .border_color(p.danger)
                                .text_size(px(12.0))
                                .text_color(p.danger)
                                .hover(move |s| s.bg(p.danger).text_color(gpui_kit::rgb(0xffffff)))
                                .child(confirm_label)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.execute_confirm_action(action.clone(), window, cx);
                                })),
                        ),
                )
                .into_any_element(),
        ),
    };

    Some(
        div()
            .id("modal-backdrop")
            .track_focus(&app.modal_focus_handle)
            .key_context(crate::actions::MODAL_CONTEXT)
            .occlude()
            .cursor_default()
            .absolute()
            .inset_0()
            .flex()
            .items_start()
            .justify_center()
            .pt(px(80.0))
            .bg(p.overlay_scrim)
            .on_action(
                cx.listener(|this, _: &crate::actions::ModalTab, window, cx| {
                    if this.modal == ModalKind::QuickTag {
                        this.autocomplete_quick_tag(window, cx);
                    }
                }),
            )
            .on_action(cx.listener(|_, _: &crate::actions::ModalTabPrev, _, _| {}))
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let ks = &ev.keystroke;
                match ks.key.as_str() {
                    "escape" => {
                        this.close_modal(window, cx);
                        cx.stop_propagation();
                    }
                    "enter" => {
                        if let ModalKind::Confirm { action, .. } = this.modal.clone() {
                            this.execute_confirm_action(action, window, cx);
                            cx.stop_propagation();
                        }
                    }
                    "up" => {
                        this.move_modal_cursor(-1, cx);
                        cx.stop_propagation();
                    }
                    "down" => {
                        this.move_modal_cursor(1, cx);
                        cx.stop_propagation();
                    }
                    "p" if ks.modifiers.control => {
                        this.move_modal_cursor(-1, cx);
                        cx.stop_propagation();
                    }
                    "n" if ks.modifiers.control => {
                        this.move_modal_cursor(1, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.close_modal(window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, window, cx| {
                    this.close_modal(window, cx);
                }),
            )
            .child(
                div()
                    .id("modal-card")
                    .occlude()
                    .cursor_default()
                    .flex()
                    .flex_col()
                    .w(px(modal_width))
                    .bg(p.overlay)
                    .border_1()
                    .border_color(p.border_control)
                    .rounded(px(6.0))
                    .shadow_lg()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_mouse_down(MouseButton::Right, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .when(!is_launcher, |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .h(px(30.0))
                                .px_2()
                                .bg(p.chrome)
                                .border_b_1()
                                .border_color(p.border_hairline)
                                .when(!has_input, |el| el.child(prefix_icon_clone(&modal, p)))
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text_primary)
                                        .truncate()
                                        .child(title),
                                )
                                .when_some(badge, |el, ctx_badge| {
                                    el.child(
                                        div()
                                            .min_w_0()
                                            .px(px(5.0))
                                            .py(px(1.0))
                                            .rounded(px(3.0))
                                            .bg(p.control)
                                            .border_1()
                                            .border_color(p.border_hairline)
                                            .text_size(px(11.5))
                                            .text_color(p.text_muted)
                                            .truncate()
                                            .child(ctx_badge),
                                    )
                                }),
                        )
                    })
                    .when(has_input, |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .h(px(if is_launcher { 38.0 } else { 34.0 }))
                                .px(px(if is_launcher { 12.0 } else { 8.0 }))
                                .gap_2()
                                .when(is_launcher, |s| {
                                    s.bg(p.chrome).border_b_1().border_color(p.border_hairline)
                                })
                                .child(prefix)
                                .child(div().flex_1().min_w_0().child(if is_launcher {
                                    Input::new(&app.modal_input)
                                        .appearance(false)
                                        .small()
                                        .px(px(2.0))
                                        .text_sm()
                                } else {
                                    Input::new(&app.modal_input)
                                        .appearance(false)
                                        .small()
                                        .px(px(2.0))
                                        .text_size(px(12.5))
                                })),
                        )
                    })
                    .when_some(body, |el, b| el.child(b)),
            )
            .into_any_element(),
    )
}

fn prefix_icon_clone(modal: &ModalKind, p: ThemePalette) -> gpui_kit::AnyElement {
    match modal {
        ModalKind::Confirm { .. } => Icon::new(IconName::TriangleAlert)
            .with_size(Size::XSmall)
            .text_color(p.danger)
            .into_any_element(),
        _ => div().into_any_element(),
    }
}
