use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::{
    ClipboardItem, Context, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};

use taggy_core::{EntryStatus, path::join_rel_path};

use crate::i18n::t;
use crate::model::{ContextMenuTarget, FlashSeverity, InlineEditState, ModalKind};
use crate::state::TaggyApp;
use crate::theme::{ThemePalette, palette};
use crate::views::components::{menu_separator, shortcut_text};

use super::MOD;
pub fn render_context_menu(
    app: &mut TaggyApp,
    viewport: gpui_kit::Size<gpui_kit::Pixels>,
    cx: &mut Context<TaggyApp>,
) -> Option<gpui_kit::AnyElement> {
    let menu = app.context_menu.clone()?;
    let p = palette(cx);
    let loc = app.locale();
    let menu_w = 184.0_f32;
    let mono_font = cx.theme().mono_font_family.clone();
    let (item_count, sep_count, items): (usize, usize, gpui_kit::AnyElement) = match menu.target {
        ContextMenuTarget::Tag(tid) => {
            let tag_opt = app.tags.iter().find(|t| t.id == tid);
            let is_divider = tag_opt.is_some_and(|t| t.is_divider);
            let current_name = tag_opt.map(|t| t.name.clone()).unwrap_or_default();
            let parent_id = tag_opt.and_then(|t| t.parent_id);

            if is_divider {
                let el = div()
                    .flex()
                    .flex_col()
                    .child(menu_item(
                        "cm-div-rename",
                        t(loc, "Rename", "重命名"),
                        None,
                        false,
                        p,
                        cx.listener(move |this, _, window, cx| {
                            this.start_inline_edit(
                                InlineEditState::RenameTag(tid),
                                &current_name,
                                window,
                                cx,
                            );
                        }),
                    ))
                    .child(menu_separator(p))
                    .child(menu_item(
                        "cm-div-del",
                        t(loc, "Delete Divider", "删除分隔线"),
                        None,
                        true,
                        p,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.delete_tag(tid, taggy_core::DeleteTagMode::PromoteChildren, cx);
                        }),
                    ))
                    .into_any_element();
                (2, 1, el)
            } else {
                let el = div()
                    .flex()
                    .flex_col()
                    .child(menu_item(
                        "cm-tag-child",
                        t(loc, "New Child", "新建子标签"),
                        None,
                        false,
                        p,
                        cx.listener(move |this, _, window, cx| {
                            this.start_inline_edit(
                                InlineEditState::NewTag {
                                    parent_id: Some(tid),
                                },
                                "",
                                window,
                                cx,
                            );
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-div-below",
                        t(loc, "Add Divider Below", "在下方添加分隔线"),
                        None,
                        false,
                        p,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.create_divider(parent_id, Some(tid), cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-rename",
                        t(loc, "Rename", "重命名"),
                        None,
                        false,
                        p,
                        cx.listener(move |this, _, window, cx| {
                            this.start_inline_edit(
                                InlineEditState::RenameTag(tid),
                                &current_name,
                                window,
                                cx,
                            );
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-color",
                        t(loc, "Recolor", "修改颜色"),
                        None,
                        false,
                        p,
                        {
                            let color_anchor = menu.pos;
                            cx.listener(move |this, _, window, cx| {
                                this.open_color_popover(tid, Some(color_anchor), window, cx);
                            })
                        },
                    ))
                    .child(menu_item(
                        "cm-tag-merge",
                        t(loc, "Merge…", "合并…"),
                        None,
                        false,
                        p,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(ModalKind::MergeTag(tid), "", window, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-aliases",
                        t(loc, "Aliases…", "别名…"),
                        None,
                        false,
                        p,
                        {
                            let initial = app
                                .tag_aliases
                                .get(&tid)
                                .map(|list| list.join(", "))
                                .unwrap_or_default();
                            cx.listener(move |this, _, window, cx| {
                                this.close_context_menu(cx);
                                this.open_modal(
                                    ModalKind::EditTagAliases(tid),
                                    &initial,
                                    window,
                                    cx,
                                );
                            })
                        },
                    ))
                    .child(menu_separator(p))
                    .child(menu_item(
                        "cm-tag-del",
                        t(loc, "Delete", "删除"),
                        None,
                        true,
                        p,
                        cx.listener(move |this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.delete_tag(tid, taggy_core::DeleteTagMode::PromoteChildren, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-tag-del-sub",
                        t(loc, "Delete Subtree…", "删除子树…"),
                        None,
                        true,
                        p,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.request_delete_tag_subtree(tid, window, cx);
                        }),
                    ))
                    .into_any_element();
                (8, 1, el)
            }
        }
        ContextMenuTarget::TagSidebarEmpty => (
            2,
            0,
            div()
                .flex()
                .flex_col()
                .child(menu_item(
                    "cm-empty-new-tag",
                    t(loc, "New Tag", "新建标签"),
                    None,
                    false,
                    p,
                    cx.listener(|this, _, window, cx| {
                        this.start_inline_edit(
                            InlineEditState::NewTag { parent_id: None },
                            "",
                            window,
                            cx,
                        );
                    }),
                ))
                .child(menu_item(
                    "cm-empty-new-div",
                    t(loc, "New Divider", "新建分隔线"),
                    None,
                    false,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.close_context_menu(cx);
                        this.create_divider(None, None, cx);
                    }),
                ))
                .into_any_element(),
        ),
        ContextMenuTarget::Dir(rel_path) => {
            let rel_open = rel_path.clone();
            let rel_new = rel_path.clone();
            let rel_tag = rel_path.clone();
            let rel_rename = rel_path.clone();
            let dir_name = taggy_core::path::rel_name(&rel_path).to_string();
            let rel_reveal = rel_path.clone();
            let rel_copy = rel_path.clone();
            let rel_trash = rel_path;
            let el = div()
                .flex()
                .flex_col()
                .child(menu_item(
                    "cm-dir-open",
                    t(loc, "Open", "打开"),
                    None,
                    false,
                    p,
                    cx.listener(move |this, _, _, cx| {
                        this.close_context_menu(cx);
                        if this.active_dir.as_deref() != Some(rel_open.as_str()) {
                            this.set_active_dir(Some(rel_open.clone()), cx);
                        }
                    }),
                ))
                .child(menu_item(
                    "cm-dir-new-folder",
                    t(loc, "New Folder", "新建文件夹"),
                    None,
                    false,
                    p,
                    cx.listener(move |this, _, window, cx| {
                        this.close_context_menu(cx);
                        if this.active_dir.as_deref() != Some(rel_new.as_str()) {
                            this.set_active_dir(Some(rel_new.clone()), cx);
                        }
                        this.start_inline_edit(
                            InlineEditState::NewFolder {
                                parent_dir: rel_new.clone(),
                            },
                            "",
                            window,
                            cx,
                        );
                    }),
                ))
                .child(menu_item(
                    "cm-dir-tag",
                    t(loc, "Tag…", "打标签…"),
                    None,
                    false,
                    p,
                    cx.listener(move |this, _, window, cx| {
                        this.close_context_menu(cx);
                        this.open_quick_tag_for_dir(rel_tag.clone(), window, cx);
                    }),
                ))
                .child(menu_item(
                    "cm-dir-rename",
                    t(loc, "Rename", "重命名"),
                    None,
                    false,
                    p,
                    cx.listener(move |this, _, window, cx| {
                        this.start_inline_edit(
                            InlineEditState::RenamePath(rel_rename.clone()),
                            &dir_name,
                            window,
                            cx,
                        );
                    }),
                ))
                .child(menu_separator(p))
                .child(menu_item(
                    "cm-dir-reveal",
                    #[cfg(target_os = "macos")]
                    t(loc, "Reveal in Finder", "在访达中显示"),
                    #[cfg(not(target_os = "macos"))]
                    t(loc, "Reveal in File Manager", "在文件管理器中显示"),
                    None,
                    false,
                    p,
                    cx.listener(move |this, _, _, cx| {
                        this.close_context_menu(cx);
                        if let Some(ws) = &this.workspace {
                            let abs = join_rel_path(ws.root(), &rel_reveal);
                            this.reveal_path_in_file_manager(abs, cx);
                        }
                    }),
                ))
                .child(menu_item(
                    "cm-dir-copy-path",
                    t(loc, "Copy Path", "复制路径"),
                    None,
                    false,
                    p,
                    cx.listener(move |this, _, _, cx| {
                        this.close_context_menu(cx);
                        if let Some(ws) = &this.workspace {
                            let abs = join_rel_path(ws.root(), &rel_copy);
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                abs.display().to_string(),
                            ));
                            this.set_flash(FlashSeverity::Info, "copied path", cx);
                            cx.notify();
                        }
                    }),
                ))
                .child(menu_separator(p))
                .child(menu_item(
                    "cm-dir-trash",
                    t(loc, "Trash", "移至废纸篓"),
                    None,
                    true,
                    p,
                    cx.listener(move |this, _, _, cx| {
                        this.close_context_menu(cx);
                        this.execute_trash_and_purge(vec![rel_trash.clone()], Vec::new(), cx);
                    }),
                ))
                .into_any_element();
            (7, 2, el)
        }
        ContextMenuTarget::SavedView(sv_id) => {
            let current_name = app
                .saved_views
                .iter()
                .find(|v| v.id == sv_id)
                .map(|v| v.name.clone())
                .unwrap_or_default();
            let el = div()
                .flex()
                .flex_col()
                .child(menu_item(
                    "cm-sv-rename",
                    t(loc, "Rename", "重命名"),
                    None,
                    false,
                    p,
                    cx.listener(move |this, _, window, cx| {
                        this.close_context_menu(cx);
                        this.open_modal(
                            ModalKind::RenameSavedView(sv_id),
                            &current_name,
                            window,
                            cx,
                        );
                    }),
                ))
                .child(menu_separator(p))
                .child(menu_item(
                    "cm-sv-del",
                    t(loc, "Delete", "删除"),
                    None,
                    true,
                    p,
                    cx.listener(move |this, _, _, cx| {
                        this.close_context_menu(cx);
                        this.delete_saved_view(sv_id, cx);
                    }),
                ))
                .into_any_element();
            (2, 1, el)
        }
        ContextMenuTarget::CanvasEmpty => {
            let new_folder_kbd = format!("{MOD}Shift+N");
            let refresh_kbd = format!("{MOD}R");
            let el = div()
                .flex()
                .flex_col()
                .child(menu_item(
                    "cm-canvas-new-folder",
                    t(loc, "New Folder", "新建文件夹"),
                    Some((new_folder_kbd, mono_font.clone())),
                    false,
                    p,
                    cx.listener(|this, _, window, cx| {
                        let parent_dir = this.active_dir.clone().unwrap_or_default();
                        this.start_inline_edit(
                            InlineEditState::NewFolder { parent_dir },
                            "",
                            window,
                            cx,
                        );
                    }),
                ))
                .child(menu_item(
                    "cm-canvas-refresh",
                    t(loc, "Refresh", "刷新"),
                    Some((refresh_kbd, mono_font)),
                    false,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.close_context_menu(cx);
                        this.reconcile_now(cx);
                    }),
                ))
                .into_any_element();
            (2, 0, el)
        }
        ContextMenuTarget::Entry(entry) => {
            let rel = entry.rel_path.clone();
            let base = taggy_core::path::rel_name(&rel).to_string();
            let is_missing = entry.status == EntryStatus::Missing;
            let eid = entry.entry_id;
            let sel_count = app.selected_or_focused_targets().len().max(1);
            let multi = sel_count > 1;

            let tag_label = if multi {
                match loc {
                    crate::i18n::Locale::En => format!("Tag {sel_count} items…"),
                    crate::i18n::Locale::ZhCn => format!("为 {sel_count} 项打标签…"),
                }
            } else {
                t(loc, "Tag…", "打标签…").to_string()
            };
            let copy_label = if multi {
                match loc {
                    crate::i18n::Locale::En => format!("Copy {sel_count} items"),
                    crate::i18n::Locale::ZhCn => format!("复制 {sel_count} 项"),
                }
            } else {
                t(loc, "Copy File", "复制文件").to_string()
            };
            let copy_path_label = if multi {
                match loc {
                    crate::i18n::Locale::En => format!("Copy {sel_count} Paths"),
                    crate::i18n::Locale::ZhCn => format!("复制 {sel_count} 个路径"),
                }
            } else {
                t(loc, "Copy Path", "复制路径").to_string()
            };
            let trash_label = if multi {
                match loc {
                    crate::i18n::Locale::En => format!("Trash {sel_count} items"),
                    crate::i18n::Locale::ZhCn => format!("移至废纸篓 ({sel_count})"),
                }
            } else {
                t(loc, "Trash", "移至废纸篓").to_string()
            };
            let reveal_kbd = format!("{MOD}Alt+R");
            let copy_kbd = format!("{MOD}C");
            let copy_plain_kbd = format!("{MOD}Shift+C");
            #[cfg(target_os = "macos")]
            let trash_kbd = "⌘⌫";
            #[cfg(not(target_os = "macos"))]
            let trash_kbd = "Del";

            let single_missing = !multi && is_missing && eid.is_some();

            if single_missing {
                let missing_id = eid.unwrap();
                let rel_relink = entry.rel_path.clone();
                let el = div()
                    .flex()
                    .flex_col()
                    .child(menu_item(
                        "cm-ent-relink",
                        t(loc, "Relink…", "重新链接…"),
                        None,
                        false,
                        p,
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
                        t(loc, "Purge…", "清除记录…"),
                        None,
                        true,
                        p,
                        cx.listener(move |this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.request_purge_missing(missing_id, window, cx);
                        }),
                    ))
                    .child(menu_separator(p))
                    .child(menu_item(
                        "cm-ent-tag",
                        tag_label,
                        Some(("T".to_string(), mono_font.clone())),
                        false,
                        p,
                        cx.listener(|this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(ModalKind::QuickTag, "", window, cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-ent-copy-path",
                        copy_path_label,
                        Some((copy_plain_kbd, mono_font.clone())),
                        false,
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.copy_plain_paths(cx);
                        }),
                    ))
                    .into_any_element();
                (4, 1, el)
            } else {
                let show_open = !multi && !is_missing;
                let show_rename = !multi;
                let show_reveal = !multi && !is_missing;
                let mut item_count = 4usize;
                if show_open {
                    item_count += 1;
                }
                if show_rename {
                    item_count += 1;
                }
                if show_reveal {
                    item_count += 1;
                }

                let el = div()
                    .flex()
                    .flex_col()
                    .when(show_open, |el| {
                        el.child(menu_item(
                            "cm-ent-open",
                            t(loc, "Open", "打开"),
                            Some(("Enter".to_string(), mono_font.clone())),
                            false,
                            p,
                            cx.listener(|this, _, _, cx| {
                                this.close_context_menu(cx);
                                this.open_selected_entry(cx);
                            }),
                        ))
                    })
                    .child(menu_item(
                        "cm-ent-tag",
                        tag_label,
                        Some(("T".to_string(), mono_font.clone())),
                        false,
                        p,
                        cx.listener(|this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.open_modal(ModalKind::QuickTag, "", window, cx);
                        }),
                    ))
                    .when(show_rename, |el| {
                        el.child(menu_item(
                            "cm-ent-rename",
                            t(loc, "Rename", "重命名"),
                            Some(("F2".to_string(), mono_font.clone())),
                            false,
                            p,
                            cx.listener(move |this, _, window, cx| {
                                this.start_inline_edit(
                                    InlineEditState::RenamePath(rel.clone()),
                                    &base,
                                    window,
                                    cx,
                                );
                            }),
                        ))
                    })
                    .child(menu_separator(p))
                    .when(show_reveal, |el| {
                        el.child(menu_item(
                            "cm-ent-reveal",
                            #[cfg(target_os = "macos")]
                            t(loc, "Reveal in Finder", "在访达中显示"),
                            #[cfg(not(target_os = "macos"))]
                            t(loc, "Reveal in File Manager", "在文件管理器中显示"),
                            Some((reveal_kbd, mono_font.clone())),
                            false,
                            p,
                            cx.listener(|this, _, _, cx| {
                                this.close_context_menu(cx);
                                this.reveal_selected_in_file_manager(cx);
                            }),
                        ))
                    })
                    .child(menu_item(
                        "cm-ent-copy",
                        copy_label,
                        Some((copy_kbd, mono_font.clone())),
                        false,
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.copy_selected_paths(cx);
                        }),
                    ))
                    .child(menu_item(
                        "cm-ent-copy-path",
                        copy_path_label,
                        Some((copy_plain_kbd, mono_font.clone())),
                        false,
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.close_context_menu(cx);
                            this.copy_plain_paths(cx);
                        }),
                    ))
                    .child(menu_separator(p))
                    .child(menu_item(
                        "cm-ent-trash",
                        trash_label,
                        Some((trash_kbd.to_string(), mono_font.clone())),
                        true,
                        p,
                        cx.listener(|this, _, window, cx| {
                            this.close_context_menu(cx);
                            this.trash_selected_entries(window, cx);
                        }),
                    ))
                    .into_any_element();
                (item_count, 2, el)
            }
        }
    };

    let vp_w: f32 = viewport.width.into();
    let vp_h: f32 = viewport.height.into();
    let menu_h = (item_count as f32) * 26.0 + (sep_count as f32) * 9.0 + 10.0;
    let raw_x: f32 = menu.pos.x.into();
    let raw_y: f32 = menu.pos.y.into();
    let left = px(raw_x.clamp(4.0, (vp_w - menu_w - 4.0).max(4.0)));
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
                    .w(px(menu_w))
                    .py_1()
                    .bg(p.overlay)
                    .border_1()
                    .border_color(p.border_control)
                    .rounded(px(6.0))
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

pub(super) fn menu_item(
    id: &'static str,
    label: impl Into<SharedString>,
    shortcut: Option<(String, SharedString)>,
    danger: bool,
    p: ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let label: SharedString = label.into();
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .h(px(26.0))
        .px_2()
        .cursor_pointer()
        .text_size(px(12.5))
        .text_color(if danger { p.danger } else { p.text_primary })
        .hover(move |s| {
            s.bg(if danger {
                p.danger_subtle
            } else {
                p.control_hover
            })
        })
        .child(div().min_w_0().truncate().child(label))
        .when_some(shortcut, |el, (sc, mono)| {
            el.child(shortcut_text(&sc, mono, p))
        })
        .on_click(on_click)
}
