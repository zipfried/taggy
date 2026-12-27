use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    AnyElement, AppContext, Context, ExternalPaths, FontWeight, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, ParentElement, SharedString, StatefulInteractiveElement, Styled,
    div, prelude::FluentBuilder, px, uniform_list,
};

use crate::i18n::t;
use crate::model::{ContextMenuTarget, DragEntries, DragTag, InlineEditState, SidebarTagRow};
use crate::state::TaggyApp;
use crate::theme::{ROW_H, ThemePalette, tag_color_for};
use crate::views::components::{empty_state, text_tooltip};

use super::{MAX_VISUAL_DEPTH, render_indent_guides};

#[allow(clippy::too_many_arguments)]
pub(super) fn render_tags_section(
    el: gpui_kit::Stateful<gpui_kit::Div>,
    app: &TaggyApp,
    tag_count: usize,
    has_ws: bool,
    is_dragging_tag: bool,
    mono_for_tags: SharedString,
    p: ThemePalette,
    cx: &mut Context<TaggyApp>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let loc = app.locale();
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
                        empty_state(IconName::Inbox, t(loc, "No tags yet", "暂无标签"), None)
                            .action(
                                "sidebar-empty-new-tag",
                                t(loc, "New Tag", "新建标签"),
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
                        t(loc, "No workspace", "未打开工作区"),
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
                            move |this: &mut TaggyApp, range: std::ops::Range<usize>, _, cx| {
                                let mut out = Vec::with_capacity(range.len());
                                for idx in range {
                                    let Some(row) = this.tag_rows.get(idx).cloned() else {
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
                this.dragging_tag = false;
                this.move_tag(drag.tag_id, None, cx);
            }))
            .when(has_ws, |el| {
                el.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.open_context_menu(ContextMenuTarget::TagSidebarEmpty, ev.position, cx);
                    }),
                )
            }),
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
                    this.dragging_tag = false;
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
                        this.dragging_tag = false;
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
                    this.dragging_tag = false;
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
                .on_drag(drag_payload, {
                    let entity = cx.entity().clone();
                    move |drag, _, _, cx| {
                        entity.update(cx, |this, _| this.dragging_tag = true);
                        cx.new(|_| drag.clone())
                    }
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
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .w(px(14.0))
                        .h(px(14.0))
                        .text_color(p.text_muted)
                        // Persistent caret when collapsed; hover-reveal when expanded
                        .when(!collapsed, |el| {
                            el.invisible().group_hover(div_group, |s| s.visible())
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
                .on_drag(drag_payload, {
                    let entity = cx.entity().clone();
                    move |drag, _, _, cx| {
                        entity.update(cx, |this, _| this.dragging_tag = true);
                        cx.new(|_| drag.clone())
                    }
                })
                .drag_over::<DragEntries>(move |s, _, _, _| s.bg(p.selected))
                .on_drop(cx.listener(move |this, drag: &DragEntries, _, cx| {
                    this.tag_dragged_items(&drag.items, tid, cx);
                }))
                .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(p.selected))
                .on_drop(cx.listener(move |this, ext: &ExternalPaths, _, cx| {
                    this.import_external_paths(ext.paths(), Some(tid), cx);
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
                        .child(div().w(px(6.0)).h(px(6.0)).rounded(px(3.0)).bg(dot_color))
                        .on_click(cx.listener(
                            move |this, ev: &gpui_kit::ClickEvent, window, cx| {
                                cx.stop_propagation();
                                this.open_color_popover(tid, Some(ev.position()), window, cx);
                            },
                        )),
                )
                .child(
                    if matches!(app.inline_edit, Some(InlineEditState::RenameTag(id)) if id == tid)
                    {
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
