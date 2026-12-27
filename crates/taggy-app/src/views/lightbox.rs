use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    Context, FontWeight, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ObjectFit,
    ParentElement, ScrollEvent, SharedString, StatefulInteractiveElement, Styled, StyledImage, div,
    img, prelude::FluentBuilder, px, rgb,
};
use taggy_core::EntryKind;

use crate::i18n::t;
use crate::model::{FlashSeverity, ModalKind};
use crate::preview::{PreviewData, PreviewKind, format_duration, format_duration_ms};
use crate::state::{LightboxZoom, TaggyApp, lightbox_wheel_zoom_factor};
use crate::theme::{ThemePalette, palette, rgba_f, tag_color_for};
use crate::views::components::{tag_pill, text_tooltip};

pub fn render_lightbox(
    app: &mut TaggyApp,
    cx: &mut Context<TaggyApp>,
) -> Option<gpui_kit::AnyElement> {
    if !app.lightbox.open {
        return None;
    }
    let item = app.focused_item().cloned()?;
    let p = palette(cx);
    let loc = app.locale();
    let mono_font = cx.theme().mono_font_family.clone();
    let rel = item.rel_path.clone();
    let name = taggy_core::path::rel_name(&rel).to_string();
    let preview_kind = PreviewKind::classify(&rel, item.kind == EntryKind::Dir);
    let is_image = preview_kind == PreviewKind::Image;
    let is_video = preview_kind == PreviewKind::Video;
    let is_text = preview_kind == PreviewKind::Text;

    let total = app.items.len();
    let cur_idx = app.focused_index.unwrap_or(0);
    let can_prev = app.find_lightbox_neighbor(cur_idx, -1).is_some();
    let can_next = app.find_lightbox_neighbor(cur_idx, 1).is_some();
    let zoom = app.lightbox.zoom;
    let is_panning = app.lightbox.pan_drag.is_some();
    let custom_zoom_label = zoom
        .scale()
        .filter(|_| !zoom.is_pct(1.0) && !zoom.is_pct(1.5))
        .map(|s| format!("{}%", (s * 100.0).round() as u32));
    let lb_img = app.lightbox.image_path.clone();
    let lb_dims = app.lightbox.dimensions;
    let lb_loading = app.lightbox.loading;
    let preview_data = if app.preview.rel_path.as_deref() == Some(rel.as_str()) {
        app.preview.data.clone()
    } else {
        None
    };
    let preview_video_meta = match preview_data.as_ref() {
        Some(PreviewData::Video {
            dimensions,
            duration_secs,
            ..
        }) => (
            *dimensions,
            duration_secs
                .filter(|d| d.is_finite() && *d >= 0.0)
                .map(|d| (d as f64 * 1000.0).round() as u64),
        ),
        _ => (None, None),
    };
    let eid = item.entry_id;

    let tag_paths = app.tag_paths.clone();
    let ordered_tags: Vec<_> = app
        .tags_in_library_order(&item.explicit_tags)
        .into_iter()
        .enumerate()
        .map(|(i, tid)| {
            let label = tag_paths.get(&tid).cloned().unwrap_or_default();
            let col = app
                .tag_colors
                .get(&tid)
                .copied()
                .unwrap_or_else(|| tag_color_for(None, i));
            (tid, label, col)
        })
        .collect();

    let abs_path = app
        .workspace
        .as_ref()
        .map(|ws| taggy_core::path::join_rel_path(ws.root(), &rel));

    let backdrop_bg = rgba_f(10, 12, 16, 0.94);
    let chrome_bg = rgba_f(20, 23, 29, 0.86);
    let chrome_border = rgba_f(255, 255, 255, 0.12);
    let fg_light: gpui_kit::Hsla = rgb(0xe6e9ef).into();
    let fg_muted: gpui_kit::Hsla = rgb(0x9aa3b4).into();

    let stage_content: gpui_kit::AnyElement = if is_image {
        if lb_loading && lb_img.is_none() {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    Spinner::new()
                        .icon(IconName::LoaderCircle)
                        .with_size(Size::Large)
                        .color(fg_muted),
                )
                .into_any_element()
        } else if let Some(path) = lb_img {
            match zoom {
                LightboxZoom::Fit => div()
                    .id("lb-image-fit-stage")
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_6()
                    .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                        let dy: f32 = ev.delta.pixel_delta(px(20.0)).y.into();
                        if dy.abs() > 0.01 {
                            cx.stop_propagation();
                            this.zoom_lightbox_by(lightbox_wheel_zoom_factor(dy), cx);
                        }
                    }))
                    .child(img(path).size_full().object_fit(ObjectFit::Contain))
                    .into_any_element(),
                LightboxZoom::Scale(scale) => {
                    let (nat_w, nat_h) = lb_dims.unwrap_or((1200, 800));
                    let w = (nat_w as f32) * scale;
                    let h = (nat_h as f32) * scale;
                    div()
                        .id("lb-zoom-scroll")
                        .size_full()
                        .overflow_scroll()
                        .track_scroll(&app.lightbox.scroll)
                        .child(
                            div()
                                .id("lb-zoom-stage")
                                .min_w_full()
                                .min_h_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .p_6()
                                .when(!is_panning, |el| el.cursor_grab())
                                .when(is_panning, |el| el.cursor_grabbing())
                                .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                                    let dy: f32 = ev.delta.pixel_delta(px(20.0)).y.into();
                                    if dy.abs() > 0.01 {
                                        cx.stop_propagation();
                                        this.zoom_lightbox_by(lightbox_wheel_zoom_factor(dy), cx);
                                    }
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.start_lightbox_pan(ev.position);
                                        cx.notify();
                                    }),
                                )
                                .child(img(path).w(px(w)).h(px(h)).object_fit(ObjectFit::Contain)),
                        )
                        .into_any_element()
                }
            }
        } else {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    Icon::new(IconName::File)
                        .with_size(Size::Large)
                        .text_color(fg_muted),
                )
                .into_any_element()
        }
    } else if is_video {
        let (video_path, poster, meta_text) = match preview_data {
            Some(PreviewData::Video {
                path,
                poster,
                duration_secs,
                dimensions,
            }) => {
                let m = match (duration_secs, dimensions) {
                    (Some(d), Some((w, h))) => Some(format!("{} · {w}×{h}", format_duration(d))),
                    (Some(d), None) => Some(format_duration(d)),
                    (None, Some((w, h))) => Some(format!("{w}×{h}")),
                    (None, None) => None,
                };
                (Some(path), poster, m)
            }
            _ => (None, None, None),
        };
        let open_abs = video_path.or_else(|| abs_path.clone());
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_4()
            .p_6()
            .child(
                div()
                    .relative()
                    .w_full()
                    .max_w(px(960.0))
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when_some(poster, |el, poster_path| {
                        el.child(img(poster_path).size_full().object_fit(ObjectFit::Contain))
                    })
                    .child(
                        div()
                            .id("lb-video-open")
                            .absolute()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_4()
                            .h(px(38.0))
                            .rounded_full()
                            .cursor_pointer()
                            .bg(rgba_f(0, 0, 0, 0.72))
                            .border_1()
                            .border_color(chrome_border)
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg_light)
                            .hover(move |s| s.border_color(p.accent).text_color(p.accent))
                            .child(Icon::new(IconName::Play).with_size(Size::Small))
                            .child(t(loc, "Open externally", "在外部打开"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(path) = &open_abs
                                    && let Err(err) = open::that(path)
                                {
                                    this.set_flash(FlashSeverity::Error, err.to_string(), cx);
                                }
                            })),
                    ),
            )
            .when_some(meta_text, |el, m| {
                el.child(div().text_size(px(12.0)).text_color(fg_muted).child(m))
            })
            .into_any_element()
    } else if is_text {
        let (snippet, truncated) = match preview_data {
            Some(PreviewData::Text { snippet, truncated }) => (snippet, truncated),
            _ => (String::new(), false),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .p_6()
            .child(
                div()
                    .relative()
                    .w_full()
                    .max_w(px(880.0))
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .rounded(px(8.0))
                    .bg(chrome_bg)
                    .border_1()
                    .border_color(chrome_border)
                    .overflow_hidden()
                    .when(truncated, |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .px_3()
                                .py_1()
                                .border_b_1()
                                .border_color(chrome_border)
                                .child(
                                    div()
                                        .px_2()
                                        .py(px(1.0))
                                        .rounded(px(3.0))
                                        .bg(rgba_f(255, 255, 255, 0.08))
                                        .font_family(mono_font.clone())
                                        .text_size(px(10.5))
                                        .text_color(fg_muted)
                                        .child("16 KB preview"),
                                ),
                        )
                    })
                    .child(
                        div()
                            .id("lb-text-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&app.lightbox.scroll)
                            .p_4()
                            .font_family(mono_font)
                            .text_size(px(12.5))
                            .text_color(fg_light)
                            .child(snippet),
                    ),
            )
            .into_any_element()
    } else {
        let open_abs = abs_path.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                Icon::new(IconName::File)
                    .with_size(Size::Large)
                    .text_color(fg_muted),
            )
            .child(
                div()
                    .id("lb-other-open")
                    .px_3()
                    .h(px(30.0))
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .bg(chrome_bg)
                    .border_1()
                    .border_color(chrome_border)
                    .text_size(px(12.5))
                    .text_color(fg_light)
                    .hover(move |s| s.border_color(p.accent).text_color(p.accent))
                    .child(Icon::new(IconName::ExternalLink).with_size(Size::XSmall))
                    .child(t(loc, "Open externally", "在外部打开"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(path) = &open_abs
                            && let Err(err) = open::that(path)
                        {
                            this.set_flash(FlashSeverity::Error, err.to_string(), cx);
                        }
                    })),
            )
            .into_any_element()
    };

    let cached_media = app.index.media_meta_cache.get(&rel).copied().filter(|m| {
        item.size.is_none_or(|sz| m.size == sz) && item.mtime_ms.is_none_or(|mt| m.mtime_ms == mt)
    });
    let (video_dims, video_dur_ms) = match cached_media {
        Some(m) => (m.width.zip(m.height), m.duration_ms),
        None => preview_video_meta,
    };
    let header_meta =
        format_lightbox_header_meta(is_image, is_video, lb_dims, video_dims, video_dur_ms);
    let open_header_abs = abs_path;

    Some(
        div()
            .id("lightbox-overlay")
            .occlude()
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .bg(backdrop_bg)
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            // Top chrome bar
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .h(px(44.0))
                    .px_4()
                    .gap_3()
                    .bg(chrome_bg)
                    .border_b_1()
                    .border_color(chrome_border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(fg_light)
                                    .truncate()
                                    .child(name),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.5))
                                    .text_color(fg_muted)
                                    .child(format!("{} / {}", cur_idx + 1, total.max(1))),
                            )
                            .when_some(header_meta, |el, meta| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(11.5))
                                        .text_color(fg_muted)
                                        .child(format!("· {meta}")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_2()
                            .when(is_image, |el| {
                                el.when_some(custom_zoom_label, |el, lbl| {
                                    el.child(
                                        div().text_size(px(11.0)).text_color(fg_muted).child(lbl),
                                    )
                                })
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(2.0))
                                        .p(px(2.0))
                                        .rounded(px(5.0))
                                        .bg(rgba_f(0, 0, 0, 0.35))
                                        .border_1()
                                        .border_color(chrome_border)
                                        .children(
                                            [
                                                (LightboxZoom::Fit, t(loc, "Fit", "适应")),
                                                (LightboxZoom::Scale(1.0), "100%"),
                                                (LightboxZoom::Scale(1.5), "150%"),
                                            ]
                                            .into_iter()
                                            .map(
                                                |(z, label)| {
                                                    let active = match z {
                                                        LightboxZoom::Fit => {
                                                            zoom == LightboxZoom::Fit
                                                        }
                                                        LightboxZoom::Scale(t) => zoom.is_pct(t),
                                                    };
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "lb-zoom-{label}"
                                                        )))
                                                        .px_2()
                                                        .h(px(22.0))
                                                        .flex()
                                                        .items_center()
                                                        .rounded(px(3.0))
                                                        .cursor_pointer()
                                                        .text_size(px(11.5))
                                                        .bg(if active {
                                                            rgba_f(255, 255, 255, 0.16)
                                                        } else {
                                                            rgba_f(0, 0, 0, 0.0)
                                                        })
                                                        .text_color(if active {
                                                            fg_light
                                                        } else {
                                                            fg_muted
                                                        })
                                                        .hover(move |s| s.text_color(fg_light))
                                                        .child(label)
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.set_lightbox_zoom(z, cx);
                                                            },
                                                        ))
                                                },
                                            ),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .id("lb-open-ext")
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .text_color(fg_muted)
                                    .hover(move |s| {
                                        s.bg(rgba_f(255, 255, 255, 0.1)).text_color(fg_light)
                                    })
                                    .tooltip(text_tooltip(t(
                                        loc,
                                        "Open in default app",
                                        "用默认应用打开",
                                    )))
                                    .child(
                                        Icon::new(IconName::ExternalLink).with_size(Size::XSmall),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(path) = &open_header_abs
                                            && let Err(err) = open::that(path)
                                        {
                                            this.set_flash(
                                                FlashSeverity::Error,
                                                err.to_string(),
                                                cx,
                                            );
                                        }
                                    })),
                            )
                            .child(
                                div()
                                    .id("lb-close")
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(26.0))
                                    .h(px(26.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .text_color(fg_muted)
                                    .hover(move |s| {
                                        s.bg(rgba_f(255, 255, 255, 0.1)).text_color(fg_light)
                                    })
                                    .tooltip(text_tooltip(t(loc, "Close (Esc)", "关闭 (Esc)")))
                                    .child(Icon::new(IconName::Close).with_size(Size::Small))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_lightbox(cx);
                                    })),
                            ),
                    ),
            )
            // Center stage with prev / next buttons
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(stage_content)
                    .when(can_prev, |el| {
                        el.child(
                            div()
                                .id("lb-prev")
                                .absolute()
                                .left(px(14.0))
                                .top(px(0.0))
                                .bottom(px(0.0))
                                .flex()
                                .items_center()
                                .child(
                                    div()
                                        .w(px(34.0))
                                        .h(px(34.0))
                                        .rounded_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .bg(rgba_f(0, 0, 0, 0.45))
                                        .border_1()
                                        .border_color(chrome_border)
                                        .text_color(fg_light)
                                        .hover(move |s| {
                                            s.border_color(p.accent).text_color(p.accent)
                                        })
                                        .child(
                                            Icon::new(IconName::ChevronLeft).with_size(Size::Small),
                                        ),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.step_lightbox(-1, cx);
                                })),
                        )
                    })
                    .when(can_next, |el| {
                        el.child(
                            div()
                                .id("lb-next")
                                .absolute()
                                .right(px(14.0))
                                .top(px(0.0))
                                .bottom(px(0.0))
                                .flex()
                                .items_center()
                                .child(
                                    div()
                                        .w(px(34.0))
                                        .h(px(34.0))
                                        .rounded_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .bg(rgba_f(0, 0, 0, 0.45))
                                        .border_1()
                                        .border_color(chrome_border)
                                        .text_color(fg_light)
                                        .hover(move |s| {
                                            s.border_color(p.accent).text_color(p.accent)
                                        })
                                        .child(
                                            Icon::new(IconName::ChevronRight)
                                                .with_size(Size::Small),
                                        ),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.step_lightbox(1, cx);
                                })),
                        )
                    })
                    // Floating bottom tag bar
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom(px(14.0))
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .max_w(px(640.0))
                                    .px_3()
                                    .py(px(6.0))
                                    .rounded_full()
                                    .bg(chrome_bg)
                                    .border_1()
                                    .border_color(chrome_border)
                                    .children(ordered_tags.into_iter().map(|(tid, label, col)| {
                                        let pill = tag_pill(
                                            SharedString::from(format!("lb-tag-{tid}")),
                                            label,
                                            col,
                                        )
                                        .palette(ThemePalette::dark())
                                        .compact(true);
                                        if let Some(tag_eid) = eid {
                                            pill.on_remove(cx.listener(move |this, _, _, cx| {
                                                this.untag_entry(tag_eid, tid, cx);
                                            }))
                                        } else {
                                            pill
                                        }
                                    }))
                                    .child(
                                        div()
                                            .id("lb-add-tag")
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .w(px(20.0))
                                            .h(px(20.0))
                                            .rounded_full()
                                            .cursor_pointer()
                                            .bg(rgba_f(255, 255, 255, 0.1))
                                            .text_color(fg_light)
                                            .hover(move |s| s.text_color(p.accent))
                                            .tooltip(text_tooltip(t(loc, "Tag (T)", "打标签 (T)")))
                                            .child(
                                                Icon::new(IconName::Plus).with_size(Size::XSmall),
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
                            ),
                    ),
            )
            .into_any_element(),
    )
}

/// Formats quiet lightbox header metadata (image dimensions or video dims/duration).
pub(crate) fn format_lightbox_header_meta(
    is_image: bool,
    is_video: bool,
    lb_dims: Option<(u32, u32)>,
    video_dims: Option<(u32, u32)>,
    video_duration_ms: Option<u64>,
) -> Option<String> {
    if is_image {
        return lb_dims
            .filter(|&(w, h)| w > 0 && h > 0)
            .map(|(w, h)| format!("{w} × {h}"));
    }
    if is_video {
        let dims = video_dims
            .filter(|&(w, h)| w > 0 && h > 0)
            .map(|(w, h)| format!("{w} × {h}"));
        let dur = video_duration_ms.map(format_duration_ms);
        return match (dims, dur) {
            (Some(d), Some(t)) => Some(format!("{d} · {t}")),
            (Some(d), None) => Some(d),
            (None, Some(t)) => Some(t),
            (None, None) => None,
        };
    }
    None
}
