use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    AppContext, ClickEvent, Context, ExternalDragPayload, FileDragPaths, FontWeight, Image,
    ImageFormat, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ObjectFit,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, StyledImage, div, img,
    prelude::FluentBuilder, px, rgba, uniform_list,
};
use taggy_core::{EntryKind, EntryStatus, SortOrder, path::join_rel_path};

use crate::model::{
    ContextMenuTarget, DragEntries, InlineEditState, ItemKey, ModalKind, ViewMode, format_bytes,
    format_mtime_local,
};
use crate::preview::{PreviewKind, format_duration};
use crate::state::TaggyApp;
use crate::theme::{GRID_GAP, ROW_H, ThemePalette, palette, tag_color_for};

use super::components::{empty_state, tag_pill, text_tooltip};

const MAX_LIST_TAGS: usize = 3;
const GRID_FOOTER_H: f32 = 46.0;
const LIST_HEADER_H: f32 = 22.0;
const LIST_SIZE_COL_W: f32 = 58.0;
const LIST_MODIFIED_COL_W: f32 = 112.0;
const LIST_MIN_NAME_COL_W: f32 = 150.0;

const APP_ICON_PNG: &[u8] = include_bytes!("../../../../assets/icon.png");

fn brand_icon_image() -> Arc<Image> {
    static ICON: OnceLock<Arc<Image>> = OnceLock::new();
    ICON.get_or_init(|| Arc::new(Image::from_bytes(ImageFormat::Png, APP_ICON_PNG.to_vec())))
        .clone()
}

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

pub fn render_main_pane(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    if app.workspace.is_none() {
        return render_empty_or_uninitialized(app, cx).into_any_element();
    }
    match app.view_mode {
        ViewMode::List => render_file_list(app, cx).into_any_element(),
        ViewMode::Grid => render_thumbnail_grid(app, cx).into_any_element(),
    }
}

fn render_empty_or_uninitialized(
    app: &mut TaggyApp,
    cx: &mut Context<TaggyApp>,
) -> impl IntoElement {
    let p = palette(cx);
    let uninit = app.uninitialized_dir.clone();
    let recent = app.recent.recent.clone();

    div()
        .flex()
        .flex_col()
        .flex_1()
        .h_full()
        .items_center()
        .justify_center()
        .gap_4()
        .bg(p.canvas)
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .child(img(brand_icon_image()).w(px(56.0)).h(px(56.0)))
                .child(
                    div()
                        .text_size(px(18.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child("Taggy"),
                ),
        )
        .when_some(uninit, |el, dir| {
            let label = dir.display().to_string();
            el.child(
                div()
                    .px_3()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(p.chrome)
                    .border_1()
                    .border_color(p.border_hairline)
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child(label),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(action_btn(
                        "btn-init-ws",
                        "Initialize Workspace",
                        true,
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.init_current_dir(cx);
                        }),
                    ))
                    .child(action_btn(
                        "btn-open-other",
                        "Open Folder…",
                        false,
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.prompt_open_workspace(cx);
                        }),
                    )),
            )
        })
        .when(app.uninitialized_dir.is_none(), |el| {
            el.child(action_btn(
                "btn-open-ws",
                "Open Folder…",
                true,
                p,
                cx.listener(|this, _, _, cx| {
                    this.prompt_open_workspace(cx);
                }),
            ))
            .when(!recent.is_empty(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .w(px(400.0))
                        .mt_1()
                        .border_1()
                        .border_color(p.border_hairline)
                        .rounded(px(6.0))
                        .bg(p.chrome)
                        .overflow_hidden()
                        .children(recent.into_iter().enumerate().map(|(i, path)| {
                            let exists = path.is_dir();
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string());
                            let path_str = path.display().to_string();
                            let open_path = path.clone();
                            let remove_path = path.clone();
                            let recent_group = SharedString::from(format!("recent-row-{i}"));
                            div()
                                .id(SharedString::from(format!("recent-{i}")))
                                .group(recent_group.clone())
                                .flex()
                                .items_center()
                                .h(px(34.0))
                                .px_3()
                                .gap_2()
                                .cursor_pointer()
                                .when(i > 0, |s| s.border_t_1().border_color(p.border_hairline))
                                .hover(move |s| s.bg(p.control_hover))
                                .child(
                                    Icon::new(IconName::Folder)
                                        .with_size(Size::XSmall)
                                        .flex_shrink_0()
                                        .text_color(if exists {
                                            p.text_muted
                                        } else {
                                            p.text_muted.opacity(0.55)
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(13.0))
                                        .text_color(if exists {
                                            p.text_primary
                                        } else {
                                            p.text_muted
                                        })
                                        .when(!exists, |s| s.line_through())
                                        .child(name),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(11.5))
                                        .text_color(p.text_muted)
                                        .when(!exists, |s| s.opacity(0.65))
                                        .truncate()
                                        .child(path_str),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("recent-delete-{i}")))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .flex_shrink_0()
                                        .w(px(20.0))
                                        .h(px(20.0))
                                        .rounded(px(3.0))
                                        .cursor_pointer()
                                        .text_color(p.text_muted)
                                        .opacity(0.0)
                                        .group_hover(recent_group, |s| s.opacity(1.0))
                                        .hover(move |s| {
                                            s.bg(p.control_hover).text_color(p.text_primary)
                                        })
                                        .tooltip(text_tooltip("Remove from recent"))
                                        .child("×")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.remove_recent_workspace(&remove_path, cx);
                                        })),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_workspace_path(&open_path, cx);
                                }))
                        })),
                )
            })
        })
}

fn render_no_items_state(browse_mode: bool, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    div()
        .flex()
        .flex_1()
        .items_center()
        .justify_center()
        .child(if browse_mode {
            empty_state(IconName::FolderOpen, "Empty folder", None)
        } else {
            empty_state(IconName::Search, "No matching files", None).action(
                "btn-clear-filters",
                "Clear filters",
                cx.listener(|this, _, window, cx| {
                    this.clear_all_filters(window, cx);
                }),
            )
        })
}

fn render_list_header(
    sort_order: SortOrder,
    cols: ListColumns,
    p: ThemePalette,
    cx: &mut Context<TaggyApp>,
) -> impl IntoElement {
    let name_ind = match sort_order {
        SortOrder::NameAsc => " ↑",
        SortOrder::NameDesc => " ↓",
        _ => "",
    };
    let size_ind = if sort_order == SortOrder::SizeDesc {
        " ↓"
    } else {
        ""
    };
    let date_ind = if sort_order == SortOrder::ModifiedDesc {
        " ↓"
    } else {
        ""
    };
    let name_active = matches!(sort_order, SortOrder::NameAsc | SortOrder::NameDesc);
    let size_active = sort_order == SortOrder::SizeDesc;
    let date_active = sort_order == SortOrder::ModifiedDesc;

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
                .child(format!("Name{name_ind}"))
                .on_click(cx.listener(|this, _, _, cx| {
                    let next = match this.sort_order {
                        SortOrder::NameAsc => SortOrder::NameDesc,
                        _ => SortOrder::NameAsc,
                    };
                    this.set_sort_order(next, cx);
                })),
        )
        .when(cols.tags_width > 0.0, |el| {
            el.child(
                div()
                    .w(px(cols.tags_width))
                    .flex_shrink_0()
                    .text_color(p.text_muted)
                    .child("Tags"),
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
                    .child(format!("Size{size_ind}"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let next = if this.sort_order == SortOrder::SizeDesc {
                            SortOrder::NameAsc
                        } else {
                            SortOrder::SizeDesc
                        };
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
                    .child(format!("Modified{date_ind}"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let next = if this.sort_order == SortOrder::ModifiedDesc {
                            SortOrder::NameAsc
                        } else {
                            SortOrder::ModifiedDesc
                        };
                        this.set_sort_order(next, cx);
                    })),
            )
        })
}

fn render_file_list(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    let p = palette(cx);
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
        .child(render_list_header(sort_order, cols, p, cx))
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
            el.child(render_no_items_state(browse_mode, cx))
        })
        .when(!is_empty, |el| {
            let root_for_rows = ws_root.clone();
            let mono_for_rows = mono_font.clone();
            el.child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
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
                                                                join_rel_path(root, r),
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
                    .vertical_scrollbar(&app.list_scroll),
            )
        })
}

fn direct_child_count(path_index: &[taggy_core::ScannedItem], dir_rel: &str) -> usize {
    let prefix = format!("{dir_rel}/");
    path_index
        .iter()
        .filter(|it| {
            if let Some(rest) = it.rel_path.strip_prefix(&prefix) {
                !rest.is_empty() && !rest.contains('/')
            } else {
                false
            }
        })
        .count()
}

/// Virtualized thumbnail grid powered by `uniform_list` chunked into rows of `grid_cols`.
/// Only visible cards are rendered and only visible images trigger thumbnail generation.
fn render_thumbnail_grid(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    let p = palette(cx);
    let cols = app.grid_cols.max(1);
    let cell_w = app.grid_cell_w;
    let max_dots: usize = if cell_w < 145.0 {
        3
    } else if cell_w < 185.0 {
        4
    } else {
        5
    };
    let thumb_h = (cell_w * 0.68).round().max(80.0);
    let card_h = thumb_h + GRID_FOOTER_H;
    let row_h = card_h + GRID_GAP;
    let grid_cover = app.grid_cover;
    let mono_font = cx.theme().mono_font_family.clone();
    let browse_mode = app.is_browse_mode(cx);
    let is_empty = app.items.is_empty();
    let new_folder_inline = matches!(app.inline_edit, Some(InlineEditState::NewFolder { .. }));
    let total_slots = app.items.len();
    let row_count = total_slots.div_ceil(cols);
    let ws_root: Option<PathBuf> = app.workspace.as_ref().map(|w| w.root().to_path_buf());

    div()
        .id("file-grid-wrap")
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .h_full()
        .bg(p.canvas)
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
            el.child(render_no_items_state(browse_mode, cx))
        })
        .when(!is_empty, |el| {
            el.child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .size_full()
                            .pl(px(GRID_GAP))
                            .pr(px(GRID_GAP))
                            .pt(px(GRID_GAP))
                            .child(
                                uniform_list(
                                    "file-grid",
                                    row_count,
                                    cx.processor(
                                        move |this: &mut TaggyApp,
                                              range: std::ops::Range<usize>,
                                              _,
                                              cx| {
                                            let start_item = range.start * cols;
                                            let end_item =
                                                (range.end * cols).min(this.items.len());
                                            if start_item < end_item {
                                                this.request_thumbnails_for_slice(
                                                    start_item..end_item,
                                                    cx,
                                                );
                                            }

                                            let mut out_rows = Vec::with_capacity(range.len());
                                            for row_idx in range {
                                                let base = row_idx * cols;
                                                let mut cards = Vec::with_capacity(cols);
                                                for col in 0..cols {
                                                    let idx = base + col;
                                                    let Some(item) = this.items.get(idx).cloned()
                                                    else {
                                                        cards.push(
                                                            div()
                                                                .flex_1()
                                                                .h(px(card_h))
                                                                .into_any_element(),
                                                        );
                                                        continue;
                                                    };
                                                    let key = ItemKey::from_browse(&item);
                                                    let is_selected =
                                                        this.selected_keys.contains(&key);
                                                    let is_focused =
                                                        this.focused_index == Some(idx);
                                                    let is_missing =
                                                        item.status == EntryStatus::Missing;
                                                    let rel = item.rel_path.clone();
                                                    let name = taggy_core::path::rel_name(&rel)
                                                        .to_string();
                                                    let is_dir = item.kind == EntryKind::Dir;
                                                    let thumb =
                                                        this.preview.thumb_paths.get(&rel).cloned();
                                                    let has_thumb = thumb.is_some();
                                                    let is_pending = !has_thumb
                                                        && this
                                                            .preview
                                                            .pending_thumbs
                                                            .contains(&rel);
                                                    let preview_kind =
                                                        PreviewKind::classify(&rel, is_dir);
                                                    let is_video =
                                                        preview_kind == PreviewKind::Video;
                                                    let is_audio =
                                                        preview_kind == PreviewKind::Audio;
                                                    let duration_badge = if is_video || is_audio {
                                                        this.index
                                                            .media_meta_cache
                                                            .get(&rel)
                                                            .and_then(|m| m.duration_ms)
                                                            .filter(|&ms| ms > 0)
                                                            .map(|ms| {
                                                                format_duration(ms as f32 / 1000.0)
                                                            })
                                                    } else {
                                                        None
                                                    };
                                                    let (icon, icon_color) =
                                                        entry_icon(&rel, item.kind, is_missing, p);

                                                    let folder_count = if is_dir && !is_missing {
                                                        Some(direct_child_count(
                                                            &this.index.path_index,
                                                            &rel,
                                                        ))
                                                    } else {
                                                        None
                                                    };

                                                    // Footer line 2 right metadata: subfolder when filtering, size when browsing
                                                    let meta_right = if is_missing {
                                                        None
                                                    } else if !browse_mode {
                                                        rel.rsplit_once('/')
                                                            .map(|(d, _)| d.to_string())
                                                    } else if is_dir {
                                                        folder_count
                                                            .filter(|&c| c > 0)
                                                            .map(|c| format!("{c}"))
                                                    } else {
                                                        item.size.map(format_bytes)
                                                    };

                                                    let ordered_tags = this
                                                        .tags_in_library_order(&item.explicit_tags);
                                                    let dot_items: Vec<_> = ordered_tags
                                                        .iter()
                                                        .take(max_dots)
                                                        .enumerate()
                                                        .map(|(ti, &tid)| {
                                                            let label = this
                                                                .display_tag_names
                                                                .get(&tid)
                                                                .cloned()
                                                                .unwrap_or_default();
                                                            let col = p.tag_display_color(
                                                                this.tag_colors
                                                                    .get(&tid)
                                                                    .copied()
                                                                    .unwrap_or_else(|| {
                                                                        tag_color_for(None, ti)
                                                                    }),
                                                            );
                                                            (tid, label, col)
                                                        })
                                                        .collect();
                                                    let dot_overflow =
                                                        ordered_tags.len().saturating_sub(max_dots);
                                                    let dot_overflow_tip = if dot_overflow > 0 {
                                                        Some(
                                                            ordered_tags[max_dots..]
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

                                                    let drag_items = if is_selected
                                                        && !this.selected_keys.is_empty()
                                                    {
                                                        this.selected_or_focused_targets()
                                                    } else {
                                                        vec![(
                                                            item.entry_id,
                                                            rel.clone(),
                                                            item.kind,
                                                        )]
                                                    };
                                                    let drag_label = if drag_items.len() == 1 {
                                                        name.clone()
                                                    } else {
                                                        format!("{} items", drag_items.len())
                                                    };
                                                    let drag_payload = DragEntries {
                                                        items: drag_items,
                                                        label: drag_label,
                                                    };
                                                    let root_for_drag = ws_root.clone();
                                                    let item_for_menu = item.clone();
                                                    let card_group = SharedString::from(format!(
                                                        "gcard-grp-{idx}"
                                                    ));
                                                    let rel_for_relink = rel.clone();

                                                    cards.push(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "gcard-{rel}"
                                                            )))
                                                            .group(card_group.clone())
                                                            .flex()
                                                            .flex_col()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .h(px(card_h))
                                                            .rounded(px(6.0))
                                                            .bg(if is_selected {
                                                                p.selected
                                                            } else {
                                                                p.chrome
                                                            })
                                                            .border_1()
                                                            .border_color(if is_focused {
                                                                p.accent
                                                            } else {
                                                                p.border_hairline
                                                            })
                                                            .overflow_hidden()
                                                            .cursor_pointer()
                                                            .hover(move |s| {
                                                                if is_selected {
                                                                    s
                                                                } else {
                                                                    s.bg(p.control_hover)
                                                                }
                                                            })
                                                            .on_mouse_down(
                                                                MouseButton::Right,
                                                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                                                    cx.stop_propagation();
                                                                    let k = ItemKey::from_browse(&item_for_menu);
                                                                    if !this.selected_keys.contains(&k) {
                                                                        this.select_row(idx, false, false, cx);
                                                                    }
                                                                    this.open_context_menu(
                                                                        ContextMenuTarget::Entry(item_for_menu.clone()),
                                                                        ev.position,
                                                                        cx,
                                                                    );
                                                                }),
                                                            )
                                                            .on_drag(
                                                                drag_payload,
                                                                |drag, _, _, cx| {
                                                                    cx.new(|_| drag.clone())
                                                                },
                                                            )
                                                            .external_drag_payload(
                                                                move |drag: &DragEntries, _, _| {
                                                                    let root =
                                                                        root_for_drag.as_ref()?;
                                                                    let files: Vec<(PathBuf, bool)> =
                                                                        drag.items
                                                                            .iter()
                                                                            .map(|(_, r, k)| {
                                                                                (
                                                                                    join_rel_path(
                                                                                        root, r,
                                                                                    ),
                                                                                    *k == EntryKind::Dir,
                                                                                )
                                                                            })
                                                                            .filter(|(path, _)| {
                                                                                path.exists()
                                                                            })
                                                                            .collect();
                                                                    if files.is_empty() {
                                                                        None
                                                                    } else {
                                                                        Some(
                                                                            ExternalDragPayload::Files(
                                                                                FileDragPaths::new(
                                                                                    files,
                                                                                ),
                                                                            ),
                                                                        )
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
                                                            // Thumbnail stage
                                                            .child(
                                                                div()
                                                                    .relative()
                                                                    .w_full()
                                                                    .h(px(thumb_h))
                                                                    .bg(if is_dir && !is_missing {
                                                                        p.accent_subtle
                                                                    } else if is_pending {
                                                                        p.chrome
                                                                    } else {
                                                                        p.canvas
                                                                    })
                                                                    .flex()
                                                                    .items_center()
                                                                    .justify_center()
                                                                    .overflow_hidden()
                                                                    .when_some(thumb, |el, path| {
                                                                        el.child(
                                                                            img(path)
                                                                                .size_full()
                                                                                .object_fit(
                                                                                    if grid_cover {
                                                                                        ObjectFit::Cover
                                                                                    } else {
                                                                                        ObjectFit::Contain
                                                                                    },
                                                                                ),
                                                                        )
                                                                    })
                                                                    .when(!has_thumb && is_pending, |el| {
                                                                        el.child(
                                                                            Spinner::new()
                                                                                .icon(IconName::LoaderCircle)
                                                                                .with_size(Size::Medium)
                                                                                .color(p.text_muted),
                                                                        )
                                                                    })
                                                                    .when(!has_thumb && !is_pending, |el| {
                                                                        el.child(if is_audio && !is_missing {
                                                                            mini_waveform_glyph(p)
                                                                                .into_any_element()
                                                                        } else if is_missing {
                                                                            div()
                                                                                .w(px(10.0))
                                                                                .h(px(10.0))
                                                                                .rounded_full()
                                                                                .bg(p.warning)
                                                                                .into_any_element()
                                                                        } else {
                                                                            icon.with_size(Size::Large)
                                                                                .text_color(icon_color)
                                                                                .into_any_element()
                                                                        })
                                                                    })
                                                                    // Video play / duration pill (ONLY duration, never ext badges)
                                                                    .when_some(
                                                                        duration_badge,
                                                                        |el, dur| {
                                                                            el.child(
                                                                                div()
                                                                                    .absolute()
                                                                                    .right(px(5.0))
                                                                                    .bottom(px(5.0))
                                                                                    .px(px(5.0))
                                                                                    .py(px(1.5))
                                                                                    .rounded(px(3.0))
                                                                                    .bg(p.overlay_badge)
                                                                                    .font_family(
                                                                                        mono_font
                                                                                            .clone(),
                                                                                    )
                                                                                    .text_size(px(
                                                                                        10.5,
                                                                                    ))
                                                                                    .text_color(
                                                                                        gpui_kit::rgb(
                                                                                            0xffffff,
                                                                                        ),
                                                                                    )
                                                                                    .child(dur),
                                                                            )
                                                                        },
                                                                    )
                                                                    .when(
                                                                        has_thumb && is_video,
                                                                        |el| {
                                                                            el.child(
                                                                                div()
                                                                                    .absolute()
                                                                                    .left(px(5.0))
                                                                                    .bottom(px(5.0))
                                                                                    .w(px(18.0))
                                                                                    .h(px(18.0))
                                                                                    .rounded(px(
                                                                                        9.0,
                                                                                    ))
                                                                                    .bg(p.overlay_badge)
                                                                                    .flex()
                                                                                    .items_center()
                                                                                    .justify_center()
                                                                                    .child(
                                                                                        Icon::new(
                                                                                            IconName::Play,
                                                                                        )
                                                                                        .with_size(
                                                                                            Size::XSmall,
                                                                                        )
                                                                                        .text_color(
                                                                                            gpui_kit::rgb(
                                                                                                0xffffff,
                                                                                            ),
                                                                                        ),
                                                                                    ),
                                                                            )
                                                                        },
                                                                    )
                                                                    // Hover Relink button for missing cards
                                                                    .when(
                                                                        is_missing
                                                                            && item
                                                                                .entry_id
                                                                                .is_some(),
                                                                        |el| {
                                                                            let missing_id = item
                                                                                .entry_id
                                                                                .unwrap();
                                                                            el.child(
                                                                                div()
                                                                                    .id(SharedString::from(format!("gcard-relink-{missing_id}")))
                                                                                    .absolute()
                                                                                    .top(px(6.0))
                                                                                    .right(px(6.0))
                                                                                    .px_2()
                                                                                    .h(px(20.0))
                                                                                    .flex()
                                                                                    .items_center()
                                                                                    .rounded(px(4.0))
                                                                                    .opacity(0.0)
                                                                                    .group_hover(card_group.clone(), |s| s.opacity(1.0))
                                                                                    .cursor_pointer()
                                                                                    .bg(p.warning_subtle)
                                                                                    .border_1()
                                                                                    .border_color(p.warning)
                                                                                    .text_size(px(11.0))
                                                                                    .text_color(p.warning)
                                                                                    .child("Relink")
                                                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                                                        cx.stop_propagation();
                                                                                        this.open_modal(
                                                                                            ModalKind::RelinkEntry(missing_id),
                                                                                            &rel_for_relink,
                                                                                            window,
                                                                                            cx,
                                                                                        );
                                                                                    })),
                                                                            )
                                                                        },
                                                                    ),
                                                            )
                                                            // Two-line 46px footer: Line 1 = pure filename, Line 2 = tag dots + meta
                                                            .child(
                                                                div()
                                                                    .flex()
                                                                    .flex_col()
                                                                    .justify_center()
                                                                    .flex_1()
                                                                    .px(px(7.0))
                                                                    .gap(px(3.0))
                                                                    // Line 1: 100% width filename (or inline rename input)
                                                                    .child(
                                                                        if matches!(
                                                                            &this.inline_edit,
                                                                            Some(InlineEditState::RenamePath(r)) if r == &rel
                                                                        ) {
                                                                            div()
                                                                                .w_full()
                                                                                .min_w_0()
                                                                                .px_1()
                                                                                .rounded(px(3.0))
                                                                                .bg(p.canvas)
                                                                                .border_1()
                                                                                .border_color(p.accent)
                                                                                .on_mouse_down(
                                                                                    MouseButton::Left,
                                                                                    |_, _, cx| {
                                                                                        cx.stop_propagation();
                                                                                    },
                                                                                )
                                                                                .child(
                                                                                    Input::new(&this.inline_edit_input)
                                                                                        .appearance(false)
                                                                                        .small()
                                                                                        .text_size(px(12.5)),
                                                                                )
                                                                                .into_any_element()
                                                                        } else {
                                                                            div()
                                                                                .w_full()
                                                                                .text_size(px(12.5))
                                                                                .text_color(
                                                                                    if is_missing {
                                                                                        p.text_muted
                                                                                    } else {
                                                                                        p.text_primary
                                                                                    },
                                                                                )
                                                                                .when(
                                                                                    is_missing,
                                                                                    |s| {
                                                                                        s.line_through()
                                                                                    },
                                                                                )
                                                                                .truncate()
                                                                                .child(name)
                                                                                .into_any_element()
                                                                        },
                                                                    )
                                                                    // Line 2: tag dots left + meta right
                                                                    .child(
                                                                        div()
                                                                            .flex()
                                                                            .items_center()
                                                                            .justify_between()
                                                                            .gap_1()
                                                                            .h(px(14.0))
                                                                            .child(
                                                                                div()
                                                                                    .flex()
                                                                                    .items_center()
                                                                                    .flex_shrink_0()
                                                                                    .gap(px(1.5))
                                                                                    .children(dot_items.into_iter().map(|(tid, label, col)| {
                                                                                        let tip = format!("{label} — click to filter");
                                                                                        div()
                                                                                            .id(SharedString::from(format!("gdot-{idx}-{tid}")))
                                                                                            .flex()
                                                                                            .items_center()
                                                                                            .justify_center()
                                                                                            .w(px(9.0))
                                                                                            .h(px(13.0))
                                                                                            .rounded(px(2.0))
                                                                                            .cursor_pointer()
                                                                                            .hover(move |s| s.bg(p.control_hover))
                                                                                            .tooltip(text_tooltip(tip))
                                                                                            .child(
                                                                                                div()
                                                                                                    .w(px(6.0))
                                                                                                    .h(px(6.0))
                                                                                                    .rounded_full()
                                                                                                    .bg(col),
                                                                                            )
                                                                                            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                                                                                                cx.stop_propagation();
                                                                                                let mods = ev.modifiers();
                                                                                                this.set_tag_filter(tid, mods.shift, mods.alt, cx);
                                                                                            }))
                                                                                    }))
                                                                                    .when(dot_overflow > 0, |dots| {
                                                                                        let tip = dot_overflow_tip.clone().unwrap_or_default();
                                                                                        dots.child(
                                                                                            div()
                                                                                                .id(SharedString::from(format!("gdot-more-{idx}")))
                                                                                                .ml(px(1.0))
                                                                                                .text_size(px(10.5))
                                                                                                .text_color(p.text_muted)
                                                                                                .tooltip(text_tooltip(tip))
                                                                                                .child(format!("+{dot_overflow}")),
                                                                                        )
                                                                                    }),
                                                                            )
                                                                            .when_some(
                                                                                meta_right,
                                                                                |el, m| {
                                                                                    el.child(
                                                                                        div()
                                                                                            .min_w_0()
                                                                                            .truncate()
                                                                                            .font_family(
                                                                                                mono_font.clone(),
                                                                                            )
                                                                                            .text_size(px(
                                                                                                10.5,
                                                                                            ))
                                                                                            .text_color(
                                                                                                p.text_muted,
                                                                                            )
                                                                                            .child(m),
                                                                                    )
                                                                                },
                                                                            ),
                                                                    ),
                                                            )
                                                            .into_any_element(),
                                                    );
                                                }
                                                out_rows.push(
                                                    div()
                                                        .flex()
                                                        .w_full()
                                                        .h(px(row_h))
                                                        .gap(px(GRID_GAP))
                                                        .pb(px(GRID_GAP))
                                                        .children(cards),
                                                );
                                            }
                                            out_rows
                                        },
                                    ),
                                )
                                .size_full()
                                .track_scroll(&app.grid_scroll),
                            ),
                    )
                    .vertical_scrollbar(&app.grid_scroll),
            )
        })
}

fn mini_waveform_glyph(p: ThemePalette) -> impl IntoElement {
    const HEIGHTS: [f32; 7] = [8.0, 16.0, 26.0, 20.0, 28.0, 14.0, 10.0];
    div()
        .flex()
        .items_center()
        .gap(px(2.5))
        .h(px(30.0))
        .children(
            HEIGHTS
                .into_iter()
                .map(move |h| div().w(px(3.0)).h(px(h)).rounded(px(1.5)).bg(p.text_muted)),
        )
}

fn action_btn(
    id: &'static str,
    label: &'static str,
    primary: bool,
    p: ThemePalette,
    on_click: impl Fn(&ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_3()
        .h(px(28.0))
        .flex()
        .items_center()
        .rounded(px(5.0))
        .cursor_pointer()
        .text_size(px(12.5))
        .font_weight(if primary {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .bg(if primary { p.accent } else { p.control })
        .border_1()
        .border_color(if primary { p.accent } else { p.border_control })
        .text_color(if primary {
            if p.is_dark {
                p.canvas
            } else {
                gpui_kit::rgb(0xffffff).into()
            }
        } else {
            p.text_primary
        })
        .hover(move |s| s.opacity(0.9))
        .child(label)
        .on_click(on_click)
}

const IMAGE_ICON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="18" x="3" y="3" rx="2" ry="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"/></svg>"#;
const WAVEFORM_ICON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M2 10v3"/><path d="M6 6v11"/><path d="M10 3v18"/><path d="M14 8v7"/><path d="M18 5v13"/><path d="M22 10v3"/></svg>"#;
const FILE_CODE_ICON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="m10 13-2 2 2 2"/><path d="m14 17 2-2-2-2"/></svg>"#;

fn entry_icon(
    rel: &str,
    kind: EntryKind,
    is_missing: bool,
    p: ThemePalette,
) -> (Icon, gpui_kit::Hsla) {
    if is_missing {
        return (Icon::new(IconName::TriangleAlert), p.warning);
    }
    match PreviewKind::classify(rel, kind == EntryKind::Dir) {
        PreviewKind::Dir => (Icon::new(IconName::Folder), p.accent),
        PreviewKind::Image => (Icon::default().data(IMAGE_ICON_SVG), p.text_muted),
        PreviewKind::Video => (Icon::new(IconName::Play), p.text_muted),
        PreviewKind::Audio => (Icon::default().data(WAVEFORM_ICON_SVG), p.text_muted),
        PreviewKind::Text => {
            if is_code_like(rel) {
                (Icon::default().data(FILE_CODE_ICON_SVG), p.text_muted)
            } else {
                (Icon::new(IconName::FileText), p.text_muted)
            }
        }
        PreviewKind::Other => (Icon::new(IconName::File), p.text_muted),
    }
}

fn is_code_like(rel: &str) -> bool {
    let lower = rel.to_lowercase();
    matches!(
        lower.rsplit_once('.').map(|(_, ext)| ext),
        Some(
            "rs" | "toml"
                | "json"
                | "jsonl"
                | "yaml"
                | "yml"
                | "nix"
                | "sh"
                | "py"
                | "js"
                | "ts"
                | "html"
                | "css"
                | "xml"
        )
    )
}
