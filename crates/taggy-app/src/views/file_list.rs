use std::path::PathBuf;

use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    AppContext, Context, ExternalDragPayload, FileDragPaths, InteractiveElement, IntoElement,
    ObjectFit, ParentElement, SharedString, StatefulInteractiveElement, Styled, StyledImage, div,
    img, prelude::FluentBuilder, px, uniform_list,
};
use taggy_core::{EntryKind, EntryStatus, path::join_rel_path};

use crate::model::{DragEntries, ViewMode, format_bytes, shortest_display_tag_path};
use crate::state::TaggyApp;
use crate::theme::{
    ACCENT, ACCENT_SUBTLE, BG_BASE, BG_ELEVATED, BG_HOVER, BG_SELECTED, BG_SURFACE, BORDER, ROW_H,
    TAG_PALETTE, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, c, parse_hex_color,
};

pub fn render_main_pane(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    if app.workspace.is_none() {
        return render_empty_or_uninitialized(app, cx).into_any_element();
    }
    match app.view_mode {
        ViewMode::List => render_file_list(app, cx).into_any_element(),
        ViewMode::Grid => render_thumbnail_grid(app, cx).into_any_element(),
    }
}

fn render_empty_or_uninitialized(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    let uninit = app.uninitialized_dir.clone();
    let recent = app.recent.recent.clone();

    div()
        .flex()
        .flex_col()
        .flex_1()
        .h_full()
        .items_center()
        .justify_center()
        .gap_3()
        .bg(c(BG_BASE))
        .when_some(uninit, |el, dir| {
            let label = dir.display().to_string();
            el.child(
                div()
                    .text_xs()
                    .text_color(c(TEXT_SECONDARY))
                    .child(label),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(action_btn(
                        "btn-init-ws",
                        "Init .taggy",
                        true,
                        cx.listener(|this, _, _, cx| {
                            this.init_current_dir(cx);
                        }),
                    ))
                    .child(action_btn(
                        "btn-open-other",
                        "Open…",
                        false,
                        cx.listener(|this, _, _, cx| {
                            this.prompt_open_workspace(cx);
                        }),
                    )),
            )
        })
        .when(app.uninitialized_dir.is_none(), |el| {
            el.child(action_btn(
                "btn-open-ws",
                "Open…",
                true,
                cx.listener(|this, _, _, cx| {
                    this.prompt_open_workspace(cx);
                }),
            ))
            .when(!recent.is_empty(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .w(px(360.0))
                        .mt_2()
                        .border_1()
                        .border_color(c(BORDER))
                        .rounded(px(4.0))
                        .overflow_hidden()
                        .children(recent.into_iter().enumerate().map(|(i, p)| {
                            let name = p
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| p.display().to_string());
                            let path_str = p.display().to_string();
                            let open_path = p.clone();
                            div()
                                .id(SharedString::from(format!("recent-{i}")))
                                .flex()
                                .items_center()
                                .h(px(28.0))
                                .px_2()
                                .gap_2()
                                .cursor_pointer()
                                .hover(|s| s.bg(c(BG_HOVER)))
                                .child(
                                    Icon::new(IconName::Folder)
                                        .with_size(Size::XSmall)
                                        .text_color(c(TEXT_MUTED)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(c(TEXT_PRIMARY))
                                        .child(name),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .text_xs()
                                        .text_color(c(TEXT_MUTED))
                                        .truncate()
                                        .child(path_str),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_workspace_path(&open_path, cx);
                                }))
                        })),
                )
            })
        })
}

fn render_file_list(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    let count = app.entries.len();
    let entity = cx.entity().clone();
    let ws_root: Option<PathBuf> = app.workspace.as_ref().map(|w| w.root().to_path_buf());

    div()
        .id("file-list-wrap")
        .flex()
        .flex_col()
        .flex_1()
        .h_full()
        .bg(c(BG_BASE))
        .child(
            uniform_list(
                "file-list",
                count,
                cx.processor(move |this: &mut TaggyApp, range: std::ops::Range<usize>, _, cx| {
                    let mut rows = Vec::with_capacity(range.len());
                    let root_ref = ws_root.as_deref();
                    for idx in range {
                        let Some(entry) = this.entries.get(idx).cloned() else {
                            continue;
                        };
                        let eid = entry.id;
                        let is_selected = this.selected_ids.contains(&eid);
                        let is_focused = this.focused_index == Some(idx);
                        let is_missing = entry.status == EntryStatus::Missing;
                        let rel = entry.rel_path.clone();
                        let kind = entry.kind;

                        let icon_name = if is_missing {
                            IconName::TriangleAlert
                        } else if kind == EntryKind::Dir {
                            IconName::Folder
                        } else if is_text_like(&rel) {
                            IconName::FileText
                        } else {
                            IconName::File
                        };
                        let icon_color = if is_missing {
                            WARNING
                        } else if kind == EntryKind::Dir {
                            ACCENT
                        } else {
                            TEXT_MUTED
                        };

                        let drag_ids = if is_selected && !this.selected_ids.is_empty() {
                            this.selected_or_focused_ids()
                        } else {
                            vec![eid]
                        };
                        let drag_label = if drag_ids.len() == 1 {
                            rel.rsplit_once('/').map(|(_, n)| n).unwrap_or(&rel).to_string()
                        } else {
                            format!("{} items", drag_ids.len())
                        };
                        let drag_payload = DragEntries {
                            ids: drag_ids,
                            label: drag_label,
                        };

                        let drag_lookup_entity = entity.clone();
                        let root_for_drag = root_ref.map(PathBuf::from);

                        let tag_pills: Vec<_> = entry
                            .explicit_tags
                            .iter()
                            .enumerate()
                            .map(|(ti, &tid)| {
                                let label = shortest_display_tag_path(tid, &this.tags, &this.tag_paths);
                                let dot_color = this
                                    .tags
                                    .iter()
                                    .find(|t| t.id == tid)
                                    .and_then(|t| t.color.as_deref())
                                    .and_then(parse_hex_color)
                                    .unwrap_or_else(|| c(TAG_PALETTE[ti % TAG_PALETTE.len()]));
                                (tid, label, dot_color)
                            })
                            .collect();

                        let size_text = if is_missing {
                            "missing".to_string()
                        } else if kind == EntryKind::Dir {
                            "—".to_string()
                        } else {
                            entry.size.map(format_bytes).unwrap_or_default()
                        };

                        let row = div()
                            .id(SharedString::from(format!("row-{eid}")))
                            .flex()
                            .items_center()
                            .w_full()
                            .h(px(ROW_H))
                            .px_2()
                            .gap_2()
                            .cursor_pointer()
                            .bg(if is_selected {
                                c(BG_SELECTED)
                            } else {
                                c(BG_BASE)
                            })
                            .when(is_focused, |el| el.border_l_2().border_color(c(ACCENT)))
                            .hover(|s| {
                                if is_selected {
                                    s
                                } else {
                                    s.bg(c(BG_HOVER))
                                }
                            })
                            .on_drag(drag_payload, |drag, _, _, cx| {
                                cx.new(|_| drag.clone())
                            })
                            .external_drag_payload(move |drag: &DragEntries, _, cx| {
                                let root = root_for_drag.as_ref()?;
                                let app_ref = drag_lookup_entity.read(cx);
                                let files: Vec<(PathBuf, bool)> = app_ref
                                    .entries
                                    .iter()
                                    .filter(|e| {
                                        drag.ids.contains(&e.id)
                                            && e.status == EntryStatus::Present
                                    })
                                    .map(|e| {
                                        (
                                            join_rel_path(root, &e.rel_path),
                                            e.kind == EntryKind::Dir,
                                        )
                                    })
                                    .collect();
                                if files.is_empty() {
                                    None
                                } else {
                                    Some(ExternalDragPayload::Files(FileDragPaths::new(files)))
                                }
                            })
                            .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, _, cx| {
                                let mods = ev.modifiers();
                                if ev.click_count() >= 2 {
                                    this.select_row(idx, false, false, cx);
                                    this.open_selected_entry(cx);
                                } else {
                                    this.select_row(idx, mods.shift, mods.platform || mods.control, cx);
                                }
                            }))
                            .child(
                                Icon::new(icon_name)
                                    .with_size(Size::XSmall)
                                    .text_color(c(icon_color)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(c(if is_missing { WARNING } else { TEXT_PRIMARY }))
                                    .truncate()
                                    .child(rel),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .children(tag_pills.into_iter().map(|(tid, label, dot)| {
                                        div()
                                            .id(SharedString::from(format!("epill-{eid}-{tid}")))
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .px(px(5.0))
                                            .h(px(17.0))
                                            .rounded(px(3.0))
                                            .bg(c(BG_ELEVATED))
                                            .text_xs()
                                            .text_color(c(TEXT_SECONDARY))
                                            .child(
                                                div()
                                                    .w(px(5.0))
                                                    .h(px(5.0))
                                                    .rounded(px(2.5))
                                                    .bg(dot),
                                            )
                                            .child(label)
                                            .on_click(cx.listener(
                                                move |this, ev: &gpui_kit::ClickEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    if ev.modifiers().shift {
                                                        this.promote_entry_tag(eid, tid, cx);
                                                    } else {
                                                        this.untag_entry(eid, tid, cx);
                                                    }
                                                },
                                            ))
                                    })),
                            )
                            .child(
                                div()
                                    .w(px(56.0))
                                    .flex()
                                    .justify_end()
                                    .text_xs()
                                    .text_color(c(if is_missing { WARNING } else { TEXT_MUTED }))
                                    .child(size_text),
                            );
                        rows.push(row);
                    }
                    rows
                }),
            )
            .size_full()
            .track_scroll(&app.list_scroll),
        )
}

fn render_thumbnail_grid(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    app.request_thumbnails(cx);
    let entity = cx.entity().clone();
    let ws_root: Option<PathBuf> = app.workspace.as_ref().map(|w| w.root().to_path_buf());
    let items: Vec<_> = app
        .entries
        .iter()
        .enumerate()
        .map(|(idx, e)| {
            let thumb = app.thumb_paths.get(&e.id).cloned();
            let is_selected = app.selected_ids.contains(&e.id);
            let is_focused = app.focused_index == Some(idx);
            (idx, e.clone(), thumb, is_selected, is_focused)
        })
        .collect();

    div()
        .id("file-grid")
        .flex()
        .flex_wrap()
        .content_start()
        .flex_1()
        .h_full()
        .p_2()
        .gap_2()
        .bg(c(BG_BASE))
        .overflow_y_scroll()
        .children(
            items
                .into_iter()
                .map(|(idx, entry, thumb, is_selected, is_focused)| {
                    let eid = entry.id;
                    let is_missing = entry.status == EntryStatus::Missing;
                    let name = taggy_core::path::rel_name(&entry.rel_path).to_string();
                    let drag_ids = if is_selected && !app.selected_ids.is_empty() {
                        app.selected_or_focused_ids()
                    } else {
                        vec![eid]
                    };
                    let drag_payload = DragEntries {
                        ids: drag_ids,
                        label: name.clone(),
                    };
                    let drag_lookup = entity.clone();
                    let root_for_drag = ws_root.clone();
                    let dot_count = entry.explicit_tags.len().min(4);

                    div()
                        .id(SharedString::from(format!("gcard-{eid}")))
                        .flex()
                        .flex_col()
                        .w(px(136.0))
                        .h(px(144.0))
                        .rounded(px(4.0))
                        .bg(c(if is_selected { BG_SELECTED } else { BG_SURFACE }))
                        .border_1()
                        .border_color(c(if is_focused { ACCENT } else { BORDER }))
                        .overflow_hidden()
                        .cursor_pointer()
                        .hover(|s| {
                            if is_selected {
                                s
                            } else {
                                s.bg(c(BG_HOVER))
                            }
                        })
                        .on_drag(drag_payload, |drag, _, _, cx| cx.new(|_| drag.clone()))
                        .external_drag_payload(move |drag: &DragEntries, _, cx| {
                            let root = root_for_drag.as_ref()?;
                            let app_ref = drag_lookup.read(cx);
                            let files: Vec<(PathBuf, bool)> = app_ref
                                .entries
                                .iter()
                                .filter(|e| {
                                    drag.ids.contains(&e.id) && e.status == EntryStatus::Present
                                })
                                .map(|e| {
                                    (
                                        join_rel_path(root, &e.rel_path),
                                        e.kind == EntryKind::Dir,
                                    )
                                })
                                .collect();
                            if files.is_empty() {
                                None
                            } else {
                                Some(ExternalDragPayload::Files(FileDragPaths::new(files)))
                            }
                        })
                        .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, _, cx| {
                            let mods = ev.modifiers();
                            if ev.click_count() >= 2 {
                                this.select_row(idx, false, false, cx);
                                this.open_selected_entry(cx);
                            } else {
                                this.select_row(idx, mods.shift, mods.platform || mods.control, cx);
                            }
                        }))
                        .child(
                            div()
                                .w_full()
                                .h(px(108.0))
                                .bg(c(BG_BASE))
                                .flex()
                                .items_center()
                                .justify_center()
                                .overflow_hidden()
                                .when_some(thumb, |el, p| {
                                    el.child(img(p).size_full().object_fit(ObjectFit::Cover))
                                })
                                .when(entry.kind == EntryKind::Dir && !app.thumb_paths.contains_key(&eid), |el| {
                                    el.child(
                                        Icon::new(IconName::Folder)
                                            .with_size(Size::Large)
                                            .text_color(c(ACCENT)),
                                    )
                                })
                                .when(entry.kind == EntryKind::File && !app.thumb_paths.contains_key(&eid), |el| {
                                    el.child(
                                        Icon::new(if is_missing {
                                            IconName::TriangleAlert
                                        } else {
                                            IconName::File
                                        })
                                        .with_size(Size::Large)
                                        .text_color(c(if is_missing { WARNING } else { TEXT_MUTED })),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .flex_1()
                                .px(px(6.0))
                                .gap_1()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(c(if is_missing {
                                            WARNING
                                        } else {
                                            TEXT_PRIMARY
                                        }))
                                        .truncate()
                                        .child(name),
                                )
                                .child(
                                    div().flex().items_center().gap(px(2.0)).children(
                                        (0..dot_count).map(|ti| {
                                            div()
                                                .w(px(5.0))
                                                .h(px(5.0))
                                                .rounded(px(2.5))
                                                .bg(c(TAG_PALETTE[ti % TAG_PALETTE.len()]))
                                        }),
                                    ),
                                ),
                        )
                }),
        )
}

fn action_btn(
    id: &'static str,
    label: &'static str,
    primary: bool,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_3()
        .h(px(26.0))
        .flex()
        .items_center()
        .rounded(px(3.0))
        .cursor_pointer()
        .text_xs()
        .bg(c(if primary { ACCENT_SUBTLE } else { BG_ELEVATED }))
        .border_1()
        .border_color(c(if primary { ACCENT } else { BORDER }))
        .text_color(c(if primary { ACCENT } else { TEXT_PRIMARY }))
        .hover(|s| s.bg(c(BG_HOVER)))
        .child(label)
        .on_click(on_click)
}

fn is_text_like(rel: &str) -> bool {
    let lower = rel.to_lowercase();
    matches!(
        lower.rsplit_once('.').map(|(_, ext)| ext),
        Some("md" | "txt" | "rs" | "toml" | "json" | "jsonl" | "yaml" | "yml" | "csv" | "log")
    )
}
