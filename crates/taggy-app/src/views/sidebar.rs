use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    AnyElement, AppContext, Context, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
    px, uniform_list,
};
use taggy_core::{BrowseItem, EntryKind, EntryStatus};

use crate::model::{
    ContextMenuTarget, DragEntries, DragTag, ModalKind, SidebarMode, SidebarTagRow,
};
use crate::state::TaggyApp;
use crate::theme::{
    ACCENT, ACCENT_SUBTLE, BG_DANGER_SUBTLE, BG_ELEVATED, BG_ELEVATED_HOVER, BG_HOVER, BG_SELECTED,
    BG_SURFACE, BORDER, DANGER, ROW_H, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, c, tag_color_for,
};
use crate::views::components::{empty_state, text_tooltip, text_tooltip_with_kbd};

const MAX_VISUAL_DEPTH: usize = 6;
/// Sentinel `size` marking a synthetic `BrowseItem` coming from a sidebar Dir row.
pub const SIDEBAR_DIR_MENU_SENTINEL: u64 = u64::MAX;

static TAG_DRAG_ACTIVE: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
const NEW_TAG_KBD: &str = "⌘⇧T";
#[cfg(not(target_os = "macos"))]
const NEW_TAG_KBD: &str = "Ctrl+Shift+T";

#[cfg(target_os = "macos")]
const NEW_FOLDER_KBD: &str = "⌘⇧N";
#[cfg(not(target_os = "macos"))]
const NEW_FOLDER_KBD: &str = "Ctrl+Shift+N";

pub fn render_sidebar(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    let mode = app.sidebar_mode;
    let width = app.sidebar_width;
    let tag_count = app.tag_rows.len();
    let dir_count = app.dir_rows.len();
    let has_ws = app.workspace.is_some();
    let has_active_drag = cx.has_active_drag();
    if !has_active_drag {
        TAG_DRAG_ACTIVE.store(false, Ordering::Relaxed);
    }
    let is_dragging_tag = has_active_drag && TAG_DRAG_ACTIVE.load(Ordering::Relaxed);

    div()
        .id("sidebar")
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w(width)
        .h_full()
        .bg(c(BG_SURFACE))
        .border_r_1()
        .border_color(c(BORDER))
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_shrink_0()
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
                                .id("btn-sidebar-add-divider")
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .w(px(20.0))
                                .h(px(20.0))
                                .rounded(px(3.0))
                                .cursor_pointer()
                                .hover(|s| s.bg(c(BG_HOVER)))
                                .tooltip(text_tooltip("Add section divider"))
                                .child(
                                    div()
                                        .w(px(10.0))
                                        .h(px(1.5))
                                        .rounded(px(1.0))
                                        .bg(c(TEXT_MUTED)),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.create_divider(None, None, cx);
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
                            .tooltip(match mode {
                                SidebarMode::Tags => text_tooltip_with_kbd("New tag", NEW_TAG_KBD),
                                SidebarMode::Dirs => {
                                    text_tooltip_with_kbd("New folder", NEW_FOLDER_KBD)
                                }
                            })
                            .child(Icon::new(IconName::Plus).with_size(Size::XSmall))
                            .on_click(cx.listener(|this, _, window, cx| match this.sidebar_mode {
                                SidebarMode::Tags => {
                                    this.open_modal(ModalKind::NewTag(None), "", window, cx);
                                }
                                SidebarMode::Dirs => {
                                    this.open_modal(ModalKind::NewFolder, "", window, cx);
                                }
                            })),
                    )
                }),
        )
        .child(
            div()
                .id("sidebar-body")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .py_1()
                .when(mode == SidebarMode::Tags, |el| {
                    if tag_count == 0 {
                        el.child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_h_0()
                                .items_center()
                                .justify_center()
                                .when(has_ws, |el| {
                                    let entity = cx.entity().clone();
                                    el.child(
                                        empty_state(
                                            IconName::Inbox,
                                            "No tags yet",
                                            Some("Create tags to organize files".into()),
                                        )
                                        .action(
                                            "sidebar-empty-new-tag",
                                            "New Tag",
                                            move |_, window, cx| {
                                                entity.update(cx, |this, cx| {
                                                    this.open_modal(
                                                        ModalKind::NewTag(None),
                                                        "",
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            },
                                        ),
                                    )
                                })
                                .when(!has_ws, |el| {
                                    el.child(empty_state(
                                        IconName::Folder,
                                        "No workspace",
                                        None,
                                    ))
                                }),
                        )
                    } else {
                        el.child(
                            div().flex_1().min_h_0().w_full().child(
                                uniform_list(
                                    "tag-tree",
                                    tag_count,
                                    cx.processor(
                                        move |this: &mut TaggyApp,
                                              range: std::ops::Range<usize>,
                                              _,
                                              cx| {
                                            let mut out = Vec::with_capacity(range.len());
                                            for idx in range {
                                                let Some(row) = this.tag_rows.get(idx).cloned()
                                                else {
                                                    continue;
                                                };
                                                out.push(render_tag_row(
                                                    row,
                                                    idx,
                                                    is_dragging_tag,
                                                    this,
                                                    cx,
                                                ));
                                            }
                                            out
                                        },
                                    ),
                                )
                                .size_full()
                                .track_scroll(&app.tag_scroll),
                            ),
                        )
                    }
                    .child(
                        div()
                            .id("tag-root-drop")
                            .w_full()
                            .h(px(32.0))
                            .flex_shrink_0()
                            .drag_over::<DragTag>(|s, _, _, _| s.bg(c(BG_ELEVATED)))
                            .on_drop(cx.listener(|this, drag: &DragTag, _, cx| {
                                TAG_DRAG_ACTIVE.store(false, Ordering::Relaxed);
                                this.move_tag(drag.tag_id, None, cx);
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
                    )
                })
                .when(mode == SidebarMode::Dirs, |el| {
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
                                        "No subfolders"
                                    } else {
                                        "No workspace"
                                    },
                                    None,
                                )),
                        )
                    } else {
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
                                                let Some(row) = this.dir_rows.get(idx).cloned()
                                                else {
                                                    continue;
                                                };
                                                let rel = row.rel_path.clone();
                                                let rel_toggle = row.rel_path.clone();
                                                let rel_drop = row.rel_path.clone();
                                                let rel_menu = row.rel_path.clone();
                                                let is_active = this.active_dir.as_deref()
                                                    == Some(row.rel_path.as_str());
                                                let visual_depth = row.depth.min(MAX_VISUAL_DEPTH);
                                                let indent =
                                                    px((visual_depth as f32) * 12.0 + 6.0);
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
                                                        .when(!is_active, |el| {
                                                            el.hover(|s| s.bg(c(BG_HOVER)))
                                                        })
                                                        .drag_over::<DragEntries>(|s, _, _, _| {
                                                            s.bg(c(BG_SELECTED))
                                                        })
                                                        .on_drop(cx.listener(
                                                            move |this,
                                                                  drag: &DragEntries,
                                                                  _,
                                                                  cx| {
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
                                                                move |this,
                                                                      ev: &MouseDownEvent,
                                                                      _,
                                                                      cx| {
                                                                    cx.stop_propagation();
                                                                    let synthetic = BrowseItem {
                                                                        entry_id: None,
                                                                        kind: EntryKind::Dir,
                                                                        rel_path: rel_menu.clone(),
                                                                        size: Some(
                                                                            SIDEBAR_DIR_MENU_SENTINEL,
                                                                        ),
                                                                        mtime_ms: None,
                                                                        status: EntryStatus::Present,
                                                                        explicit_tags: Vec::new(),
                                                                    };
                                                                    this.open_context_menu(
                                                                        ContextMenuTarget::Entry(
                                                                            synthetic,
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
                                                                .text_color(c(TEXT_MUTED))
                                                                .when(row.has_children, |el| {
                                                                    el.child(
                                                                        Icon::new(
                                                                            if row.expanded {
                                                                                IconName::ChevronDown
                                                                            } else {
                                                                                IconName::ChevronRight
                                                                            },
                                                                        )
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
                    }
                    .child(
                        div()
                            .id("dir-root-drop")
                            .w_full()
                            .h(px(32.0))
                            .flex_shrink_0()
                            .drag_over::<DragEntries>(|s, _, _, _| s.bg(c(BG_ELEVATED)))
                            .on_drop(cx.listener(|this, drag: &DragEntries, _, cx| {
                                this.move_dragged_items(&drag.items, None, cx);
                            })),
                    )
                }),
        )
}

fn render_drop_zones(
    prefix: &'static str,
    target_id: taggy_core::TagId,
    target_parent: Option<taggy_core::TagId>,
    allow_nest: bool,
    cx: &mut Context<TaggyApp>,
) -> AnyElement {
    div()
        .absolute()
        .inset_0()
        .flex()
        .flex_col()
        .child(
            div()
                .id(SharedString::from(format!("{prefix}-before-{target_id}")))
                .w_full()
                .when(allow_nest, |el| el.h(px(6.0)))
                .when(!allow_nest, |el| el.flex_1())
                .can_drop(|value, _, _| value.is::<DragTag>())
                .drag_over::<DragTag>(move |s, drag: &DragTag, _, _| {
                    if drag.tag_id != target_id {
                        s.border_t_2().border_color(c(ACCENT))
                    } else {
                        s
                    }
                })
                .on_drop(cx.listener(move |this, drag: &DragTag, _, cx| {
                    cx.stop_propagation();
                    TAG_DRAG_ACTIVE.store(false, Ordering::Relaxed);
                    if drag.tag_id != target_id {
                        this.reorder_tag(drag.tag_id, target_parent, Some(target_id), None, cx);
                    }
                })),
        )
        .when(allow_nest, |el| {
            el.child(
                div()
                    .id(SharedString::from(format!("{prefix}-in-{target_id}")))
                    .w_full()
                    .flex_1()
                    .can_drop(|value, _, _| value.is::<DragTag>())
                    .drag_over::<DragTag>(move |s, drag: &DragTag, _, _| {
                        if drag.tag_id != target_id {
                            s.bg(c(ACCENT_SUBTLE)).border_1().border_color(c(ACCENT))
                        } else {
                            s
                        }
                    })
                    .on_drop(cx.listener(move |this, drag: &DragTag, _, cx| {
                        cx.stop_propagation();
                        TAG_DRAG_ACTIVE.store(false, Ordering::Relaxed);
                        if drag.tag_id != target_id {
                            this.move_tag(drag.tag_id, Some(target_id), cx);
                        }
                    })),
            )
        })
        .child(
            div()
                .id(SharedString::from(format!("{prefix}-after-{target_id}")))
                .w_full()
                .when(allow_nest, |el| el.h(px(6.0)))
                .when(!allow_nest, |el| el.flex_1())
                .can_drop(|value, _, _| value.is::<DragTag>())
                .drag_over::<DragTag>(move |s, drag: &DragTag, _, _| {
                    if drag.tag_id != target_id {
                        s.border_b_2().border_color(c(ACCENT))
                    } else {
                        s
                    }
                })
                .on_drop(cx.listener(move |this, drag: &DragTag, _, cx| {
                    cx.stop_propagation();
                    TAG_DRAG_ACTIVE.store(false, Ordering::Relaxed);
                    if drag.tag_id != target_id {
                        this.reorder_tag(drag.tag_id, target_parent, None, Some(target_id), cx);
                    }
                })),
        )
        .into_any_element()
}

fn render_tag_row(
    entry: SidebarTagRow,
    row_idx: usize,
    is_dragging_tag: bool,
    app: &TaggyApp,
    cx: &mut Context<TaggyApp>,
) -> AnyElement {
    match entry {
        SidebarTagRow::Divider {
            divider_id,
            parent_id,
            name,
            depth,
            collapsed,
            section_count,
        } => {
            let visual_depth = depth.min(MAX_VISUAL_DEPTH);
            let indent = px((visual_depth as f32) * 12.0 + 6.0);
            let drag_payload = DragTag {
                tag_id: divider_id,
                is_divider: true,
                label: if name.is_empty() {
                    "divider".to_string()
                } else {
                    name.clone()
                },
            };
            let has_name = !name.is_empty();
            div()
                .id(SharedString::from(format!("tag-div-{divider_id}")))
                .relative()
                .flex()
                .items_center()
                .w_full()
                .h(px(ROW_H))
                .pl(indent)
                .pr_2()
                .gap(px(5.0))
                .cursor_pointer()
                .hover(|s| s.bg(c(BG_HOVER)))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.open_context_menu(ContextMenuTarget::Tag(divider_id), ev.position, cx);
                    }),
                )
                .on_drag(drag_payload, |drag, _, _, cx| {
                    TAG_DRAG_ACTIVE.store(true, Ordering::Relaxed);
                    cx.new(|_| drag.clone())
                })
                .when(is_dragging_tag, |el| {
                    el.child(render_drop_zones(
                        "div-drop", divider_id, parent_id, false, cx,
                    ))
                })
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .w(px(14.0))
                        .h(px(14.0))
                        .text_color(c(TEXT_MUTED))
                        .child(
                            Icon::new(if collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .with_size(Size::XSmall),
                        ),
                )
                .when(has_name, |el| {
                    el.child(
                        div()
                            .min_w_0()
                            .text_xs()
                            .text_color(c(TEXT_MUTED))
                            .truncate()
                            .child(name),
                    )
                })
                .child(div().flex_1().h(px(1.0)).bg(c(BORDER)))
                .when(collapsed && section_count > 0, |el| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(c(TEXT_MUTED))
                            .child(format!("{section_count}")),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_divider_collapsed(divider_id, cx);
                }))
                .into_any_element()
        }
        SidebarTagRow::Tag(row) => {
            let tid = row.tag_id;
            let row_parent = row.parent_id;
            let visual_depth = row.depth.min(MAX_VISUAL_DEPTH);
            let indent = px((visual_depth as f32) * 12.0 + 6.0);
            let chip = app.filter_chips.iter().find(|c| c.tag_id == tid);
            let is_active = chip.is_some();
            let is_negated = chip.is_some_and(|c| c.negated);
            let is_direct = chip.is_some_and(|c| c.direct_only);
            let dot_color = if is_negated {
                c(DANGER)
            } else {
                app.tag_colors
                    .get(&tid)
                    .copied()
                    .unwrap_or_else(|| tag_color_for(row.color.as_deref(), row_idx))
            };
            let row_bg = if is_negated {
                BG_DANGER_SUBTLE
            } else if is_active {
                BG_SELECTED
            } else {
                BG_SURFACE
            };
            let label_color = if is_negated {
                DANGER
            } else if is_active {
                TEXT_PRIMARY
            } else {
                TEXT_SECONDARY
            };
            let label = app
                .tag_paths
                .get(&tid)
                .cloned()
                .unwrap_or_else(|| row.name.clone());
            let drag_payload = DragTag {
                tag_id: tid,
                is_divider: false,
                label,
            };

            div()
                .id(SharedString::from(format!("tag-row-{tid}")))
                .relative()
                .flex()
                .items_center()
                .w_full()
                .h(px(ROW_H))
                .pl(indent)
                .pr_2()
                .gap_1()
                .cursor_pointer()
                .bg(c(row_bg))
                .when(!is_active, |el| el.hover(|s| s.bg(c(BG_HOVER))))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.open_context_menu(ContextMenuTarget::Tag(tid), ev.position, cx);
                    }),
                )
                .on_drag(drag_payload, |drag, _, _, cx| {
                    TAG_DRAG_ACTIVE.store(true, Ordering::Relaxed);
                    cx.new(|_| drag.clone())
                })
                .drag_over::<DragEntries>(|s, _, _, _| s.bg(c(BG_SELECTED)))
                .on_drop(cx.listener(move |this, drag: &DragEntries, _, cx| {
                    this.tag_dragged_items(&drag.items, tid, cx);
                }))
                .when(is_dragging_tag, |el| {
                    el.child(render_drop_zones("tag-drop", tid, row_parent, true, cx))
                })
                .child(
                    div()
                        .id(SharedString::from(format!("tag-exp-{tid}")))
                        .flex()
                        .flex_shrink_0()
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
                .child(
                    div()
                        .w(px(6.0))
                        .h(px(6.0))
                        .rounded(px(3.0))
                        .flex_shrink_0()
                        .bg(dot_color),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(c(label_color))
                        .truncate()
                        .child(row.name),
                )
                .when(is_negated || is_direct, |el| {
                    let (badge_txt, badge_bg, badge_fg) = match (is_negated, is_direct) {
                        (true, true) => ("-=", BG_DANGER_SUBTLE, DANGER),
                        (true, false) => ("-", BG_DANGER_SUBTLE, DANGER),
                        (false, true) => ("=", ACCENT_SUBTLE, ACCENT),
                        (false, false) => ("", BG_SURFACE, TEXT_MUTED),
                    };
                    el.child(
                        div()
                            .flex_shrink_0()
                            .px(px(3.0))
                            .rounded(px(2.0))
                            .bg(c(badge_bg))
                            .border_1()
                            .border_color(c(badge_fg))
                            .text_xs()
                            .text_color(c(badge_fg))
                            .child(badge_txt),
                    )
                })
                .when(
                    row.counts.direct > 0 && row.counts.direct != row.counts.subtree,
                    |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!("tag-direct-{tid}")))
                                .flex_shrink_0()
                                .px_1()
                                .rounded(px(2.0))
                                .bg(if is_direct {
                                    c(ACCENT_SUBTLE)
                                } else {
                                    c(row_bg)
                                })
                                .text_xs()
                                .text_color(c(if is_direct { ACCENT } else { TEXT_MUTED }))
                                .hover(|s| s.bg(c(BG_ELEVATED_HOVER)).text_color(c(ACCENT)))
                                .tooltip(text_tooltip("Filter direct items only"))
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
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(c(TEXT_MUTED))
                        .child(format!("{}", row.counts.subtree)),
                )
                .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, _, cx| {
                    let shift = ev.modifiers().shift;
                    let alt = ev.modifiers().alt;
                    this.set_tag_filter(tid, shift, alt, cx);
                }))
                .into_any_element()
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
        .hover(move |s| {
            let s = s.text_color(c(TEXT_PRIMARY));
            if active {
                s.bg(c(BG_ELEVATED_HOVER))
            } else {
                s
            }
        })
        .child(label)
        .on_click(on_click)
}
