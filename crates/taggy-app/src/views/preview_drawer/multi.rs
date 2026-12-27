use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    Context, FontWeight, InteractiveElement, ObjectFit, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, div, img, prelude::FluentBuilder, px,
};
use taggy_core::EntryKind;

use crate::i18n::t;
use crate::model::{ModalKind, format_bytes};
use crate::state::TaggyApp;
use crate::theme::{ThemePalette, tag_color_for};
use crate::views::components::{tag_pill, text_tooltip};

use super::header_icon_btn;
pub(super) fn render_multi_select_inspector(
    drawer: gpui_kit::Stateful<gpui_kit::Div>,
    app: &mut TaggyApp,
    p: ThemePalette,
    cx: &mut Context<TaggyApp>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let loc = app.locale();
    let selected_items = app.selected_or_focused_browse_items();
    let total = selected_items.len();
    let total_bytes: u64 = selected_items.iter().filter_map(|i| i.size).sum();
    let size_summary = (total_bytes > 0).then(|| format_bytes(total_bytes));

    let strip_thumbs: Vec<_> = selected_items
        .iter()
        .take(4)
        .map(|it| {
            let thumb = app.preview.get_thumb(&it.rel_path, it.size, it.mtime_ms);
            let is_dir = it.kind == EntryKind::Dir;
            (thumb, is_dir)
        })
        .collect();

    let selection_tags = app.quick_tag_selection_tags();
    let mut common_tags = Vec::new();
    let mut partial_tags = Vec::new();
    for (idx, (tag, count, tot)) in selection_tags.into_iter().enumerate() {
        let full = app
            .tag_paths
            .get(&tag.id)
            .cloned()
            .unwrap_or_else(|| tag.name.clone());
        let color = app
            .tag_colors
            .get(&tag.id)
            .copied()
            .unwrap_or_else(|| tag_color_for(tag.color.as_deref(), idx));
        let has_parent = tag.parent_id.is_some();
        if count == tot {
            common_tags.push((tag.id, full, color, has_parent));
        } else {
            partial_tags.push((tag.id, full, color, count, tot));
        }
    }
    let tag_max_w = (app.preview_width - px(28.0)).max(px(120.0));

    drawer
        // Header
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .px_3()
                .py(px(9.0))
                .gap_2()
                .border_b_1()
                .border_color(p.border_hairline)
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child(match loc {
                                    crate::i18n::Locale::En => format!("{total} items"),
                                    crate::i18n::Locale::ZhCn => format!("{total} 项"),
                                }),
                        )
                        .when_some(size_summary, |el, s| {
                            el.child(div().text_size(px(11.5)).text_color(p.text_muted).child(s))
                        }),
                )
                .child(header_icon_btn(
                    "btn-preview-close",
                    Icon::new(IconName::Close),
                    t(loc, "Close inspector", "关闭检查器"),
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_preview_drawer(cx);
                    }),
                )),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    div()
                        .id("pv-multi-scroll")
                        .size_full()
                        .flex()
                        .flex_col()
                        .p_3()
                        .pr(px(10.0))
                        .gap_3()
                        .overflow_y_scroll()
                        .track_scroll(&app.preview_scroll)
                        // Mini thumbnail strip (up to 4 items)
                        .child(div().flex().items_center().gap_1().children(
                            strip_thumbs.into_iter().map(|(thumb, is_dir)| {
                                let has_thumb = thumb.is_some();
                                div()
                                    .flex_1()
                                    .h(px(48.0))
                                    .rounded(px(4.0))
                                    .bg(p.canvas)
                                    .border_1()
                                    .border_color(p.border_hairline)
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when_some(thumb, |el, path| {
                                        el.child(img(path).size_full().object_fit(ObjectFit::Cover))
                                    })
                                    .when(!has_thumb, |el| {
                                        el.child(
                                            Icon::new(if is_dir {
                                                IconName::Folder
                                            } else {
                                                IconName::File
                                            })
                                            .with_size(Size::Small)
                                            .text_color(p.text_muted),
                                        )
                                    })
                            }),
                        ))
                        // Common Tags
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .pt_2()
                                .border_t_1()
                                .border_color(p.border_hairline)
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.text_muted)
                                                .child(t(loc, "Common Tags", "共有标签")),
                                        )
                                        .child(
                                            div()
                                                .id("pv-batch-add-tag")
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .w(px(20.0))
                                                .h(px(20.0))
                                                .rounded(px(4.0))
                                                .cursor_pointer()
                                                .text_color(p.text_muted)
                                                .hover(move |s| {
                                                    s.bg(p.control_hover).text_color(p.accent)
                                                })
                                                .tooltip(text_tooltip(t(
                                                    loc,
                                                    "Tag all selected (T)",
                                                    "为选中项全部打标签 (T)",
                                                )))
                                                .child(
                                                    Icon::new(IconName::Plus)
                                                        .with_size(Size::XSmall),
                                                )
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.open_modal(
                                                        ModalKind::QuickTag,
                                                        "",
                                                        window,
                                                        cx,
                                                    );
                                                })),
                                        ),
                                )
                                .when(!common_tags.is_empty(), |el| {
                                    el.child(
                                        div().flex().flex_wrap().items_center().gap_1().children(
                                            common_tags.into_iter().map(
                                                |(tid, full, color, has_parent)| {
                                                    tag_pill(
                                                        format!("pv-common-{tid}"),
                                                        full,
                                                        color,
                                                    )
                                                    .has_parent(has_parent)
                                                    .max_w(tag_max_w)
                                                    .on_promote(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.promote_selected_entries_tag(
                                                                tid, cx,
                                                            );
                                                        },
                                                    ))
                                                    .on_remove(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.untag_selected_entries(tid, cx);
                                                        },
                                                    ))
                                                },
                                            ),
                                        ),
                                    )
                                }),
                        )
                        // Partial Tags (dashed border k/n, click applies to all selected)
                        .when(!partial_tags.is_empty(), |el| {
                            el.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .pt_2()
                                    .border_t_1()
                                    .border_color(p.border_hairline)
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_muted)
                                            .child(t(loc, "Partial Tags", "部分标签")),
                                    )
                                    .child(
                                        div().flex().flex_wrap().items_center().gap_1().children(
                                            partial_tags.into_iter().map(
                                                |(tid, full, color, count, tot)| {
                                                    let display_col = p.tag_display_color(color);
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "pv-partial-{tid}"
                                                        )))
                                                        .flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .h(px(21.0))
                                                        .px(px(7.0))
                                                        .max_w(tag_max_w)
                                                        .rounded(px(4.0))
                                                        .border_1()
                                                        .border_dashed()
                                                        .border_color(p.border_control)
                                                        .bg(p.control)
                                                        .cursor_pointer()
                                                        .text_size(px(11.5))
                                                        .text_color(p.text_primary)
                                                        .hover(move |s| s.border_color(p.accent))
                                                        .tooltip(text_tooltip(t(
                                                            loc,
                                                            "Click to apply to all selected items",
                                                            "点击应用到所有选中项",
                                                        )))
                                                        .child(
                                                            div()
                                                                .w(px(6.0))
                                                                .h(px(6.0))
                                                                .rounded_full()
                                                                .flex_shrink_0()
                                                                .bg(display_col),
                                                        )
                                                        .child(
                                                            div().min_w_0().truncate().child(full),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .text_color(p.text_muted)
                                                                .child(format!("{count}/{tot}")),
                                                        )
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.apply_tag_to_selected(tid, cx);
                                                            },
                                                        ))
                                                },
                                            ),
                                        ),
                                    ),
                            )
                        }),
                )
                .vertical_scrollbar(&app.preview_scroll),
        )
}
