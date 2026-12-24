use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    AnyElement, App, Context, Entity, Focusable, InteractiveElement, IntoElement, ParentElement,
    RenderOnce, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use taggy_core::{EntryKind, EntryStatus, SortOrder, Term};

use crate::model::{ModalKind, ViewMode};
use crate::state::TaggyApp;
use crate::theme::{
    GRID_CELL_MAX_W, GRID_CELL_MIN_W, GRID_ZOOM_STEP, TOPBAR_H, ThemePalette, palette,
};
use crate::views::components::{text_tooltip, text_tooltip_with_kbd};

const SYNTAX_HINT: &str =
    "ext:  size:  date:  res:  orientation:  type:dir  untagged  status:missing";
const SUBFOLDERS_ICON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 10a1 1 0 0 0 1-1V6a1 1 0 0 0-1-1h-2.5a1 1 0 0 1-.8-.4l-.9-1.2A1 1 0 0 0 15 3h-2a1 1 0 0 0-1 1v5a1 1 0 0 0 1 1Z"/><path d="M20 21a1 1 0 0 0 1-1v-3a1 1 0 0 0-1-1h-2.9a1 1 0 0 1-.88-.55l-.42-.85a1 1 0 0 0-.92-.6H13a1 1 0 0 0-1 1v5a1 1 0 0 0 1 1Z"/><path d="M3 5a2 2 0 0 0 2 2h3"/><path d="M3 3v13a2 2 0 0 0 2 2h3"/></svg>"#;
const FIT_CONTAIN_ICON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2"/><rect x="7" y="7" width="10" height="10" rx="1" fill="currentColor" fill-opacity="0.25"/></svg>"#;
const FILL_COVER_ICON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2" fill="currentColor" fill-opacity="0.25"/><path d="M8 4v16M16 4v16" stroke-dasharray="2 2"/></svg>"#;
const COMMAND_ICON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M15 6v12a3 3 0 1 0 3-3H6a3 3 0 1 0 3 3V6a3 3 0 1 0-3 3h12a3 3 0 1 0-3-3"/></svg>"#;

pub fn render_query_syntax_hint(app: &TaggyApp) -> impl IntoElement {
    QuerySyntaxHint {
        input: app.search_input.clone(),
    }
}

#[derive(IntoElement)]
struct QuerySyntaxHint {
    input: Entity<InputState>,
}

impl RenderOnce for QuerySyntaxHint {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let state = self.input.read(cx);
        let focused = state.focus_handle(cx).is_focused(window);
        let val = state.value();
        let show = focused
            && (val.is_empty()
                || val
                    .split_whitespace()
                    .last()
                    .is_some_and(|tok| tok.contains(':') || tok.starts_with('-')));
        if !show {
            return div().absolute().into_any_element();
        }
        div()
            .id("query-syntax-hint")
            .occlude()
            .absolute()
            .top(px(TOPBAR_H))
            .left(px(0.0))
            .right(px(0.0))
            .h(px(22.0))
            .px_3()
            .flex()
            .items_center()
            .bg(p.overlay)
            .border_b_1()
            .border_color(p.border_control)
            .shadow_sm()
            .text_size(px(11.5))
            .text_color(p.text_muted)
            .truncate()
            .child(SYNTAX_HINT)
            .into_any_element()
    }
}

#[cfg(target_os = "macos")]
const MOD: &str = "⌘";
#[cfg(not(target_os = "macos"))]
const MOD: &str = "Ctrl+";

#[derive(IntoElement)]
struct SearchBarFrame {
    input: Entity<InputState>,
    children: Vec<AnyElement>,
}

impl RenderOnce for SearchBarFrame {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        div()
            .id("search-bar")
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .h(px(24.0))
            .px_2()
            .gap_1()
            .rounded(px(4.0))
            .bg(p.control)
            .border_1()
            .border_color(if focused { p.accent } else { p.border_hairline })
            .overflow_hidden()
            .children(self.children)
    }
}

pub fn render_topbar(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    let p = palette(cx);
    let ws_name = app.workspace_name();
    let has_ws = app.workspace.is_some();
    let view_mode = app.view_mode;
    let sort_order = app.sort_order;
    let sidebar_visible = app.sidebar_visible;
    let preview_open = app.preview.open;
    let scanning = app.scanning;
    let chips = app.filter_chips.clone();
    let special_terms = app.special_terms.clone();
    let active_dir = app.active_dir.clone();
    let dir_recursive = app.dir_recursive;
    let is_filtering = !app.is_browse_mode(cx);
    let search_empty = app.search_input.read(cx).value().is_empty();
    let has_active_filters =
        !chips.is_empty() || !special_terms.is_empty() || active_dir.is_some() || !search_empty;

    let sort_label = match sort_order {
        SortOrder::NameAsc => "A-Z",
        SortOrder::NameDesc => "Z-A",
        SortOrder::SizeDesc => "Size",
        SortOrder::ModifiedDesc => "Date",
    };

    let mut search_children: Vec<AnyElement> = Vec::new();
    search_children.push(
        Icon::new(IconName::Search)
            .with_size(Size::XSmall)
            .text_color(p.text_muted)
            .into_any_element(),
    );

    if let Some(dir) = active_dir {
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
        search_children.push(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(2.0))
                .px(px(5.0))
                .h(px(18.0))
                .rounded(px(3.0))
                .bg(p.info_subtle)
                .text_size(px(11.5))
                .text_color(p.text_secondary)
                .children(segs.into_iter().enumerate().map(|(i, (seg, full))| {
                    let is_last = i == last_idx;
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.0))
                        .child(
                            div()
                                .id(SharedString::from(format!("bc-{i}")))
                                .text_color(if is_last {
                                    p.text_primary
                                } else {
                                    p.text_secondary
                                })
                                .when(!is_last, |el| {
                                    el.cursor_pointer()
                                        .hover(move |s| s.text_color(p.text_primary))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.set_active_dir(Some(full.clone()), cx);
                                        }))
                                })
                                .child(seg),
                        )
                        .when(!is_last, |el| {
                            el.child(div().text_color(p.text_muted).child("/"))
                        })
                }))
                .when(is_filtering, |bc| {
                    bc.child(
                        div()
                            .id("btn-bc-rec")
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .px(px(3.0))
                            .ml(px(2.0))
                            .h(px(14.0))
                            .rounded(px(2.0))
                            .cursor_pointer()
                            .bg(if dir_recursive {
                                p.accent_subtle
                            } else {
                                p.control
                            })
                            .text_color(if dir_recursive {
                                p.accent
                            } else {
                                p.text_muted
                            })
                            .hover(move |s| s.bg(p.control_hover).text_color(p.accent))
                            .tooltip(text_tooltip(if dir_recursive {
                                "Including subfolders (click for direct folder only)"
                            } else {
                                "Direct folder only (click to include subfolders)"
                            }))
                            .child(
                                Icon::default()
                                    .data(SUBFOLDERS_ICON_SVG)
                                    .with_size(Size::Size(px(10.0))),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.dir_recursive = !this.dir_recursive;
                                this.refresh_items(cx);
                                cx.notify();
                            })),
                    )
                })
                .child(
                    div()
                        .id("btn-bc-clear")
                        .px(px(2.0))
                        .cursor_pointer()
                        .text_color(p.text_muted)
                        .hover(move |s| s.text_color(p.text_primary))
                        .tooltip(text_tooltip("Return to workspace root"))
                        .child("×")
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.set_active_dir(None, cx);
                        })),
                )
                .into_any_element(),
        );
    }

    for chip in chips {
        let tid = chip.tag_id;
        let prefix = match (chip.negated, chip.direct_only) {
            (false, false) => "",
            (false, true) => "=",
            (true, false) => "-",
            (true, true) => "-=",
        };
        let (bg, border, fg) = if chip.negated {
            (p.danger_subtle, p.danger, p.danger)
        } else if chip.direct_only {
            (p.accent_subtle, p.accent, p.accent)
        } else {
            (p.selected, p.border_control, p.text_primary)
        };
        let dot_color = if chip.negated {
            p.danger
        } else {
            p.tag_display_color(app.tag_colors.get(&tid).copied().unwrap_or(p.accent))
        };
        search_children.push(
            div()
                .id(SharedString::from(format!("chip-{tid}")))
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .px(px(5.0))
                .h(px(18.0))
                .rounded(px(3.0))
                .bg(bg)
                .border_1()
                .border_color(border)
                .text_size(px(11.5))
                .text_color(fg)
                .cursor_pointer()
                .tooltip(text_tooltip(
                    "Click to cycle: include / exact (=) / exclude (-) / exclude exact (-=)",
                ))
                .child(
                    div()
                        .w(px(6.0))
                        .h(px(6.0))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(dot_color),
                )
                .child(format!("{prefix}{}", chip.full_path))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.cycle_tag_chip(tid, cx);
                }))
                .child(
                    div()
                        .id(SharedString::from(format!("chip-x-{tid}")))
                        .px(px(1.0))
                        .text_color(p.text_muted)
                        .hover(move |s| s.text_color(p.text_primary))
                        .tooltip(text_tooltip("Remove tag filter"))
                        .child("×")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.remove_tag_chip(tid, cx);
                        })),
                )
                .into_any_element(),
        );
    }

    for (i, term) in special_terms.into_iter().enumerate() {
        let label = match &term {
            Term::Untagged => "untagged",
            Term::Status(s) => match s {
                EntryStatus::Missing => "status:missing",
                EntryStatus::Present => "status:present",
            },
            Term::Kind(k) => match k {
                EntryKind::File => "type:file",
                EntryKind::Dir => "type:dir",
            },
            _ => "filter",
        };
        let term_for_body = term.clone();
        search_children.push(
            div()
                .id(SharedString::from(format!("schip-{i}")))
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .px(px(5.0))
                .h(px(18.0))
                .rounded(px(3.0))
                .bg(p.info_subtle)
                .border_1()
                .border_color(p.border_control)
                .text_size(px(11.5))
                .text_color(p.accent)
                .cursor_pointer()
                .tooltip(text_tooltip("Remove filter"))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_special_term(term_for_body.clone(), cx);
                }))
                .child(
                    div()
                        .id(SharedString::from(format!("schip-x-{i}")))
                        .px(px(1.0))
                        .text_color(p.text_muted)
                        .hover(move |s| s.text_color(p.text_primary))
                        .tooltip(text_tooltip("Remove filter"))
                        .child("×")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_special_term(term.clone(), cx);
                        })),
                )
                .into_any_element(),
        );
    }

    search_children.push(
        div()
            .flex_1()
            .min_w(px(60.0))
            .child(
                Input::new(&app.search_input)
                    .appearance(false)
                    .cleanable(false)
                    .small()
                    .px(px(2.0))
                    .text_size(px(12.5)),
            )
            .into_any_element(),
    );

    if has_active_filters {
        search_children.push(
            div()
                .id("btn-clear-filters")
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .w(px(18.0))
                .h(px(18.0))
                .rounded(px(3.0))
                .cursor_pointer()
                .text_xs()
                .text_color(p.text_muted)
                .hover(move |s| s.bg(p.control_hover).text_color(p.text_primary))
                .tooltip(text_tooltip("Clear all filters"))
                .child("×")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.clear_all_filters(window, cx);
                }))
                .into_any_element(),
        );
    }

    let search_bar = SearchBarFrame {
        input: app.search_input.clone(),
        children: search_children,
    };

    let sidebar_kbd = format!("{MOD}B");
    let view_kbd = format!("{MOD}1");
    let zoom_out_kbd = format!("{MOD}-");
    let zoom_in_kbd = format!("{MOD}=");
    let cmd_kbd = format!("{MOD}K");
    let reconcile_kbd = format!("{MOD}R");
    let can_zoom_out = app.grid_cell_w > GRID_CELL_MIN_W + 0.5;
    let can_zoom_in = app.grid_cell_w < GRID_CELL_MAX_W - 0.5;
    let grid_cover = app.grid_cover;

    div()
        .id("topbar")
        .relative()
        .flex()
        .items_center()
        .h(px(TOPBAR_H))
        .w_full()
        .px_2()
        .gap_2()
        .bg(p.chrome)
        .border_b_1()
        .border_color(p.border_hairline)
        // Sidebar toggle
        .when(has_ws, |el| {
            el.child(
                icon_btn(
                    "btn-sidebar",
                    IconName::PanelLeft,
                    sidebar_visible,
                    false,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_sidebar(cx);
                    }),
                )
                .tooltip(text_tooltip_with_kbd("Toggle sidebar", sidebar_kbd)),
            )
        })
        // Workspace switcher button
        .child(
            div()
                .id("btn-ws")
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .px_2()
                .h(px(22.0))
                .max_w(px(180.0))
                .min_w_0()
                .rounded(px(4.0))
                .cursor_pointer()
                .text_size(px(12.5))
                .text_color(if has_ws { p.text_primary } else { p.text_muted })
                .hover(move |s| s.bg(p.control_hover).text_color(p.text_primary))
                .tooltip(text_tooltip(if has_ws {
                    "Switch workspace"
                } else {
                    "Open or switch workspace"
                }))
                .child(
                    Icon::new(IconName::Folder)
                        .with_size(Size::XSmall)
                        .flex_shrink_0(),
                )
                .child(div().min_w_0().truncate().child(ws_name))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_workspace_switcher(window, cx);
                })),
        )
        // Unified filter bar (workspace only)
        .when(has_ws, |el| el.child(search_bar))
        .when(!has_ws, |el| el.child(div().flex_1()))
        // Right utility icons
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .when(has_ws, |el| {
                    el.when(view_mode == ViewMode::Grid, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .h(px(24.0))
                                .p(px(2.0))
                                .gap(px(1.0))
                                .rounded(px(4.0))
                                .bg(p.canvas)
                                .border_1()
                                .border_color(p.border_hairline)
                                .child(
                                    div()
                                        .id("btn-grid-zoom-out")
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .w(px(18.0))
                                        .h(px(18.0))
                                        .rounded(px(2.5))
                                        .text_xs()
                                        .text_color(if can_zoom_out {
                                            p.text_secondary
                                        } else {
                                            p.border_control
                                        })
                                        .when(can_zoom_out, |s| {
                                            s.cursor_pointer()
                                                .hover(move |h| {
                                                    h.bg(p.control_hover).text_color(p.text_primary)
                                                })
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.zoom_grid(-GRID_ZOOM_STEP, cx);
                                                }))
                                        })
                                        .tooltip(text_tooltip_with_kbd(
                                            "Smaller thumbnails",
                                            zoom_out_kbd,
                                        ))
                                        .child("−"),
                                )
                                .child(
                                    div()
                                        .id("btn-grid-zoom-in")
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .w(px(18.0))
                                        .h(px(18.0))
                                        .rounded(px(2.5))
                                        .text_xs()
                                        .text_color(if can_zoom_in {
                                            p.text_secondary
                                        } else {
                                            p.border_control
                                        })
                                        .when(can_zoom_in, |s| {
                                            s.cursor_pointer()
                                                .hover(move |h| {
                                                    h.bg(p.control_hover).text_color(p.text_primary)
                                                })
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.zoom_grid(GRID_ZOOM_STEP, cx);
                                                }))
                                        })
                                        .tooltip(text_tooltip_with_kbd(
                                            "Larger thumbnails",
                                            zoom_in_kbd,
                                        ))
                                        .child("+"),
                                ),
                        )
                        .child(
                            div()
                                .id("btn-grid-fit")
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .w(px(24.0))
                                .h(px(24.0))
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .bg(if grid_cover { p.control } else { p.chrome })
                                .text_color(if grid_cover {
                                    p.accent
                                } else {
                                    p.text_secondary
                                })
                                .hover(move |s| {
                                    s.bg(p.control_hover).text_color(p.text_primary)
                                })
                                .tooltip(text_tooltip(if grid_cover {
                                    "Fit thumbnails (Contain)"
                                } else {
                                    "Fill thumbnails (Cover)"
                                }))
                                .child(
                                    Icon::default()
                                        .data(if grid_cover {
                                            FILL_COVER_ICON_SVG
                                        } else {
                                            FIT_CONTAIN_ICON_SVG
                                        })
                                        .with_size(Size::Size(px(13.0))),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_grid_fit(cx);
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("btn-sort-order")
                            .flex()
                            .items_center()
                            .px(px(6.0))
                            .h(px(24.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(p.text_secondary)
                            .hover(move |s| s.bg(p.control_hover).text_color(p.text_primary))
                            .tooltip(text_tooltip("Cycle sort order (A-Z / Z-A / Size / Date)"))
                            .child(sort_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cycle_sort_order(cx);
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .h(px(24.0))
                            .p(px(2.0))
                            .gap(px(1.0))
                            .rounded(px(4.0))
                            .bg(p.canvas)
                            .border_1()
                            .border_color(p.border_hairline)
                            .child(
                                div()
                                    .id("btn-view-list")
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(20.0))
                                    .h(px(18.0))
                                    .rounded(px(2.5))
                                    .cursor_pointer()
                                    .bg(if view_mode == ViewMode::List {
                                        p.control
                                    } else {
                                        p.canvas
                                    })
                                    .hover(move |s| s.bg(p.control_hover))
                                    .tooltip(text_tooltip_with_kbd("List view", view_kbd.clone()))
                                    .child(list_view_glyph(view_mode == ViewMode::List, p))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_view_mode(ViewMode::List, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .id("btn-view-grid")
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(20.0))
                                    .h(px(18.0))
                                    .rounded(px(2.5))
                                    .cursor_pointer()
                                    .bg(if view_mode == ViewMode::Grid {
                                        p.control
                                    } else {
                                        p.canvas
                                    })
                                    .text_color(if view_mode == ViewMode::Grid {
                                        p.accent
                                    } else {
                                        p.text_muted
                                    })
                                    .hover(move |s| {
                                        s.bg(p.control_hover).text_color(
                                            if view_mode == ViewMode::Grid {
                                                p.accent
                                            } else {
                                                p.text_primary
                                            },
                                        )
                                    })
                                    .tooltip(text_tooltip_with_kbd("Grid view", view_kbd))
                                    .child(
                                        Icon::new(IconName::LayoutDashboard).with_size(Size::XSmall),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_view_mode(ViewMode::Grid, cx);
                                    })),
                            ),
                    )
                    .child(
                        icon_btn(
                            "btn-preview",
                            IconName::PanelRight,
                            preview_open,
                            false,
                            p,
                            cx.listener(|this, _, _, cx| {
                                this.toggle_preview_drawer(cx);
                            }),
                        )
                        .tooltip(text_tooltip_with_kbd("Toggle inspector", "Space")),
                    )
                    .child(
                        icon_btn(
                            "btn-reconcile",
                            if scanning {
                                IconName::LoaderCircle
                            } else {
                                IconName::RefreshCw
                            },
                            scanning,
                            scanning,
                            p,
                            cx.listener(|this, _, _, cx| {
                                this.reconcile_now(cx);
                            }),
                        )
                        .tooltip(if scanning {
                            text_tooltip_with_kbd("Scanning workspace…", reconcile_kbd.clone())
                        } else {
                            text_tooltip_with_kbd("Rescan & reconcile workspace", reconcile_kbd)
                        }),
                    )
                })
                .child(
                    icon_btn_el(
                        "btn-cmd",
                        Icon::default().data(COMMAND_ICON_SVG),
                        false,
                        false,
                        p,
                        cx.listener(|this, _, window, cx| {
                            this.open_modal(ModalKind::CommandPalette, "", window, cx);
                        }),
                    )
                    .tooltip(text_tooltip_with_kbd("Command palette", cmd_kbd)),
                ),
        )
}

fn list_view_glyph(active: bool, p: ThemePalette) -> impl IntoElement {
    let color = if active { p.accent } else { p.text_muted };
    div()
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(2.5))
        .w(px(12.0))
        .h(px(12.0))
        .children((0..3).map(move |_| {
            div()
                .flex()
                .items_center()
                .gap(px(2.0))
                .child(div().w(px(2.0)).h(px(1.5)).rounded(px(0.5)).bg(color))
                .child(div().flex_1().h(px(1.5)).rounded(px(0.5)).bg(color))
        }))
}

fn icon_btn(
    id: &'static str,
    icon: IconName,
    active: bool,
    busy: bool,
    p: ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    icon_btn_el(id, Icon::new(icon), active, busy, p, on_click)
}

fn icon_btn_el(
    id: &'static str,
    icon: Icon,
    active: bool,
    busy: bool,
    p: ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .w(px(24.0))
        .h(px(24.0))
        .rounded(px(4.0))
        .cursor_pointer()
        .bg(if active { p.control } else { p.chrome })
        .text_color(if active || busy {
            p.accent
        } else {
            p.text_secondary
        })
        .hover(move |s| {
            s.bg(p.control_hover)
                .text_color(if busy { p.accent } else { p.text_primary })
        })
        .child(if busy {
            Spinner::new()
                .icon(IconName::LoaderCircle)
                .with_size(Size::XSmall)
                .color(p.accent)
                .into_any_element()
        } else {
            icon.with_size(Size::XSmall).into_any_element()
        })
        .on_click(on_click)
}
