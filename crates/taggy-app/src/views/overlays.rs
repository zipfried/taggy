use gpui_kit::component::input::Input;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    Context, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};

use crate::model::{ContextMenuTarget, ModalKind};
use crate::state::{AssignGroupCandidate, QuickJumpItem, QuickTagCandidate, TaggyApp};
use crate::theme::{
    ACCENT, BG_ELEVATED, BG_HOVER, BG_SELECTED, BG_SURFACE, BORDER, DANGER, TAG_PALETTE,
    TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, c,
};

pub fn render_overlay(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> Option<gpui_kit::AnyElement> {
    let modal = app.modal.clone();
    if modal == ModalKind::None {
        return None;
    }

    let query = app.modal_input.read(cx).value().to_string();
    let trimmed = query.trim().to_lowercase();
    let cursor = app.modal_cursor;

    let (modal_width, prefix): (f32, gpui_kit::AnyElement) = match &modal {
        ModalKind::QuickTag => (
            420.0,
            div().text_xs().text_color(c(ACCENT)).child("#").into_any_element(),
        ),
        ModalKind::CommandPalette => (
            420.0,
            div().text_xs().text_color(c(ACCENT)).child(">").into_any_element(),
        ),
        ModalKind::QuickJump => (
            420.0,
            Icon::new(IconName::Search)
                .with_size(Size::XSmall)
                .text_color(c(TEXT_MUTED))
                .into_any_element(),
        ),
        ModalKind::NewFolder => (
            320.0,
            div().text_xs().text_color(c(TEXT_MUTED)).child("/").into_any_element(),
        ),
        ModalKind::NewTag {
            is_group: false, ..
        }
        | ModalKind::RenameTag(_)
        | ModalKind::RecolorTag(_) => (
            320.0,
            div().text_xs().text_color(c(ACCENT)).child("#").into_any_element(),
        ),
        ModalKind::NewTag { is_group: true, .. } => (
            320.0,
            Icon::new(IconName::GalleryVerticalEnd)
                .with_size(Size::XSmall)
                .text_color(c(ACCENT))
                .into_any_element(),
        ),
        ModalKind::AssignTagGroup(_) => (
            340.0,
            Icon::new(IconName::GalleryVerticalEnd)
                .with_size(Size::XSmall)
                .text_color(c(ACCENT))
                .into_any_element(),
        ),
        ModalKind::MergeTag(_) | ModalKind::RelinkEntry(_) => (
            320.0,
            div().text_xs().text_color(c(ACCENT)).child("→").into_any_element(),
        ),
        ModalKind::RenamePath(_) => (
            320.0,
            Icon::new(IconName::File)
                .with_size(Size::XSmall)
                .text_color(c(TEXT_MUTED))
                .into_any_element(),
        ),
        ModalKind::None => return None,
    };

    let body: Option<gpui_kit::AnyElement> = match modal.clone() {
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

            let el = div()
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
                .into_any_element();
            Some(el)
        }
        ModalKind::CommandPalette => {
            let cmds = app.filtered_commands(&trimmed);
            let el = div()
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
                .into_any_element();
            Some(el)
        }
        ModalKind::QuickJump => {
            let items = app.filtered_quick_jump(&trimmed);
            let el = div()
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
                .into_any_element();
            Some(el)
        }
        ModalKind::RecolorTag(tag_id) => Some(div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_2()
            .border_t_1()
            .border_color(c(BORDER))
            .children(TAG_PALETTE.iter().enumerate().map(|(i, &hex)| {
                let hex_str = format!("#{hex:06x}");
                div()
                    .id(SharedString::from(format!("swatch-{i}")))
                    .w(px(18.0))
                    .h(px(18.0))
                    .rounded(px(3.0))
                    .cursor_pointer()
                    .bg(c(hex))
                    .border_1()
                    .border_color(c(BORDER))
                    .hover(|s| s.border_color(c(TEXT_PRIMARY)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.recolor_tag(tag_id, Some(hex_str.clone()), cx);
                        this.close_modal(window, cx);
                    }))
            }))
            .child(div().flex_1())
            .child(
                div()
                    .id("swatch-clear")
                    .px_2()
                    .h(px(20.0))
                    .flex()
                    .items_center()
                    .rounded(px(3.0))
                    .cursor_pointer()
                    .bg(c(BG_ELEVATED))
                    .text_xs()
                    .text_color(c(TEXT_SECONDARY))
                    .hover(|s| s.bg(c(BG_HOVER)).text_color(c(TEXT_PRIMARY)))
                    .child("clear")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.recolor_tag(tag_id, None, cx);
                        this.close_modal(window, cx);
                    })),
            )
            .into_any_element()),
        ModalKind::AssignTagGroup(tag_id) => {
            let candidates = app.assign_group_candidates(tag_id, &query);
            let el = div()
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
                                let (label, is_create, is_muted) = match &cand {
                                    AssignGroupCandidate::Existing(_, name) => {
                                        (name.clone(), false, false)
                                    }
                                    AssignGroupCandidate::Ungrouped => {
                                        ("Ungrouped".to_string(), false, true)
                                    }
                                    AssignGroupCandidate::CreateNew(name) => {
                                        (format!("+ {name}"), true, false)
                                    }
                                };
                                div()
                                    .id(SharedString::from(format!("ag-item-{i}")))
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
                                    .text_color(c(if is_create {
                                        ACCENT
                                    } else if is_muted {
                                        TEXT_MUTED
                                    } else {
                                        TEXT_PRIMARY
                                    }))
                                    .child(label)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.apply_assign_group_candidate(
                                            tag_id,
                                            cand.clone(),
                                            cx,
                                        );
                                        this.close_modal(window, cx);
                                    }))
                            })),
                    )
                })
                .into_any_element();
            Some(el)
        }
        ModalKind::RenamePath(_)
        | ModalKind::NewFolder
        | ModalKind::NewTag { .. }
        | ModalKind::RenameTag(_)
        | ModalKind::MergeTag(_)
        | ModalKind::RelinkEntry(_) => None,
    };

    Some(
        div()
            .id("modal-backdrop")
            .occlude()
            .cursor_default()
            .absolute()
            .inset_0()
            .flex()
            .items_start()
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
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.close_modal(window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, window, cx| {
                    this.close_modal(window, cx);
                }),
            )
            .child(
                div()
                    .id("modal-card")
                    .occlude()
                    .cursor_default()
                    .flex()
                    .flex_col()
                    .w(px(modal_width))
                    .bg(c(BG_SURFACE))
                    .border_1()
                    .border_color(c(0x3a3e48))
                    .rounded(px(6.0))
                    .shadow_lg()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_mouse_down(MouseButton::Right, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .h(px(34.0))
                            .px_2()
                            .gap_2()
                            .child(prefix)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&app.modal_input).appearance(false).small()),
                            ),
                    )
                    .when_some(body, |el, b| el.child(b)),
            )
            .into_any_element(),
    )
}

pub fn render_context_menu(
    app: &mut TaggyApp,
    viewport: gpui_kit::Size<gpui_kit::Pixels>,
    cx: &mut Context<TaggyApp>,
) -> Option<gpui_kit::AnyElement> {
    let menu = app.context_menu.clone()?;
    let (item_count, items): (usize, gpui_kit::AnyElement) = match menu.target {
        ContextMenuTarget::Tag(tid) => {
            let tag_opt = app.tags.iter().find(|t| t.id == tid);
            let is_group = tag_opt.is_some_and(|t| t.is_group);
            let current_name = tag_opt.map(|t| t.name.clone()).unwrap_or_default();
            let current_color = tag_opt.and_then(|t| t.color.clone()).unwrap_or_default();
            let enclosing_parent = tag_opt.and_then(|t| t.parent_id);
            let in_group = enclosing_parent.is_some_and(|pid| {
                app.tags.iter().any(|t| t.id == pid && t.is_group)
            });
            let move_out_target = enclosing_parent.and_then(|pid| {
                app.tags
                    .iter()
                    .find(|t| t.id == pid)
                    .and_then(|t| t.parent_id)
            });

            if is_group {
                let count = 6 + usize::from(in_group);
                let el = div()
                    .flex()
                    .flex_col()
                    .child(menu_item(
                        "cm-grp-new-tag",
                        "New Tag",
                        false,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(
                                ModalKind::NewTag {
                                    parent_id: Some(tid),
                                    is_group: false,
                                },
                                "",
                                window,
                                cx,
                            );
                        }),
                    ))
                    .child(menu_item(
                        "cm-grp-new-sub",
                        "New Subgroup",
                        false,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(
                                ModalKind::NewTag {
                                    parent_id: Some(tid),
                                    is_group: true,
                                },
                                "",
                                window,
                                cx,
                            );
                        }),
                    ))
                    .child(menu_item(
                        "cm-grp-rename",
                        "Rename",
                        false,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(ModalKind::RenameTag(tid), &current_name, window, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-grp-up",
                        "Move Up",
                        false,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.nudge_tag_order(tid, -1, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-grp-down",
                        "Move Down",
                        false,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.nudge_tag_order(tid, 1, cx);
                        }),
                    ))
                    .when(in_group, |el| {
                        el.child(menu_item(
                            "cm-grp-unnest",
                            "Move Out of Group",
                            false,
                            cx.listener(move |this, _, _, cx| {
                                this.close_context_menu(cx);
                                this.move_tag(tid, move_out_target, cx);
                            }),
                        ))
                    })
                    .child(menu_item(
                        "cm-grp-del",
                        "Delete Group",
                        true,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.delete_tag(tid, taggy_core::DeleteTagMode::PromoteChildren, cx);
                        }),
                    ))
                    .into_any_element();
                (count, el)
            } else {
                let count = 10 + usize::from(in_group);
                let sem_parent = app
                    .workspace
                    .as_ref()
                    .and_then(|ws| ws.semantic_parent_tag(tid));
                let el = div()
                    .flex()
                    .flex_col()
                    .child(menu_item(
                        "cm-tag-child",
                        "New Child",
                        false,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(
                                ModalKind::NewTag {
                                    parent_id: Some(tid),
                                    is_group: false,
                                },
                                "",
                                window,
                                cx,
                            );
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-child-grp",
                        "New Child Group",
                        false,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(
                                ModalKind::NewTag {
                                    parent_id: Some(tid),
                                    is_group: true,
                                },
                                "",
                                window,
                                cx,
                            );
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-rename",
                        "Rename",
                        false,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(ModalKind::RenameTag(tid), &current_name, window, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-color",
                        "Color",
                        false,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(ModalKind::RecolorTag(tid), &current_color, window, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-group",
                        "Move to Group…",
                        false,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(ModalKind::AssignTagGroup(tid), "", window, cx);
                        }),
                    ))
                    .when(in_group, |el| {
                        el.child(menu_item(
                            "cm-tag-ungroup",
                            "Ungroup",
                            false,
                            cx.listener(move |this, _, _, cx| {
                                this.close_context_menu(cx);
                                this.move_tag(tid, sem_parent, cx);
                            }),
                        ))
                    })
                    .child(menu_item(
                        "cm-tag-up",
                        "Move Up",
                        false,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.nudge_tag_order(tid, -1, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-down",
                        "Move Down",
                        false,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.nudge_tag_order(tid, 1, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-merge",
                        "Merge…",
                        false,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(ModalKind::MergeTag(tid), "", window, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-del",
                        "Delete",
                        true,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.delete_tag(tid, taggy_core::DeleteTagMode::PromoteChildren, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-del-sub",
                        "Delete Subtree",
                        true,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.delete_tag(tid, taggy_core::DeleteTagMode::Cascade, cx);
                        }),
                    ))
                    .into_any_element();
                (count, el)
            }
        }
        ContextMenuTarget::TagSidebarEmpty => (
            2,
            div()
            .flex()
            .flex_col()
            .child(menu_item(
                "cm-empty-new-tag",
                "New Tag",
                false,
                cx.listener(|this, _, window, cx| {
                    this.close_context_menu(cx);
                    this.open_modal(
                        ModalKind::NewTag {
                            parent_id: None,
                            is_group: false,
                        },
                        "",
                        window,
                        cx,
                    );
                }),
            ))
            .child(menu_item(
                "cm-empty-new-group",
                "New Group",
                false,
                cx.listener(|this, _, window, cx| {
                    this.close_context_menu(cx);
                    this.open_modal(
                        ModalKind::NewTag {
                            parent_id: None,
                            is_group: true,
                        },
                        "",
                        window,
                        cx,
                    );
                }),
            ))
            .into_any_element(),
        ),
        ContextMenuTarget::Entry(entry) => {
            let rel = entry.rel_path.clone();
            let base = taggy_core::path::rel_name(&rel).to_string();
            let is_missing = entry.status == taggy_core::EntryStatus::Missing;
            let eid = entry.entry_id;
            let count = 4 + if is_missing && eid.is_some() { 2 } else { 0 };
            let el = div()
                .flex()
                .flex_col()
                .child(menu_item(
                    "cm-ent-tag",
                    "Tag…",
                    false,
                    cx.listener(|this, _, window, cx| {
                        this.close_context_menu(cx);
                        this.open_modal(ModalKind::QuickTag, "", window, cx);
                    }),
                ))
                .child(menu_item(
                    "cm-ent-rename",
                    "Rename",
                    false,
                    cx.listener(move |this, _, window, cx| {
                        this.close_context_menu(cx);
                        this.open_modal(ModalKind::RenamePath(rel.clone()), &base, window, cx);
                    }),
                ))
                .child(menu_item(
                    "cm-ent-copy",
                    "Copy Path",
                    false,
                    cx.listener(|this, _, _, cx| {
                        this.close_context_menu(cx);
                        this.copy_selected_paths(cx);
                    }),
                ))
                .when(is_missing && eid.is_some(), |el| {
                    let missing_id = eid.unwrap();
                    let rel_relink = entry.rel_path.clone();
                    el.child(menu_item(
                        "cm-ent-relink",
                        "Relink…",
                        false,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(
                                ModalKind::RelinkEntry(missing_id),
                                &rel_relink,
                                window,
                                cx,
                            );
                        }),
                    ))
                    .child(menu_item(
                        "cm-ent-purge",
                        "Purge",
                        true,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            if let Some(ws) = &mut this.workspace {
                                let _ = ws.purge_missing(missing_id);
                                this.refresh_all(cx);
                                cx.notify();
                            }
                        }),
                    ))
                })
                .child(menu_item(
                    "cm-ent-trash",
                    "Trash",
                    true,
                    cx.listener(|this, _, _, cx| {
                        this.close_context_menu(cx);
                        this.trash_selected_entries(cx);
                    }),
                ))
                .into_any_element();
            (count, el)
        }
    };

    let vp_w: f32 = viewport.width.into();
    let vp_h: f32 = viewport.height.into();
    let menu_h = (item_count as f32) * 22.0 + 10.0;
    let raw_x: f32 = menu.pos.x.into();
    let raw_y: f32 = menu.pos.y.into();
    let left = px(raw_x.clamp(4.0, (vp_w - 152.0).max(4.0)));
    let top = px(raw_y.clamp(4.0, (vp_h - menu_h - 4.0).max(4.0)));

    Some(
        div()
            .id("context-menu-backdrop")
            .occlude()
            .cursor_default()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_context_menu(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.close_context_menu(cx);
                }),
            )
            .child(
                div()
                    .id("context-menu-card")
                    .occlude()
                    .cursor_default()
                    .absolute()
                    .left(left)
                    .top(top)
                    .w(px(148.0))
                    .py_1()
                    .bg(c(BG_SURFACE))
                    .border_1()
                    .border_color(c(0x3a3e48))
                    .rounded(px(4.0))
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_mouse_down(MouseButton::Right, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(items),
            )
            .into_any_element(),
    )
}

fn menu_item(
    id: &'static str,
    label: &'static str,
    danger: bool,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .h(px(22.0))
        .px_2()
        .cursor_pointer()
        .text_xs()
        .text_color(c(if danger { DANGER } else { TEXT_PRIMARY }))
        .hover(|s| s.bg(c(BG_HOVER)))
        .child(label)
        .on_click(on_click)
}
