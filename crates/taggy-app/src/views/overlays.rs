use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    ClipboardItem, Context, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
    px,
};
use taggy_core::{EntryStatus, path::join_rel_path};

use crate::model::{ContextMenuTarget, FlashSeverity, ModalKind};
use crate::state::{QuickJumpItem, QuickTagCandidate, TaggyApp};
use crate::theme::{TAG_PALETTE, ThemePalette, c, palette, parse_hex_color, tag_color_for};
use crate::views::components::{kbd_badge, menu_separator, shortcut_text, tag_pill};

#[cfg(target_os = "macos")]
const MOD: &str = "⌘";
#[cfg(not(target_os = "macos"))]
const MOD: &str = "Ctrl+";

fn reveal_path_on_disk(abs: &std::path::Path, ws_root: &std::path::Path) -> Result<(), String> {
    if !abs.exists() {
        return Err("path does not exist on disk".to_string());
    }
    #[cfg(target_os = "windows")]
    let res = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{}\"", abs.display()))
            .spawn()
            .map(|_| ())
    };
    #[cfg(target_os = "macos")]
    let res = std::process::Command::new("open")
        .arg("-R")
        .arg(abs)
        .spawn()
        .map(|_| ());
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let res = open::that(if abs.is_dir() {
        abs
    } else {
        abs.parent().unwrap_or(ws_root)
    });
    let _ = ws_root;
    res.map_err(|e| format!("reveal failed: {e}"))
}

fn empty_list_row(message: &'static str, p: ThemePalette) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_center()
        .h(px(36.0))
        .text_size(px(12.0))
        .text_color(p.text_muted)
        .child(message)
}

fn footer_hint(items: Vec<(&'static str, &'static str)>, p: ThemePalette) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_end()
        .gap_3()
        .px_2()
        .py_1()
        .border_t_1()
        .border_color(p.border_hairline)
        .bg(p.chrome)
        .children(items.into_iter().map(|(key, label)| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(kbd_badge(key, p))
                .child(div().text_size(px(11.0)).text_color(p.text_muted).child(label))
        }))
}

pub fn render_overlay(
    app: &mut TaggyApp,
    cx: &mut Context<TaggyApp>,
) -> Option<gpui_kit::AnyElement> {
    let modal = app.modal.clone();
    if modal == ModalKind::None {
        return None;
    }

    let p = palette(cx);
    let query = app.modal_input.read(cx).value().to_string();
    let trimmed = query.trim().to_lowercase();
    let cursor = app.modal_cursor;
    let mono_font = cx.theme().mono_font_family.clone();
    let is_launcher = matches!(modal, ModalKind::CommandPalette | ModalKind::QuickJump);

    let (modal_width, title, badge, prefix, has_input): (
        f32,
        String,
        Option<String>,
        gpui_kit::AnyElement,
        bool,
    ) = match &modal {
        ModalKind::QuickTag => {
            let targets = app.selected_or_focused_targets();
            let count = targets.len();
            let (title, item_badge) = if count == 1 {
                let name = taggy_core::path::rel_name(&targets[0].1).to_string();
                ("Tag item".to_string(), Some(name))
            } else if count == 0 {
                ("Tag item".to_string(), None)
            } else {
                (format!("Tag {count} items"), None)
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
        ModalKind::CommandPalette => (
            440.0,
            "Commands".to_string(),
            None,
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.accent)
                .child(">")
                .into_any_element(),
            true,
        ),
        ModalKind::QuickJump => (
            460.0,
            "Quick Jump".to_string(),
            None,
            Icon::new(IconName::Search)
                .with_size(Size::Small)
                .text_color(p.text_muted)
                .into_any_element(),
            true,
        ),
        ModalKind::SwitchWorkspace => (
            460.0,
            "Switch Workspace".to_string(),
            None,
            Icon::new(IconName::Folder)
                .with_size(Size::XSmall)
                .text_color(p.accent)
                .into_any_element(),
            true,
        ),
        ModalKind::NewFolder => (
            360.0,
            "New Folder".to_string(),
            app.active_dir.clone(),
            div()
                .text_xs()
                .text_color(p.text_muted)
                .child("/")
                .into_any_element(),
            true,
        ),
        ModalKind::NewTag(parent_id) => {
            let parent_badge = parent_id.and_then(|pid| app.tag_paths.get(&pid).cloned());
            (
                360.0,
                "New Tag".to_string(),
                parent_badge,
                div()
                    .text_xs()
                    .text_color(p.accent)
                    .child("#")
                    .into_any_element(),
                true,
            )
        }
        ModalKind::RenameTag(tid) => {
            let is_div = app
                .tags
                .iter()
                .find(|t| t.id == *tid)
                .is_some_and(|t| t.is_divider);
            let ctx_badge = app.tag_paths.get(tid).cloned();
            (
                360.0,
                if is_div {
                    "Rename Divider".to_string()
                } else {
                    "Rename Tag".to_string()
                },
                ctx_badge,
                div()
                    .text_xs()
                    .text_color(p.accent)
                    .child("#")
                    .into_any_element(),
                true,
            )
        }
        ModalKind::RecolorTag(tid) => {
            let ctx_badge = app.tag_paths.get(tid).cloned();
            let preview_color = if !trimmed.is_empty() {
                parse_hex_color(&trimmed)
            } else {
                app.tags
                    .iter()
                    .find(|t| t.id == *tid)
                    .and_then(|t| t.color.as_deref())
                    .and_then(parse_hex_color)
            };
            let swatch = div()
                .w(px(14.0))
                .h(px(14.0))
                .flex_shrink_0()
                .rounded(px(3.0))
                .border_1()
                .border_color(p.border_control)
                .bg(preview_color.unwrap_or(p.control))
                .into_any_element();
            (360.0, "Tag Color".to_string(), ctx_badge, swatch, true)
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
                format!("Merge \"{src_name}\" into…"),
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
            420.0,
            "Relink Missing Entry".to_string(),
            None,
            div()
                .text_xs()
                .text_color(p.accent)
                .child("→")
                .into_any_element(),
            true,
        ),
        ModalKind::RenamePath(rel) => {
            let parent_badge = rel.rsplit_once('/').map(|(parent, _)| parent.to_string());
            (
                360.0,
                "Rename".to_string(),
                parent_badge,
                Icon::new(IconName::File)
                    .with_size(Size::XSmall)
                    .text_color(p.text_muted)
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

    let (body, footer): (Option<gpui_kit::AnyElement>, Option<gpui_kit::AnyElement>) = match modal
        .clone()
    {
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

            let el = div()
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
                                .when(candidates.is_empty(), |el| {
                                    el.child(empty_list_row("No matches", p))
                                })
                                .children(candidates.into_iter().enumerate().map(|(i, cand)| {
                                    let target = cand.text().to_string();
                                    let (label, is_create, is_recent, dot_color, is_applied) =
                                        match cand {
                                            QuickTagCandidate::Existing { path, recent } => {
                                                let meta = path_to_meta.get(&path).copied();
                                                let color = meta.map(|(_, col)| p.tag_display_color(col));
                                                let applied = meta.is_some_and(|(tid, _)| {
                                                    applied_all.contains(&tid)
                                                });
                                                (path, false, recent, color, applied)
                                            }
                                            QuickTagCandidate::CreateNew(s) => {
                                                (format!("+ {s}"), true, false, None, false)
                                            }
                                        };
                                    let is_cur = i == cursor;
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
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_1()
                                                .flex_shrink_0()
                                                .when(is_applied, |el| {
                                                    el.child(
                                                        Icon::new(IconName::Check)
                                                            .with_size(Size::XSmall)
                                                            .text_color(p.accent),
                                                    )
                                                })
                                                .when(is_recent, |el| {
                                                    el.child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .px_1()
                                                            .rounded(px(2.0))
                                                            .bg(p.control)
                                                            .text_size(px(11.0))
                                                            .text_color(p.text_muted)
                                                            .child("recent"),
                                                    )
                                                }),
                                        )
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.apply_quick_tag_text(&target, cx);
                                            this.close_modal(window, cx);
                                        }))
                                })),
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
                                        app.tag_colors.get(&tid).copied().unwrap_or_else(|| {
                                            tag_color_for(tag.color.as_deref(), idx)
                                        });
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
                                    .on_remove(
                                        move |_, _, cx| {
                                            e_remove.update(cx, |this, cx| {
                                                this.untag_selected_entries(tid, cx);
                                            });
                                        },
                                    );
                                    if total > 1 {
                                        pill = pill.count_label(format!("{count}/{total}"));
                                    }
                                    pill
                                },
                            )),
                    )
                })
                .into_any_element();
            let hint = footer_hint(
                vec![
                    ("Tab", "complete"),
                    ("Shift+Enter", "add & keep"),
                    ("Enter", "apply"),
                    ("Esc", "close"),
                ],
                p,
            )
            .into_any_element();
            (Some(el), Some(hint))
        }
        ModalKind::CommandPalette => {
            let cmds = app.filtered_commands(&trimmed);
            let el = div()
                .relative()
                .w_full()
                .border_t_1()
                .border_color(p.border_hairline)
                .child(
                    div()
                        .id("cmd-list")
                        .flex()
                        .flex_col()
                        .max_h(px(300.0))
                        .overflow_y_scroll()
                        .track_scroll(&app.modal_scroll)
                        .when(cmds.is_empty(), |el| el.child(empty_list_row("No matches", p)))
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
                                .child(div().min_w_0().truncate().child(cmd.label))
                                .when_some(cmd.shortcut, |el, sc| {
                                    el.child(shortcut_text(sc, mono_font.clone(), p))
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.close_modal(window, cx);
                                    this.run_command(id, window, cx);
                                }))
                        })),
                )
                .vertical_scrollbar(&app.modal_scroll)
                .into_any_element();
            let hint = footer_hint(vec![("Enter", "run"), ("Esc", "close")], p).into_any_element();
            (Some(el), Some(hint))
        }
        ModalKind::QuickJump => {
            let items = app.filtered_quick_jump(&trimmed);
            let el = div()
                .relative()
                .w_full()
                .border_t_1()
                .border_color(p.border_hairline)
                .child(
                    div()
                        .id("qj-list")
                        .flex()
                        .flex_col()
                        .max_h(px(300.0))
                        .overflow_y_scroll()
                        .track_scroll(&app.modal_scroll)
                        .when(items.is_empty(), |el| {
                            el.child(empty_list_row("No matches", p))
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
                        })),
                )
                .vertical_scrollbar(&app.modal_scroll)
                .into_any_element();
            let hint = footer_hint(vec![("Enter", "open"), ("Esc", "close")], p).into_any_element();
            (Some(el), Some(hint))
        }
        ModalKind::SwitchWorkspace => {
            let recents = app.filtered_recent_workspaces(&query);
            let el = div()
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
                                        .when(!is_cur, |el| el.hover(move |s| s.bg(p.control_hover)))
                                        .child(
                                            Icon::new(if exists {
                                                IconName::Folder
                                            } else {
                                                IconName::TriangleAlert
                                            })
                                            .with_size(Size::XSmall)
                                            .flex_shrink_0()
                                            .text_color(if exists {
                                                p.text_muted
                                            } else {
                                                p.warning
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
                                                        .truncate()
                                                        .child(name),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .text_color(p.text_muted)
                                                        .truncate()
                                                        .child(display),
                                                ),
                                        )
                                        .when(!exists, |el| {
                                            el.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px_1()
                                                    .rounded(px(2.0))
                                                    .bg(p.danger_subtle)
                                                    .text_size(px(11.0))
                                                    .text_color(p.warning)
                                                    .child("missing"),
                                            )
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.close_modal(window, cx);
                                            this.open_workspace_path(&path_click, cx);
                                        }))
                                })),
                        )
                        .vertical_scrollbar(&app.modal_scroll),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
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
                                .hover(move |s| s.bg(p.control_hover).border_color(p.accent))
                                .child(Icon::new(IconName::FolderOpen).with_size(Size::XSmall))
                                .child("Open Folder…")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_modal(window, cx);
                                    this.prompt_open_workspace(cx);
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(kbd_badge("Enter", p))
                                        .child(
                                            div().text_size(px(11.0)).text_color(p.text_muted).child("open"),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(kbd_badge("Esc", p))
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(p.text_muted)
                                                .child("close"),
                                        ),
                                ),
                        ),
                )
                .into_any_element();
            (Some(el), None)
        }
        ModalKind::MergeTag(source_id) => {
            let cands = app.merge_candidates(source_id, &query);
            let el = div()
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
                            el.child(empty_list_row("No matches", p))
                        })
                        .children(cands.into_iter().enumerate().map(|(i, (target_id, path))| {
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
                                .when(!is_cur, |el| el.hover(move |s| s.bg(p.control_hover)))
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
                        })),
                )
                .vertical_scrollbar(&app.modal_scroll)
                .into_any_element();
            let hint = footer_hint(vec![("Enter", "merge"), ("Esc", "close")], p).into_any_element();
            (Some(el), Some(hint))
        }
        ModalKind::RelinkEntry(entry_id) => {
            let el = div()
                .flex()
                .items_center()
                .justify_between()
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
                        .child("Browse…")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.pick_relink_target(entry_id, cx);
                        })),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(kbd_badge("Enter", p))
                                .child(div().text_size(px(11.0)).text_color(p.text_muted).child("relink")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(kbd_badge("Esc", p))
                                .child(div().text_size(px(11.0)).text_color(p.text_muted).child("close")),
                        ),
                )
                .into_any_element();
            (Some(el), None)
        }
        ModalKind::RecolorTag(tag_id) => {
            let current_norm = if !trimmed.is_empty() {
                trimmed.trim_start_matches('#').to_string()
            } else {
                app.tags
                    .iter()
                    .find(|t| t.id == tag_id)
                    .and_then(|t| t.color.as_deref())
                    .map(|s| s.trim().trim_start_matches('#').to_lowercase())
                    .unwrap_or_default()
            };
            let el = div()
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_2()
                .border_t_1()
                .border_color(p.border_hairline)
                .children(TAG_PALETTE.iter().enumerate().map(|(i, &hex)| {
                    let hex_bare = format!("{hex:06x}");
                    let hex_str = format!("#{hex_bare}");
                    let is_selected = current_norm == hex_bare;
                    div()
                        .id(SharedString::from(format!("swatch-{i}")))
                        .w(px(20.0))
                        .h(px(20.0))
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .bg(c(hex))
                        .border_2()
                        .border_color(if is_selected {
                            p.text_primary
                        } else {
                            p.border_hairline
                        })
                        .when(!is_selected, |el| {
                            el.hover(move |s| s.border_color(p.text_secondary))
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.recolor_tag(tag_id, Some(hex_str.clone()), cx);
                            this.close_modal(window, cx);
                        }))
                }))
                .child(div().flex_1())
                .child(
                    div()
                        .id("swatch-clear")
                        .px_2()
                        .h(px(20.0))
                        .flex()
                        .items_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .bg(p.control)
                        .border_1()
                        .border_color(p.border_hairline)
                        .text_size(px(11.5))
                        .text_color(p.text_secondary)
                        .hover(move |s| s.bg(p.control_hover).text_color(p.text_primary))
                        .child("Clear")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.recolor_tag(tag_id, None, cx);
                            this.close_modal(window, cx);
                        })),
                )
                .into_any_element();
            let hint =
                footer_hint(vec![("Enter", "apply hex"), ("Esc", "close")], p).into_any_element();
            (Some(el), Some(hint))
        }
        ModalKind::Confirm {
            detail,
            confirm_label,
            action,
            ..
        } => {
            let el = div()
                .flex()
                .flex_col()
                .gap_3()
                .p_3()
                .child(div().text_size(px(12.5)).text_color(p.text_secondary).child(detail))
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
                                .child("Cancel")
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
                .into_any_element();
            let hint =
                footer_hint(vec![("Enter", "confirm"), ("Esc", "cancel")], p).into_any_element();
            (Some(el), Some(hint))
        }
        ModalKind::RenamePath(_)
        | ModalKind::NewFolder
        | ModalKind::NewTag(_)
        | ModalKind::RenameTag(_) => {
            let hint =
                footer_hint(vec![("Enter", "save"), ("Esc", "cancel")], p).into_any_element();
            (None, Some(hint))
        }
    };

    Some(
        div()
            .id("modal-backdrop")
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
                    // Unified title bar (omitted for single-row launcher modals)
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
                    // Input row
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
                    .when_some(body, |el, b| el.child(b))
                    .when_some(footer, |el, f| el.child(f)),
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

pub fn render_context_menu(
    app: &mut TaggyApp,
    viewport: gpui_kit::Size<gpui_kit::Pixels>,
    cx: &mut Context<TaggyApp>,
) -> Option<gpui_kit::AnyElement> {
    let menu = app.context_menu.clone()?;
    let p = palette(cx);
    let menu_w = 184.0_f32;
    let mono_font = cx.theme().mono_font_family.clone();
    let (item_count, sep_count, items): (usize, usize, gpui_kit::AnyElement) = match menu.target {
        ContextMenuTarget::Tag(tid) => {
            let tag_opt = app.tags.iter().find(|t| t.id == tid);
            let is_divider = tag_opt.is_some_and(|t| t.is_divider);
            let current_name = tag_opt.map(|t| t.name.clone()).unwrap_or_default();
            let current_color = tag_opt.and_then(|t| t.color.clone()).unwrap_or_default();
            let parent_id = tag_opt.and_then(|t| t.parent_id);

            if is_divider {
                let el = div()
                    .flex()
                    .flex_col()
                    .child(menu_item(
                        "cm-div-rename",
                        "Rename",
                        None,
                        false,
                        p,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(ModalKind::RenameTag(tid), &current_name, window, cx);
                        }),
                    ))
                    .child(menu_separator(p))
                    .child(menu_item(
                        "cm-div-up",
                        "Move Up",
                        None,
                        false,
                        p,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.nudge_tag_order(tid, -1, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-div-down",
                        "Move Down",
                        None,
                        false,
                        p,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.nudge_tag_order(tid, 1, cx);
                        }),
                    ))
                    .child(menu_separator(p))
                    .child(menu_item(
                        "cm-div-del",
                        "Delete Divider",
                        None,
                        true,
                        p,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.delete_tag(tid, taggy_core::DeleteTagMode::PromoteChildren, cx);
                        }),
                    ))
                    .into_any_element();
                (4, 2, el)
            } else {
                let el = div()
                    .flex()
                    .flex_col()
                    .child(menu_item(
                        "cm-tag-child",
                        "New Child",
                        None,
                        false,
                        p,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(ModalKind::NewTag(Some(tid)), "", window, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-div-below",
                        "Add Divider Below",
                        None,
                        false,
                        p,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.create_divider(parent_id, Some(tid), cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-rename",
                        "Rename",
                        None,
                        false,
                        p,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(ModalKind::RenameTag(tid), &current_name, window, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-color",
                        "Color",
                        None,
                        false,
                        p,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(ModalKind::RecolorTag(tid), &current_color, window, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-merge",
                        "Merge…",
                        None,
                        false,
                        p,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(ModalKind::MergeTag(tid), "", window, cx);
                        }),
                    ))
                    .child(menu_separator(p))
                    .child(menu_item(
                        "cm-tag-up",
                        "Move Up",
                        None,
                        false,
                        p,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.nudge_tag_order(tid, -1, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-down",
                        "Move Down",
                        None,
                        false,
                        p,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.nudge_tag_order(tid, 1, cx);
                        }),
                    ))
                    .child(menu_separator(p))
                    .child(menu_item(
                        "cm-tag-del",
                        "Delete",
                        None,
                        true,
                        p,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.delete_tag(tid, taggy_core::DeleteTagMode::PromoteChildren, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-del-sub",
                        "Delete Subtree…",
                        None,
                        true,
                        p,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.request_delete_tag_subtree(tid, window, cx);
                        }),
                    ))
                    .into_any_element();
                (9, 2, el)
            }
        }
        ContextMenuTarget::TagSidebarEmpty => (
            2,
            0,
            div()
                .flex()
                .flex_col()
                .child(menu_item(
                    "cm-empty-new-tag",
                    "New Tag",
                    None,
                    false,
                    p,
                    cx.listener(|this, _, window, cx| {
                        this.close_context_menu(cx);
                        this.open_modal(ModalKind::NewTag(None), "", window, cx);
                    }),
                ))
                .child(menu_item(
                    "cm-empty-new-div",
                    "New Divider",
                    None,
                    false,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.close_context_menu(cx);
                        this.create_divider(None, None, cx);
                    }),
                ))
                .into_any_element(),
        ),
        ContextMenuTarget::Dir(rel_path) => {
            let rel_open = rel_path.clone();
            let rel_new = rel_path.clone();
            let rel_reveal = rel_path.clone();
            let rel_copy = rel_path;
            let el = div()
                .flex()
                .flex_col()
                .child(menu_item(
                    "cm-dir-open",
                    "Open",
                    None,
                    false,
                    p,
                    cx.listener(move |this, _, _, cx| {
                        this.close_context_menu(cx);
                        if this.active_dir.as_deref() != Some(rel_open.as_str()) {
                            this.set_active_dir(Some(rel_open.clone()), cx);
                        }
                    }),
                ))
                .child(menu_item(
                    "cm-dir-new-folder",
                    "New Folder",
                    None,
                    false,
                    p,
                    cx.listener(move |this, _, window, cx| {
                        this.close_context_menu(cx);
                        if this.active_dir.as_deref() != Some(rel_new.as_str()) {
                            this.set_active_dir(Some(rel_new.clone()), cx);
                        }
                        this.open_modal(ModalKind::NewFolder, "", window, cx);
                    }),
                ))
                .child(menu_separator(p))
                .child(menu_item(
                    "cm-dir-reveal",
                    #[cfg(target_os = "macos")]
                    "Reveal in Finder",
                    #[cfg(not(target_os = "macos"))]
                    "Reveal in File Manager",
                    None,
                    false,
                    p,
                    cx.listener(move |this, _, _, cx| {
                        this.close_context_menu(cx);
                        if let Some(ws) = &this.workspace {
                            let abs = join_rel_path(ws.root(), &rel_reveal);
                            if let Err(err) = reveal_path_on_disk(&abs, ws.root()) {
                                this.set_flash(FlashSeverity::Error, err, cx);
                                cx.notify();
                            }
                        }
                    }),
                ))
                .child(menu_item(
                    "cm-dir-copy-path",
                    "Copy Path",
                    None,
                    false,
                    p,
                    cx.listener(move |this, _, _, cx| {
                        this.close_context_menu(cx);
                        if let Some(ws) = &this.workspace {
                            let abs = join_rel_path(ws.root(), &rel_copy);
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                abs.display().to_string(),
                            ));
                            this.set_flash(FlashSeverity::Info, "copied path", cx);
                            cx.notify();
                        }
                    }),
                ))
                .into_any_element();
            (4, 1, el)
        }
        ContextMenuTarget::Entry(entry) => {
            let rel = entry.rel_path.clone();
            let base = taggy_core::path::rel_name(&rel).to_string();
            let is_missing = entry.status == EntryStatus::Missing;
            let eid = entry.entry_id;
            let sel_count = app.selected_or_focused_targets().len().max(1);
            let multi = sel_count > 1;

            let tag_label = if multi {
                format!("Tag {sel_count} items…")
            } else {
                "Tag…".to_string()
            };
            let copy_label = if multi {
                format!("Copy {sel_count} items")
            } else {
                "Copy File".to_string()
            };
            let copy_path_label = if multi {
                format!("Copy {sel_count} Paths")
            } else {
                "Copy Path".to_string()
            };
            let trash_label = if multi {
                format!("Trash {sel_count} items")
            } else {
                "Trash".to_string()
            };
            let reveal_kbd = format!("{MOD}Alt+R");
            let copy_kbd = format!("{MOD}C");
            let copy_plain_kbd = format!("{MOD}Shift+C");
            #[cfg(target_os = "macos")]
            let trash_kbd = "⌘⌫";
            #[cfg(not(target_os = "macos"))]
            let trash_kbd = "Del";

            let single_missing = !multi && is_missing && eid.is_some();

            if single_missing {
                let missing_id = eid.unwrap();
                let rel_relink = entry.rel_path.clone();
                let el = div()
                    .flex()
                    .flex_col()
                    .child(menu_item(
                        "cm-ent-relink",
                        "Relink…",
                        None,
                        false,
                        p,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(
                                ModalKind::RelinkEntry(missing_id),
                                &rel_relink,
                                window,
                                cx,
                            );
                        }),
                    ))
                    .child(menu_item(
                        "cm-ent-purge",
                        "Purge…",
                        None,
                        true,
                        p,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.request_purge_missing(missing_id, window, cx);
                        }),
                    ))
                    .child(menu_separator(p))
                    .child(menu_item(
                        "cm-ent-tag",
                        tag_label,
                        Some(("T".to_string(), mono_font.clone())),
                        false,
                        p,
                        cx.listener(|this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(ModalKind::QuickTag, "", window, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-ent-copy-path",
                        copy_path_label,
                        Some((copy_plain_kbd, mono_font.clone())),
                        false,
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.copy_plain_paths(cx);
                        }),
                    ))
                    .into_any_element();
                (4, 1, el)
            } else {
                let show_rename = !multi;
                let show_reveal = !multi && !is_missing;

                let mut item_count = 4usize; // Tag, Copy, Copy Path, Trash
                if show_rename {
                    item_count += 1;
                }
                if show_reveal {
                    item_count += 1;
                }

                let el = div()
                    .flex()
                    .flex_col()
                    .child(menu_item(
                        "cm-ent-tag",
                        tag_label,
                        Some(("T".to_string(), mono_font.clone())),
                        false,
                        p,
                        cx.listener(|this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(ModalKind::QuickTag, "", window, cx);
                        }),
                    ))
                    .when(show_rename, |el| {
                        el.child(menu_item(
                            "cm-ent-rename",
                            "Rename",
                            Some(("F2".to_string(), mono_font.clone())),
                            false,
                            p,
                            cx.listener(move |this, _, window, cx| {
                                this.close_context_menu(cx);
                                this.open_modal(
                                    ModalKind::RenamePath(rel.clone()),
                                    &base,
                                    window,
                                    cx,
                                );
                            }),
                        ))
                    })
                    .child(menu_separator(p))
                    .when(show_reveal, |el| {
                        el.child(menu_item(
                            "cm-ent-reveal",
                            #[cfg(target_os = "macos")]
                            "Reveal in Finder",
                            #[cfg(not(target_os = "macos"))]
                            "Reveal in File Manager",
                            Some((reveal_kbd, mono_font.clone())),
                            false,
                            p,
                            cx.listener(|this, _, _, cx| {
                                this.close_context_menu(cx);
                                this.reveal_selected_in_file_manager(cx);
                            }),
                        ))
                    })
                    .child(menu_item(
                        "cm-ent-copy",
                        copy_label,
                        Some((copy_kbd, mono_font.clone())),
                        false,
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.copy_selected_paths(cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-ent-copy-path",
                        copy_path_label,
                        Some((copy_plain_kbd, mono_font.clone())),
                        false,
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.copy_plain_paths(cx);
                        }),
                    ))
                    .child(menu_separator(p))
                    .child(menu_item(
                        "cm-ent-trash",
                        trash_label,
                        Some((trash_kbd.to_string(), mono_font.clone())),
                        true,
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.trash_selected_entries(cx);
                        }),
                    ))
                    .into_any_element();
                (item_count, 2, el)
            }
        }
    };

    let vp_w: f32 = viewport.width.into();
    let vp_h: f32 = viewport.height.into();
    let menu_h = (item_count as f32) * 26.0 + (sep_count as f32) * 9.0 + 10.0;
    let raw_x: f32 = menu.pos.x.into();
    let raw_y: f32 = menu.pos.y.into();
    let left = px(raw_x.clamp(4.0, (vp_w - menu_w - 4.0).max(4.0)));
    let top = px(raw_y.clamp(4.0, (vp_h - menu_h - 4.0).max(4.0)));

    Some(
        div()
            .id("context-menu-backdrop")
            .occlude()
            .cursor_default()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_context_menu(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.close_context_menu(cx);
                }),
            )
            .child(
                div()
                    .id("context-menu-card")
                    .occlude()
                    .cursor_default()
                    .absolute()
                    .left(left)
                    .top(top)
                    .w(px(menu_w))
                    .py_1()
                    .bg(p.overlay)
                    .border_1()
                    .border_color(p.border_control)
                    .rounded(px(6.0))
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_mouse_down(MouseButton::Right, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(items),
            )
            .into_any_element(),
    )
}

fn menu_item(
    id: &'static str,
    label: impl Into<SharedString>,
    shortcut: Option<(String, SharedString)>,
    danger: bool,
    p: ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let label: SharedString = label.into();
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .h(px(26.0))
        .px_2()
        .cursor_pointer()
        .text_size(px(12.5))
        .text_color(if danger { p.danger } else { p.text_primary })
        .hover(move |s| s.bg(if danger { p.danger_subtle } else { p.control_hover }))
        .child(div().min_w_0().truncate().child(label))
        .when_some(shortcut, |el, (sc, mono)| {
            el.child(shortcut_text(&sc, mono, p))
        })
        .on_click(on_click)
}
