use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    AppContext, Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};

use crate::model::{DragEntries, DragTag, ModalKind, SidebarMode};
use crate::state::TaggyApp;
use crate::theme::{
    ACCENT, BG_ELEVATED, BG_HOVER, BG_SELECTED, BG_SURFACE, BORDER, ROW_H, TAG_PALETTE,
    TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, c, parse_hex_color,
};

pub fn render_sidebar(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    let mode = app.sidebar_mode;
    let width = app.sidebar_width;
    let tag_rows = app.tag_rows.clone();
    let dir_rows = app.dir_rows.clone();
    let active_dir = app.active_dir.clone();
    let dir_recursive = app.dir_recursive;
    let filter_chips = app.filter_chips.clone();
    let has_ws = app.workspace.is_some();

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
                    el.when(mode == SidebarMode::Dirs, |el| {
                        el.child(
                            div()
                                .id("btn-dir-recursive")
                                .px_1()
                                .rounded(px(3.0))
                                .cursor_pointer()
                                .text_xs()
                                .text_color(c(if dir_recursive { ACCENT } else { TEXT_MUTED }))
                                .hover(|s| s.bg(c(BG_HOVER)))
                                .child(if dir_recursive { "/**" } else { "/*" })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.dir_recursive = !this.dir_recursive;
                                    this.refresh_items_cx(cx);
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("btn-sidebar-add")
                            .flex()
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
                .py_1()
                .overflow_y_scroll()
                .when(mode == SidebarMode::Tags, |el| {
                    el.children(tag_rows.into_iter().enumerate().map(|(idx, row)| {
                        let tid = row.tag_id;
                        let is_active = filter_chips.iter().any(|c| c.tag_id == tid);
                        let is_direct = filter_chips
                            .iter()
                            .any(|c| c.tag_id == tid && c.direct_only);
                        let dot_color = row
                            .color
                            .as_deref()
                            .and_then(parse_hex_color)
                            .unwrap_or_else(|| c(TAG_PALETTE[idx % TAG_PALETTE.len()]));
                        let drag_payload = DragTag {
                            tag_id: tid,
                            full_path: row.full_path.clone(),
                        };
                        let indent = px((row.depth as f32) * 12.0 + 6.0);

                        div()
                            .id(SharedString::from(format!("tag-row-{tid}")))
                            .flex()
                            .items_center()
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
                            .on_drag(drag_payload, |drag, _, _, cx| {
                                cx.new(|_| drag.clone())
                            })
                            .drag_over::<DragEntries>(|s, _, _, _| s.bg(c(BG_SELECTED)))
                            .on_drop(cx.listener(move |this, drag: &DragEntries, _, cx| {
                                this.tag_dragged_items(&drag.items, tid, cx);
                            }))
                            .drag_over::<DragTag>(|s, _, _, _| {
                                s.border_b_2().border_color(c(ACCENT))
                            })
                            .on_drop(cx.listener(move |this, drag: &DragTag, _, cx| {
                                if drag.tag_id != tid {
                                    this.move_tag(drag.tag_id, Some(tid), cx);
                                }
                            }))
                            // Expand/collapse chevron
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
                            // Muted color dot
                            .child(
                                div()
                                    .w(px(6.0))
                                    .h(px(6.0))
                                    .rounded(px(3.0))
                                    .bg(dot_color),
                            )
                            // Tag name
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(c(if is_active {
                                        TEXT_PRIMARY
                                    } else {
                                        TEXT_SECONDARY
                                    }))
                                    .truncate()
                                    .child(row.name),
                            )
                            // Direct unrefined count pill (=N) when distinct from subtree
                            .when(row.counts.direct > 0 && row.counts.direct != row.counts.subtree, |el| {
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
                            })
                            // Subtree count (right-aligned)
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
                            }))
                    }))
                    // Drop zone to promote any dragged tag back to root
                    .child(
                        div()
                            .id("tag-root-drop")
                            .flex_1()
                            .min_h(px(32.0))
                            .drag_over::<DragTag>(|s, _, _, _| s.bg(c(0x23262e)))
                            .on_drop(cx.listener(|this, drag: &DragTag, _, cx| {
                                this.move_tag(drag.tag_id, None, cx);
                            })),
                    )
                })
                .when(mode == SidebarMode::Dirs, |el| {
                    el.children(dir_rows.into_iter().map(|row| {
                        let rel = row.rel_path.clone();
                        let rel_toggle = row.rel_path.clone();
                        let is_active = active_dir.as_deref() == Some(row.rel_path.as_str());
                        let indent = px((row.depth as f32) * 12.0 + 6.0);
                        div()
                            .id(SharedString::from(format!("dir-row-{rel}")))
                            .flex()
                            .items_center()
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
                            .child(
                                div()
                                    .id(SharedString::from(format!("dir-exp-{rel}")))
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
                                            this.toggle_dir_expanded(rel_toggle.clone(), cx);
                                        }))
                                    }),
                            )
                            .child(
                                Icon::new(if is_active {
                                    IconName::FolderOpen
                                } else {
                                    IconName::Folder
                                })
                                .with_size(Size::XSmall)
                                .text_color(c(if is_active { ACCENT } else { TEXT_MUTED })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(c(if is_active {
                                        TEXT_PRIMARY
                                    } else {
                                        TEXT_SECONDARY
                                    }))
                                    .truncate()
                                    .child(row.name),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_active_dir(Some(rel.clone()), cx);
                            }))
                    }))
                }),
        )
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
