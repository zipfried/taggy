use gpui_kit::component::input::Input;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    Context, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};

use crate::i18n::t;
use crate::model::ActivePopover;
use crate::state::TaggyApp;
use crate::theme::{TAG_PALETTE, c, palette};
use crate::views::components::menu_separator;

use super::context_menu::menu_item;
fn clamped_popover_pos(
    anchor: Option<gpui_kit::Point<gpui_kit::Pixels>>,
    default_x: f32,
    default_y: f32,
    card_w: f32,
    card_h: f32,
    viewport: gpui_kit::Size<gpui_kit::Pixels>,
) -> (f32, f32) {
    let vp_w: f32 = viewport.width.into();
    let vp_h: f32 = viewport.height.into();
    let x: f32 = anchor.map(|a| a.x.into()).unwrap_or(default_x);
    let y: f32 = anchor.map(|a| a.y.into()).unwrap_or(default_y);
    let left = x.clamp(8.0, (vp_w - card_w - 8.0).max(8.0));
    let top = y.clamp(crate::theme::TOPBAR_H + 2.0, (vp_h - card_h - 8.0).max(8.0));
    (left, top)
}

pub fn render_active_popover(
    app: &TaggyApp,
    viewport: gpui_kit::Size<gpui_kit::Pixels>,
    cx: &mut Context<TaggyApp>,
) -> Option<gpui_kit::AnyElement> {
    let pop = app.active_popover.clone();
    if pop == ActivePopover::None {
        return None;
    }
    let p = palette(cx);
    let loc = app.locale();
    let anchor = app.active_popover_anchor;

    let card: gpui_kit::AnyElement = match pop {
        ActivePopover::None => return None,
        ActivePopover::TagChip(tid) => {
            let chip = app.filter_chips.iter().find(|c| c.tag_id == tid)?;
            let modes = [
                (false, false, t(loc, "Include subtree", "包含子标签"), ""),
                (true, false, t(loc, "Direct only", "仅直接标签"), "="),
                (false, true, t(loc, "Exclude", "排除"), "-"),
                (true, true, t(loc, "Exclude direct", "仅排除直接"), "-="),
            ];
            let (left, _) = clamped_popover_pos(
                anchor,
                260.0,
                crate::theme::TOPBAR_H + 4.0,
                210.0,
                128.0,
                viewport,
            );
            div()
                .id("tag-chip-popover")
                .occlude()
                .absolute()
                .top(px(crate::theme::TOPBAR_H + 4.0))
                .left(px(left))
                .w(px(210.0))
                .py_1()
                .rounded(px(6.0))
                .bg(p.overlay)
                .border_1()
                .border_color(p.border_control)
                .shadow_lg()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .children(modes.into_iter().map(|(direct, neg, label, prefix)| {
                    let active = chip.direct_only == direct && chip.negated == neg;
                    div()
                        .id(SharedString::from(format!("chip-mode-{label}")))
                        .flex()
                        .items_center()
                        .justify_between()
                        .h(px(28.0))
                        .px_3()
                        .cursor_pointer()
                        .bg(if active { p.selected } else { p.overlay })
                        .hover(move |s| s.bg(p.control_hover))
                        .text_size(px(12.5))
                        .text_color(if neg {
                            p.danger
                        } else if active {
                            p.accent
                        } else {
                            p.text_primary
                        })
                        .child(label)
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(p.text_muted)
                                .child(if prefix.is_empty() { "any" } else { prefix }),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_tag_chip_mode(tid, direct, neg, cx);
                        }))
                }))
                .into_any_element()
        }
        ActivePopover::TagColor(tid) => {
            let current_norm = app
                .tags
                .iter()
                .find(|t| t.id == tid)
                .and_then(|t| t.color.as_deref())
                .map(|s| s.trim().trim_start_matches('#').to_lowercase())
                .unwrap_or_default();
            let (left, top) = clamped_popover_pos(anchor, 16.0, 140.0, 224.0, 118.0, viewport);
            div()
                .id("tag-color-popover")
                .occlude()
                .absolute()
                .top(px(top))
                .left(px(left))
                .w(px(224.0))
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .rounded(px(6.0))
                .bg(p.overlay)
                .border_1()
                .border_color(p.border_control)
                .shadow_lg()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(div().flex().flex_wrap().gap(px(6.0)).children(
                    TAG_PALETTE.iter().enumerate().map(|(i, &hex)| {
                        let hex_bare = format!("{hex:06x}");
                        let hex_str = format!("#{hex_bare}");
                        let is_sel = current_norm == hex_bare;
                        div()
                            .id(SharedString::from(format!("pop-swatch-{i}")))
                            .w(px(20.0))
                            .h(px(20.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .bg(c(hex))
                            .border_2()
                            .border_color(if is_sel {
                                p.text_primary
                            } else {
                                p.border_hairline
                            })
                            .hover(move |s| s.border_color(p.text_secondary))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.recolor_tag(tid, Some(hex_str.clone()), cx);
                                this.active_popover = ActivePopover::None;
                                this.focus_handle.focus(window, cx);
                                cx.notify();
                            }))
                    }),
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .px_2()
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(p.canvas)
                                .border_1()
                                .border_color(p.border_hairline)
                                .child(
                                    Input::new(&app.color_hex_input)
                                        .appearance(false)
                                        .small()
                                        .text_size(px(11.5)),
                                ),
                        )
                        .child(
                            div()
                                .id("pop-swatch-clear")
                                .px_2()
                                .h(px(22.0))
                                .flex()
                                .items_center()
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .bg(p.control)
                                .border_1()
                                .border_color(p.border_hairline)
                                .text_size(px(11.0))
                                .text_color(p.text_secondary)
                                .hover(move |s| s.bg(p.control_hover).text_color(p.text_primary))
                                .child(t(loc, "Clear", "清除"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.recolor_tag(tid, None, cx);
                                    this.active_popover = ActivePopover::None;
                                    this.focus_handle.focus(window, cx);
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element()
        }
        ActivePopover::WorkspaceMenu => {
            let recents = app.recent.recent.clone();
            let current_root = app.workspace.as_ref().map(|w| w.root().to_path_buf());
            let (left, _) = clamped_popover_pos(
                anchor,
                44.0,
                crate::theme::TOPBAR_H + 2.0,
                270.0,
                280.0,
                viewport,
            );
            div()
                .id("workspace-menu-popover")
                .occlude()
                .absolute()
                .top(px(crate::theme::TOPBAR_H + 2.0))
                .left(px(left))
                .w(px(270.0))
                .py_1()
                .flex()
                .flex_col()
                .rounded(px(6.0))
                .bg(p.overlay)
                .border_1()
                .border_color(p.border_control)
                .shadow_lg()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .children(recents.into_iter().take(8).enumerate().map(|(i, path)| {
                    let is_cur = current_root.as_ref() == Some(&path);
                    let exists = path.is_dir();
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("workspace")
                        .to_string();
                    let click_path = path.clone();
                    div()
                        .id(SharedString::from(format!("ws-pop-{i}")))
                        .flex()
                        .items_center()
                        .gap_2()
                        .h(px(28.0))
                        .px_3()
                        .cursor_pointer()
                        .bg(if is_cur { p.selected } else { p.overlay })
                        .hover(move |s| s.bg(p.control_hover))
                        .text_size(px(12.5))
                        .child(
                            Icon::new(IconName::Folder)
                                .with_size(Size::XSmall)
                                .flex_shrink_0()
                                .text_color(if is_cur { p.accent } else { p.text_muted }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(if exists { p.text_primary } else { p.text_muted })
                                .when(!exists, |s| s.line_through())
                                .child(name),
                        )
                        .when(is_cur, |el| {
                            el.child(
                                Icon::new(IconName::Check)
                                    .with_size(Size::XSmall)
                                    .text_color(p.accent),
                            )
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.active_popover = ActivePopover::None;
                            this.open_workspace_path(&click_path, cx);
                        }))
                }))
                .child(menu_separator(p))
                .child(menu_item(
                    "ws-pop-open",
                    t(loc, "Open Folder…", "打开文件夹…"),
                    None,
                    false,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.active_popover = ActivePopover::None;
                        this.prompt_open_workspace(cx);
                    }),
                ))
                .when(app.uninitialized_dir.is_some(), |el| {
                    el.child(menu_item(
                        "ws-pop-init",
                        t(loc, "Initialize Workspace", "初始化工作区"),
                        None,
                        false,
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.active_popover = ActivePopover::None;
                            this.init_current_dir(cx);
                        }),
                    ))
                })
                .into_any_element()
        }
    };

    Some(
        div()
            .id("popover-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.close_active_popover(window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, window, cx| {
                    this.close_active_popover(window, cx);
                }),
            )
            .child(card)
            .into_any_element(),
    )
}
