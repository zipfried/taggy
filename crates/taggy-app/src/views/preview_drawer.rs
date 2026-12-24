use std::collections::HashMap;

use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    ClickEvent, Context, FontWeight, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ObjectFit, ParentElement, SharedString, StatefulInteractiveElement, Styled, StyledImage, div,
    img, prelude::FluentBuilder, px, rgb,
};
use taggy_core::{EntryKind, EntryStatus};

use crate::model::{FlashSeverity, ModalKind, format_bytes, format_mtime_local};
use crate::preview::{PreviewData, PreviewKind, format_duration};
use crate::state::{ResizeSide, TaggyApp};
use crate::theme::{ThemePalette, palette, tag_color_for};

use super::components::{empty_state, tag_pill, text_tooltip};

pub fn render_preview_drawer(
    app: &mut TaggyApp,
    is_overlay: bool,
    cx: &mut Context<TaggyApp>,
) -> impl IntoElement {
    let p = palette(cx);
    let entry = app.focused_item().cloned();
    let auto_audition = app.preview.auto_audition;
    let preview_data = app.preview.data.clone();
    let preview_rel_path = app.preview.rel_path.clone();
    let drawer_width = app.preview_width;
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
    let is_resizing = app
        .active_resize
        .is_some_and(|r| r.side == ResizeSide::Preview);

    let tag_paths = app.tag_paths.clone();
    let tag_has_parent: HashMap<_, _> = app
        .tags
        .iter()
        .filter(|t| !t.is_divider)
        .map(|t| (t.id, t.parent_id.is_some()))
        .collect();
    let tag_max_w = (drawer_width - px(24.0)).max(px(120.0));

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

    let Some(entry) = entry else {
        return drawer
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .py_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .truncate()
                            .child("Preview"),
                    )
                    .child(render_close_button(p, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .child(empty_state(
                        IconName::Eye,
                        "No selection",
                        Some("Select a file or folder to inspect its preview and tags.".into()),
                    )),
            );
    };

    let eid = entry.entry_id;
    let name = taggy_core::path::rel_name(&entry.rel_path).to_string();
    let rel_path = entry.rel_path.clone();
    let is_missing = entry.status == EntryStatus::Missing;
    let preview_kind = PreviewKind::classify(&rel_path, entry.kind == EntryKind::Dir);
    let type_label = file_type_label(&rel_path, entry.kind);
    let size_label = if is_missing {
        "missing".to_string()
    } else if entry.kind == EntryKind::Dir {
        "—".to_string()
    } else {
        entry.size.map(format_bytes).unwrap_or_default()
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
    let rel_for_meta = rel_path.clone();

    drawer
        // Header
        .child(
            div()
                .flex()
                .flex_col()
                .px_2()
                .py_2()
                .gap_1()
                .border_b_1()
                .border_color(p.border_hairline)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_missing { p.warning } else { p.text_primary })
                                .truncate()
                                .child(name),
                        )
                        .child(render_close_button(p, cx)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .text_size(px(11.5))
                        .text_color(p.text_muted)
                        .child(div().flex_1().min_w_0().truncate().child(type_label))
                        .child(div().flex_shrink_0().child(size_label)),
                ),
        )
        // Preview content + metadata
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
                        .p_2()
                        .pr(px(10.0))
                        .gap_2()
                        .overflow_y_scroll()
                        .track_scroll(&app.preview_scroll)
                        .when(is_loading, |body| {
                            body.child(
                                div()
                                    .w_full()
                                    .h(px(120.0))
                                    .rounded(px(4.0))
                                    .bg(p.canvas)
                                    .border_1()
                                    .border_color(p.border_hairline)
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .gap_1()
                                    .child(
                                        Spinner::new()
                                            .icon(IconName::LoaderCircle)
                                            .with_size(Size::Medium)
                                            .color(p.text_muted),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(p.text_muted)
                                            .child("Loading preview…"),
                                    ),
                            )
                        })
                        .when(!is_loading, |body| {
                            body.when_some(preview_data, |body, data| match data {
                                PreviewData::Image { path, dimensions } => {
                                    let open_path = path.clone();
                                    body.child(
                                        div()
                                            .id("btn-image-open")
                                            .w_full()
                                            .max_h(px(260.0))
                                            .rounded(px(4.0))
                                            .bg(p.canvas)
                                            .border_1()
                                            .border_color(p.border_hairline)
                                            .overflow_hidden()
                                            .cursor_pointer()
                                            .hover(move |s| s.border_color(p.accent))
                                            .tooltip(text_tooltip("Open in default app"))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                img(path)
                                                    .w_full()
                                                    .max_h(px(260.0))
                                                    .object_fit(ObjectFit::Contain),
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Err(err) = open::that(&open_path) {
                                                    this.set_flash(
                                                        FlashSeverity::Error,
                                                        err.to_string(),
                                                        cx,
                                                    );
                                                }
                                            })),
                                    )
                                    .when_some(
                                        dimensions,
                                        |el, (w, h)| {
                                            el.child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .text_color(p.text_muted)
                                                    .child(format!("{w}×{h}")),
                                            )
                                        },
                                    )
                                }
                                PreviewData::Video {
                                    path,
                                    poster,
                                    duration_secs,
                                    dimensions,
                                } => {
                                    let open_path = path.clone();
                                    let has_poster = poster.is_some();
                                    let meta_text = match (duration_secs, dimensions) {
                                        (Some(d), Some((w, h))) => {
                                            Some(format!("{} · {w}×{h}", format_duration(d)))
                                        }
                                        (Some(d), None) => Some(format_duration(d)),
                                        (None, Some((w, h))) => Some(format!("{w}×{h}")),
                                        (None, None) => None,
                                    };
                                    body.child(
                                        div()
                                            .id("btn-video-open")
                                            .relative()
                                            .w_full()
                                            .h(px(160.0))
                                            .rounded(px(4.0))
                                            .bg(p.canvas)
                                            .border_1()
                                            .border_color(p.border_hairline)
                                            .overflow_hidden()
                                            .cursor_pointer()
                                            .hover(move |s| s.border_color(p.accent))
                                            .tooltip(text_tooltip("Open in default app"))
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
                                                        .right(px(6.0))
                                                        .bottom(px(6.0))
                                                        .w(px(22.0))
                                                        .h(px(22.0))
                                                        .rounded(px(11.0))
                                                        .bg(p.overlay_badge)
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .child(
                                                            Icon::new(IconName::Play)
                                                                .with_size(Size::XSmall)
                                                                .text_color(rgb(0xffffff)),
                                                        ),
                                                )
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Err(err) = open::that(&open_path) {
                                                    this.set_flash(
                                                        FlashSeverity::Error,
                                                        err.to_string(),
                                                        cx,
                                                    );
                                                }
                                            })),
                                    )
                                    .when_some(
                                        meta_text,
                                        |el, m| {
                                            el.child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .text_color(p.text_muted)
                                                    .child(m),
                                            )
                                        },
                                    )
                                }
                                PreviewData::Text { snippet, truncated } => body
                                    .child(
                                        div()
                                            .w_full()
                                            .p_2()
                                            .rounded(px(4.0))
                                            .bg(p.canvas)
                                            .border_1()
                                            .border_color(p.border_hairline)
                                            .font_family(mono_font.clone())
                                            .text_size(px(11.5))
                                            .text_color(p.text_secondary)
                                            .child(if truncated {
                                                format!("{snippet}\n…")
                                            } else {
                                                snippet
                                            }),
                                    )
                                    .when(truncated, |el| {
                                        el.child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(p.text_muted)
                                                .child("Preview truncated (first 16 KB)."),
                                        )
                                    }),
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
                                    .rounded(px(4.0))
                                    .bg(p.canvas)
                                    .border_1()
                                    .border_color(p.border_hairline)
                                    // 48-bar Ableton-style waveform with progress and click-to-seek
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
                                                    let bar_group =
                                                        SharedString::from(format!("wf-grp-{i}"));
                                                    let seek_tip = format!(
                                                        "Seek to {}",
                                                        format_duration(offset_ms as f32 / 1000.0)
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
                                                                .tooltip(text_tooltip(seek_tip))
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        this.seek_audio(
                                                                            seek_path.clone(),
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
                                                                })
                                                                .when(seek_enabled, |bar| {
                                                                    bar.group_hover(
                                                                        bar_group,
                                                                        move |s| {
                                                                            s.bg(if is_played {
                                                                                p.text_primary
                                                                            } else {
                                                                                p.accent
                                                                            })
                                                                        },
                                                                    )
                                                                }),
                                                        )
                                                },
                                            )),
                                    )
                                    // Transport strip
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
                                                    .tooltip(text_tooltip(if is_audio_playing {
                                                        "Pause"
                                                    } else {
                                                        "Play"
                                                    }))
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
                                                    .text_size(px(11.5))
                                                    .text_color(p.text_muted)
                                                    .child(if let Some(prog) = audio_progress {
                                                        format!(
                                                            "{} / {} · {}k · {}ch",
                                                            format_duration(duration_secs * prog),
                                                            format_duration(duration_secs),
                                                            sample_rate / 1000,
                                                            channels
                                                        )
                                                    } else {
                                                        format!(
                                                            "{} · {}k · {}ch",
                                                            format_duration(duration_secs),
                                                            sample_rate / 1000,
                                                            channels
                                                        )
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .id("btn-auto-audition")
                                                    .flex_shrink_0()
                                                    .px(px(6.0))
                                                    .h(px(20.0))
                                                    .flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .rounded(px(4.0))
                                                    .cursor_pointer()
                                                    .text_size(px(11.0))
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
                                                    .hover(move |s| s.bg(p.control_hover))
                                                    .tooltip(text_tooltip(
                                                        "Auto-play audio when selected",
                                                    ))
                                                    .child(
                                                        div()
                                                            .w(px(5.0))
                                                            .h(px(5.0))
                                                            .rounded_full()
                                                            .bg(if auto_audition {
                                                                p.accent
                                                            } else {
                                                                p.text_muted
                                                            }),
                                                    )
                                                    .child("Auto-play")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.toggle_auto_audition(cx);
                                                    })),
                                            ),
                                    ),
                            )
                                }
                                PreviewData::MetaOnly => {
                                    if !is_missing
                                        && entry.kind == EntryKind::File
                                        && matches!(
                                            preview_kind,
                                            PreviewKind::Image
                                                | PreviewKind::Video
                                                | PreviewKind::Audio
                                                | PreviewKind::Text
                                        )
                                    {
                                        body.child(
                                            div()
                                                .w_full()
                                                .py_3()
                                                .px_2()
                                                .rounded(px(4.0))
                                                .bg(p.canvas)
                                                .border_1()
                                                .border_color(p.border_hairline)
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(11.5))
                                                .text_color(p.text_muted)
                                                .child("No inline preview available."),
                                        )
                                    } else {
                                        body
                                    }
                                }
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
                                            .px_2()
                                            .h(px(22.0))
                                            .flex()
                                            .items_center()
                                            .rounded(px(4.0))
                                            .cursor_pointer()
                                            .bg(p.accent_subtle)
                                            .border_1()
                                            .border_color(p.accent)
                                            .text_size(px(12.0))
                                            .text_color(p.accent)
                                            .hover(move |s| s.bg(p.control_hover))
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
                                            .px_2()
                                            .h(px(22.0))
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
                        // Universal quick actions
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_1()
                                .when(!is_missing, |el| {
                                    el.child(quick_action_btn(
                                        "pv-act-open",
                                        IconName::ExternalLink,
                                        "Open",
                                        "Open in default app",
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            this.open_selected_entry(cx);
                                        }),
                                    ))
                                    .child(quick_action_btn(
                                        "pv-act-reveal",
                                        IconName::FolderOpen,
                                        "Reveal",
                                        "Reveal in File Manager",
                                        p,
                                        cx.listener(|this, _, _, cx| {
                                            this.reveal_selected_in_file_manager(cx);
                                        }),
                                    ))
                                })
                                .child(quick_action_btn(
                                    "pv-act-copy-path",
                                    IconName::Copy,
                                    "Copy Path",
                                    "Copy full path",
                                    p,
                                    cx.listener(|this, _, _, cx| {
                                        this.copy_plain_paths(cx);
                                    }),
                                )),
                        )
                        // Universal file metadata (Type and Size are already shown in header)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .p_2()
                                .rounded(px(4.0))
                                .bg(p.canvas)
                                .border_1()
                                .border_color(p.border_hairline)
                                .when_some(modified_label, |el, m| {
                                    el.child(meta_row("Modified", m, None, p))
                                })
                                .child(meta_row(
                                    "Path",
                                    rel_for_meta.clone(),
                                    Some((mono_font, rel_for_meta)),
                                    p,
                                )),
                        ),
                )
                .vertical_scrollbar(&app.preview_scroll),
        )
        // Explicit tags footer
        .child({
            let has_tags = !explicit_tags.is_empty();
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .p_2()
                .border_t_1()
                .border_color(p.border_hairline)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_size(px(11.5)).text_color(p.text_muted).child("Tags"))
                        .when(has_tags, |el| {
                            el.child(
                                div()
                                    .id("pv-add-tag")
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(18.0))
                                    .h(px(18.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .bg(p.control)
                                    .border_1()
                                    .border_color(p.border_hairline)
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .hover(move |s| {
                                        s.bg(p.control_hover).text_color(p.text_primary)
                                    })
                                    .tooltip(text_tooltip("Add tag (T)"))
                                    .child("+")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_modal(ModalKind::QuickTag, "", window, cx);
                                    })),
                            )
                        }),
                )
                .when(has_tags, |el| {
                    el.child(
                        div().flex().flex_wrap().items_center().gap_1().children(
                            explicit_tags.into_iter().filter_map(
                                |(tid, full, color, has_parent)| {
                                    let tag_eid = eid?;
                                    Some(
                                        tag_pill(format!("pv-tag-{tid}"), full, color)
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
                                            .on_promote(cx.listener(move |this, _, _, cx| {
                                                this.promote_entry_tag(tag_eid, tid, cx);
                                            }))
                                            .on_remove(cx.listener(move |this, _, _, cx| {
                                                this.untag_entry(tag_eid, tid, cx);
                                            })),
                                    )
                                },
                            ),
                        ),
                    )
                })
                .when(!has_tags, |el| {
                    el.child(
                        div()
                            .id("pv-add-tag")
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .h(px(24.0))
                            .px_2()
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .bg(p.control)
                            .border_1()
                            .border_color(p.border_hairline)
                            .text_size(px(12.0))
                            .text_color(p.text_muted)
                            .hover(move |s| s.bg(p.control_hover).text_color(p.text_primary))
                            .tooltip(text_tooltip("Add tag (T)"))
                            .child("+ Add tag")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_modal(ModalKind::QuickTag, "", window, cx);
                            })),
                    )
                })
        })
}

fn render_close_button(p: ThemePalette, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    div()
        .id("btn-preview-close")
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .w(px(20.0))
        .h(px(20.0))
        .rounded(px(4.0))
        .cursor_pointer()
        .text_color(p.text_muted)
        .hover(move |s| s.bg(p.control_hover).text_color(p.text_primary))
        .tooltip(text_tooltip("Close preview"))
        .child(Icon::new(IconName::Close).with_size(Size::XSmall))
        .on_click(cx.listener(|this, _, _, cx| {
            this.toggle_preview_drawer(cx);
        }))
}

fn quick_action_btn(
    id: &'static str,
    icon: IconName,
    label: &'static str,
    tip: &'static str,
    p: ThemePalette,
    on_click: impl Fn(&ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_1()
        .h(px(24.0))
        .px(px(7.0))
        .rounded(px(4.0))
        .cursor_pointer()
        .bg(p.control)
        .border_1()
        .border_color(p.border_hairline)
        .text_size(px(12.0))
        .text_color(p.text_secondary)
        .hover(move |s| s.bg(p.control_hover).text_color(p.text_primary))
        .tooltip(text_tooltip(tip))
        .child(Icon::new(icon).with_size(Size::XSmall))
        .child(label)
        .on_click(on_click)
}

fn meta_row(
    label: &'static str,
    value: String,
    mono_tooltip: Option<(SharedString, String)>,
    p: ThemePalette,
) -> impl IntoElement {
    let tip = mono_tooltip.as_ref().map(|(_, t)| t.clone());
    let mono = mono_tooltip.map(|(f, _)| f);
    let val_id = SharedString::from(format!("pv-meta-{label}"));

    div()
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(11.5))
        .child(
            div()
                .min_w(px(64.0))
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_color(p.text_muted)
                .child(label),
        )
        .child(
            div()
                .id(val_id)
                .flex_1()
                .min_w_0()
                .text_color(p.text_secondary)
                .truncate()
                .when_some(mono, |el, font| el.font_family(font))
                .when_some(tip, |el, t| el.tooltip(text_tooltip(t)))
                .child(value),
        )
}

fn file_type_label(rel_path: &str, kind: EntryKind) -> String {
    if kind == EntryKind::Dir {
        return "Folder".to_string();
    }
    let ext = rel_path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_uppercase())
        .filter(|e| !e.is_empty() && e.len() <= 10);
    let cat = match PreviewKind::classify(rel_path, false) {
        PreviewKind::Image => "Image",
        PreviewKind::Video => "Video",
        PreviewKind::Audio => "Audio",
        PreviewKind::Text => {
            if matches!(
                ext.as_deref(),
                Some(
                    "RS" | "TOML"
                        | "JSON"
                        | "JSONL"
                        | "YAML"
                        | "YML"
                        | "NIX"
                        | "SH"
                        | "PY"
                        | "JS"
                        | "TS"
                        | "HTML"
                        | "CSS"
                        | "XML"
                )
            ) {
                "Code"
            } else {
                "Text"
            }
        }
        PreviewKind::Dir => "Folder",
        PreviewKind::Other => "File",
    };
    match ext {
        Some(e) => format!("{cat} · {e}"),
        None => cat.to_string(),
    }
}
