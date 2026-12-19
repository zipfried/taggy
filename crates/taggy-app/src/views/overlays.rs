use gpui_kit::component::Sizable;
use gpui_kit::component::input::Input;
use gpui_kit::{
    Context, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};

use crate::model::ModalKind;
use crate::state::{QuickJumpItem, QuickTagCandidate, TaggyApp};
use crate::theme::{
    ACCENT, BG_ELEVATED, BG_HOVER, BG_SELECTED, BG_SURFACE, BORDER, TEXT_MUTED, TEXT_PRIMARY,
    TEXT_SECONDARY, c,
};

pub fn render_overlay(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> Option<gpui_kit::AnyElement> {
    let modal = app.modal.clone();
    if modal == ModalKind::None {
        return None;
    }

    let query = app.modal_input.read(cx).value().to_string();
    let trimmed = query.trim().to_lowercase();
    let cursor = app.modal_cursor;

    let body = match modal.clone() {
        ModalKind::None => return None,
        ModalKind::QuickTag => {
            let candidates = app.quick_tag_candidates(&query);
            let focused_tags: Vec<_> = app
                .focused_item()
                .and_then(|e| {
                    let eid = e.entry_id?;
                    Some(
                        e.explicit_tags
                            .iter()
                            .map(|&tid| {
                                let full = app.tag_paths.get(&tid).cloned().unwrap_or_default();
                                (eid, tid, full)
                            })
                            .collect::<Vec<_>>(),
                    )
                })
                .unwrap_or_default();

            div()
                .flex()
                .flex_col()
                .when(!candidates.is_empty(), |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_col()
                            .max_h(px(260.0))
                            .border_t_1()
                            .border_color(c(BORDER))
                            .children(candidates.into_iter().enumerate().map(|(i, cand)| {
                                let target = cand.text().to_string();
                                let (label, is_create) = match cand {
                                    QuickTagCandidate::Existing(s) => (s, false),
                                    QuickTagCandidate::CreateNew(s) => (format!("+ {s}"), true),
                                };
                                div()
                                    .id(SharedString::from(format!("qt-item-{i}")))
                                    .flex()
                                    .items_center()
                                    .h(px(24.0))
                                    .px_2()
                                    .cursor_pointer()
                                    .bg(if i == cursor {
                                        c(BG_SELECTED)
                                    } else {
                                        c(BG_SURFACE)
                                    })
                                    .hover(|s| s.bg(c(BG_HOVER)))
                                    .text_xs()
                                    .text_color(c(if is_create { ACCENT } else { TEXT_PRIMARY }))
                                    .child(label)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.apply_quick_tag_text(&target, cx);
                                        this.close_modal(window, cx);
                                    }))
                            })),
                    )
                })
                .when(!focused_tags.is_empty(), |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .px_2()
                            .py_1()
                            .border_t_1()
                            .border_color(c(BORDER))
                            .children(focused_tags.into_iter().map(|(eid, tid, full)| {
                                div()
                                    .id(SharedString::from(format!("qt-cur-{tid}")))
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
                                            .id(SharedString::from(format!("qt-up-{tid}")))
                                            .cursor_pointer()
                                            .text_color(c(TEXT_MUTED))
                                            .hover(|s| s.text_color(c(ACCENT)))
                                            .child("↑")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.promote_entry_tag(eid, tid, cx);
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("qt-rm-{tid}")))
                                            .cursor_pointer()
                                            .text_color(c(TEXT_MUTED))
                                            .hover(|s| s.text_color(c(TEXT_PRIMARY)))
                                            .child("×")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.untag_entry(eid, tid, cx);
                                            })),
                                    )
                            })),
                    )
                })
                .into_any_element()
        }
        ModalKind::CommandPalette => {
            let cmds = app.filtered_commands(&trimmed);
            div()
                .flex()
                .flex_col()
                .border_t_1()
                .border_color(c(BORDER))
                .children(cmds.into_iter().enumerate().map(|(i, cmd)| {
                    let id = cmd.id;
                    div()
                        .id(SharedString::from(format!("cmd-{i}")))
                        .flex()
                        .items_center()
                        .h(px(24.0))
                        .px_2()
                        .cursor_pointer()
                        .bg(if i == cursor {
                            c(BG_SELECTED)
                        } else {
                            c(BG_SURFACE)
                        })
                        .hover(|s| s.bg(c(BG_HOVER)))
                        .text_xs()
                        .text_color(c(TEXT_PRIMARY))
                        .child(cmd.label)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.close_modal(window, cx);
                            this.run_command(id, window, cx);
                        }))
                }))
                .into_any_element()
        }
        ModalKind::QuickJump => {
            let items = app.filtered_quick_jump(&trimmed);
            div()
                .flex()
                .flex_col()
                .max_h(px(300.0))
                .border_t_1()
                .border_color(c(BORDER))
                .children(items.into_iter().enumerate().map(|(i, item)| {
                    let (label, badge) = match &item {
                        QuickJumpItem::Path(p) => (p.clone(), ""),
                        QuickJumpItem::Tag(tid) => {
                            (app.tag_paths.get(tid).cloned().unwrap_or_default(), "#")
                        }
                    };
                    div()
                        .id(SharedString::from(format!("qj-{i}")))
                        .flex()
                        .items_center()
                        .h(px(24.0))
                        .px_2()
                        .gap_2()
                        .cursor_pointer()
                        .bg(if i == cursor {
                            c(BG_SELECTED)
                        } else {
                            c(BG_SURFACE)
                        })
                        .hover(|s| s.bg(c(BG_HOVER)))
                        .text_xs()
                        .when(!badge.is_empty(), |el| {
                            el.child(div().text_color(c(ACCENT)).child(badge))
                        })
                        .child(div().flex_1().truncate().text_color(c(TEXT_PRIMARY)).child(label))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.jump_to_quick_item(item.clone(), window, cx);
                        }))
                }))
                .into_any_element()
        }
        ModalKind::RenamePath(_)
        | ModalKind::NewFolder
        | ModalKind::NewTag(_)
        | ModalKind::MergeTag(_)
        | ModalKind::RelinkEntry(_) => div().into_any_element(),
    };

    Some(
        div()
            .id("modal-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .pt(px(80.0))
            .bg(gpui_kit::rgba(0x00000066))
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let ks = &ev.keystroke;
                match ks.key.as_str() {
                    "escape" => {
                        this.close_modal(window, cx);
                        cx.stop_propagation();
                    }
                    "up" => {
                        this.move_modal_cursor(-1, cx);
                        cx.stop_propagation();
                    }
                    "down" => {
                        this.move_modal_cursor(1, cx);
                        cx.stop_propagation();
                    }
                    "p" if ks.modifiers.control => {
                        this.move_modal_cursor(-1, cx);
                        cx.stop_propagation();
                    }
                    "n" if ks.modifiers.control => {
                        this.move_modal_cursor(1, cx);
                        cx.stop_propagation();
                    }
                    "tab" if this.modal == ModalKind::QuickTag => {
                        this.autocomplete_quick_tag(window, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }))
            .child(
                div()
                    .id("modal-card")
                    .flex()
                    .flex_col()
                    .w(px(440.0))
                    .h_auto()
                    .bg(c(BG_SURFACE))
                    .border_1()
                    .border_color(c(BORDER))
                    .rounded(px(4.0))
                    .overflow_hidden()
                    .on_click(|_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .child(Input::new(&app.modal_input).appearance(false).small()),
                    )
                    .child(body),
            )
            .into_any_element(),
    )
}
