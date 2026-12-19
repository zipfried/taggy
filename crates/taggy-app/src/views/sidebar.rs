use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    AnyElement, AppContext, Context, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
    px, uniform_list,
};
use taggy_core::SidebarItemId;

use crate::model::{
    ContextMenuTarget, DragEntries, DragTag, DragTagGroup, ModalKind, SidebarMode, SidebarTagNode,
};
use crate::state::TaggyApp;
use crate::theme::{
    ACCENT, ACCENT_SUBTLE, BG_ELEVATED, BG_HOVER, BG_SELECTED, BG_SURFACE, BORDER, ROW_H,
    TAG_PALETTE, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, c, parse_hex_color,
};

const GROUP_BORDER: u32 = 0x363a45;
const GROUP_DIVIDER: u32 = 0x2d313b;
const GROUP_BG_EVEN: u32 = 0x22252c;
const GROUP_BG_ODD: u32 = 0x1f2228;

pub fn render_sidebar(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    let mode = app.sidebar_mode;
    let width = app.sidebar_width;
    let dir_count = app.dir_rows.len();
    let has_ws = app.workspace.is_some();
    let has_active_drag = cx.has_active_drag();

    let tag_nodes: Vec<AnyElement> = if mode == SidebarMode::Tags {
        app.tag_tree
            .iter()
            .map(|node| render_sidebar_node(node, 0, has_active_drag, app, cx))
            .collect()
    } else {
        Vec::new()
    };

    div()
        .id("sidebar")
        .flex()
        .flex_col()
        .w(width)
        .h_full()
        .bg(c(BG_SURFACE))
        .border_r_1()
        .border_color(c(BORDER))
        .overflow_hidden()
        // Ultra-compact mode switcher header (no prose/subtitles)
        .child(
            div()
                .flex()
                .items_center()
                .h(px(28.0))
                .px_2()
                .gap_1()
                .border_b_1()
                .border_color(c(BORDER))
                .child(tab_pill(
                    "tab-tags",
                    "Tags",
                    mode == SidebarMode::Tags,
                    cx.listener(|this, _, _, cx| {
                        this.sidebar_mode = SidebarMode::Tags;
                        cx.notify();
                    }),
                ))
                .child(tab_pill(
                    "tab-dirs",
                    "Dirs",
                    mode == SidebarMode::Dirs,
                    cx.listener(|this, _, _, cx| {
                        this.sidebar_mode = SidebarMode::Dirs;
                        cx.notify();
                    }),
                ))
                .child(div().flex_1())
                .when(has_ws, |el| {
                    el.when(mode == SidebarMode::Tags, |el| {
                        el.child(
                            div()
                                .id("btn-sidebar-add-group")
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .w(px(20.0))
                                .h(px(20.0))
                                .rounded(px(3.0))
                                .cursor_pointer()
                                .text_color(c(TEXT_MUTED))
                                .hover(|s| s.bg(c(BG_HOVER)).text_color(c(TEXT_PRIMARY)))
                                .child(
                                    Icon::new(IconName::GalleryVerticalEnd).with_size(Size::XSmall),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_modal(
                                        ModalKind::NewTagGroup {
                                            parent_tag_id: None,
                                            parent_group_id: None,
                                        },
                                        "",
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("btn-sidebar-add")
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .w(px(20.0))
                            .h(px(20.0))
                            .rounded(px(3.0))
                            .cursor_pointer()
                            .text_color(c(TEXT_MUTED))
                            .hover(|s| s.bg(c(BG_HOVER)).text_color(c(TEXT_PRIMARY)))
                            .child(Icon::new(IconName::Plus).with_size(Size::XSmall))
                            .on_click(cx.listener(|this, _, window, cx| {
                                match this.sidebar_mode {
                                    SidebarMode::Tags => {
                                        this.open_modal(ModalKind::NewTag(None), "", window, cx);
                                    }
                                    SidebarMode::Dirs => {
                                        this.open_modal(ModalKind::NewFolder, "", window, cx);
                                    }
                                }
                            })),
                    )
                }),
        )
        // Tree body
        .child(
            div()
                .id("sidebar-body")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .py_1()
                .when(mode == SidebarMode::Tags, |el| {
                    el.child(
                        div()
                            .id("tag-tree")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .track_scroll(&app.tag_scroll)
                            .px(px(4.0))
                            .py(px(2.0))
                            .gap(px(1.0))
                            .children(tag_nodes)
                            // Drop zone to promote any dragged root-scoped group or tag back to root
                            .child(
                                div()
                                    .id("tag-root-drop")
                                    .w_full()
                                    .h(px(36.0))
                                    .flex_shrink_0()
                                    .drag_over::<DragTag>(|s, _, _, _| s.bg(c(0x23262e)))
                                    .drag_over::<DragTagGroup>(|s, drag: &DragTagGroup, _, _| {
                                        if drag.parent_tag_id.is_none() {
                                            s.bg(c(0x23262e))
                                        } else {
                                            s
                                        }
                                    })
                                    .on_drop(cx.listener(|this, drag: &DragTag, _, cx| {
                                        this.move_tag(drag.tag_id, None, cx);
                                    }))
                                    .on_drop(cx.listener(|this, drag: &DragTagGroup, _, cx| {
                                        if drag.parent_tag_id.is_none() {
                                            this.move_tag_group(drag.group_id, None, cx);
                                        }
                                    }))
                                    .when(has_ws, |el| {
                                        el.on_mouse_down(
                                            MouseButton::Right,
                                            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                                cx.stop_propagation();
                                                this.open_context_menu(
                                                    ContextMenuTarget::TagSidebarEmpty,
                                                    ev.position,
                                                    cx,
                                                );
                                            }),
                                        )
                                    }),
                            ),
                    )
                })
                .when(mode == SidebarMode::Dirs, |el| {
                    el.child(
                        div().flex_1().min_h_0().w_full().child(
                            uniform_list(
                                "dir-tree",
                                dir_count,
                                cx.processor(
                                    |this: &mut TaggyApp,
                                     range: std::ops::Range<usize>,
                                     _,
                                     cx| {
                                        let mut rows = Vec::with_capacity(range.len());
                                        for idx in range {
                                            let Some(row) = this.dir_rows.get(idx).cloned() else {
                                                continue;
                                            };
                                            let rel = row.rel_path.clone();
                                            let rel_toggle = row.rel_path.clone();
                                            let rel_drop = row.rel_path.clone();
                                            let is_active = this.active_dir.as_deref()
                                                == Some(row.rel_path.as_str());
                                            let indent = px((row.depth as f32) * 12.0 + 6.0);
                                            rows.push(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "dir-row-{rel}"
                                                    )))
                                                    .flex()
                                                    .items_center()
                                                    .w_full()
                                                    .h(px(ROW_H))
                                                    .pl(indent)
                                                    .pr_2()
                                                    .gap_1()
                                                    .cursor_pointer()
                                                    .bg(if is_active {
                                                        c(BG_SELECTED)
                                                    } else {
                                                        c(BG_SURFACE)
                                                    })
                                                    .hover(|s| s.bg(c(BG_HOVER)))
                                                    .drag_over::<DragEntries>(|s, _, _, _| {
                                                        s.bg(c(BG_SELECTED))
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
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "dir-exp-{rel}"
                                                            )))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .w(px(14.0))
                                                            .h(px(14.0))
                                                            .text_color(c(TEXT_MUTED))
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
                                                        .text_color(c(if is_active {
                                                            ACCENT
                                                        } else {
                                                            TEXT_MUTED
                                                        })),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .text_xs()
                                                            .text_color(c(if is_active {
                                                                TEXT_PRIMARY
                                                            } else {
                                                                TEXT_SECONDARY
                                                            }))
                                                            .truncate()
                                                            .child(row.name),
                                                    )
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.set_active_dir(
                                                                Some(rel.clone()),
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                            );
                                        }
                                        rows
                                    },
                                ),
                            )
                            .size_full()
                            .track_scroll(&app.dir_scroll),
                        ),
                    )
                    // Drop zone to move dragged entries back to workspace root
                    .child(
                        div()
                            .id("dir-root-drop")
                            .w_full()
                            .h(px(32.0))
                            .drag_over::<DragEntries>(|s, _, _, _| s.bg(c(0x23262e)))
                            .on_drop(cx.listener(|this, drag: &DragEntries, _, cx| {
                                this.move_dragged_items(&drag.items, None, cx);
                            })),
                    )
                }),
        )
}

fn render_sidebar_node(
    node: &SidebarTagNode,
    group_nesting: usize,
    has_active_drag: bool,
    app: &TaggyApp,
    cx: &mut Context<TaggyApp>,
) -> AnyElement {
    match node {
        SidebarTagNode::Group {
            group_id,
            parent_tag_id,
            parent_group_id,
            name,
            tag_count,
            expanded,
            children,
        } => {
            let gid = *group_id;
            let pt = *parent_tag_id;
            let pg = *parent_group_id;
            let is_expanded = *expanded;
            let bg_hex = if group_nesting.is_multiple_of(2) {
                GROUP_BG_EVEN
            } else {
                GROUP_BG_ODD
            };
            let drag_group = DragTagGroup {
                group_id: gid,
                parent_tag_id: pt,
                name: name.clone(),
            };
            let child_elements: Vec<AnyElement> = if is_expanded {
                children
                    .iter()
                    .map(|ch| render_sidebar_node(ch, group_nesting + 1, has_active_drag, app, cx))
                    .collect()
            } else {
                Vec::new()
            };

            let header = div()
                .id(SharedString::from(format!("tag-group-hdr-{gid}")))
                .relative()
                .flex()
                .items_center()
                .w_full()
                .h(px(22.0))
                .px(px(6.0))
                .gap_1()
                .cursor_pointer()
                .when(is_expanded, |el| {
                    el.border_b_1().border_color(c(GROUP_DIVIDER))
                })
                .hover(|s| s.bg(c(BG_HOVER)))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.open_context_menu(ContextMenuTarget::TagGroup(gid), ev.position, cx);
                    }),
                )
                .on_drag(drag_group, |drag, _, _, cx| cx.new(|_| drag.clone()))
                .when(has_active_drag, |el| {
                    el.child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .id(SharedString::from(format!("grp-drop-before-{gid}")))
                                    .w_full()
                                    .h(px(5.0))
                                    .drag_over::<DragTag>(|s, _, _, _| {
                                        s.border_t_2().border_color(c(ACCENT))
                                    })
                                    .drag_over::<DragTagGroup>(move |s, drag: &DragTagGroup, _, _| {
                                        if drag.parent_tag_id == pt && drag.group_id != gid {
                                            s.border_t_2().border_color(c(ACCENT))
                                        } else {
                                            s
                                        }
                                    })
                                    .on_drop(cx.listener(move |this, drag: &DragTag, _, cx| {
                                        cx.stop_propagation();
                                        this.reorder_tag_in_container(
                                            drag.tag_id,
                                            pt,
                                            pg,
                                            Some(SidebarItemId::Group(gid)),
                                            None,
                                            cx,
                                        );
                                    }))
                                    .on_drop(cx.listener(
                                        move |this, drag: &DragTagGroup, _, cx| {
                                            cx.stop_propagation();
                                            if drag.parent_tag_id == pt && drag.group_id != gid {
                                                this.reorder_tag_group_in(
                                                    drag.group_id,
                                                    pg,
                                                    Some(SidebarItemId::Group(gid)),
                                                    None,
                                                    cx,
                                                );
                                            }
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("grp-drop-in-{gid}")))
                                    .w_full()
                                    .flex_1()
                                    .drag_over::<DragTag>(|s, _, _, _| {
                                        s.bg(c(ACCENT_SUBTLE))
                                            .border_1()
                                            .border_color(c(ACCENT))
                                    })
                                    .drag_over::<DragTagGroup>(move |s, drag: &DragTagGroup, _, _| {
                                        if drag.parent_tag_id == pt && drag.group_id != gid {
                                            s.bg(c(ACCENT_SUBTLE))
                                                .border_1()
                                                .border_color(c(ACCENT))
                                        } else {
                                            s
                                        }
                                    })
                                    .on_drop(cx.listener(move |this, drag: &DragTag, _, cx| {
                                        cx.stop_propagation();
                                        this.set_tag_group(drag.tag_id, Some(gid), cx);
                                    }))
                                    .on_drop(cx.listener(
                                        move |this, drag: &DragTagGroup, _, cx| {
                                            cx.stop_propagation();
                                            if drag.parent_tag_id == pt && drag.group_id != gid {
                                                this.move_tag_group(drag.group_id, Some(gid), cx);
                                            }
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("grp-drop-after-{gid}")))
                                    .w_full()
                                    .h(px(5.0))
                                    .drag_over::<DragTag>(|s, _, _, _| {
                                        s.border_b_2().border_color(c(ACCENT))
                                    })
                                    .drag_over::<DragTagGroup>(move |s, drag: &DragTagGroup, _, _| {
                                        if drag.parent_tag_id == pt && drag.group_id != gid {
                                            s.border_b_2().border_color(c(ACCENT))
                                        } else {
                                            s
                                        }
                                    })
                                    .on_drop(cx.listener(move |this, drag: &DragTag, _, cx| {
                                        cx.stop_propagation();
                                        this.reorder_tag_in_container(
                                            drag.tag_id,
                                            pt,
                                            pg,
                                            None,
                                            Some(SidebarItemId::Group(gid)),
                                            cx,
                                        );
                                    }))
                                    .on_drop(cx.listener(
                                        move |this, drag: &DragTagGroup, _, cx| {
                                            cx.stop_propagation();
                                            if drag.parent_tag_id == pt && drag.group_id != gid {
                                                this.reorder_tag_group_in(
                                                    drag.group_id,
                                                    pg,
                                                    None,
                                                    Some(SidebarItemId::Group(gid)),
                                                    cx,
                                                );
                                            }
                                        },
                                    )),
                            ),
                    )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(14.0))
                        .h(px(14.0))
                        .text_color(c(TEXT_MUTED))
                        .child(
                            Icon::new(if is_expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .with_size(Size::XSmall),
                        ),
                )
                .child(
                    Icon::new(IconName::GalleryVerticalEnd)
                        .with_size(Size::XSmall)
                        .text_color(c(TEXT_MUTED)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(c(if is_expanded {
                            TEXT_PRIMARY
                        } else {
                            TEXT_SECONDARY
                        }))
                        .truncate()
                        .child(name.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(c(TEXT_MUTED))
                        .child(format!("{tag_count}")),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_tag_group_expanded(gid, cx);
                }));

            div()
                .id(SharedString::from(format!("tag-group-{gid}")))
                .relative()
                .flex()
                .flex_col()
                .w_full()
                .my(px(2.0))
                .rounded(px(5.0))
                .border_1()
                .border_color(c(GROUP_BORDER))
                .bg(c(bg_hex))
                .overflow_hidden()
                .child(header)
                .when(is_expanded, |el| {
                    if !child_elements.is_empty() {
                        el.child(
                            div()
                                .flex()
                                .flex_col()
                                .px(px(3.0))
                                .py(px(2.0))
                                .gap(px(1.0))
                                .children(child_elements),
                        )
                        .when(has_active_drag, |el| {
                            el.child(
                                div()
                                    .id(SharedString::from(format!("grp-box-drop-after-{gid}")))
                                    .absolute()
                                    .left_0()
                                    .right_0()
                                    .bottom_0()
                                    .h(px(5.0))
                                    .drag_over::<DragTag>(|s, _, _, _| {
                                        s.border_b_2().border_color(c(ACCENT))
                                    })
                                    .drag_over::<DragTagGroup>(
                                        move |s, drag: &DragTagGroup, _, _| {
                                            if drag.parent_tag_id == pt && drag.group_id != gid {
                                                s.border_b_2().border_color(c(ACCENT))
                                            } else {
                                                s
                                            }
                                        },
                                    )
                                    .on_drop(cx.listener(move |this, drag: &DragTag, _, cx| {
                                        cx.stop_propagation();
                                        this.reorder_tag_in_container(
                                            drag.tag_id,
                                            pt,
                                            pg,
                                            None,
                                            Some(SidebarItemId::Group(gid)),
                                            cx,
                                        );
                                    }))
                                    .on_drop(cx.listener(
                                        move |this, drag: &DragTagGroup, _, cx| {
                                            cx.stop_propagation();
                                            if drag.parent_tag_id == pt && drag.group_id != gid {
                                                this.reorder_tag_group_in(
                                                    drag.group_id,
                                                    pg,
                                                    None,
                                                    Some(SidebarItemId::Group(gid)),
                                                    cx,
                                                );
                                            }
                                        },
                                    )),
                            )
                        })
                    } else {
                        el.child(
                            div()
                                .id(SharedString::from(format!("grp-empty-{gid}")))
                                .flex()
                                .items_center()
                                .h(px(20.0))
                                .px(px(10.0))
                                .text_xs()
                                .text_color(c(TEXT_MUTED))
                                .drag_over::<DragTag>(|s, _, _, _| s.bg(c(ACCENT_SUBTLE)))
                                .drag_over::<DragTagGroup>(
                                    move |s, drag: &DragTagGroup, _, _| {
                                        if drag.parent_tag_id == pt && drag.group_id != gid {
                                            s.bg(c(ACCENT_SUBTLE))
                                        } else {
                                            s
                                        }
                                    },
                                )
                                .on_drop(cx.listener(move |this, drag: &DragTag, _, cx| {
                                    cx.stop_propagation();
                                    this.set_tag_group(drag.tag_id, Some(gid), cx);
                                }))
                                .on_drop(cx.listener(
                                    move |this, drag: &DragTagGroup, _, cx| {
                                        cx.stop_propagation();
                                        if drag.parent_tag_id == pt && drag.group_id != gid {
                                            this.move_tag_group(drag.group_id, Some(gid), cx);
                                        }
                                    },
                                ))
                                .child("empty"),
                        )
                    }
                })
                .into_any_element()
        }
        SidebarTagNode::Tag { row, children } => {
            let tid = row.tag_id;
            let row_parent = row.parent_id;
            let row_group = row.group_id;
            let is_active = app.filter_chips.iter().any(|c| c.tag_id == tid);
            let is_direct = app
                .filter_chips
                .iter()
                .any(|c| c.tag_id == tid && c.direct_only);
            let dot_color = row
                .color
                .as_deref()
                .and_then(parse_hex_color)
                .or_else(|| app.tag_colors.get(&tid).copied())
                .unwrap_or_else(|| c(TAG_PALETTE[0]));
            let drag_payload = DragTag {
                tag_id: tid,
                full_path: row.full_path.clone(),
            };

            let tag_row_el = div()
                .id(SharedString::from(format!("tag-row-{tid}")))
                .relative()
                .flex()
                .items_center()
                .w_full()
                .h(px(ROW_H))
                .px(px(4.0))
                .gap_1()
                .rounded(px(3.0))
                .cursor_pointer()
                .when(is_active, |el| el.bg(c(BG_SELECTED)))
                .hover(|s| s.bg(c(BG_HOVER)))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.open_context_menu(ContextMenuTarget::Tag(tid), ev.position, cx);
                    }),
                )
                .on_drag(drag_payload, |drag, _, _, cx| cx.new(|_| drag.clone()))
                .drag_over::<DragEntries>(|s, _, _, _| s.bg(c(BG_SELECTED)))
                .on_drop(cx.listener(move |this, drag: &DragEntries, _, cx| {
                    this.tag_dragged_items(&drag.items, tid, cx);
                }))
                .when(has_active_drag, |el| {
                    el.child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .id(SharedString::from(format!("tag-drop-before-{tid}")))
                                    .w_full()
                                    .h(px(6.0))
                                    .drag_over::<DragTag>(move |s, drag: &DragTag, _, _| {
                                        if drag.tag_id != tid {
                                            s.border_t_2().border_color(c(ACCENT))
                                        } else {
                                            s
                                        }
                                    })
                                    .drag_over::<DragTagGroup>(
                                        move |s, drag: &DragTagGroup, _, _| {
                                            if drag.parent_tag_id == row_parent {
                                                s.border_t_2().border_color(c(ACCENT))
                                            } else {
                                                s
                                            }
                                        },
                                    )
                                    .on_drop(cx.listener(move |this, drag: &DragTag, _, cx| {
                                        cx.stop_propagation();
                                        if drag.tag_id != tid {
                                            this.reorder_tag_in_container(
                                                drag.tag_id,
                                                row_parent,
                                                row_group,
                                                Some(SidebarItemId::Tag(tid)),
                                                None,
                                                cx,
                                            );
                                        }
                                    }))
                                    .on_drop(cx.listener(
                                        move |this, drag: &DragTagGroup, _, cx| {
                                            cx.stop_propagation();
                                            if drag.parent_tag_id == row_parent {
                                                this.reorder_tag_group_in(
                                                    drag.group_id,
                                                    row_group,
                                                    Some(SidebarItemId::Tag(tid)),
                                                    None,
                                                    cx,
                                                );
                                            }
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("tag-drop-in-{tid}")))
                                    .w_full()
                                    .flex_1()
                                    .drag_over::<DragTag>(move |s, drag: &DragTag, _, _| {
                                        if drag.tag_id != tid {
                                            s.bg(c(ACCENT_SUBTLE))
                                                .border_1()
                                                .border_color(c(ACCENT))
                                        } else {
                                            s
                                        }
                                    })
                                    .on_drop(cx.listener(move |this, drag: &DragTag, _, cx| {
                                        cx.stop_propagation();
                                        if drag.tag_id != tid {
                                            this.move_tag(drag.tag_id, Some(tid), cx);
                                        }
                                    })),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("tag-drop-after-{tid}")))
                                    .w_full()
                                    .h(px(6.0))
                                    .drag_over::<DragTag>(move |s, drag: &DragTag, _, _| {
                                        if drag.tag_id != tid {
                                            s.border_b_2().border_color(c(ACCENT))
                                        } else {
                                            s
                                        }
                                    })
                                    .drag_over::<DragTagGroup>(
                                        move |s, drag: &DragTagGroup, _, _| {
                                            if drag.parent_tag_id == row_parent {
                                                s.border_b_2().border_color(c(ACCENT))
                                            } else {
                                                s
                                            }
                                        },
                                    )
                                    .on_drop(cx.listener(move |this, drag: &DragTag, _, cx| {
                                        cx.stop_propagation();
                                        if drag.tag_id != tid {
                                            this.reorder_tag_in_container(
                                                drag.tag_id,
                                                row_parent,
                                                row_group,
                                                None,
                                                Some(SidebarItemId::Tag(tid)),
                                                cx,
                                            );
                                        }
                                    }))
                                    .on_drop(cx.listener(
                                        move |this, drag: &DragTagGroup, _, cx| {
                                            cx.stop_propagation();
                                            if drag.parent_tag_id == row_parent {
                                                this.reorder_tag_group_in(
                                                    drag.group_id,
                                                    row_group,
                                                    None,
                                                    Some(SidebarItemId::Tag(tid)),
                                                    cx,
                                                );
                                            }
                                        },
                                    )),
                            ),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!("tag-exp-{tid}")))
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(14.0))
                        .h(px(14.0))
                        .text_color(c(TEXT_MUTED))
                        .when(row.has_children, |el| {
                            el.child(
                                Icon::new(if row.expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .with_size(Size::XSmall),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_tag_expanded(tid, cx);
                            }))
                        }),
                )
                .child(div().w(px(6.0)).h(px(6.0)).rounded(px(3.0)).bg(dot_color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(c(if is_active {
                            TEXT_PRIMARY
                        } else {
                            TEXT_SECONDARY
                        }))
                        .truncate()
                        .child(row.name.clone()),
                )
                .when(
                    row.counts.direct > 0 && row.counts.direct != row.counts.subtree,
                    |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!("tag-direct-{tid}")))
                                .px_1()
                                .rounded(px(2.0))
                                .text_xs()
                                .text_color(c(if is_direct { ACCENT } else { TEXT_MUTED }))
                                .hover(|s| s.bg(c(BG_ELEVATED)).text_color(c(ACCENT)))
                                .child(format!("={}", row.counts.direct))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.set_tag_filter(tid, true, false, cx);
                                })),
                        )
                    },
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(c(TEXT_MUTED))
                        .child(format!("{}", row.counts.subtree)),
                )
                .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, _, cx| {
                    let shift = ev.modifiers().shift;
                    let alt = ev.modifiers().alt;
                    this.set_tag_filter(tid, shift, alt, cx);
                }));

            if children.is_empty() {
                tag_row_el.into_any_element()
            } else {
                let child_elements: Vec<AnyElement> = children
                    .iter()
                    .map(|ch| render_sidebar_node(ch, group_nesting, has_active_drag, app, cx))
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .child(tag_row_el)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .pl(px(12.0))
                            .gap(px(1.0))
                            .children(child_elements),
                    )
                    .into_any_element()
            }
        }
    }
}

fn tab_pill(
    id: &'static str,
    label: &'static str,
    active: bool,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_2()
        .h(px(20.0))
        .flex()
        .items_center()
        .rounded(px(3.0))
        .cursor_pointer()
        .text_xs()
        .bg(if active { c(BG_ELEVATED) } else { c(BG_SURFACE) })
        .text_color(c(if active { TEXT_PRIMARY } else { TEXT_MUTED }))
        .hover(|s| s.text_color(c(TEXT_PRIMARY)))
        .child(label)
        .on_click(on_click)
}
