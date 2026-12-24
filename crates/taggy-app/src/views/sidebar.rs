use std::sync::atomic::{AtomicBool, Ordering};

use crate::model::{
    ContextMenuTarget, DragEntries, DragTag, InlineEditState, SidebarMode, SidebarTagRow,
};
use crate::state::{ResizeSide, TaggyApp};
use crate::theme::{ROW_H, ThemePalette, palette, tag_color_for};
use crate::views::components::{empty_state, text_tooltip, text_tooltip_with_kbd};
use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    AnyElement, AppContext, Context, FontWeight, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, SharedString, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder, px, uniform_list,
};
use taggy_core::{EntryStatus, Term};

const MAX_VISUAL_DEPTH: usize = 6;
const TAG_ICON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12.586 2.586A2 2 0 0 0 11.172 2H4a2 2 0 0 0-2 2v7.172a2 2 0 0 0 .586 1.414l8.704 8.704a2.426 2.426 0 0 0 3.42 0l6.58-6.58a2.426 2.426 0 0 0 0-3.42z"/><circle cx="7.5" cy="7.5" r=".5" fill="currentColor"/></svg>"#;

static TAG_DRAG_ACTIVE: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
const NEW_TAG_KBD: &str = "⌘⇧T";
#[cfg(not(target_os = "macos"))]
const NEW_TAG_KBD: &str = "Ctrl+Shift+T";

#[cfg(target_os = "macos")]
const NEW_FOLDER_KBD: &str = "⌘⇧N";
#[cfg(not(target_os = "macos"))]
const NEW_FOLDER_KBD: &str = "Ctrl+Shift+N";

pub fn render_sidebar(
    app: &mut TaggyApp,
    is_overlay: bool,
    cx: &mut Context<TaggyApp>,
) -> impl IntoElement {
    let p = palette(cx);
    let mode = app.sidebar_mode;
    let width = app.sidebar_width;
    let tag_count = app.tag_rows.len();
    let dir_count = app.dir_rows.len();
    let has_ws = app.workspace.is_some();
    let mono_font = cx.theme().mono_font_family.clone();
    let mono_for_tags = mono_font.clone();
    let has_active_drag = cx.has_active_drag();
    if !has_active_drag {
        TAG_DRAG_ACTIVE.store(false, Ordering::Relaxed);
    }
    let is_dragging_tag = has_active_drag && TAG_DRAG_ACTIVE.load(Ordering::Relaxed);

    let is_resizing = app
        .active_resize
        .is_some_and(|r| r.side == ResizeSide::Sidebar);

    let is_all_active = app.filter_chips.is_empty() && app.special_terms.is_empty();
    let is_untagged_active = app.special_terms.contains(&Term::Untagged);
    let is_missing_active = app
        .special_terms
        .contains(&Term::Status(EntryStatus::Missing));
    let missing_count = app.missing_count;

    div()
        .id("sidebar")
        .when(is_overlay, |s| {
            s.occlude()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .shadow_lg()
        })
        .when(!is_overlay, |s| s.relative())
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w(width)
        .h_full()
        .bg(p.chrome)
        .border_r_1()
        .border_color(p.border_hairline)
        .overflow_hidden()
        // Pinned Smart Views (always visible in both Tags and Folders modes)
        .when(has_ws, |el| {
            el.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .py_1()
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .child(smart_filter_row(
                        SmartFilterRow {
                            id: "smart-all",
                            icon: Icon::new(IconName::Inbox),
                            label: "All Files",
                            active: is_all_active,
                            badge: None,
                            warning: false,
                            mono_font: mono_font.clone(),
                            p,
                        },
                        cx.listener(|this, _, _, cx| {
                            this.filter_chips.clear();
                            this.special_terms.clear();
                            this.refresh_items(cx);
                            cx.notify();
                        }),
                    ))
                    .child(smart_filter_row(
                        SmartFilterRow {
                            id: "smart-untagged",
                            icon: Icon::default().data(TAG_ICON_SVG),
                            label: "Untagged",
                            active: is_untagged_active,
                            badge: None,
                            warning: false,
                            mono_font: mono_font.clone(),
                            p,
                        },
                        cx.listener(|this, _, _, cx| {
                            this.toggle_special_term(Term::Untagged, cx);
                        }),
                    ))
                    .when(missing_count > 0 || is_missing_active, |s| {
                        s.child(smart_filter_row(
                            SmartFilterRow {
                                id: "smart-missing",
                                icon: Icon::new(IconName::TriangleAlert),
                                label: "Missing",
                                active: is_missing_active,
                                badge: (missing_count > 0).then(|| format!("{missing_count}")),
                                warning: true,
                                mono_font: mono_font.clone(),
                                p,
                            },
                            cx.listener(|this, _, _, cx| {
                                this.toggle_special_term(Term::Status(EntryStatus::Missing), cx);
                            }),
                        ))
                    }),
            )
        })
        // Mode tabs [Tags | Folders] + single '+' action button
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .h(px(30.0))
                .px_2()
                .gap_1()
                .border_b_1()
                .border_color(p.border_hairline)
                .child(tab_pill(
                    "tab-tags",
                    "Tags",
                    mode == SidebarMode::Tags,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.set_sidebar_mode(SidebarMode::Tags, cx);
                    }),
                ))
                .child(tab_pill(
                    "tab-dirs",
                    "Folders",
                    mode == SidebarMode::Dirs,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.set_sidebar_mode(SidebarMode::Dirs, cx);
                    }),
                ))
                .child(div().flex_1())
                .when(has_ws, |el| {
                    el.child(
                        div()
                            .id("btn-sidebar-add")
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .w(px(20.0))
                            .h(px(20.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .text_color(p.text_muted)
                            .hover(move |s| s.bg(p.control_hover).text_color(p.text_primary))
                            .tooltip(match mode {
                                SidebarMode::Tags => text_tooltip_with_kbd("New tag", NEW_TAG_KBD),
                                SidebarMode::Dirs => {
                                    text_tooltip_with_kbd("New folder", NEW_FOLDER_KBD)
                                }
                            })
                            .child(Icon::new(IconName::Plus).with_size(Size::XSmall))
                            .on_click(cx.listener(|this, _, window, cx| match this.sidebar_mode {
                                SidebarMode::Tags => {
                                    this.start_inline_edit(
                                        InlineEditState::NewTag { parent_id: None },
                                        "",
                                        window,
                                        cx,
                                    );
                                }
                                SidebarMode::Dirs => {
                                    let parent_dir = this.active_dir.clone().unwrap_or_default();
                                    this.start_inline_edit(
                                        InlineEditState::NewFolder { parent_dir },
                                        "",
                                        window,
                                        cx,
                                    );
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
                    let new_tag_inline = matches!(app.inline_edit, Some(InlineEditState::NewTag { .. }));
                    let el = el.when(new_tag_inline, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1()
                                .h(px(ROW_H))
                                .px_2()
                                .bg(p.selected)
                                .child(
                                    div()
                                        .w(px(6.0))
                                        .h(px(6.0))
                                        .rounded_full()
                                        .flex_shrink_0()
                                        .bg(p.accent),
                                )
                                .child(
                                    div().flex_1().min_w_0().child(
                                        Input::new(&app.inline_edit_input)
                                            .appearance(false)
                                            .small()
                                            .text_size(px(12.5)),
                                    ),
                                ),
                        )
                    });
                    if tag_count == 0 {
                        el.child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_h_0()
                                .items_center()
                                .justify_center()
                                .when(has_ws && !new_tag_inline, |el| {
                                    let entity = cx.entity().clone();
                                    el.child(
                                        empty_state(IconName::Inbox, "No tags yet", None).action(
                                            "sidebar-empty-new-tag",
                                            "New Tag",
                                            move |_, window, cx| {
                                                entity.update(cx, |this, cx| {
                                                    this.start_inline_edit(
                                                        InlineEditState::NewTag { parent_id: None },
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
                            div()
                                .relative()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .child(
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
                                                    let Some(row) =
                                                        this.tag_rows.get(idx).cloned()
                                                    else {
                                                        continue;
                                                    };
                                                    out.push(render_tag_row(
                                                        row,
                                                        idx,
                                                        is_dragging_tag,
                                                        &mono_for_tags,
                                                        p,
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
                                )
                                .vertical_scrollbar(&app.tag_scroll),
                        )
                    }
                    .child(
                        div()
                            .id("tag-root-drop")
                            .w_full()
                            .h(px(32.0))
                            .flex_shrink_0()
                            .drag_over::<DragTag>(move |s, _, _, _| s.bg(p.control_hover))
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
                                .bg(if is_root_active {
                                    p.selected
                                } else {
                                    p.chrome
                                })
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
                                    .text_color(if is_root_active { p.accent } else { p.text_muted }),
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
                                        "No subfolders"
                                    } else {
                                        "No workspace"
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
                                            move |this: &mut TaggyApp,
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
                                                    px(((visual_depth + 1) as f32) * 12.0 + 6.0);
                                                rows.push(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "dir-row-{rel}"
                                                        )))
                                                        .relative()
                                                        .flex()
                                                        .items_center()
                                                        .w_full()
                                                        .h(px(ROW_H))
                                                        .pl(indent)
                                                        .pr(px(10.0))
                                                        .gap_1()
                                                        .cursor_pointer()
                                                        .bg(if is_active {
                                                            p.selected
                                                        } else {
                                                            p.chrome
                                                        })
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
                                                            .text_color(if is_active {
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
                                                                .text_color(if is_active {
                                                                    p.text_primary
                                                                } else {
                                                                    p.text_secondary
                                                                })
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
                }),
        )
        .child(
            div()
                .id("sidebar-resize-handle")
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .w(px(4.0))
                .cursor_col_resize()
                .when(is_resizing, |s| s.bg(p.accent))
                .hover(move |s| s.bg(p.accent))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.start_resize(ResizeSide::Sidebar, ev.position.x.into());
                        cx.notify();
                    }),
                ),
        )
}

fn render_drop_zones(
    prefix: &'static str,
    target_id: taggy_core::TagId,
    target_parent: Option<taggy_core::TagId>,
    allow_nest: bool,
    p: ThemePalette,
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
                        s.border_t_2().border_color(p.accent)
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
                            s.bg(p.accent_subtle).border_1().border_color(p.accent)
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
                        s.border_b_2().border_color(p.accent)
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

fn render_indent_guides(count: usize, base_offset: f32, p: ThemePalette) -> Vec<AnyElement> {
    (0..count)
        .map(|d| {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(base_offset + (d as f32) * 12.0))
                .w(px(1.0))
                .bg(p.border_hairline.opacity(0.8))
                .into_any_element()
        })
        .collect()
}

fn render_tag_row(
    entry: SidebarTagRow,
    row_idx: usize,
    is_dragging_tag: bool,
    mono_font: &SharedString,
    p: ThemePalette,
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
            let div_group = SharedString::from(format!("tag-div-grp-{divider_id}"));
            div()
                .id(SharedString::from(format!("tag-div-{divider_id}")))
                .group(div_group.clone())
                .relative()
                .flex()
                .items_center()
                .w_full()
                .h(px(ROW_H))
                .pl(indent)
                .pr(px(10.0))
                .gap(px(5.0))
                .cursor_pointer()
                .hover(move |s| s.bg(p.control_hover))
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
                .when(visual_depth > 0, |el| {
                    el.children(render_indent_guides(visual_depth, 12.5, p))
                })
                .when(is_dragging_tag, |el| {
                    el.child(render_drop_zones(
                        "div-drop", divider_id, parent_id, false, p, cx,
                    ))
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .w(px(14.0))
                        .h(px(14.0))
                        .text_color(p.text_muted)
                        // Persistent caret when collapsed; hover-reveal when expanded
                        .when(collapsed, |el| el.flex())
                        .when(!collapsed, |el| {
                            el.hidden()
                                .group_hover(div_group, |s| s.flex().items_center().justify_center())
                        })
                        .child(
                            Icon::new(if collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .with_size(Size::XSmall),
                        ),
                )
                .child(if matches!(app.inline_edit, Some(InlineEditState::RenameTag(id)) if id == divider_id) {
                    div()
                        .flex_1()
                        .min_w_0()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            Input::new(&app.inline_edit_input)
                                .appearance(false)
                                .small()
                                .text_size(px(12.0)),
                        )
                        .into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(5.0))
                        .when(has_name, |el| {
                            el.child(
                                div()
                                    .min_w_0()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_muted)
                                    .truncate()
                                    .child(name.to_uppercase()),
                            )
                        })
                        .child(div().flex_1().h(px(1.0)).bg(p.border_hairline))
                        .into_any_element()
                })
                .when(collapsed && section_count > 0, |el| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .font_family(mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(p.text_muted)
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
                p.danger
            } else {
                p.tag_display_color(
                    app.tag_colors
                        .get(&tid)
                        .copied()
                        .unwrap_or_else(|| tag_color_for(row.color.as_deref(), row_idx)),
                )
            };
            let row_bg = if is_negated {
                p.danger_subtle
            } else if is_active {
                p.selected
            } else {
                p.chrome
            };
            let label_color = if is_negated {
                p.danger
            } else if is_active {
                p.text_primary
            } else {
                p.text_secondary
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

            let effective_count = if is_direct {
                row.counts.direct
            } else {
                row.counts.subtree
            };
            let count_tooltip = if row.counts.direct != row.counts.subtree {
                Some(format!(
                    "{} direct / {} total (Shift+Click for direct)",
                    row.counts.direct, row.counts.subtree
                ))
            } else {
                None
            };
            let row_group = SharedString::from(format!("tag-row-grp-{tid}"));
            div()
                .id(SharedString::from(format!("tag-row-{tid}")))
                .group(row_group)
                .relative()
                .flex()
                .items_center()
                .w_full()
                .h(px(ROW_H))
                .pl(indent)
                .pr(px(10.0))
                .gap_1()
                .cursor_pointer()
                .bg(row_bg)
                .when(!is_active, |el| el.hover(move |s| s.bg(p.control_hover)))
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
                .drag_over::<DragEntries>(move |s, _, _, _| s.bg(p.selected))
                .on_drop(cx.listener(move |this, drag: &DragEntries, _, cx| {
                    this.tag_dragged_items(&drag.items, tid, cx);
                }))
                .when(visual_depth > 0, |el| {
                    el.children(render_indent_guides(visual_depth, 12.5, p))
                })
                .when(is_dragging_tag, |el| {
                    el.child(render_drop_zones("tag-drop", tid, row_parent, true, p, cx))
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
                                    this.toggle_tag_expanded(tid, cx);
                                },
                            ))
                        }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("tag-dot-{tid}")))
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(14.0))
                        .h(px(14.0))
                        .rounded(px(3.0))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.control_hover))
                        .tooltip(text_tooltip("Change color"))
                        .child(
                            div()
                                .w(px(6.0))
                                .h(px(6.0))
                                .rounded(px(3.0))
                                .bg(dot_color),
                        )
                        .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_color_popover(tid, Some(ev.position()), window, cx);
                        })),
                )
                .child(
                    if matches!(app.inline_edit, Some(InlineEditState::RenameTag(id)) if id == tid) {
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                Input::new(&app.inline_edit_input)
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
                            .text_color(label_color)
                            .truncate()
                            .child(row.name)
                            .into_any_element()
                    },
                )
                .when(is_negated || is_direct, |el| {
                    let (badge_txt, badge_fg) = match (is_negated, is_direct) {
                        (true, true) => ("-=", p.danger),
                        (true, false) => ("-", p.danger),
                        (false, true) => ("=", p.accent),
                        (false, false) => ("", p.text_muted),
                    };
                    el.child(
                        div()
                            .flex_shrink_0()
                            .font_family(mono_font.clone())
                            .text_size(px(11.0))
                            .text_color(badge_fg)
                            .child(badge_txt),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!("tag-cnt-{tid}")))
                        .flex_shrink_0()
                        .font_family(mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(if is_direct { p.accent } else { p.text_muted })
                        .when_some(count_tooltip, |el, tip| el.tooltip(text_tooltip(tip)))
                        .child(format!("{effective_count}")),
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

struct SmartFilterRow {
    id: &'static str,
    icon: Icon,
    label: &'static str,
    active: bool,
    badge: Option<String>,
    warning: bool,
    mono_font: SharedString,
    p: ThemePalette,
}

fn smart_filter_row(
    row: SmartFilterRow,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let SmartFilterRow {
        id,
        icon,
        label,
        active,
        badge,
        warning,
        mono_font,
        p,
    } = row;
    let icon_color = if warning {
        p.warning
    } else if active {
        p.accent
    } else {
        p.text_muted
    };
    let text_color = if warning && active {
        p.warning
    } else if active {
        p.text_primary
    } else {
        p.text_secondary
    };

    div()
        .id(id)
        .flex()
        .items_center()
        .w_full()
        .h(px(ROW_H))
        .pl(px(10.0))
        .pr_2()
        .gap_2()
        .cursor_pointer()
        .bg(if active { p.selected } else { p.chrome })
        .when(!active, |s| s.hover(move |s| s.bg(p.control_hover)))
        .child(
            icon
                .with_size(Size::XSmall)
                .flex_shrink_0()
                .text_color(icon_color),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.5))
                .text_color(text_color)
                .truncate()
                .child(label),
        )
        .when_some(badge, |el, count| {
            el.child(
                div()
                    .flex_shrink_0()
                    .font_family(mono_font)
                    .text_size(px(11.5))
                    .text_color(if warning { p.warning } else { p.text_muted })
                    .child(count),
            )
        })
        .on_click(on_click)
}

fn tab_pill(
    id: &'static str,
    label: &'static str,
    active: bool,
    p: ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_2()
        .h(px(20.0))
        .flex()
        .items_center()
        .rounded(px(4.0))
        .cursor_pointer()
        .text_size(px(12.0))
        .bg(if active { p.control } else { p.chrome })
        .text_color(if active { p.text_primary } else { p.text_muted })
        .hover(move |s| {
            let s = s.text_color(p.text_primary);
            if active { s.bg(p.control_hover) } else { s }
        })
        .child(label)
        .on_click(on_click)
}
