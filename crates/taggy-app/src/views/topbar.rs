use gpui_kit::component::input::Input;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use taggy_core::{SortOrder, Term};

use crate::model::{ModalKind, ViewMode};
use crate::state::TaggyApp;
use crate::theme::{
    ACCENT, ACCENT_SUBTLE, BG_ELEVATED, BG_HOVER, BG_SURFACE, BORDER, DANGER, TEXT_MUTED,
    TEXT_PRIMARY, TEXT_SECONDARY, TOPBAR_H, c,
};

pub fn render_topbar(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    let ws_name = app.workspace_name();
    let has_ws = app.workspace.is_some();
    let view_mode = app.view_mode;
    let sort_order = app.sort_order;
    let sidebar_visible = app.sidebar_visible;
    let preview_open = app.preview_open;
    let chips = app.filter_chips.clone();
    let special_terms = app.special_terms.clone();
    let active_dir = app.active_dir.clone();
    let dir_recursive = app.dir_recursive;
    let is_filtering = !app.is_browse_mode(cx);
    let sort_label = match sort_order {
        SortOrder::NameAsc => "A-Z",
        SortOrder::NameDesc => "Z-A",
        SortOrder::SizeDesc => "Size",
        SortOrder::ModifiedDesc => "Date",
    };

    div()
        .id("topbar")
        .flex()
        .items_center()
        .h(px(TOPBAR_H))
        .w_full()
        .px_2()
        .gap_2()
        .bg(c(BG_SURFACE))
        .border_b_1()
        .border_color(c(BORDER))
        // Sidebar toggle
        .child(icon_btn(
            "btn-sidebar",
            IconName::PanelLeft,
            sidebar_visible,
            cx.listener(|this, _, _, cx| {
                this.sidebar_visible = !this.sidebar_visible;
                cx.notify();
            }),
        ))
        // Workspace switcher button
        .child(
            div()
                .id("btn-ws")
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .h(px(22.0))
                .rounded(px(3.0))
                .cursor_pointer()
                .text_xs()
                .text_color(c(if has_ws { TEXT_PRIMARY } else { TEXT_MUTED }))
                .hover(|s| s.bg(c(BG_HOVER)))
                .child(Icon::new(IconName::Folder).with_size(Size::XSmall))
                .child(ws_name)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.prompt_open_workspace(cx);
                })),
        )
        // Unified filter bar (clickable breadcrumbs + chips + borderless input)
        .child(
            div()
                .flex()
                .flex_1()
                .items_center()
                .h(px(24.0))
                .px_2()
                .gap_1()
                .rounded(px(3.0))
                .bg(c(BG_ELEVATED))
                .border_1()
                .border_color(c(BORDER))
                .overflow_hidden()
                .child(
                    Icon::new(IconName::Search)
                        .with_size(Size::XSmall)
                        .text_color(c(TEXT_MUTED)),
                )
                .when_some(active_dir, |el, dir| {
                    let segs: Vec<(String, String)> = dir
                        .split('/')
                        .scan(String::new(), |acc, seg| {
                            if !acc.is_empty() {
                                acc.push('/');
                            }
                            acc.push_str(seg);
                            Some((seg.to_string(), acc.clone()))
                        })
                        .collect();
                    let last_idx = segs.len().saturating_sub(1);
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .px(px(5.0))
                            .h(px(18.0))
                            .rounded(px(3.0))
                            .bg(c(0x28323e))
                            .text_xs()
                            .text_color(c(TEXT_SECONDARY))
                            .children(segs.into_iter().enumerate().map(|(i, (seg, full))| {
                                let target = if i == last_idx {
                                    None
                                } else {
                                    Some(full)
                                };
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("bc-{i}")))
                                            .cursor_pointer()
                                            .hover(|s| s.text_color(c(TEXT_PRIMARY)))
                                            .child(seg)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.set_active_dir(target.clone(), cx);
                                            })),
                                    )
                                    .child(div().text_color(c(TEXT_MUTED)).child("/"))
                            }))
                            .when(is_filtering, |bc| {
                                bc.child(
                                    div()
                                        .id("btn-bc-rec")
                                        .px(px(2.0))
                                        .cursor_pointer()
                                        .text_color(c(if dir_recursive { ACCENT } else { TEXT_MUTED }))
                                        .hover(|s| s.text_color(c(ACCENT)))
                                        .child(if dir_recursive { "**" } else { "*" })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.dir_recursive = !this.dir_recursive;
                                            this.refresh_items_cx(cx);
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                })
                .children(chips.into_iter().map(|chip| {
                    let tid = chip.tag_id;
                    let prefix = match (chip.negated, chip.direct_only) {
                        (false, false) => "",
                        (false, true) => "=",
                        (true, false) => "-",
                        (true, true) => "-=",
                    };
                    let (bg, fg) = if chip.negated {
                        (0x3a2325, DANGER)
                    } else if chip.direct_only {
                        (ACCENT_SUBTLE, ACCENT)
                    } else {
                        (0x2b3445, TEXT_PRIMARY)
                    };
                    div()
                        .id(SharedString::from(format!("chip-{tid}")))
                        .flex()
                        .items_center()
                        .gap_1()
                        .px(px(5.0))
                        .h(px(18.0))
                        .rounded(px(3.0))
                        .bg(c(bg))
                        .text_xs()
                        .text_color(c(fg))
                        .cursor_pointer()
                        .child(format!("{prefix}{}", chip.full_path))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.cycle_tag_chip(tid, cx);
                        }))
                        .child(
                            div()
                                .id(SharedString::from(format!("chip-x-{tid}")))
                                .text_color(c(TEXT_MUTED))
                                .hover(|s| s.text_color(c(TEXT_PRIMARY)))
                                .child("×")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.remove_tag_chip(tid, cx);
                                })),
                        )
                }))
                .children(special_terms.into_iter().enumerate().map(|(i, term)| {
                    let label = match &term {
                        Term::Untagged => "untagged",
                        Term::Status(s) => match s {
                            taggy_core::EntryStatus::Missing => "status:missing",
                            taggy_core::EntryStatus::Present => "status:present",
                        },
                        Term::Kind(k) => match k {
                            taggy_core::EntryKind::File => "type:file",
                            taggy_core::EntryKind::Dir => "type:dir",
                        },
                        _ => "filter",
                    };
                    div()
                        .id(SharedString::from(format!("schip-{i}")))
                        .flex()
                        .items_center()
                        .px(px(5.0))
                        .h(px(18.0))
                        .rounded(px(3.0))
                        .bg(c(ACCENT_SUBTLE))
                        .text_xs()
                        .text_color(c(ACCENT))
                        .cursor_pointer()
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_special_term(term.clone(), cx);
                        }))
                }))
                .child(
                    div().flex_1().min_w(px(60.0)).child(
                        Input::new(&app.search_input)
                            .appearance(false)
                            .cleanable(true)
                            .small(),
                    ),
                ),
        )
        // Right utility icons
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .when(has_ws, |el| {
                    el.child(
                        div()
                            .id("btn-sort-order")
                            .flex()
                            .items_center()
                            .px(px(6.0))
                            .h(px(24.0))
                            .rounded(px(3.0))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(c(TEXT_SECONDARY))
                            .hover(|s| s.bg(c(BG_HOVER)).text_color(c(TEXT_PRIMARY)))
                            .child(sort_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cycle_sort_order(cx);
                            })),
                    )
                })
                .child(icon_btn(
                    "btn-view-mode",
                    match view_mode {
                        ViewMode::List => IconName::Menu,
                        ViewMode::Grid => IconName::LayoutDashboard,
                    },
                    false,
                    cx.listener(|this, _, _, cx| {
                        this.view_mode = match this.view_mode {
                            ViewMode::List => ViewMode::Grid,
                            ViewMode::Grid => ViewMode::List,
                        };
                        cx.notify();
                    }),
                ))
                .child(icon_btn(
                    "btn-preview",
                    IconName::Eye,
                    preview_open,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_preview_drawer(cx);
                    }),
                ))
                .when(has_ws, |el| {
                    el.child(icon_btn(
                        "btn-reconcile",
                        IconName::RefreshCw,
                        false,
                        cx.listener(|this, _, _, cx| {
                            this.reconcile_now(cx);
                        }),
                    ))
                    .child(icon_btn(
                        "btn-cmd",
                        IconName::SquareTerminal,
                        false,
                        cx.listener(|this, _, window, cx| {
                            this.open_modal(ModalKind::CommandPalette, "", window, cx);
                        }),
                    ))
                }),
        )
}

fn icon_btn(
    id: &'static str,
    icon: IconName,
    active: bool,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .w(px(24.0))
        .h(px(24.0))
        .rounded(px(3.0))
        .cursor_pointer()
        .bg(if active { c(BG_ELEVATED) } else { c(BG_SURFACE) })
        .text_color(c(if active { ACCENT } else { TEXT_SECONDARY }))
        .hover(|s| s.bg(c(BG_HOVER)).text_color(c(TEXT_PRIMARY)))
        .child(Icon::new(icon).with_size(Size::XSmall))
        .on_click(on_click)
}
