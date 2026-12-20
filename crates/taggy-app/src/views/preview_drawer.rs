use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    Context, InteractiveElement, IntoElement, ObjectFit, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, div, img, prelude::FluentBuilder, px,
};
use taggy_core::{EntryKind, EntryStatus};

use crate::model::{ModalKind, format_bytes};
use crate::preview::{PreviewData, format_duration};
use crate::state::TaggyApp;
use crate::theme::{
    ACCENT, ACCENT_SUBTLE, BG_BASE, BG_ELEVATED, BG_HOVER, BG_SURFACE, BORDER, DANGER, TEXT_MUTED,
    TEXT_PRIMARY, TEXT_SECONDARY, WARNING, c,
};

const DRAWER_W: f32 = 280.0;

pub fn render_preview_drawer(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    let entry = app.focused_item().cloned();
    let auto_audition = app.preview.auto_audition;
    let preview_data = app.preview.data.clone();

    let is_audio_playing = match &preview_data {
        Some(PreviewData::Audio { path, .. }) => app.preview.audio_player.is_playing(path),
        _ => false,
    };

    let tag_paths = app.tag_paths.clone();

    div()
        .id("preview-drawer")
        .flex()
        .flex_col()
        .w(px(DRAWER_W))
        .h_full()
        .bg(c(BG_SURFACE))
        .border_l_1()
        .border_color(c(BORDER))
        .overflow_hidden()
        .when_some(entry, |el, entry| {
            let eid = entry.entry_id;
            let name = taggy_core::path::rel_name(&entry.rel_path).to_string();
            let rel_path = entry.rel_path.clone();
            let is_missing = entry.status == EntryStatus::Missing;
            let size_label = if is_missing {
                "missing".to_string()
            } else if entry.kind == EntryKind::Dir {
                "dir".to_string()
            } else {
                entry.size.map(format_bytes).unwrap_or_default()
            };
            let explicit_tags: Vec<_> = app
                .tags_in_library_order(&entry.explicit_tags)
                .into_iter()
                .map(|tid| (tid, tag_paths.get(&tid).cloned().unwrap_or_default()))
                .collect();

            el
                // Header
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .px_2()
                        .py_2()
                        .gap_1()
                        .border_b_1()
                        .border_color(c(BORDER))
                        .child(
                            div()
                                .text_xs()
                                .text_color(c(if is_missing { WARNING } else { TEXT_PRIMARY }))
                                .truncate()
                                .child(name),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_xs()
                                .text_color(c(TEXT_MUTED))
                                .child(div().flex_1().truncate().child(rel_path.clone()))
                                .child(size_label),
                        ),
                )
                // Preview content
                .child(
                    div()
                        .id("preview-body")
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .p_2()
                        .gap_2()
                        .overflow_y_scroll()
                        .when_some(preview_data, |body, data| match data {
                            PreviewData::Image { path, dimensions } => body
                                .child(
                                    div()
                                        .w_full()
                                        .max_h(px(260.0))
                                        .rounded(px(3.0))
                                        .bg(c(BG_BASE))
                                        .overflow_hidden()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            img(path)
                                                .w_full()
                                                .max_h(px(260.0))
                                                .object_fit(ObjectFit::Contain),
                                        ),
                                )
                                .when_some(dimensions, |el, (w, h)| {
                                    el.child(
                                        div()
                                            .text_xs()
                                            .text_color(c(TEXT_MUTED))
                                            .child(format!("{w}×{h}")),
                                    )
                                }),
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
                                        .rounded(px(3.0))
                                        .bg(c(BG_BASE))
                                        .border_1()
                                        .border_color(c(BORDER))
                                        .overflow_hidden()
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .when_some(poster, |el, p| {
                                            el.child(
                                                img(p).size_full().object_fit(ObjectFit::Contain),
                                            )
                                        })
                                        .when(!has_poster, |el| {
                                            el.child(
                                                Icon::new(IconName::Play)
                                                    .with_size(Size::Large)
                                                    .text_color(c(TEXT_MUTED)),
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
                                                    .bg(gpui_kit::rgba(0x000000aa))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .child(
                                                        Icon::new(IconName::Play)
                                                            .with_size(Size::XSmall)
                                                            .text_color(c(TEXT_PRIMARY)),
                                                    ),
                                            )
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Err(err) = open::that(&open_path) {
                                                this.status_flash = Some(err.to_string());
                                                cx.notify();
                                            }
                                        })),
                                )
                                .when_some(meta_text, |el, m| {
                                    el.child(div().text_xs().text_color(c(TEXT_MUTED)).child(m))
                                })
                            }
                            PreviewData::Text { snippet, truncated } => body.child(
                                div()
                                    .w_full()
                                    .p_2()
                                    .rounded(px(3.0))
                                    .bg(c(BG_BASE))
                                    .border_1()
                                    .border_color(c(BORDER))
                                    .text_xs()
                                    .text_color(c(TEXT_SECONDARY))
                                    .child(if truncated {
                                        format!("{snippet}\n…")
                                    } else {
                                        snippet
                                    }),
                            ),
                            PreviewData::Audio {
                                path,
                                duration_secs,
                                sample_rate,
                                channels,
                                peaks,
                            } => {
                                let play_path = path.clone();
                                body.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .p_2()
                                        .rounded(px(3.0))
                                        .bg(c(BG_BASE))
                                        .border_1()
                                        .border_color(c(BORDER))
                                        // 48-bar Ableton-style waveform
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .h(px(56.0))
                                                .gap(px(1.5))
                                                .children(peaks.into_iter().map(|p| {
                                                    let h = (p * 52.0).max(3.0);
                                                    div()
                                                        .flex_1()
                                                        .h(px(h))
                                                        .rounded(px(1.0))
                                                        .bg(c(if is_audio_playing {
                                                            ACCENT
                                                        } else {
                                                            TEXT_MUTED
                                                        }))
                                                })),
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
                                                        .w(px(24.0))
                                                        .h(px(24.0))
                                                        .rounded(px(3.0))
                                                        .cursor_pointer()
                                                        .bg(c(if is_audio_playing {
                                                            ACCENT_SUBTLE
                                                        } else {
                                                            BG_ELEVATED
                                                        }))
                                                        .text_color(c(if is_audio_playing {
                                                            ACCENT
                                                        } else {
                                                            TEXT_PRIMARY
                                                        }))
                                                        .hover(|s| s.bg(c(BG_HOVER)))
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
                                                                    this.play_audio(
                                                                        play_path.clone(),
                                                                        cx,
                                                                    );
                                                                }
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .text_xs()
                                                        .text_color(c(TEXT_MUTED))
                                                        .child(format!(
                                                            "{} · {}k · {}ch",
                                                            format_duration(duration_secs),
                                                            sample_rate / 1000,
                                                            channels
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .id("btn-auto-audition")
                                                        .px(px(5.0))
                                                        .h(px(20.0))
                                                        .flex()
                                                        .items_center()
                                                        .rounded(px(3.0))
                                                        .cursor_pointer()
                                                        .text_xs()
                                                        .bg(c(if auto_audition {
                                                            ACCENT_SUBTLE
                                                        } else {
                                                            BG_ELEVATED
                                                        }))
                                                        .text_color(c(if auto_audition {
                                                            ACCENT
                                                        } else {
                                                            TEXT_MUTED
                                                        }))
                                                        .child("auto")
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
                                            .rounded(px(3.0))
                                            .cursor_pointer()
                                            .bg(c(ACCENT_SUBTLE))
                                            .border_1()
                                            .border_color(c(ACCENT))
                                            .text_xs()
                                            .text_color(c(ACCENT))
                                            .child("Relink")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.open_modal(
                                                    ModalKind::RelinkEntry(missing_id),
                                                    &rel_path,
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
                                            .rounded(px(3.0))
                                            .cursor_pointer()
                                            .bg(c(BG_ELEVATED))
                                            .border_1()
                                            .border_color(c(DANGER))
                                            .text_xs()
                                            .text_color(c(DANGER))
                                            .child("Purge")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(ws) = &mut this.workspace {
                                                    let _ = ws.purge_missing(missing_id);
                                                    this.refresh_all(cx);
                                                    cx.notify();
                                                }
                                            })),
                                    ),
                            )
                        }),
                )
                // Explicit tags footer
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .p_2()
                        .border_t_1()
                        .border_color(c(BORDER))
                        .children(explicit_tags.into_iter().filter_map(|(tid, full)| {
                            let tag_eid = eid?;
                            Some(
                                div()
                                    .id(SharedString::from(format!("pv-tag-{tid}")))
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .px(px(5.0))
                                    .h(px(20.0))
                                    .rounded(px(3.0))
                                    .bg(c(BG_ELEVATED))
                                    .text_xs()
                                    .text_color(c(TEXT_SECONDARY))
                                    .child(full)
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("pv-up-{tid}")))
                                            .cursor_pointer()
                                            .text_color(c(TEXT_MUTED))
                                            .hover(|s| s.text_color(c(ACCENT)))
                                            .child("↑")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.promote_entry_tag(tag_eid, tid, cx);
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("pv-rm-{tid}")))
                                            .cursor_pointer()
                                            .text_color(c(TEXT_MUTED))
                                            .hover(|s| s.text_color(c(TEXT_PRIMARY)))
                                            .child("×")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.untag_entry(tag_eid, tid, cx);
                                            })),
                                    ),
                            )
                        }))
                        .child(
                            div()
                                .id("pv-add-tag")
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(px(20.0))
                                .h(px(20.0))
                                .rounded(px(3.0))
                                .cursor_pointer()
                                .bg(c(BG_ELEVATED))
                                .text_xs()
                                .text_color(c(TEXT_MUTED))
                                .hover(|s| s.bg(c(BG_HOVER)).text_color(c(TEXT_PRIMARY)))
                                .child("+")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_modal(ModalKind::QuickTag, "", window, cx);
                                })),
                        ),
                )
        })
}
