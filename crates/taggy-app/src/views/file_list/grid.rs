use std::path::PathBuf;

use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    AppContext, ClickEvent, Context, ExternalDragPayload, ExternalPaths, FileDragPaths,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ObjectFit, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, StyledImage, canvas, div, img,
    prelude::FluentBuilder, px, uniform_list,
};
use taggy_core::{EntryKind, EntryStatus, path::join_rel_path};

use crate::model::{
    ContextMenuTarget, DragEntries, InlineEditState, ItemKey, ModalKind, format_bytes,
};
use crate::preview::{PreviewKind, format_duration};
use crate::state::TaggyApp;
use crate::theme::{GRID_GAP, ROW_H, palette, tag_color_for};
use crate::views::components::text_tooltip;

use super::empty::render_no_items_state;
use super::{entry_icon, grid_card_metrics, mini_waveform_glyph, render_marquee_overlay};
pub(super) fn render_thumbnail_grid(
    app: &mut TaggyApp,
    cx: &mut Context<TaggyApp>,
) -> impl IntoElement {
    let p = palette(cx);
    let loc = app.locale();
    let cols = app.grid_cols.max(1);
    let cell_w = app.grid_cell_w;
    let max_dots: usize = if cell_w < 145.0 {
        3
    } else if cell_w < 185.0 {
        4
    } else {
        5
    };
    let (thumb_h, card_h, row_h) = grid_card_metrics(cell_w);
    let grid_cover = app.grid_cover;
    let mono_font = cx.theme().mono_font_family.clone();
    let browse_mode = app.is_browse_mode(cx);
    let is_empty = app.items.is_empty();
    let new_folder_inline = matches!(app.inline_edit, Some(InlineEditState::NewFolder { .. }));
    let total_slots = app.items.len();
    let row_count = total_slots.div_ceil(cols);
    let ws_root: Option<PathBuf> = app.workspace.as_ref().map(|w| w.root().to_path_buf());

    div()
        .id("file-grid-wrap")
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .h_full()
        .bg(p.canvas)
        .when(new_folder_inline, |el| {
            el.child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .w_full()
                    .h(px(ROW_H))
                    .pl_2()
                    .pr(px(10.0))
                    .gap_2()
                    .bg(p.selected)
                    .border_l_2()
                    .border_color(p.accent)
                    .child(
                        Icon::new(IconName::Folder)
                            .with_size(Size::XSmall)
                            .flex_shrink_0()
                            .text_color(p.accent),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&app.inline_edit_input)
                                .appearance(false)
                                .small()
                                .text_size(px(13.0)),
                        ),
                    ),
            )
        })
        .when(is_empty && !new_folder_inline, |el| {
            el.child(
                div()
                    .id("file-grid-empty-canvas")
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .drag_over::<ExternalPaths>(move |s, _, _, _| {
                        s.bg(p.accent_subtle).border_1().border_color(p.accent)
                    })
                    .on_drop(cx.listener(|this, ext: &ExternalPaths, _, cx| {
                        this.import_external_paths(ext.paths(), None, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_context_menu(
                                ContextMenuTarget::CanvasEmpty,
                                ev.position,
                                cx,
                            );
                        }),
                    )
                    .child(render_no_items_state(browse_mode, loc, cx)),
            )
        })
        .when(!is_empty, |el| {
            let canvas_bounds = app.file_canvas_bounds.clone();
            let marquee_overlay = render_marquee_overlay(app, p);
            el.child(
                div()
                    .id("file-grid-canvas")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .drag_over::<ExternalPaths>(move |s, _, _, _| {
                        s.bg(p.accent_subtle).border_1().border_color(p.accent)
                    })
                    .on_drop(cx.listener(|this, ext: &ExternalPaths, _, cx| {
                        this.import_external_paths(ext.paths(), None, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                            this.focus_handle.focus(window, cx);
                            if this.item_mouse_down_pos.take() == Some(ev.position) {
                                return;
                            }
                            let additive = ev.modifiers.shift
                                || ev.modifiers.control
                                || ev.modifiers.platform;
                            this.start_marquee(ev.position, additive, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_context_menu(
                                ContextMenuTarget::CanvasEmpty,
                                ev.position,
                                cx,
                            );
                        }),
                    )
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                canvas_bounds.set(Some(bounds));
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .child(
                        div()
                            .size_full()
                            .pl(px(GRID_GAP))
                            .pr(px(GRID_GAP))
                            .pt(px(GRID_GAP))
                            .child(
                                uniform_list(
                                    "file-grid",
                                    row_count,
                                    cx.processor(
                                        move |this: &mut TaggyApp,
                                              range: std::ops::Range<usize>,
                                              _,
                                              cx| {
                                            let start_item = range.start * cols;
                                            let end_item =
                                                (range.end * cols).min(this.items.len());
                                            if start_item < end_item {
                                                this.request_thumbnails_for_slice(
                                                    start_item..end_item,
                                                    cx,
                                                );
                                            }

                                            let mut out_rows = Vec::with_capacity(range.len());
                                            for row_idx in range {
                                                let base = row_idx * cols;
                                                let mut cards = Vec::with_capacity(cols);
                                                for col in 0..cols {
                                                    let idx = base + col;
                                                    let Some(item) = this.items.get(idx).cloned()
                                                    else {
                                                        cards.push(
                                                            div()
                                                                .flex_1()
                                                                .h(px(card_h))
                                                                .into_any_element(),
                                                        );
                                                        continue;
                                                    };
                                                    let key = ItemKey::from_browse(&item);
                                                    let is_selected =
                                                        this.selected_keys.contains(&key);
                                                    let is_focused =
                                                        this.focused_index == Some(idx);
                                                    let is_missing =
                                                        item.status == EntryStatus::Missing;
                                                    let rel = item.rel_path.clone();
                                                    let name = taggy_core::path::rel_name(&rel)
                                                        .to_string();
                                                    let is_dir = item.kind == EntryKind::Dir;
                                                    let thumb = this.preview.get_thumb(
                                                        &rel,
                                                        item.size,
                                                        item.mtime_ms,
                                                    );
                                                    let has_thumb = thumb.is_some();
                                                    let is_pending = !has_thumb
                                                        && this
                                                            .preview
                                                            .pending_thumbs
                                                            .contains(&rel);
                                                    let preview_kind =
                                                        PreviewKind::classify(&rel, is_dir);
                                                    let is_video =
                                                        preview_kind == PreviewKind::Video;
                                                    let is_audio =
                                                        preview_kind == PreviewKind::Audio;
                                                    let duration_badge = if is_video {
                                                        this.index
                                                            .media_meta_cache
                                                            .get(&rel)
                                                            .and_then(|m| m.duration_ms)
                                                            .filter(|&ms| ms > 0)
                                                            .map(|ms| {
                                                                format_duration(ms as f32 / 1000.0)
                                                            })
                                                    } else {
                                                        None
                                                    };
                                                    let (icon, icon_color) =
                                                        entry_icon(&rel, item.kind, is_missing, p);

                                                    let folder_count = if is_dir && !is_missing {
                                                        Some(this.index.direct_child_count(&rel))
                                                    } else {
                                                        None
                                                    };

                                                    // Footer line 2 right metadata: subfolder when filtering, size when browsing
                                                    let meta_right = if is_missing {
                                                        None
                                                    } else if !browse_mode {
                                                        rel.rsplit_once('/')
                                                            .map(|(d, _)| d.to_string())
                                                    } else if is_dir {
                                                        folder_count
                                                            .filter(|&c| c > 0)
                                                            .map(|c| format!("{c}"))
                                                    } else {
                                                        item.size.map(format_bytes)
                                                    };

                                                    let ordered_tags = this
                                                        .tags_in_library_order(&item.explicit_tags);
                                                    let dot_items: Vec<_> = ordered_tags
                                                        .iter()
                                                        .take(max_dots)
                                                        .enumerate()
                                                        .map(|(ti, &tid)| {
                                                            let label = this
                                                                .display_tag_names
                                                                .get(&tid)
                                                                .cloned()
                                                                .unwrap_or_default();
                                                            let col = p.tag_display_color(
                                                                this.tag_colors
                                                                    .get(&tid)
                                                                    .copied()
                                                                    .unwrap_or_else(|| {
                                                                        tag_color_for(None, ti)
                                                                    }),
                                                            );
                                                            (tid, label, col)
                                                        })
                                                        .collect();
                                                    let dot_overflow =
                                                        ordered_tags.len().saturating_sub(max_dots);
                                                    let dot_overflow_tip = if dot_overflow > 0 {
                                                        Some(
                                                            ordered_tags[max_dots..]
                                                                .iter()
                                                                .filter_map(|tid| {
                                                                    this.display_tag_names.get(tid)
                                                                })
                                                                .cloned()
                                                                .collect::<Vec<_>>()
                                                                .join(", "),
                                                        )
                                                    } else {
                                                        None
                                                    };

                                                    let drag_items = if is_selected
                                                        && !this.selected_keys.is_empty()
                                                    {
                                                        this.selected_or_focused_targets()
                                                    } else {
                                                        vec![(
                                                            item.entry_id,
                                                            rel.clone(),
                                                            item.kind,
                                                        )]
                                                    };
                                                    let drag_label = if drag_items.len() == 1 {
                                                        name.clone()
                                                    } else {
                                                        format!("{} items", drag_items.len())
                                                    };
                                                    let drag_payload = DragEntries {
                                                        items: drag_items,
                                                        label: drag_label,
                                                    };
                                                    let root_for_drag = ws_root.clone();
                                                    let item_for_menu = item.clone();
                                                    let card_group = SharedString::from(format!(
                                                        "gcard-grp-{idx}"
                                                    ));
                                                    let rel_for_relink = rel.clone();

                                                    cards.push(
                                                        div()
                                                            .id(SharedString::from(format!(
                                                                "gcard-{rel}"
                                                            )))
                                                            .group(card_group.clone())
                                                            .flex()
                                                            .flex_col()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .h(px(card_h))
                                                            .rounded(px(6.0))
                                                            .bg(if is_selected {
                                                                p.selected
                                                            } else {
                                                                p.chrome
                                                            })
                                                            .border_1()
                                                            .border_color(if is_focused {
                                                                p.accent
                                                            } else {
                                                                p.border_hairline
                                                            })
                                                            .overflow_hidden()
                                                            .cursor_pointer()
                                                            .hover(move |s| {
                                                                if is_selected {
                                                                    s
                                                                } else {
                                                                    s.bg(p.control_hover)
                                                                }
                                                            })
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(
                                                                    |this, ev: &MouseDownEvent, _, _| {
                                                                        this.item_mouse_down_pos
                                                                            .set(Some(ev.position));
                                                                    },
                                                                ),
                                                            )
                                                            .on_mouse_down(
                                                                MouseButton::Right,
                                                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                                                    cx.stop_propagation();
                                                                    let k = ItemKey::from_browse(&item_for_menu);
                                                                    if !this.selected_keys.contains(&k) {
                                                                        this.select_row(idx, false, false, cx);
                                                                    }
                                                                    this.open_context_menu(
                                                                        ContextMenuTarget::Entry(item_for_menu.clone()),
                                                                        ev.position,
                                                                        cx,
                                                                    );
                                                                }),
                                                            )
                                                            .on_drag(
                                                                drag_payload,
                                                                |drag, _, _, cx| {
                                                                    cx.new(|_| drag.clone())
                                                                },
                                                            )
                                                            .external_drag_payload(
                                                                move |drag: &DragEntries, _, _| {
                                                                    let root =
                                                                        root_for_drag.as_ref()?;
                                                                    let files: Vec<(PathBuf, bool)> =
                                                                        drag.items
                                                                            .iter()
                                                                            .map(|(_, r, k)| {
                                                                                (
                                                                                    crate::platform::display_path(
                                                                                        &join_rel_path(
                                                                                            root, r,
                                                                                        ),
                                                                                    ),
                                                                                    *k == EntryKind::Dir,
                                                                                )
                                                                            })
                                                                            .filter(|(path, _)| {
                                                                                path.exists()
                                                                            })
                                                                            .collect();
                                                                    if files.is_empty() {
                                                                        None
                                                                    } else {
                                                                        Some(
                                                                            ExternalDragPayload::Files(
                                                                                FileDragPaths::new(
                                                                                    files,
                                                                                ),
                                                                            ),
                                                                        )
                                                                    }
                                                                },
                                                            )
                                                            .on_click(cx.listener(
                                                                move |this, ev: &ClickEvent, _, cx| {
                                                                    let mods = ev.modifiers();
                                                                    if ev.click_count() >= 2 {
                                                                        this.select_row(idx, false, false, cx);
                                                                        this.open_selected_entry(cx);
                                                                    } else {
                                                                        this.select_row(
                                                                            idx,
                                                                            mods.shift,
                                                                            mods.platform || mods.control,
                                                                            cx,
                                                                        );
                                                                    }
                                                                },
                                                            ))
                                                            // Thumbnail stage
                                                            .child(
                                                                div()
                                                                    .relative()
                                                                    .w_full()
                                                                    .h(px(thumb_h))
                                                                    .bg(if is_pending {
                                                                        p.chrome
                                                                    } else {
                                                                        p.canvas
                                                                    })
                                                                    .flex()
                                                                    .items_center()
                                                                    .justify_center()
                                                                    .overflow_hidden()
                                                                    .when_some(thumb, |el, path| {
                                                                        el.child(
                                                                            img(path)
                                                                                .size_full()
                                                                                .object_fit(
                                                                                    if grid_cover {
                                                                                        ObjectFit::Cover
                                                                                    } else {
                                                                                        ObjectFit::Contain
                                                                                    },
                                                                                ),
                                                                        )
                                                                    })
                                                                    .when(!has_thumb && is_pending, |el| {
                                                                        el.child(
                                                                            Spinner::new()
                                                                                .icon(IconName::LoaderCircle)
                                                                                .with_size(Size::Medium)
                                                                                .color(p.text_muted),
                                                                        )
                                                                    })
                                                                    .when(!has_thumb && !is_pending, |el| {
                                                                        el.child(if is_audio && !is_missing {
                                                                            mini_waveform_glyph(p)
                                                                                .into_any_element()
                                                                        } else if is_missing {
                                                                            div()
                                                                                .w(px(10.0))
                                                                                .h(px(10.0))
                                                                                .rounded_full()
                                                                                .bg(p.warning)
                                                                                .into_any_element()
                                                                        } else {
                                                                            icon.with_size(Size::Large)
                                                                                .text_color(icon_color)
                                                                                .into_any_element()
                                                                        })
                                                                    })
                                                                    // Video play / duration pill (ONLY duration, never ext badges)
                                                                    .when_some(
                                                                        duration_badge,
                                                                        |el, dur| {
                                                                            el.child(
                                                                                div()
                                                                                    .absolute()
                                                                                    .right(px(5.0))
                                                                                    .bottom(px(5.0))
                                                                                    .px(px(5.0))
                                                                                    .py(px(1.5))
                                                                                    .rounded(px(3.0))
                                                                                    .bg(p.overlay_badge)
                                                                                    .font_family(
                                                                                        mono_font
                                                                                            .clone(),
                                                                                    )
                                                                                    .text_size(px(
                                                                                        10.5,
                                                                                    ))
                                                                                    .text_color(
                                                                                        gpui_kit::rgb(
                                                                                            0xffffff,
                                                                                        ),
                                                                                    )
                                                                                    .child(dur),
                                                                            )
                                                                        },
                                                                    )
                                                                    .when(
                                                                        has_thumb && is_video,
                                                                        |el| {
                                                                            el.child(
                                                                                div()
                                                                                    .absolute()
                                                                                    .left(px(5.0))
                                                                                    .bottom(px(5.0))
                                                                                    .w(px(18.0))
                                                                                    .h(px(18.0))
                                                                                    .rounded(px(
                                                                                        9.0,
                                                                                    ))
                                                                                    .bg(p.overlay_badge)
                                                                                    .flex()
                                                                                    .items_center()
                                                                                    .justify_center()
                                                                                    .child(
                                                                                        Icon::new(
                                                                                            IconName::Play,
                                                                                        )
                                                                                        .with_size(
                                                                                            Size::XSmall,
                                                                                        )
                                                                                        .text_color(
                                                                                            gpui_kit::rgb(
                                                                                                0xffffff,
                                                                                            ),
                                                                                        ),
                                                                                    ),
                                                                            )
                                                                        },
                                                                    )
                                                                    // Hover Relink button for missing cards
                                                                    .when(
                                                                        is_missing
                                                                            && item
                                                                                .entry_id
                                                                                .is_some(),
                                                                        |el| {
                                                                            let missing_id = item
                                                                                .entry_id
                                                                                .unwrap();
                                                                            el.child(
                                                                                div()
                                                                                    .id(SharedString::from(format!("gcard-relink-{missing_id}")))
                                                                                    .absolute()
                                                                                    .top(px(6.0))
                                                                                    .right(px(6.0))
                                                                                    .px_2()
                                                                                    .h(px(20.0))
                                                                                    .flex()
                                                                                    .items_center()
                                                                                    .rounded(px(4.0))
                                                                                    .opacity(0.0)
                                                                                    .group_hover(card_group.clone(), |s| s.opacity(1.0))
                                                                                    .cursor_pointer()
                                                                                    .bg(p.warning_subtle)
                                                                                    .border_1()
                                                                                    .border_color(p.warning)
                                                                                    .text_size(px(11.0))
                                                                                    .text_color(p.warning)
                                                                                    .child("Relink")
                                                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                                                        cx.stop_propagation();
                                                                                        this.open_modal(
                                                                                            ModalKind::RelinkEntry(missing_id),
                                                                                            &rel_for_relink,
                                                                                            window,
                                                                                            cx,
                                                                                        );
                                                                                    })),
                                                                            )
                                                                        },
                                                                    ),
                                                            )
                                                            // Two-line 46px footer: Line 1 = pure filename, Line 2 = tag dots + meta
                                                            .child(
                                                                div()
                                                                    .flex()
                                                                    .flex_col()
                                                                    .justify_center()
                                                                    .flex_1()
                                                                    .px(px(7.0))
                                                                    .gap(px(3.0))
                                                                    // Line 1: 100% width filename (or inline rename input)
                                                                    .child(
                                                                        if matches!(
                                                                            &this.inline_edit,
                                                                            Some(InlineEditState::RenamePath(r)) if r == &rel
                                                                        ) {
                                                                            div()
                                                                                .w_full()
                                                                                .min_w_0()
                                                                                .px_1()
                                                                                .rounded(px(3.0))
                                                                                .bg(p.canvas)
                                                                                .border_1()
                                                                                .border_color(p.accent)
                                                                                .on_mouse_down(
                                                                                    MouseButton::Left,
                                                                                    |_, _, cx| {
                                                                                        cx.stop_propagation();
                                                                                    },
                                                                                )
                                                                                .child(
                                                                                    Input::new(&this.inline_edit_input)
                                                                                        .appearance(false)
                                                                                        .small()
                                                                                        .text_size(px(12.5)),
                                                                                )
                                                                                .into_any_element()
                                                                        } else {
                                                                            div()
                                                                                .w_full()
                                                                                .text_size(px(12.5))
                                                                                .text_color(
                                                                                    if is_missing {
                                                                                        p.text_muted
                                                                                    } else {
                                                                                        p.text_primary
                                                                                    },
                                                                                )
                                                                                .when(
                                                                                    is_missing,
                                                                                    |s| {
                                                                                        s.line_through()
                                                                                    },
                                                                                )
                                                                                .truncate()
                                                                                .child(name)
                                                                                .into_any_element()
                                                                        },
                                                                    )
                                                                    // Line 2: tag dots left + meta right
                                                                    .child(
                                                                        div()
                                                                            .flex()
                                                                            .items_center()
                                                                            .justify_between()
                                                                            .gap_1()
                                                                            .h(px(14.0))
                                                                            .child(
                                                                                div()
                                                                                    .flex()
                                                                                    .items_center()
                                                                                    .flex_shrink_0()
                                                                                    .gap(px(1.5))
                                                                                    .children(dot_items.into_iter().map(|(tid, label, col)| {
                                                                                        let tip = format!("{label} — click to filter");
                                                                                        div()
                                                                                            .id(SharedString::from(format!("gdot-{idx}-{tid}")))
                                                                                            .flex()
                                                                                            .items_center()
                                                                                            .justify_center()
                                                                                            .w(px(9.0))
                                                                                            .h(px(13.0))
                                                                                            .rounded(px(2.0))
                                                                                            .cursor_pointer()
                                                                                            .hover(move |s| s.bg(p.control_hover))
                                                                                            .tooltip(text_tooltip(tip))
                                                                                            .child(
                                                                                                div()
                                                                                                    .w(px(6.0))
                                                                                                    .h(px(6.0))
                                                                                                    .rounded_full()
                                                                                                    .bg(col),
                                                                                            )
                                                                                            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                                                                                                cx.stop_propagation();
                                                                                                let mods = ev.modifiers();
                                                                                                this.set_tag_filter(tid, mods.shift, mods.alt, cx);
                                                                                            }))
                                                                                    }))
                                                                                    .when(dot_overflow > 0, |dots| {
                                                                                        let tip = dot_overflow_tip.clone().unwrap_or_default();
                                                                                        dots.child(
                                                                                            div()
                                                                                                .id(SharedString::from(format!("gdot-more-{idx}")))
                                                                                                .ml(px(1.0))
                                                                                                .text_size(px(10.5))
                                                                                                .text_color(p.text_muted)
                                                                                                .tooltip(text_tooltip(tip))
                                                                                                .child(format!("+{dot_overflow}")),
                                                                                        )
                                                                                    }),
                                                                            )
                                                                            .when_some(
                                                                                meta_right,
                                                                                |el, m| {
                                                                                    el.child(
                                                                                        div()
                                                                                            .min_w_0()
                                                                                            .truncate()
                                                                                            .font_family(
                                                                                                mono_font.clone(),
                                                                                            )
                                                                                            .text_size(px(
                                                                                                10.5,
                                                                                            ))
                                                                                            .text_color(
                                                                                                p.text_muted,
                                                                                            )
                                                                                            .child(m),
                                                                                    )
                                                                                },
                                                                            ),
                                                                    ),
                                                            )
                                                            .into_any_element(),
                                                    );
                                                }
                                                out_rows.push(
                                                    div()
                                                        .flex()
                                                        .w_full()
                                                        .h(px(row_h))
                                                        .gap(px(GRID_GAP))
                                                        .pb(px(GRID_GAP))
                                                        .children(cards),
                                                );
                                            }
                                            out_rows
                                        },
                                    ),
                                )
                                .size_full()
                                .track_scroll(&app.grid_scroll),
                            ),
                    )
                    .when_some(marquee_overlay, |el, ov| el.child(ov))
                    .vertical_scrollbar(&app.grid_scroll),
            )
        })
}
