use gpui_kit::component::TitleBar;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    AnyElement, App, Context, Entity, ExternalPaths, Focusable, InteractiveElement, IntoElement,
    MouseButton, ParentElement, RenderOnce, SharedString, StatefulInteractiveElement, Styled,
    Window, deferred, div, prelude::FluentBuilder, px,
};
use taggy_core::{EntryKind, EntryStatus, Term};

use crate::i18n::t;
use crate::model::{ActivePopover, LauncherMode, ModalKind, ViewMode};
use crate::state::{SearchCompletionKind, TaggyApp};
use crate::theme::{TOPBAR_H, ThemePalette, palette};
use crate::views::components::{text_tooltip, text_tooltip_with_kbd};
use crate::views::icons::{BOOKMARK_ICON_SVG, COMMAND_ICON_SVG, SUBFOLDERS_ICON_SVG};

const QUICK_FILTER_CHIPS: &[(&str, &str)] = &[
    ("untagged", "untagged"),
    ("ext:", "ext:"),
    ("type:", "type:"),
    ("status:", "status:"),
    ("size:", "size:"),
    ("date:", "date:"),
    ("res:", "res:"),
    ("orientation:", "orientation:"),
    ("dur:", "dur:"),
];

#[cfg(target_os = "macos")]
const MOD: &str = "⌘";
#[cfg(not(target_os = "macos"))]
const MOD: &str = "Ctrl+";

#[derive(IntoElement)]
struct SearchBarFrame {
    input: Entity<InputState>,
    show_popover: bool,
    children: Vec<AnyElement>,
    popover: Option<AnyElement>,
}

impl RenderOnce for SearchBarFrame {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        div()
            .relative()
            .occlude()
            .flex()
            .flex_grow(4.0)
            .flex_shrink(1.0)
            .flex_basis(px(0.0))
            .min_w(px(240.0))
            .max_w(px(500.0))
            .child(
                div()
                    .id("search-bar")
                    .flex()
                    .w_full()
                    .items_center()
                    .h(px(26.0))
                    .px_2()
                    .gap_1()
                    .rounded(px(5.0))
                    .bg(p.control)
                    .border_1()
                    .border_color(if focused { p.accent } else { p.border_hairline })
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .children(self.children),
            )
            .when(focused && self.show_popover, |el| {
                el.when_some(self.popover, |el, pop| {
                    el.child(deferred(pop).with_priority(10))
                })
            })
    }
}

pub fn render_topbar(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    let p = palette(cx);
    let loc = app.locale();
    let has_ws = app.workspace.is_some();

    if !has_ws {
        return TitleBar::new()
            .h(px(TOPBAR_H))
            .bg(p.canvas)
            .border_b_0()
            .child(
                div()
                    .id("topbar-empty")
                    .flex_1()
                    .h_full()
                    .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(p.selected))
                    .on_drop(cx.listener(|this, ext: &ExternalPaths, _, cx| {
                        this.open_dropped_external_workspace(ext.paths(), cx);
                    })),
            );
    }

    let ws_name = app.workspace_name();
    let view_mode = app.view_mode;
    let sidebar_visible = app.sidebar_visible;
    let preview_open = app.preview.open;
    let ws_menu_open = app.active_popover == ActivePopover::WorkspaceMenu;
    let chips = app.filter_chips.clone();
    let special_terms = app.special_terms.clone();
    let active_dir = app.active_dir.clone();
    let dir_recursive = app.dir_recursive;
    let search_val = app.search_input.read(cx).value().to_string();
    let search_empty = search_val.is_empty();
    let has_active_filters =
        !chips.is_empty() || !special_terms.is_empty() || active_dir.is_some() || !search_empty;

    // Build same-width Search Completion Popover rows (value / #tag+alias / "text").
    let completions = app.search_completions(&search_val);
    let completion_cursor = app.search_completion_cursor;

    let popover_el = div()
        .id("search-completion-popover")
        .occlude()
        .absolute()
        .top(px(30.0))
        .left_0()
        .right_0()
        .rounded(px(6.0))
        .bg(p.overlay)
        .border_1()
        .border_color(p.border_control)
        .shadow_lg()
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        // Quick filter syntax chips
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .p_2()
                .border_b_1()
                .border_color(p.border_hairline)
                .children(QUICK_FILTER_CHIPS.iter().map(|&(label, token)| {
                    div()
                        .id(SharedString::from(format!("qchip-{label}")))
                        .px(px(6.0))
                        .h(px(20.0))
                        .flex()
                        .items_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .bg(p.control)
                        .border_1()
                        .border_color(p.border_hairline)
                        .text_size(px(11.0))
                        .text_color(p.text_secondary)
                        .hover(move |s| s.border_color(p.accent).text_color(p.accent))
                        .child(label)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.append_search_token(token, window, cx);
                        }))
                })),
        )
        .when(!completions.is_empty(), |el| {
            el.child(div().flex().flex_col().py_1().children(
                completions.into_iter().enumerate().map(|(i, item)| {
                    let is_cur = completion_cursor == Some(i);
                    let insert_tok = item.insert_token.clone();
                    let dot_color = item.color_tag_id.map(|tid| {
                        p.tag_display_color(app.tag_colors.get(&tid).copied().unwrap_or(p.accent))
                    });
                    let is_literal = item.kind == SearchCompletionKind::Literal;
                    div()
                        .id(SharedString::from(format!("sc-item-{i}")))
                        .flex()
                        .items_center()
                        .gap_2()
                        .h(px(26.0))
                        .px_2()
                        .when(is_literal && i > 0, |s| {
                            s.border_t_1().border_color(p.border_hairline)
                        })
                        .cursor_pointer()
                        .bg(if is_cur { p.selected } else { p.overlay })
                        .when(!is_cur, |s| s.hover(move |h| h.bg(p.control_hover)))
                        .text_size(px(12.0))
                        .text_color(if is_literal {
                            p.text_secondary
                        } else {
                            p.text_primary
                        })
                        .when_some(dot_color, |s, col| {
                            s.child(
                                div()
                                    .w(px(6.0))
                                    .h(px(6.0))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(col),
                            )
                        })
                        .when(is_literal, |s| {
                            s.child(
                                Icon::new(IconName::Search)
                                    .with_size(Size::XSmall)
                                    .text_color(p.text_muted),
                            )
                        })
                        .child(div().min_w_0().truncate().child(item.label))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.replace_trailing_search_token(&insert_tok, window, cx);
                        }))
                }),
            ))
        })
        .into_any_element();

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
                .h(px(19.0))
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
                                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                            window.prevent_default();
                                            cx.stop_propagation();
                                        })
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
                .child(
                    div()
                        .id("btn-bc-rec")
                        .flex()
                        .items_center()
                        .justify_center()
                        .px(px(3.0))
                        .ml(px(2.0))
                        .h(px(15.0))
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
                            t(
                                loc,
                                "Recursive subfolders (click for direct folder only)",
                                "包含子文件夹（点击仅看当前文件夹）",
                            )
                        } else {
                            t(
                                loc,
                                "Direct folder only (click to include subfolders)",
                                "仅当前文件夹（点击包含子文件夹）",
                            )
                        }))
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .child(
                            Icon::default()
                                .data(SUBFOLDERS_ICON_SVG)
                                .with_size(Size::Size(px(10.5))),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_dir_recursive(cx);
                        })),
                )
                .child(
                    div()
                        .id("btn-bc-clear")
                        .px(px(2.0))
                        .cursor_pointer()
                        .text_color(p.text_muted)
                        .hover(move |s| s.text_color(p.text_primary))
                        .tooltip(text_tooltip(t(
                            loc,
                            "Return to workspace root",
                            "返回工作区根目录",
                        )))
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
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
                .h(px(19.0))
                .rounded(px(3.0))
                .bg(bg)
                .border_1()
                .border_color(border)
                .text_size(px(11.5))
                .text_color(fg)
                .cursor_pointer()
                .tooltip(text_tooltip(t(loc, "Change filter mode", "切换筛选模式")))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .w(px(6.0))
                        .h(px(6.0))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(dot_color),
                )
                .child(format!("{prefix}{}", chip.full_path))
                .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, _, cx| {
                    if this.active_popover == ActivePopover::TagChip(tid) {
                        this.active_popover = ActivePopover::None;
                        this.active_popover_anchor = None;
                    } else {
                        this.dismiss_settings();
                        this.context_menu = None;
                        this.active_popover = ActivePopover::TagChip(tid);
                        this.active_popover_anchor = Some(ev.position());
                    }
                    cx.notify();
                }))
                .child(
                    div()
                        .id(SharedString::from(format!("chip-x-{tid}")))
                        .px(px(1.0))
                        .text_color(p.text_muted)
                        .hover(move |s| s.text_color(p.text_primary))
                        .tooltip(text_tooltip(t(loc, "Remove tag filter", "移除标签筛选")))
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
                .h(px(19.0))
                .rounded(px(3.0))
                .bg(p.info_subtle)
                .border_1()
                .border_color(p.border_control)
                .text_size(px(11.5))
                .text_color(p.accent)
                .cursor_pointer()
                .tooltip(text_tooltip("Remove filter"))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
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
        let default_name = app.default_saved_view_name(&search_val);
        search_children.push(
            div()
                .id("btn-save-view")
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .w(px(18.0))
                .h(px(18.0))
                .rounded(px(3.0))
                .cursor_pointer()
                .text_color(p.text_muted)
                .hover(move |s| s.bg(p.control_hover).text_color(p.accent))
                .tooltip(text_tooltip(t(loc, "Save current view…", "保存当前视图…")))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .child(
                    Icon::default()
                        .data(BOOKMARK_ICON_SVG)
                        .with_size(Size::Size(px(11.5))),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_modal(ModalKind::SaveView, &default_name, window, cx);
                }))
                .into_any_element(),
        );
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
                .tooltip(text_tooltip(t(loc, "Clear all filters", "清除全部筛选")))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .child("×")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.clear_all_filters(window, cx);
                }))
                .into_any_element(),
        );
    }

    let show_search_popover = app.active_popover == ActivePopover::None
        && !app.settings_open
        && !app.lightbox.open
        && app.modal == ModalKind::None
        && app.context_menu.is_none();
    let search_bar = SearchBarFrame {
        input: app.search_input.clone(),
        show_popover: show_search_popover,
        children: search_children,
        popover: Some(popover_el),
    };

    let sidebar_kbd = format!("{MOD}B");
    let list_kbd = format!("{MOD}1");
    let grid_kbd = format!("{MOD}2");
    let inspector_kbd = format!("{MOD}I");
    let cmd_kbd = format!("{MOD}K");

    TitleBar::new()
        .h(px(TOPBAR_H))
        .bg(p.chrome)
        .border_b_1()
        .border_color(p.border_hairline)
        .child(
            div()
                .id("topbar")
                .flex()
                .items_center()
                .w_full()
                .h_full()
                .pr_2()
                .gap_2()
                .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(p.selected))
                .on_drop(cx.listener(|this, ext: &ExternalPaths, _, cx| {
                    this.open_dropped_external_workspace(ext.paths(), cx);
                }))
                // Fixed Left Group: Sidebar toggle + Workspace dropdown
                .child(
                    div()
                        .occlude()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .child(
                            icon_btn(
                                "btn-sidebar",
                                IconName::PanelLeft,
                                sidebar_visible,
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.toggle_sidebar(cx);
                                }),
                            )
                            .tooltip(text_tooltip_with_kbd(
                                t(loc, "Toggle sidebar", "切换侧栏"),
                                sidebar_kbd,
                            )),
                        )
                        .child(
                            div()
                                .id("btn-ws")
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1()
                                .px_2()
                                .h(px(24.0))
                                .max_w(px(176.0))
                                .min_w_0()
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .bg(if ws_menu_open { p.control } else { p.chrome })
                                .text_size(px(12.5))
                                .text_color(p.text_primary)
                                .hover(move |s| s.bg(p.control_hover))
                                .tooltip(text_tooltip(t(loc, "Workspace menu", "工作区菜单")))
                                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                })
                                .child(
                                    Icon::new(IconName::Folder)
                                        .with_size(Size::XSmall)
                                        .flex_shrink_0()
                                        .text_color(p.text_muted),
                                )
                                .child(div().min_w_0().truncate().child(ws_name))
                                .child(
                                    Icon::new(IconName::ChevronDown)
                                        .with_size(Size::Size(px(11.0)))
                                        .flex_shrink_0()
                                        .text_color(p.text_muted),
                                )
                                .on_click(cx.listener(|this, ev: &gpui_kit::ClickEvent, _, cx| {
                                    if this.active_popover == ActivePopover::WorkspaceMenu {
                                        this.active_popover = ActivePopover::None;
                                        this.active_popover_anchor = None;
                                    } else {
                                        this.dismiss_settings();
                                        this.context_menu = None;
                                        this.active_popover = ActivePopover::WorkspaceMenu;
                                        this.active_popover_anchor = Some(ev.position());
                                    }
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .flex_grow(1.0)
                        .flex_shrink(1.0)
                        .flex_basis(px(0.0))
                        .min_w(px(16.0))
                        .h_full(),
                )
                .child(search_bar)
                .child(
                    div()
                        .flex_grow(1.0)
                        .flex_shrink(1.0)
                        .flex_basis(px(0.0))
                        .min_w(px(16.0))
                        .h_full(),
                )
                // Fixed Right Group: List|Grid + Inspector toggle + Command Palette
                .child(
                    div()
                        .occlude()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .h(px(26.0))
                                .p(px(2.0))
                                .gap(px(1.0))
                                .rounded(px(5.0))
                                .bg(p.canvas)
                                .border_1()
                                .border_color(p.border_hairline)
                                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                })
                                .child(
                                    div()
                                        .id("btn-view-list")
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .w(px(22.0))
                                        .h(px(20.0))
                                        .rounded(px(3.0))
                                        .cursor_pointer()
                                        .bg(if view_mode == ViewMode::List {
                                            p.control
                                        } else {
                                            p.canvas
                                        })
                                        .hover(move |s| s.bg(p.control_hover))
                                        .tooltip(text_tooltip_with_kbd(
                                            t(loc, "List view", "列表视图"),
                                            list_kbd,
                                        ))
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
                                        .w(px(22.0))
                                        .h(px(20.0))
                                        .rounded(px(3.0))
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
                                        .tooltip(text_tooltip_with_kbd(
                                            t(loc, "Grid view", "网格视图"),
                                            grid_kbd,
                                        ))
                                        .child(
                                            Icon::new(IconName::LayoutDashboard)
                                                .with_size(Size::XSmall),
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
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.toggle_preview_drawer(cx);
                                }),
                            )
                            .tooltip(text_tooltip_with_kbd(
                                t(loc, "Toggle inspector", "切换检查器"),
                                inspector_kbd,
                            )),
                        )
                        .child(
                            icon_btn_el(
                                "btn-cmd",
                                Icon::default().data(COMMAND_ICON_SVG),
                                false,
                                p,
                                cx.listener(|this, _, window, cx| {
                                    this.open_modal(
                                        ModalKind::Launcher(LauncherMode::Commands),
                                        "",
                                        window,
                                        cx,
                                    );
                                }),
                            )
                            .tooltip(text_tooltip_with_kbd(
                                t(loc, "Command palette", "命令面板"),
                                cmd_kbd,
                            )),
                        ),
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
    p: ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    icon_btn_el(id, Icon::new(icon), active, p, on_click)
}

fn icon_btn_el(
    id: &'static str,
    icon: Icon,
    active: bool,
    p: ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .w(px(26.0))
        .h(px(26.0))
        .rounded(px(4.0))
        .cursor_pointer()
        .bg(if active { p.control } else { p.chrome })
        .text_color(if active { p.accent } else { p.text_secondary })
        .hover(move |s| s.bg(p.control_hover).text_color(p.text_primary))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .child(icon.with_size(Size::XSmall))
        .on_click(on_click)
}
