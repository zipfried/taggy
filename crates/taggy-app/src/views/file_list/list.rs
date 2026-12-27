use std::path::PathBuf;

use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    AppContext, ClickEvent, Context, ExternalDragPayload, ExternalPaths, FileDragPaths, FontWeight,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, canvas, div, prelude::FluentBuilder, px, rgba,
    uniform_list,
};
use taggy_core::{EntryKind, EntryStatus, SortOrder, path::join_rel_path};

use crate::i18n::{Locale, t};
use crate::model::{
    ContextMenuTarget, DragEntries, InlineEditState, ItemKey, ModalKind, format_bytes,
    format_mtime_local,
};
use crate::state::TaggyApp;
use crate::theme::{ROW_H, ThemePalette, palette, tag_color_for};
use crate::views::components::{tag_pill, text_tooltip};

use super::empty::render_no_items_state;
use super::{
    LIST_HEADER_H, LIST_MIN_NAME_COL_W, LIST_MODIFIED_COL_W, LIST_SIZE_COL_W, MAX_LIST_TAGS,
    entry_icon, render_marquee_overlay,
};
#[derive(Clone, Copy, Debug)]
struct ListColumns {
    tags_width: f32,
    max_tags: usize,
    pill_max_w: f32,
    show_size: bool,
    show_modified: bool,
}

impl ListColumns {
    fn from_width(pane_w: f32) -> Self {
        let show_modified = pane_w >= 540.0;
        let show_size = pane_w >= 280.0;

        let mut reserved = 38.0;
        if show_size {
            reserved += LIST_SIZE_COL_W + 8.0;
        }
        if show_modified {
            reserved += LIST_MODIFIED_COL_W + 8.0;
        }

        let avail_for_tags = pane_w - reserved - LIST_MIN_NAME_COL_W - 8.0;
        let tags_width = if avail_for_tags >= 88.0 {
            let cap = (pane_w - reserved) * 0.44;
            avail_for_tags.min(cap).clamp(88.0, 290.0)
        } else {
            0.0
        };

        let (max_tags, pill_max_w) = if tags_width >= 224.0 {
            (MAX_LIST_TAGS, 92.0)
        } else if tags_width >= 148.0 {
            (2, 78.0)
        } else if tags_width > 0.0 {
            (1, (tags_width - 52.0).max(48.0))
        } else {
            (0, 0.0)
        };

        Self {
            tags_width,
            max_tags,
            pill_max_w,
            show_size,
            show_modified,
        }
    }
}

fn render_list_header(
    sort_order: SortOrder,
    cols: ListColumns,
    loc: Locale,
    p: ThemePalette,
    cx: &mut Context<TaggyApp>,
) -> impl IntoElement {
    let name_ind = match sort_order {
        SortOrder::NameAsc => " ↑",
        SortOrder::NameDesc => " ↓",
        _ => "",
    };
    let size_ind = match sort_order {
        SortOrder::SizeAsc => " ↑",
        SortOrder::SizeDesc => " ↓",
        _ => "",
    };
    let date_ind = match sort_order {
        SortOrder::ModifiedAsc => " ↑",
        SortOrder::ModifiedDesc => " ↓",
        _ => "",
    };
    let name_active = matches!(sort_order, SortOrder::NameAsc | SortOrder::NameDesc);
    let size_active = matches!(sort_order, SortOrder::SizeAsc | SortOrder::SizeDesc);
    let date_active = matches!(sort_order, SortOrder::ModifiedAsc | SortOrder::ModifiedDesc);

    div()
        .id("list-col-header")
        .flex()
        .flex_shrink_0()
        .items_center()
        .w_full()
        .h(px(LIST_HEADER_H))
        .pl(px(10.0))
        .pr(px(10.0))
        .gap_2()
        .border_b_1()
        .border_color(p.border_hairline)
        .bg(p.chrome)
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .child(
            div()
                .id("col-sort-name")
                .flex_1()
                .min_w(px(100.0))
                .cursor_pointer()
                .text_color(if name_active {
                    p.text_secondary
                } else {
                    p.text_muted
                })
                .hover(move |s| s.text_color(p.text_primary))
                .child(format!("{}{name_ind}", t(loc, "Name", "名称")))
                .on_click(cx.listener(|this, _, _, cx| {
                    let next = toggle_name_sort(this.sort_order);
                    this.set_sort_order(next, cx);
                })),
        )
        .when(cols.tags_width > 0.0, |el| {
            el.child(
                div()
                    .w(px(cols.tags_width))
                    .flex_shrink_0()
                    .text_color(p.text_muted)
                    .child(t(loc, "Tags", "标签")),
            )
        })
        .when(cols.show_size, |el| {
            el.child(
                div()
                    .id("col-sort-size")
                    .w(px(LIST_SIZE_COL_W))
                    .flex_shrink_0()
                    .flex()
                    .justify_end()
                    .cursor_pointer()
                    .text_color(if size_active {
                        p.text_secondary
                    } else {
                        p.text_muted
                    })
                    .hover(move |s| s.text_color(p.text_primary))
                    .child(format!("{}{size_ind}", t(loc, "Size", "大小")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let next = toggle_size_sort(this.sort_order);
                        this.set_sort_order(next, cx);
                    })),
            )
        })
        .when(cols.show_modified, |el| {
            el.child(
                div()
                    .id("col-sort-date")
                    .w(px(LIST_MODIFIED_COL_W))
                    .flex_shrink_0()
                    .flex()
                    .justify_end()
                    .cursor_pointer()
                    .text_color(if date_active {
                        p.text_secondary
                    } else {
                        p.text_muted
                    })
                    .hover(move |s| s.text_color(p.text_primary))
                    .child(format!("{}{date_ind}", t(loc, "Modified", "修改时间")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let next = toggle_modified_sort(this.sort_order);
                        this.set_sort_order(next, cx);
                    })),
            )
        })
}

pub(crate) fn toggle_name_sort(current: SortOrder) -> SortOrder {
    match current {
        SortOrder::NameAsc => SortOrder::NameDesc,
        _ => SortOrder::NameAsc,
    }
}

pub(crate) fn toggle_size_sort(current: SortOrder) -> SortOrder {
    match current {
        SortOrder::SizeDesc => SortOrder::SizeAsc,
        _ => SortOrder::SizeDesc,
    }
}

pub(crate) fn toggle_modified_sort(current: SortOrder) -> SortOrder {
    match current {
        SortOrder::ModifiedDesc => SortOrder::ModifiedAsc,
        _ => SortOrder::ModifiedDesc,
    }
}

pub(super) fn render_file_list(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    let p = palette(cx);
    let loc = app.locale();
    let browse_mode = app.is_browse_mode(cx);
    let is_empty = app.items.is_empty();
    let count = app.items.len();
    let ws_root: Option<PathBuf> = app.workspace.as_ref().map(|w| w.root().to_path_buf());
    let sort_order = app.sort_order;
    let cols = ListColumns::from_width(app.main_pane_width);
    let mono_font = cx.theme().mono_font_family.clone();

    let new_folder_inline = matches!(app.inline_edit, Some(InlineEditState::NewFolder { .. }));

    div()
        .id("file-list-wrap")
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .h_full()
        .bg(p.canvas)
        .child(render_list_header(sort_order, cols, loc, p, cx))
        .when(new_folder_inline, |el| {
            el.child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .w_full()
                    .h(px(ROW_H))
                    .pl_2()
                    .pr(px(10.0))
                    .gap_2()
                    .bg(p.selected)
                    .border_l_2()
                    .border_color(p.accent)
                    .child(
                        Icon::new(IconName::Folder)
                            .with_size(Size::XSmall)
                            .flex_shrink_0()
                            .text_color(p.accent),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&app.inline_edit_input)
                                .appearance(false)
                                .small()
                                .text_size(px(13.0)),
                        ),
                    ),
            )
        })
        .when(is_empty && !new_folder_inline, |el| {
            el.child(
                div()
                    .id("file-list-empty-canvas")
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .drag_over::<ExternalPaths>(move |s, _, _, _| {
                        s.bg(p.accent_subtle).border_1().border_color(p.accent)
                    })
                    .on_drop(cx.listener(|this, ext: &ExternalPaths, _, cx| {
                        this.import_external_paths(ext.paths(), None, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_context_menu(
                                ContextMenuTarget::CanvasEmpty,
                                ev.position,
                                cx,
                            );
                        }),
                    )
                    .child(render_no_items_state(browse_mode, loc, cx)),
            )
        })
        .when(!is_empty, |el| {
            let root_for_rows = ws_root.clone();
            let mono_for_rows = mono_font.clone();
            let canvas_bounds = app.file_canvas_bounds.clone();
            let marquee_overlay = render_marquee_overlay(app, p);
            el.child(
                div()
                    .id("file-list-canvas")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .drag_over::<ExternalPaths>(move |s, _, _, _| {
                        s.bg(p.accent_subtle).border_1().border_color(p.accent)
                    })
                    .on_drop(cx.listener(|this, ext: &ExternalPaths, _, cx| {
                        this.import_external_paths(ext.paths(), None, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                            this.focus_handle.focus(window, cx);
                            if this.item_mouse_down_pos.take() == Some(ev.position) {
                                return;
                            }
                            let additive = ev.modifiers.shift
                                || ev.modifiers.control
                                || ev.modifiers.platform;
                            this.start_marquee(ev.position, additive, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_context_menu(
                                ContextMenuTarget::CanvasEmpty,
                                ev.position,
                                cx,
                            );
                        }),
                    )
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                canvas_bounds.set(Some(bounds));
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .child(
                        uniform_list(
                            "file-list",
                            count,
                            cx.processor(
                                move |this: &mut TaggyApp,
                                      range: std::ops::Range<usize>,
                                      _,
                                      cx| {
                                    let mut rows = Vec::with_capacity(range.len());
                                    let root_ref = root_for_rows.as_deref();

                                    for idx in range {
                                        let Some(item) = this.items.get(idx).cloned() else {
                                            continue;
                                        };
                                        let key = ItemKey::from_browse(&item);
                                        let is_selected = this.selected_keys.contains(&key);
                                        let is_focused = this.focused_index == Some(idx);
                                        let is_missing = item.status == EntryStatus::Missing;
                                        let rel = item.rel_path.clone();
                                        let kind = item.kind;
                                        let eid_opt = item.entry_id;

                                        let (icon, icon_color) =
                                            entry_icon(&rel, kind, is_missing, p);

                                        let drag_items =
                                            if is_selected && !this.selected_keys.is_empty() {
                                                this.selected_or_focused_targets()
                                            } else {
                                                vec![(eid_opt, rel.clone(), kind)]
                                            };
                                        let drag_label = if drag_items.len() == 1 {
                                            taggy_core::path::rel_name(&rel).to_string()
                                        } else {
                                            format!("{} items", drag_items.len())
                                        };
                                        let drag_payload = DragEntries {
                                            items: drag_items,
                                            label: drag_label,
                                        };
                                        let root_for_drag = root_ref.map(PathBuf::from);

                                        let ordered_tags =
                                            this.tags_in_library_order(&item.explicit_tags);
                                        let visible_tags: Vec<_> = ordered_tags
                                            .iter()
                                            .take(cols.max_tags)
                                            .enumerate()
                                            .map(|(ti, &tid)| {
                                                let label = this
                                                    .display_tag_names
                                                    .get(&tid)
                                                    .cloned()
                                                    .unwrap_or_default();
                                                let dot_color = this
                                                    .tag_colors
                                                    .get(&tid)
                                                    .copied()
                                                    .unwrap_or_else(|| tag_color_for(None, ti));
                                                (tid, label, dot_color)
                                            })
                                            .collect();
                                        let overflow_count =
                                            ordered_tags.len().saturating_sub(cols.max_tags);
                                        let overflow_tooltip = if overflow_count > 0 {
                                            Some(
                                                ordered_tags[cols.max_tags..]
                                                    .iter()
                                                    .filter_map(|tid| {
                                                        this.display_tag_names.get(tid)
                                                    })
                                                    .cloned()
                                                    .collect::<Vec<_>>()
                                                    .join(", "),
                                            )
                                        } else {
                                            None
                                        };

                                        let size_text = if is_missing {
                                            String::new()
                                        } else if kind == EntryKind::Dir {
                                            "—".to_string()
                                        } else {
                                            item.size.map(format_bytes).unwrap_or_default()
                                        };
                                        let mtime_text = if is_missing || kind == EntryKind::Dir {
                                            "—".to_string()
                                        } else {
                                            item.mtime_ms
                                                .map(format_mtime_local)
                                                .unwrap_or_else(|| "—".to_string())
                                        };

                                        let file_name =
                                            taggy_core::path::rel_name(&rel).to_string();
                                        let dir_prefix = if !browse_mode {
                                            rel.rsplit_once('/').map(|(d, _)| format!("{d}/"))
                                        } else {
                                            None
                                        };

                                        let row_group = SharedString::from(format!("row-grp-{idx}"));
                                        let item_for_menu = item.clone();
                                        let rel_for_relink = rel.clone();

                                        let row = div()
                                            .id(SharedString::from(format!("row-{rel}")))
                                            .group(row_group.clone())
                                            .flex()
                                            .items_center()
                                            .w_full()
                                            .h(px(ROW_H))
                                            .pl_2()
                                            .pr(px(10.0))
                                            .gap_2()
                                            .border_l_2()
                                            .border_color(if is_focused {
                                                p.accent
                                            } else {
                                                rgba(0x00000000).into()
                                            })
                                            .cursor_pointer()
                                            .bg(if is_selected { p.selected } else { p.canvas })
                                            .hover(move |s| {
                                                if is_selected {
                                                    s
                                                } else {
                                                    s.bg(p.control_hover)
                                                }
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(
                                                    |this, ev: &MouseDownEvent, _, _| {
                                                        this.item_mouse_down_pos
                                                            .set(Some(ev.position));
                                                    },
                                                ),
                                            )
                                            .on_mouse_down(
                                                MouseButton::Right,
                                                cx.listener(
                                                    move |this, ev: &MouseDownEvent, _, cx| {
                                                        cx.stop_propagation();
                                                        let k =
                                                            ItemKey::from_browse(&item_for_menu);
                                                        if !this.selected_keys.contains(&k) {
                                                            this.select_row(idx, false, false, cx);
                                                        }
                                                        this.open_context_menu(
                                                            ContextMenuTarget::Entry(
                                                                item_for_menu.clone(),
                                                            ),
                                                            ev.position,
                                                            cx,
                                                        );
                                                    },
                                                ),
                                            )
                                            .on_drag(drag_payload, |drag, _, _, cx| {
                                                cx.new(|_| drag.clone())
                                            })
                                            .external_drag_payload(
                                                move |drag: &DragEntries, _, _| {
                                                    let root = root_for_drag.as_ref()?;
                                                    let files: Vec<(PathBuf, bool)> = drag
                                                        .items
                                                        .iter()
                                                        .map(|(_, r, k)| {
                                                            (
                                                                crate::platform::display_path(
                                                                    &join_rel_path(root, r),
                                                                ),
                                                                *k == EntryKind::Dir,
                                                            )
                                                        })
                                                        .filter(|(path, _)| path.exists())
                                                        .collect();
                                                    if files.is_empty() {
                                                        None
                                                    } else {
                                                        Some(ExternalDragPayload::Files(
                                                            FileDragPaths::new(files),
                                                        ))
                                                    }
                                                },
                                            )
                                            .on_click(cx.listener(
                                                move |this, ev: &ClickEvent, _, cx| {
                                                    let mods = ev.modifiers();
                                                    if ev.click_count() >= 2 {
                                                        this.select_row(idx, false, false, cx);
                                                        this.open_selected_entry(cx);
                                                    } else {
                                                        this.select_row(
                                                            idx,
                                                            mods.shift,
                                                            mods.platform || mods.control,
                                                            cx,
                                                        );
                                                    }
                                                },
                                            ))
                                            .child(if is_missing {
                                                div()
                                                    .w(px(14.0))
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .child(
                                                        div()
                                                            .w(px(6.0))
                                                            .h(px(6.0))
                                                            .rounded_full()
                                                            .bg(p.warning),
                                                    )
                                                    .into_any_element()
                                            } else {
                                                icon.with_size(Size::XSmall)
                                                    .flex_shrink_0()
                                                    .text_color(icon_color)
                                                    .into_any_element()
                                            })
                                            .child(
                                                if matches!(
                                                    &this.inline_edit,
                                                    Some(InlineEditState::RenamePath(r)) if r == &rel
                                                ) {
                                                    div()
                                                        .flex_1()
                                                        .min_w(px(100.0))
                                                        .child(
                                                            Input::new(&this.inline_edit_input)
                                                                .appearance(false)
                                                                .small()
                                                                .text_size(px(13.0)),
                                                        )
                                                        .into_any_element()
                                                } else {
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .flex_1()
                                                        .min_w(px(100.0))
                                                        .gap_1()
                                                        .overflow_hidden()
                                                        .child(
                                                            div()
                                                                .min_w_0()
                                                                .flex_shrink(0.5)
                                                                .text_size(px(13.0))
                                                                .text_color(if is_missing {
                                                                    p.text_muted
                                                                } else {
                                                                    p.text_primary
                                                                })
                                                                .when(is_missing, |s| {
                                                                    s.line_through()
                                                                })
                                                                .truncate()
                                                                .child(file_name),
                                                        )
                                                        .when_some(dir_prefix, |el, dp| {
                                                            el.child(
                                                                div()
                                                                    .flex_shrink(1.0)
                                                                    .min_w_0()
                                                                    .text_size(px(11.5))
                                                                    .text_color(p.text_muted)
                                                                    .truncate()
                                                                    .child(dp),
                                                            )
                                                        })
                                                        .into_any_element()
                                                },
                                            )
                                            .when(is_missing && eid_opt.is_some(), |el| {
                                                let missing_id = eid_opt.unwrap();
                                                el.child(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "row-relink-{missing_id}"
                                                        )))
                                                        .flex_shrink_0()
                                                        .px_2()
                                                        .h(px(20.0))
                                                        .flex()
                                                        .items_center()
                                                        .rounded(px(4.0))
                                                        .cursor_pointer()
                                                        .bg(p.warning_subtle)
                                                        .text_size(px(11.0))
                                                        .text_color(p.warning)
                                                        .hover(move |s| s.opacity(0.85))
                                                        .child("Relink")
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                cx.stop_propagation();
                                                                this.open_modal(
                                                                    ModalKind::RelinkEntry(
                                                                        missing_id,
                                                                    ),
                                                                    &rel_for_relink,
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                            })
                                            .when(cols.tags_width > 0.0, |el| {
                                                el.child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .w(px(cols.tags_width))
                                                        .flex_shrink_0()
                                                        .overflow_hidden()
                                                        .when_some(eid_opt, |e, tag_eid| {
                                                            e.when(
                                                                !visible_tags.is_empty(),
                                                                |row_tags| {
                                                                    row_tags
                                                                        .children(
                                                                            visible_tags
                                                                                .into_iter()
                                                                                .map(
                                                                                    |(
                                                                                        tid,
                                                                                        label,
                                                                                        dot,
                                                                                    )| {
                                                                                        tag_pill(
                                                                                            format!(
                                                                                                "epill-{tag_eid}-{tid}"
                                                                                            ),
                                                                                            label,
                                                                                            dot,
                                                                                        )
                                                                                        .compact(
                                                                                            true,
                                                                                        )
                                                                                        .max_w(px(
                                                                                            cols.pill_max_w,
                                                                                        ))
                                                                                        .on_click(
                                                                                            cx.listener(
                                                                                                move |this, ev: &ClickEvent, _, cx| {
                                                                                                    cx.stop_propagation();
                                                                                                    let mods = ev.modifiers();
                                                                                                    this.set_tag_filter(tid, mods.shift, mods.alt, cx);
                                                                                                },
                                                                                            ),
                                                                                        )
                                                                                        .on_remove(
                                                                                            cx.listener(
                                                                                                move |this, ev: &ClickEvent, _, cx| {
                                                                                                    if ev.modifiers().shift {
                                                                                                        this.promote_entry_tag(tag_eid, tid, cx);
                                                                                                    } else {
                                                                                                        this.untag_entry(tag_eid, tid, cx);
                                                                                                    }
                                                                                                },
                                                                                            ),
                                                                                        )
                                                                                    },
                                                                                ),
                                                                        )
                                                                        .when(
                                                                            overflow_count > 0,
                                                                            |row_tags| {
                                                                                let tip = overflow_tooltip
                                                                                    .clone()
                                                                                    .unwrap_or_default();
                                                                                row_tags.child(
                                                                                    div()
                                                                                        .id(SharedString::from(format!("epill-more-{tag_eid}")))
                                                                                        .flex_shrink_0()
                                                                                        .h(px(18.0))
                                                                                        .px(px(5.0))
                                                                                        .flex()
                                                                                        .items_center()
                                                                                        .rounded(px(4.0))
                                                                                        .bg(p.control)
                                                                                        .text_size(px(11.0))
                                                                                        .text_color(p.text_muted)
                                                                                        .tooltip(text_tooltip(tip))
                                                                                        .child(format!("+{overflow_count}")),
                                                                                )
                                                                            },
                                                                        )
                                                                },
                                                            )
                                                        })
                                                        .child(
                                                            div()
                                                                .id(SharedString::from(format!(
                                                                    "row-qtag-{idx}"
                                                                )))
                                                                .flex_shrink_0()
                                                                .w(px(18.0))
                                                                .h(px(18.0))
                                                                .rounded(px(4.0))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .opacity(0.0)
                                                                .group_hover(row_group, |s| {
                                                                    s.opacity(1.0)
                                                                })
                                                                .text_color(p.text_muted)
                                                                .hover(move |s| {
                                                                    s.bg(p.control_hover)
                                                                        .text_color(p.accent)
                                                                })
                                                                .tooltip(text_tooltip("Tag (T)"))
                                                                .child(
                                                                    Icon::new(IconName::Plus)
                                                                        .with_size(Size::Size(px(
                                                                            11.0,
                                                                        ))),
                                                                )
                                                                .on_click(cx.listener(
                                                                    move |this, _, window, cx| {
                                                                        cx.stop_propagation();
                                                                        this.select_row(
                                                                            idx, false, false, cx,
                                                                        );
                                                                        this.open_modal(
                                                                            ModalKind::QuickTag,
                                                                            "",
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                )),
                                                        ),
                                                )
                                            })
                                            .when(cols.show_size, |el| {
                                                el.child(
                                                    div()
                                                        .w(px(LIST_SIZE_COL_W))
                                                        .flex_shrink_0()
                                                        .flex()
                                                        .justify_end()
                                                        .font_family(mono_for_rows.clone())
                                                        .text_size(px(11.5))
                                                        .text_color(p.text_muted)
                                                        .child(size_text),
                                                )
                                            })
                                            .when(cols.show_modified, |el| {
                                                el.child(
                                                    div()
                                                        .w(px(LIST_MODIFIED_COL_W))
                                                        .flex_shrink_0()
                                                        .flex()
                                                        .justify_end()
                                                        .font_family(mono_for_rows.clone())
                                                        .text_size(px(11.5))
                                                        .text_color(p.text_muted)
                                                        .child(mtime_text),
                                                )
                                            });
                                        rows.push(row.into_any_element());
                                    }
                                    rows
                                },
                            ),
                        )
                        .size_full()
                        .track_scroll(&app.list_scroll),
                    )
                    .when_some(marquee_overlay, |el, ov| el.child(ov))
                    .vertical_scrollbar(&app.list_scroll),
            )
        })
}
