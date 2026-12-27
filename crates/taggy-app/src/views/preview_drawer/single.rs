use std::collections::HashMap;

use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    ClickEvent, Context, FontWeight, InteractiveElement, IntoElement, MouseButton, ObjectFit,
    ParentElement, StatefulInteractiveElement, Styled, StyledImage, div, img, linear_color_stop,
    linear_gradient, prelude::FluentBuilder, px, rgb,
};
use taggy_core::{EntryKind, EntryStatus};

use crate::i18n::t;
use crate::model::{InlineEditState, ModalKind, format_bytes, format_mtime_local};
use crate::preview::{PreviewData, format_duration};
use crate::state::TaggyApp;
use crate::theme::{ThemePalette, rgba_f, tag_color_for};
use crate::views::components::{tag_pill, text_tooltip};
use crate::views::icons::EXPAND_ICON_SVG;

use super::header_icon_btn;

pub(super) fn render_single_inspector(
    drawer: gpui_kit::Stateful<gpui_kit::Div>,
    app: &mut TaggyApp,
    p: ThemePalette,
    cx: &mut Context<TaggyApp>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let drawer_width = app.preview_width;
    let loc = app.locale();
    let Some(entry) = app.focused_item().cloned() else {
        return drawer.child(
            div().flex().flex_1().items_center().justify_center().child(
                Icon::new(IconName::Eye)
                    .with_size(Size::Large)
                    .text_color(p.text_muted.opacity(0.4)),
            ),
        );
    };

    let preview_data = app.preview.data.clone();
    let preview_rel_path = app.preview.rel_path.clone();
    let mono_font = cx.theme().mono_font_family.clone();

    let tag_paths = app.tag_paths.clone();
    let tag_has_parent: HashMap<_, _> = app
        .tags
        .iter()
        .filter(|t| !t.is_divider)
        .map(|t| (t.id, t.parent_id.is_some()))
        .collect();
    let tag_max_w = (drawer_width - px(28.0)).max(px(120.0));

    let eid = entry.entry_id;
    let name = taggy_core::path::rel_name(&entry.rel_path).to_string();
    let rel_path = entry.rel_path.clone();
    let parent_dir = rel_path.rsplit_once('/').map(|(d, _)| d.to_string());
    let is_missing = entry.status == EntryStatus::Missing;
    let ext_upper = rel_path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_uppercase())
        .filter(|e| !e.is_empty() && e.len() <= 8);
    let size_label = if is_missing || entry.kind == EntryKind::Dir {
        None
    } else {
        entry.size.map(format_bytes)
    };
    let modified_label = entry.mtime_ms.map(format_mtime_local);
    let is_loading = !is_missing
        && (preview_data.is_none() || preview_rel_path.as_deref() != Some(rel_path.as_str()));

    let explicit_tags: Vec<_> = app
        .tags_in_library_order(&entry.explicit_tags)
        .into_iter()
        .enumerate()
        .map(|(idx, tid)| {
            let full = tag_paths.get(&tid).cloned().unwrap_or_default();
            let color = app
                .tag_colors
                .get(&tid)
                .copied()
                .unwrap_or_else(|| tag_color_for(None, idx));
            let has_parent = tag_has_parent.get(&tid).copied().unwrap_or(false);
            (tid, full, color, has_parent)
        })
        .collect();

    let rel_for_relink = rel_path.clone();
    let has_tags = !explicit_tags.is_empty();

    let fade_color = p.canvas;
    let fade_clear = rgba_f(
        (fade_color.to_rgb().r * 255.0) as u8,
        (fade_color.to_rgb().g * 255.0) as u8,
        (fade_color.to_rgb().b * 255.0) as u8,
        0.0,
    );

    drawer
        // 1. Compact Header: filename + icon-only actions (Open, Reveal, Copy Path, Close)
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .px_3()
                .py(px(9.0))
                .border_b_1()
                .border_color(p.border_hairline)
                .child(
                    if matches!(
                        &app.inline_edit,
                        Some(InlineEditState::RenamePath(r)) if r == &rel_path
                    ) {
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_1()
                            .rounded(px(3.0))
                            .bg(p.canvas)
                            .border_1()
                            .border_color(p.accent)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .child(
                                Input::new(&app.inline_edit_input)
                                    .appearance(false)
                                    .small()
                                    .text_size(px(13.0)),
                            )
                            .into_any_element()
                    } else {
                        let rel_rename = rel_path.clone();
                        let name_rename = name.clone();
                        div()
                            .id("pv-title-rename")
                            .flex_1()
                            .min_w_0()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if is_missing {
                                p.text_muted
                            } else {
                                p.text_primary
                            })
                            .when(is_missing, |s| s.line_through())
                            .truncate()
                            .child(name)
                            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                if ev.click_count() >= 2 {
                                    this.start_inline_edit(
                                        InlineEditState::RenamePath(rel_rename.clone()),
                                        &name_rename,
                                        window,
                                        cx,
                                    );
                                }
                            }))
                            .into_any_element()
                    },
                )
                .when(!is_missing, |el| {
                    el.child(header_icon_btn(
                        "pv-act-open",
                        Icon::new(IconName::ExternalLink),
                        t(loc, "Open in default app", "用默认应用打开"),
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.open_selected_entry(cx);
                        }),
                    ))
                    .child(header_icon_btn(
                        "pv-act-reveal",
                        Icon::new(IconName::FolderOpen),
                        t(loc, "Reveal in File Manager", "在文件管理器中显示"),
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.reveal_selected_in_file_manager(cx);
                        }),
                    ))
                })
                .child(header_icon_btn(
                    "pv-act-copy-path",
                    Icon::new(IconName::Copy),
                    t(loc, "Copy full path", "复制完整路径"),
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.copy_plain_paths(cx);
                    }),
                ))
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
        // Scrollable Inspector Body
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    div()
                        .id("preview-body")
                        .size_full()
                        .flex()
                        .flex_col()
                        .p_3()
                        .pr(px(10.0))
                        .gap_3()
                        .overflow_y_scroll()
                        .track_scroll(&app.preview_scroll)
                        // 2. Media Stage + inline single-line spec
                        .when(is_loading, |body| {
                            body.child(
                                div()
                                    .w_full()
                                    .h(px(120.0))
                                    .rounded(px(6.0))
                                    .bg(p.canvas)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        Spinner::new()
                                            .icon(IconName::LoaderCircle)
                                            .with_size(Size::Medium)
                                            .color(p.text_muted),
                                    ),
                            )
                        })
                        .when(!is_loading, |body| {
                            body.when_some(preview_data, |body, data| match data {
                                PreviewData::Image { path, dimensions } => {
                                    let mut parts = Vec::new();
                                    if let Some(ext) = &ext_upper {
                                        parts.push(ext.clone());
                                    }
                                    if let Some((w, h)) = dimensions {
                                        parts.push(format!("{w}×{h}"));
                                    }
                                    if let Some(sz) = &size_label {
                                        parts.push(sz.clone());
                                    }
                                    let spec_line = parts.join(" · ");
                                    body.child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .id("btn-image-lightbox")
                                                    .w_full()
                                                    .max_h(px(260.0))
                                                    .rounded(px(6.0))
                                                    .bg(p.canvas)
                                                    .border_1()
                                                    .border_color(p.border_hairline)
                                                    .overflow_hidden()
                                                    .cursor_pointer()
                                                    .hover(move |s| s.border_color(p.accent))
                                                    .tooltip(text_tooltip(t(
                                                        loc,
                                                        "Open in Lightbox",
                                                        "在灯箱中打开",
                                                    )))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .child(
                                                        img(path)
                                                            .w_full()
                                                            .max_h(px(260.0))
                                                            .object_fit(ObjectFit::Contain),
                                                    )
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.open_lightbox(cx);
                                                    })),
                                            )
                                            .when(!spec_line.is_empty(), |el| {
                                                el.child(
                                                    div()
                                                        .font_family(mono_font.clone())
                                                        .text_size(px(11.0))
                                                        .text_color(p.text_muted)
                                                        .child(spec_line),
                                                )
                                            }),
                                    )
                                }
                                PreviewData::Video {
                                    poster,
                                    duration_secs,
                                    dimensions,
                                    ..
                                } => {
                                    let has_poster = poster.is_some();
                                    let mut parts = Vec::new();
                                    if let Some(ext) = &ext_upper {
                                        parts.push(ext.clone());
                                    }
                                    if let Some(d) = duration_secs {
                                        parts.push(format_duration(d));
                                    }
                                    if let Some((w, h)) = dimensions {
                                        parts.push(format!("{w}×{h}"));
                                    }
                                    if let Some(sz) = &size_label {
                                        parts.push(sz.clone());
                                    }
                                    let spec_line = parts.join(" · ");
                                    body.child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .id("btn-video-lightbox")
                                                    .relative()
                                                    .w_full()
                                                    .h(px(164.0))
                                                    .rounded(px(6.0))
                                                    .bg(p.canvas)
                                                    .border_1()
                                                    .border_color(p.border_hairline)
                                                    .overflow_hidden()
                                                    .cursor_pointer()
                                                    .hover(move |s| s.border_color(p.accent))
                                                    .tooltip(text_tooltip(t(
                                                        loc,
                                                        "Open in Lightbox",
                                                        "在灯箱中打开",
                                                    )))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .when_some(poster, |el, poster_path| {
                                                        el.child(
                                                            img(poster_path)
                                                                .size_full()
                                                                .object_fit(ObjectFit::Contain),
                                                        )
                                                    })
                                                    .when(!has_poster, |el| {
                                                        el.child(
                                                            Icon::new(IconName::Play)
                                                                .with_size(Size::Large)
                                                                .text_color(p.text_muted),
                                                        )
                                                    })
                                                    .when(has_poster, |el| {
                                                        el.child(
                                                            div()
                                                                .absolute()
                                                                .w(px(30.0))
                                                                .h(px(30.0))
                                                                .rounded_full()
                                                                .bg(p.overlay_badge)
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .child(
                                                                    Icon::new(IconName::Play)
                                                                        .with_size(Size::Small)
                                                                        .text_color(rgb(0xffffff)),
                                                                ),
                                                        )
                                                    })
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.open_lightbox(cx);
                                                    })),
                                            )
                                            .when(!spec_line.is_empty(), |el| {
                                                el.child(
                                                    div()
                                                        .font_family(mono_font.clone())
                                                        .text_size(px(11.0))
                                                        .text_color(p.text_muted)
                                                        .child(spec_line),
                                                )
                                            }),
                                    )
                                }
                                PreviewData::Text { snippet, truncated } => body.child(
                                    div()
                                        .relative()
                                        .w_full()
                                        .max_h(px(210.0))
                                        .rounded(px(6.0))
                                        .bg(p.canvas)
                                        .border_1()
                                        .border_color(p.border_hairline)
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .p_2()
                                                .pr(px(28.0))
                                                .font_family(mono_font.clone())
                                                .text_size(px(11.5))
                                                .text_color(p.text_secondary)
                                                .child(snippet),
                                        )
                                        .when(truncated, |el| {
                                            el.child(
                                                div()
                                                    .absolute()
                                                    .left_0()
                                                    .right_0()
                                                    .bottom_0()
                                                    .h(px(36.0))
                                                    .bg(linear_gradient(
                                                        180.0,
                                                        linear_color_stop(fade_clear, 0.0),
                                                        linear_color_stop(fade_color, 1.0),
                                                    )),
                                            )
                                        })
                                        .child(
                                            div()
                                                .id("btn-text-lightbox")
                                                .absolute()
                                                .top(px(6.0))
                                                .right(px(6.0))
                                                .w(px(20.0))
                                                .h(px(20.0))
                                                .rounded(px(4.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .bg(p.control)
                                                .text_color(p.text_muted)
                                                .hover(move |s| {
                                                    s.bg(p.control_hover).text_color(p.accent)
                                                })
                                                .tooltip(text_tooltip(t(
                                                    loc,
                                                    "Expand in Lightbox",
                                                    "在灯箱中展开",
                                                )))
                                                .child(
                                                    Icon::default()
                                                        .data(EXPAND_ICON_SVG)
                                                        .with_size(Size::Size(px(11.0))),
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.open_lightbox(cx);
                                                })),
                                        ),
                                ),
                                PreviewData::MetaOnly => body,
                            })
                        })
                        .when(is_missing && eid.is_some(), |body| {
                            let missing_id = eid.unwrap();
                            body.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id("btn-relink")
                                            .px_3()
                                            .h(px(24.0))
                                            .flex()
                                            .items_center()
                                            .rounded(px(4.0))
                                            .cursor_pointer()
                                            .bg(p.warning_subtle)
                                            .border_1()
                                            .border_color(p.warning)
                                            .text_size(px(12.0))
                                            .text_color(p.warning)
                                            .hover(move |s| s.opacity(0.85))
                                            .child(t(loc, "Relink", "重新链接"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.open_modal(
                                                    ModalKind::RelinkEntry(missing_id),
                                                    &rel_for_relink,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("btn-purge")
                                            .px_3()
                                            .h(px(24.0))
                                            .flex()
                                            .items_center()
                                            .rounded(px(4.0))
                                            .cursor_pointer()
                                            .bg(p.control)
                                            .border_1()
                                            .border_color(p.danger)
                                            .text_size(px(12.0))
                                            .text_color(p.danger)
                                            .hover(move |s| s.bg(p.danger_subtle))
                                            .child(t(loc, "Purge", "清除记录"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.request_purge_missing(missing_id, window, cx);
                                            })),
                                    ),
                            )
                        })
                        // 3. Tags Hero Section immediately below media spec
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
                                                .child(t(loc, "Tags", "标签")),
                                        )
                                        .child(
                                            div()
                                                .id("pv-add-tag")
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
                                                    "Add tag (T)",
                                                    "添加标签 (T)",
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
                                .when(has_tags, |el| {
                                    el.child(
                                        div().flex().flex_wrap().items_center().gap_1().children(
                                            explicit_tags.into_iter().filter_map(
                                                |(tid, full, color, has_parent)| {
                                                    let tag_eid = eid?;
                                                    Some(
                                                        tag_pill(
                                                            format!("pv-tag-{tid}"),
                                                            full,
                                                            color,
                                                        )
                                                        .has_parent(has_parent)
                                                        .max_w(tag_max_w)
                                                        .on_click(cx.listener(
                                                            move |this, ev: &ClickEvent, _, cx| {
                                                                cx.stop_propagation();
                                                                let mods = ev.modifiers();
                                                                this.set_tag_filter(
                                                                    tid, mods.shift, mods.alt, cx,
                                                                );
                                                            },
                                                        ))
                                                        .on_promote(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.promote_entry_tag(
                                                                    tag_eid, tid, cx,
                                                                );
                                                            },
                                                        ))
                                                        .on_remove(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.untag_entry(tag_eid, tid, cx);
                                                            },
                                                        )),
                                                    )
                                                },
                                            ),
                                        ),
                                    )
                                }),
                        )
                        // 4. Quiet borderless metadata at bottom (Location omitted at workspace root)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(5.0))
                                .pt_2()
                                .border_t_1()
                                .border_color(p.border_hairline)
                                .when_some(parent_dir, |el, dir| {
                                    let dir_click = dir.clone();
                                    el.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .text_size(px(11.5))
                                            .child(
                                                div()
                                                    .min_w(px(62.0))
                                                    .flex_shrink_0()
                                                    .text_color(p.text_muted)
                                                    .child(t(loc, "Location", "位置")),
                                            )
                                            .child(
                                                div()
                                                    .id("pv-meta-location")
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .cursor_pointer()
                                                    .text_color(p.text_secondary)
                                                    .hover(move |s| {
                                                        s.text_color(p.accent).underline()
                                                    })
                                                    .tooltip(text_tooltip(dir.clone()))
                                                    .child(dir)
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.set_active_dir(
                                                                Some(dir_click.clone()),
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                            ),
                                    )
                                })
                                .when_some(modified_label, |el, m| {
                                    el.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .text_size(px(11.5))
                                            .child(
                                                div()
                                                    .min_w(px(62.0))
                                                    .flex_shrink_0()
                                                    .text_color(p.text_muted)
                                                    .child(t(loc, "Modified", "修改时间")),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_family(mono_font)
                                                    .text_color(p.text_secondary)
                                                    .child(m),
                                            ),
                                    )
                                }),
                        ),
                )
                .vertical_scrollbar(&app.preview_scroll),
        )
}
