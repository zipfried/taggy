use std::collections::HashMap;

use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    ClickEvent, Context, FontWeight, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ObjectFit, ParentElement, SharedString, StatefulInteractiveElement, Styled, StyledImage, div,
    img, linear_color_stop, linear_gradient, prelude::FluentBuilder, px, rgb,
};
use taggy_core::{EntryKind, EntryStatus};

use crate::model::{InlineEditState, ModalKind, format_bytes, format_mtime_local};
use crate::preview::{PreviewData, format_duration};
use crate::state::{ResizeSide, TaggyApp};
use crate::theme::{ThemePalette, palette, rgba_f, tag_color_for};

use super::components::{tag_pill, text_tooltip};

const AUTO_AUDITION_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/></svg>"#;
const EXPAND_ICON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="15 3 21 3 21 9"/><polyline points="9 21 3 21 3 15"/><line x1="21" x2="14" y1="3" y2="10"/><line x1="3" x2="10" y1="21" y2="14"/></svg>"#;

pub fn render_preview_drawer(
    app: &mut TaggyApp,
    is_overlay: bool,
    cx: &mut Context<TaggyApp>,
) -> impl IntoElement {
    let p = palette(cx);
    let drawer_width = app.preview_width;
    let is_resizing = app
        .active_resize
        .is_some_and(|r| r.side == ResizeSide::Preview);

    let drawer = div()
        .id("preview-drawer")
        .when(is_overlay, |s| {
            s.occlude()
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .shadow_lg()
        })
        .when(!is_overlay, |s| s.relative())
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w(drawer_width)
        .h_full()
        .bg(p.chrome)
        .border_l_1()
        .border_color(p.border_hairline)
        .overflow_hidden()
        .child(
            div()
                .id("preview-resize-handle")
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(px(4.0))
                .cursor_col_resize()
                .when(is_resizing, |s| s.bg(p.accent))
                .hover(move |s| s.bg(p.accent))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.start_resize(ResizeSide::Preview, ev.position.x.into());
                        cx.notify();
                    }),
                ),
        );

    // Multi-select inspector
    if app.selected_keys.len() > 1 {
        return render_multi_select_inspector(drawer, app, p, cx);
    }

    let Some(entry) = app.focused_item().cloned() else {
        return drawer.child(
            div().flex().flex_1().items_center().justify_center().child(
                Icon::new(IconName::Eye)
                    .with_size(Size::Large)
                    .text_color(p.text_muted.opacity(0.4)),
            ),
        );
    };

    let auto_audition = app.preview.auto_audition;
    let preview_data = app.preview.data.clone();
    let preview_rel_path = app.preview.rel_path.clone();
    let mono_font = cx.theme().mono_font_family.clone();

    let is_audio_playing = match &preview_data {
        Some(PreviewData::Audio { path, .. }) => app.preview.audio_player.is_playing(path),
        _ => false,
    };
    let audio_progress = if is_audio_playing {
        app.preview.audio_player.progress()
    } else {
        None
    };
    let can_seek = app.preview.audio_player.can_seek();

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
                        "Open in default app",
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.open_selected_entry(cx);
                        }),
                    ))
                    .child(header_icon_btn(
                        "pv-act-reveal",
                        Icon::new(IconName::FolderOpen),
                        "Reveal in File Manager",
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.reveal_selected_in_file_manager(cx);
                        }),
                    ))
                })
                .child(header_icon_btn(
                    "pv-act-copy-path",
                    Icon::new(IconName::Copy),
                    "Copy full path",
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.copy_plain_paths(cx);
                    }),
                ))
                .child(header_icon_btn(
                    "btn-preview-close",
                    Icon::new(IconName::Close),
                    "Close inspector",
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
                                                    .tooltip(text_tooltip("Open in Lightbox"))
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
                                                    .tooltip(text_tooltip("Open in Lightbox"))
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
                                                .tooltip(text_tooltip("Expand in Lightbox"))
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
                                PreviewData::Audio {
                                    path,
                                    duration_secs,
                                    sample_rate,
                                    channels,
                                    peaks,
                                } => {
                                    let play_path = path.clone();
                                    let duration_ms = (duration_secs * 1000.0).max(0.0) as u64;
                                    let duration_ms_opt = (duration_ms > 0).then_some(duration_ms);
                                    let bar_count = peaks.len().max(1);
                                    let seek_enabled = can_seek && duration_ms > 0;
                                    body.child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .p_2()
                                            .rounded(px(6.0))
                                            .bg(p.canvas)
                                            .border_1()
                                            .border_color(p.border_hairline)
                                            // 48-bar seekable waveform
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .h(px(56.0))
                                                    .gap(px(1.5))
                                                    .children(peaks.into_iter().enumerate().map(
                                                        |(i, peak)| {
                                                            let h = (peak * 52.0).max(3.0);
                                                            let frac = i as f32 / bar_count as f32;
                                                            let is_played = is_audio_playing
                                                                && audio_progress
                                                                    .map(|prog| frac <= prog)
                                                                    .unwrap_or(true);
                                                            let seek_path = path.clone();
                                                            let offset_ms = (((i as f32 + 0.5)
                                                                / bar_count as f32)
                                                                * duration_ms as f32)
                                                                as u64;
                                                            let bar_group = SharedString::from(
                                                                format!("wf-grp-{i}"),
                                                            );
                                                            let seek_tip = format!(
                                                                "Seek to {}",
                                                                format_duration(
                                                                    offset_ms as f32 / 1000.0
                                                                )
                                                            );
                                                            div()
                                                                .id(SharedString::from(format!(
                                                                    "wf-bar-{i}"
                                                                )))
                                                                .group(bar_group.clone())
                                                                .flex_1()
                                                                .h_full()
                                                                .flex()
                                                                .items_center()
                                                                .when(seek_enabled, |el| {
                                                                    el.cursor_pointer()
                                                                        .tooltip(text_tooltip(
                                                                            seek_tip,
                                                                        ))
                                                                        .on_click(cx.listener(
                                                                            move |this, _, _, cx| {
                                                                                this.seek_audio(
                                                                                    seek_path
                                                                                        .clone(),
                                                                                    offset_ms,
                                                                                    duration_ms_opt,
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        ))
                                                                })
                                                                .child(
                                                                    div()
                                                                        .w_full()
                                                                        .h(px(h))
                                                                        .rounded(px(1.0))
                                                                        .bg(if is_played {
                                                                            p.accent
                                                                        } else {
                                                                            p.text_muted
                                                                                .opacity(0.65)
                                                                        })
                                                                        .when(
                                                                            seek_enabled,
                                                                            |bar| {
                                                                                bar.group_hover(
                                                                                    bar_group,
                                                                                    move |s| {
                                                                                        s.bg(
                                                                                            if is_played {
                                                                                                p.text_primary
                                                                                            } else {
                                                                                                p.accent
                                                                                            },
                                                                                        )
                                                                                    },
                                                                                )
                                                                            },
                                                                        ),
                                                                )
                                                        },
                                                    )),
                                            )
                                            // Single-line transport: [▶/⏸] 0:01 / 0:02  44k · 2ch  [icon]
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .id("btn-audio-toggle")
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .flex_shrink_0()
                                                            .w(px(24.0))
                                                            .h(px(24.0))
                                                            .rounded(px(4.0))
                                                            .cursor_pointer()
                                                            .bg(if is_audio_playing {
                                                                p.accent_subtle
                                                            } else {
                                                                p.control
                                                            })
                                                            .text_color(if is_audio_playing {
                                                                p.accent
                                                            } else {
                                                                p.text_primary
                                                            })
                                                            .hover(move |s| s.bg(p.control_hover))
                                                            .tooltip(text_tooltip(
                                                                if is_audio_playing {
                                                                    "Pause"
                                                                } else {
                                                                    "Play"
                                                                },
                                                            ))
                                                            .child(
                                                                Icon::new(if is_audio_playing {
                                                                    IconName::Pause
                                                                } else {
                                                                    IconName::Play
                                                                })
                                                                .with_size(Size::XSmall),
                                                            )
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if this
                                                                        .preview
                                                                        .audio_player
                                                                        .is_playing(&play_path)
                                                                    {
                                                                        this.stop_audio(cx);
                                                                    } else {
                                                                        this.play_audio_with_duration(
                                                                            play_path.clone(),
                                                                            duration_ms_opt,
                                                                            cx,
                                                                        );
                                                                    }
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .font_family(mono_font.clone())
                                                            .text_size(px(11.0))
                                                            .text_color(p.text_muted)
                                                            .child(
                                                                if let Some(prog) = audio_progress {
                                                                    format!(
                                                                        "{} / {}  {}k · {}ch",
                                                                        format_duration(
                                                                            duration_secs * prog
                                                                        ),
                                                                        format_duration(
                                                                            duration_secs
                                                                        ),
                                                                        sample_rate / 1000,
                                                                        channels
                                                                    )
                                                                } else {
                                                                    format!(
                                                                        "{}  {}k · {}ch",
                                                                        format_duration(
                                                                            duration_secs
                                                                        ),
                                                                        sample_rate / 1000,
                                                                        channels
                                                                    )
                                                                },
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .id("btn-auto-audition")
                                                            .flex_shrink_0()
                                                            .w(px(22.0))
                                                            .h(px(22.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .rounded(px(4.0))
                                                            .cursor_pointer()
                                                            .bg(if auto_audition {
                                                                p.accent_subtle
                                                            } else {
                                                                p.control
                                                            })
                                                            .text_color(if auto_audition {
                                                                p.accent
                                                            } else {
                                                                p.text_muted
                                                            })
                                                            .hover(move |s| {
                                                                s.bg(p.control_hover)
                                                                    .text_color(p.text_primary)
                                                            })
                                                            .tooltip(text_tooltip(
                                                                if auto_audition {
                                                                    "Auto-audition: On"
                                                                } else {
                                                                    "Auto-audition: Off"
                                                                },
                                                            ))
                                                            .child(
                                                                Icon::default()
                                                                    .data(AUTO_AUDITION_SVG)
                                                                    .with_size(Size::XSmall),
                                                            )
                                                            .on_click(cx.listener(
                                                                |this, _, _, cx| {
                                                                    this.toggle_auto_audition(cx);
                                                                },
                                                            )),
                                                    ),
                                            ),
                                    )
                                }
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
                                            .child("Relink")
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
                                            .child("Purge")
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
                                                .child("Tags"),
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
                                                .tooltip(text_tooltip("Add tag (T)"))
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
                                                    .child("Location"),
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
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.set_active_dir(
                                                            Some(dir_click.clone()),
                                                            cx,
                                                        );
                                                    })),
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
                                                    .child("Modified"),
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

fn render_multi_select_inspector(
    drawer: gpui_kit::Stateful<gpui_kit::Div>,
    app: &mut TaggyApp,
    p: ThemePalette,
    cx: &mut Context<TaggyApp>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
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
                                .child(format!("{total} items")),
                        )
                        .when_some(size_summary, |el, s| {
                            el.child(div().text_size(px(11.5)).text_color(p.text_muted).child(s))
                        }),
                )
                .child(header_icon_btn(
                    "btn-preview-close",
                    Icon::new(IconName::Close),
                    "Close inspector",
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
                                                .child("Common Tags"),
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
                                                .tooltip(text_tooltip("Tag all selected (T)"))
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
                                            .child("Partial Tags"),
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
                                                        .tooltip(text_tooltip(
                                                            "Click to apply to all selected items",
                                                        ))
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

fn header_icon_btn(
    id: &'static str,
    icon: Icon,
    tip: &'static str,
    p: ThemePalette,
    on_click: impl Fn(&ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .w(px(22.0))
        .h(px(22.0))
        .rounded(px(4.0))
        .cursor_pointer()
        .text_color(p.text_muted)
        .hover(move |s| s.bg(p.control_hover).text_color(p.text_primary))
        .tooltip(text_tooltip(tip))
        .child(icon.with_size(Size::XSmall))
        .on_click(on_click)
}
