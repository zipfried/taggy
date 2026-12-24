use gpui_kit::component::TitleBar;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    AnyElement, App, Context, Entity, Focusable, Hsla, InteractiveElement, IntoElement,
    MouseButton, ParentElement, RenderOnce, SharedString, StatefulInteractiveElement, Styled,
    Window, deferred, div, prelude::FluentBuilder, px,
};
use taggy_core::{EntryKind, EntryStatus, Term};

use crate::model::{ActivePopover, LauncherMode, ModalKind, ViewMode};
use crate::state::TaggyApp;
use crate::theme::{TOPBAR_H, ThemePalette, palette};
use crate::views::components::{text_tooltip, text_tooltip_with_kbd};

const SUBFOLDERS_ICON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 10a1 1 0 0 0 1-1V6a1 1 0 0 0-1-1h-2.5a1 1 0 0 1-.8-.4l-.9-1.2A1 1 0 0 0 15 3h-2a1 1 0 0 0-1 1v5a1 1 0 0 0 1 1Z"/><path d="M20 21a1 1 0 0 0 1-1v-3a1 1 0 0 0-1-1h-2.9a1 1 0 0 1-.88-.55l-.42-.85a1 1 0 0 0-.92-.6H13a1 1 0 0 0-1 1v5a1 1 0 0 0 1 1Z"/><path d="M3 5a2 2 0 0 0 2 2h3"/><path d="M3 3v13a2 2 0 0 0 2 2h3"/></svg>"#;
const COMMAND_ICON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M15 6v12a3 3 0 1 0 3-3H6a3 3 0 1 0 3 3V6a3 3 0 1 0-3 3h12a3 3 0 1 0-3-3"/></svg>"#;

const QUICK_FILTER_CHIPS: &[(&str, &str)] = &[
    ("untagged", "untagged"),
    ("ext:", "ext:"),
    ("size:", "size:"),
    ("date:", "date:"),
    ("res:", "res:"),
    ("orientation:", "orientation:"),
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
    let has_ws = app.workspace.is_some();

    if !has_ws {
        return TitleBar::new()
            .h(px(TOPBAR_H))
            .bg(p.canvas)
            .border_b_0()
            .child(div().flex_1().h_full());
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

    // Build same-width Search Completion Popover rows (disambiguated #tag vs "text").
    let last_token = search_val
        .split_whitespace()
        .last()
        .unwrap_or("")
        .trim_start_matches('#')
        .to_lowercase();
    let tag_suggestions: Vec<(String, Hsla)> = app
        .tags
        .iter()
        .filter(|t| !t.is_divider)
        .filter_map(|t| {
            let path = app.tag_paths.get(&t.id)?;
            if !last_token.is_empty() && !path.to_lowercase().contains(&last_token) {
                return None;
            }
            let col = p.tag_display_color(app.tag_colors.get(&t.id).copied().unwrap_or(p.accent));
            Some((path.clone(), col))
        })
        .take(5)
        .collect();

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
        // Disambiguated #tag vs "text" rows
        .when(!tag_suggestions.is_empty(), |el| {
            el.child(
                div().flex().flex_col().py_1().children(
                    tag_suggestions
                        .into_iter()
                        .enumerate()
                        .map(|(i, (path, col))| {
                            let insert_tok = format!("#{path}");
                            div()
                                .id(SharedString::from(format!("sc-tag-{i}")))
                                .flex()
                                .items_center()
                                .gap_2()
                                .h(px(26.0))
                                .px_2()
                                .cursor_pointer()
                                .text_size(px(12.0))
                                .text_color(p.text_primary)
                                .hover(move |s| s.bg(p.control_hover))
                                .child(
                                    div()
                                        .w(px(6.0))
                                        .h(px(6.0))
                                        .rounded_full()
                                        .flex_shrink_0()
                                        .bg(col),
                                )
                                .child(div().min_w_0().truncate().child(insert_tok.clone()))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.replace_trailing_search_token(&insert_tok, window, cx);
                                }))
                        }),
                ),
            )
        })
        .when(!last_token.is_empty(), |el| {
            let quoted = format!("\"{last_token}\"");
            el.child(
                div()
                    .id("sc-literal-text")
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(26.0))
                    .px_2()
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .hover(move |s| s.bg(p.control_hover).text_color(p.text_primary))
                    .child(
                        Icon::new(IconName::Search)
                            .with_size(Size::XSmall)
                            .text_color(p.text_muted),
                    )
                    .child(format!("Filename contains {quoted}"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.replace_trailing_search_token(&quoted, window, cx);
                    })),
            )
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
                            "Recursive subfolders (click for direct folder only)"
                        } else {
                            "Direct folder only (click to include subfolders)"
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
                        .tooltip(text_tooltip("Return to workspace root"))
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
                .tooltip(text_tooltip("Change filter mode"))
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
                        this.settings_open = false;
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
                            .tooltip(text_tooltip_with_kbd("Toggle sidebar", sidebar_kbd)),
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
                                .tooltip(text_tooltip("Workspace menu"))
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
                                        this.settings_open = false;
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
                                        .tooltip(text_tooltip_with_kbd("List view", list_kbd))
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
                                        .tooltip(text_tooltip_with_kbd("Grid view", grid_kbd))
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
                            .tooltip(text_tooltip_with_kbd("Toggle inspector", inspector_kbd)),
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
                            .tooltip(text_tooltip_with_kbd("Command palette", cmd_kbd)),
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
