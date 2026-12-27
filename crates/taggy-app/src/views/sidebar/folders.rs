use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    Context, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
    uniform_list,
};

use crate::i18n::t;
use crate::model::{ContextMenuTarget, DragEntries, InlineEditState};
use crate::state::TaggyApp;
use crate::theme::{ROW_H, ThemePalette};
use crate::views::components::empty_state;

use super::{MAX_VISUAL_DEPTH, render_indent_guides};

pub(super) fn render_folders_section(
    el: gpui_kit::Stateful<gpui_kit::Div>,
    app: &TaggyApp,
    dir_count: usize,
    has_ws: bool,
    p: ThemePalette,
    cx: &mut Context<TaggyApp>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let loc = app.locale();
    let is_root_active = app.active_dir.is_none();
    let ws_name = app.workspace_name();
    let el = el.when(has_ws, |el| {
        el.child(
            div()
                .id("dir-row-root")
                .flex()
                .flex_shrink_0()
                .items_center()
                .w_full()
                .h(px(ROW_H))
                .pl(px(8.0))
                .pr_2()
                .gap_1()
                .cursor_pointer()
                .bg(if is_root_active { p.selected } else { p.chrome })
                .when(!is_root_active, |s| s.hover(move |s| s.bg(p.control_hover)))
                .drag_over::<DragEntries>(move |s, _, _, _| s.bg(p.selected))
                .on_drop(cx.listener(|this, drag: &DragEntries, _, cx| {
                    this.move_dragged_items(&drag.items, None, cx);
                }))
                .child(
                    Icon::new(if is_root_active {
                        IconName::FolderOpen
                    } else {
                        IconName::Folder
                    })
                    .with_size(Size::XSmall)
                    .flex_shrink_0()
                    .text_color(if is_root_active {
                        p.accent
                    } else {
                        p.text_muted
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.5))
                        .text_color(if is_root_active {
                            p.text_primary
                        } else {
                            p.text_secondary
                        })
                        .truncate()
                        .child(ws_name),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_active_dir(None, cx);
                })),
        )
    });
    if dir_count == 0 {
        el.child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .child(empty_state(
                    IconName::Folder,
                    if has_ws {
                        t(loc, "No subfolders", "无子文件夹")
                    } else {
                        t(loc, "No workspace", "未打开工作区")
                    },
                    None,
                )),
        )
    } else {
        el.child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    uniform_list(
                        "dir-tree",
                        dir_count,
                        cx.processor(
                            move |this: &mut TaggyApp, range: std::ops::Range<usize>, _, cx| {
                                let mut rows = Vec::with_capacity(range.len());
                                for idx in range {
                                    let Some(row) = this.dir_rows.get(idx).cloned() else {
                                        continue;
                                    };
                                    let rel = row.rel_path.clone();
                                    let rel_toggle = row.rel_path.clone();
                                    let rel_drop = row.rel_path.clone();
                                    let rel_menu = row.rel_path.clone();
                                    let is_active =
                                        this.active_dir.as_deref() == Some(row.rel_path.as_str());
                                    let visual_depth = row.depth.min(MAX_VISUAL_DEPTH);
                                    let indent = px(((visual_depth + 1) as f32) * 12.0 + 6.0);
                                    rows.push(
                                        div()
                                            .id(SharedString::from(format!("dir-row-{rel}")))
                                            .relative()
                                            .flex()
                                            .items_center()
                                            .w_full()
                                            .h(px(ROW_H))
                                            .pl(indent)
                                            .pr(px(10.0))
                                            .gap_1()
                                            .cursor_pointer()
                                            .bg(if is_active { p.selected } else { p.chrome })
                                            .when(!is_active, |el| {
                                                el.hover(move |s| s.bg(p.control_hover))
                                            })
                                            .when(visual_depth > 0, |el| {
                                                el.children(render_indent_guides(
                                                    visual_depth,
                                                    24.5,
                                                    p,
                                                ))
                                            })
                                            .drag_over::<DragEntries>(move |s, _, _, _| {
                                                s.bg(p.selected)
                                            })
                                            .on_drop(cx.listener(
                                                move |this, drag: &DragEntries, _, cx| {
                                                    this.move_dragged_items(
                                                        &drag.items,
                                                        Some(&rel_drop),
                                                        cx,
                                                    );
                                                },
                                            ))
                                            .on_mouse_down(
                                                MouseButton::Right,
                                                cx.listener(
                                                    move |this, ev: &MouseDownEvent, _, cx| {
                                                        cx.stop_propagation();
                                                        this.open_context_menu(
                                                            ContextMenuTarget::Dir(
                                                                rel_menu.clone(),
                                                            ),
                                                            ev.position,
                                                            cx,
                                                        );
                                                    },
                                                ),
                                            )
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "dir-exp-{rel}"
                                                    )))
                                                    .flex()
                                                    .flex_shrink_0()
                                                    .items_center()
                                                    .justify_center()
                                                    .w(px(14.0))
                                                    .h(px(14.0))
                                                    .text_color(p.text_muted)
                                                    .when(row.has_children, |el| {
                                                        el.child(
                                                            Icon::new(if row.expanded {
                                                                IconName::ChevronDown
                                                            } else {
                                                                IconName::ChevronRight
                                                            })
                                                            .with_size(Size::XSmall),
                                                        )
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                this.toggle_dir_expanded(
                                                                    rel_toggle.clone(),
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                    }),
                                            )
                                            .child(
                                                Icon::new(if is_active {
                                                    IconName::FolderOpen
                                                } else {
                                                    IconName::Folder
                                                })
                                                .with_size(Size::XSmall)
                                                .flex_shrink_0()
                                                .text_color(if is_active {
                                                    p.accent
                                                } else {
                                                    p.text_muted
                                                }),
                                            )
                                            .child(
                                                if matches!(
                                                    &this.inline_edit,
                                                    Some(InlineEditState::RenamePath(r)) if r == &rel
                                                ) {
                                                    div()
                                                        .flex_1()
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
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_size(px(12.5))
                                                        .text_color(if is_active {
                                                            p.text_primary
                                                        } else {
                                                            p.text_secondary
                                                        })
                                                        .truncate()
                                                        .child(row.name)
                                                        .into_any_element()
                                                },
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.set_active_dir(Some(rel.clone()), cx);
                                            })),
                                    );
                                }
                                rows
                            },
                        ),
                    )
                    .size_full()
                    .track_scroll(&app.dir_scroll),
                )
                .vertical_scrollbar(&app.dir_scroll),
        )
    }
    .child(
        div()
            .id("dir-root-drop")
            .w_full()
            .h(px(32.0))
            .flex_shrink_0()
            .drag_over::<DragEntries>(move |s, _, _, _| s.bg(p.control_hover))
            .on_drop(cx.listener(|this, drag: &DragEntries, _, cx| {
                this.move_dragged_items(&drag.items, None, cx);
            })),
    )
}
