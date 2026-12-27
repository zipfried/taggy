mod folders;
mod tags;

use crate::i18n::t;
use crate::model::{ContextMenuTarget, InlineEditState, SidebarMode};
use crate::state::{ResizeSide, TaggyApp};
use crate::theme::{ROW_H, ThemePalette, palette};
use crate::views::components::text_tooltip_with_kbd;
use crate::views::icons::{BOOKMARK_ICON_SVG, TAG_ICON_SVG};
use crate::views::statusbar::format_count;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
    px,
};
use taggy_core::{EntryStatus, Term};

pub(super) const MAX_VISUAL_DEPTH: usize = 6;

#[cfg(target_os = "macos")]
const NEW_TAG_KBD: &str = "⌘⇧T";
#[cfg(not(target_os = "macos"))]
const NEW_TAG_KBD: &str = "Ctrl+Shift+T";

#[cfg(target_os = "macos")]
const NEW_FOLDER_KBD: &str = "⌘⇧N";
#[cfg(not(target_os = "macos"))]
const NEW_FOLDER_KBD: &str = "Ctrl+Shift+N";
pub fn render_sidebar(
    app: &mut TaggyApp,
    is_overlay: bool,
    cx: &mut Context<TaggyApp>,
) -> impl IntoElement {
    let p = palette(cx);
    let loc = app.locale();
    let mode = app.sidebar_mode;
    let width = app.sidebar_width;
    let tag_count = app.tag_rows.len();
    let dir_count = app.dir_rows.len();
    let has_ws = app.workspace.is_some();
    let mono_font = cx.theme().mono_font_family.clone();
    let mono_for_tags = mono_font.clone();
    let has_active_drag = cx.has_active_drag();
    if !has_active_drag {
        app.dragging_tag = false;
    }
    let is_dragging_tag = has_active_drag && app.dragging_tag;

    let is_resizing = app
        .active_resize
        .is_some_and(|r| r.side == ResizeSide::Sidebar);

    let is_all_active = app.filter_chips.is_empty() && app.special_terms.is_empty();
    let is_untagged_active = app.special_terms.contains(&Term::Untagged);
    let is_missing_active = app
        .special_terms
        .contains(&Term::Status(EntryStatus::Missing));
    let missing_count = app.missing_count;
    let saved_views = app.saved_views.clone();
    let active_saved_view = app.active_saved_view;

    div()
        .id("sidebar")
        .when(is_overlay, |s| {
            s.occlude()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .shadow_lg()
        })
        .when(!is_overlay, |s| s.relative())
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w(width)
        .h_full()
        .bg(p.chrome)
        .border_r_1()
        .border_color(p.border_hairline)
        .overflow_hidden()
        // Pinned Smart Views (always visible in both Tags and Folders modes)
        .when(has_ws, |el| {
            el.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .py_1()
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .child(smart_filter_row(
                        SmartFilterRow {
                            id: "smart-all",
                            icon: Icon::new(IconName::Inbox),
                            label: t(loc, "All Files", "全部文件"),
                            active: is_all_active,
                            badge: app.index_ready.then(|| format_count(app.all_files_count)),
                            warning: false,
                            mono_font: mono_font.clone(),
                            p,
                        },
                        cx.listener(|this, _, _, cx| {
                            this.filter_chips.clear();
                            this.special_terms.clear();
                            if this.active_dir.is_some() {
                                this.set_active_dir(None, cx);
                            } else {
                                this.refresh_items(cx);
                                cx.notify();
                            }
                        }),
                    ))
                    .child(smart_filter_row(
                        SmartFilterRow {
                            id: "smart-untagged",
                            icon: Icon::default().data(TAG_ICON_SVG),
                            label: t(loc, "Untagged", "未打标签"),
                            active: is_untagged_active,
                            badge: app.index_ready.then(|| format_count(app.untagged_count)),
                            warning: false,
                            mono_font: mono_font.clone(),
                            p,
                        },
                        cx.listener(|this, _, _, cx| {
                            this.toggle_special_term(Term::Untagged, cx);
                        }),
                    ))
                    .when(missing_count > 0 || is_missing_active, |s| {
                        s.child(smart_filter_row(
                            SmartFilterRow {
                                id: "smart-missing",
                                icon: Icon::new(IconName::TriangleAlert),
                                label: t(loc, "Missing", "缺失文件"),
                                active: is_missing_active,
                                badge: (missing_count > 0).then(|| format!("{missing_count}")),
                                warning: true,
                                mono_font: mono_font.clone(),
                                p,
                            },
                            cx.listener(|this, _, _, cx| {
                                this.toggle_special_term(Term::Status(EntryStatus::Missing), cx);
                            }),
                        ))
                    })
                    .when(!saved_views.is_empty(), |s| {
                        s.children(saved_views.into_iter().map(|sv| {
                            let sv_id = sv.id;
                            let is_active = active_saved_view == Some(sv_id);
                            div()
                                .id(SharedString::from(format!("sv-{sv_id}")))
                                .flex()
                                .items_center()
                                .w_full()
                                .h(px(ROW_H))
                                .pl(px(10.0))
                                .pr_2()
                                .gap_2()
                                .cursor_pointer()
                                .bg(if is_active { p.selected } else { p.chrome })
                                .when(!is_active, |el| el.hover(move |s| s.bg(p.control_hover)))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.open_context_menu(
                                            ContextMenuTarget::SavedView(sv_id),
                                            ev.position,
                                            cx,
                                        );
                                    }),
                                )
                                .child(
                                    Icon::default()
                                        .data(BOOKMARK_ICON_SVG)
                                        .with_size(Size::XSmall)
                                        .flex_shrink_0()
                                        .text_color(if is_active {
                                            p.accent
                                        } else {
                                            p.text_muted
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(12.5))
                                        .text_color(if is_active {
                                            p.text_primary
                                        } else {
                                            p.text_secondary
                                        })
                                        .truncate()
                                        .child(sv.name),
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.apply_saved_view(sv_id, window, cx);
                                }))
                        }))
                    }),
            )
        })
        // Mode tabs [Tags | Folders] + single '+' action button
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .h(px(30.0))
                .px_2()
                .gap_1()
                .border_b_1()
                .border_color(p.border_hairline)
                .child(tab_pill(
                    "tab-tags",
                    t(loc, "Tags", "标签"),
                    mode == SidebarMode::Tags,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.set_sidebar_mode(SidebarMode::Tags, cx);
                    }),
                ))
                .child(tab_pill(
                    "tab-dirs",
                    t(loc, "Folders", "文件夹"),
                    mode == SidebarMode::Dirs,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.set_sidebar_mode(SidebarMode::Dirs, cx);
                    }),
                ))
                .child(div().flex_1())
                .when(has_ws, |el| {
                    el.child(
                        div()
                            .id("btn-sidebar-add")
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .w(px(20.0))
                            .h(px(20.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .text_color(p.text_muted)
                            .hover(move |s| s.bg(p.control_hover).text_color(p.text_primary))
                            .tooltip(match mode {
                                SidebarMode::Tags => text_tooltip_with_kbd(
                                    t(loc, "New tag", "新建标签"),
                                    NEW_TAG_KBD,
                                ),
                                SidebarMode::Dirs => text_tooltip_with_kbd(
                                    t(loc, "New folder", "新建文件夹"),
                                    NEW_FOLDER_KBD,
                                ),
                            })
                            .child(Icon::new(IconName::Plus).with_size(Size::XSmall))
                            .on_click(cx.listener(|this, _, window, cx| match this.sidebar_mode {
                                SidebarMode::Tags => {
                                    this.start_inline_edit(
                                        InlineEditState::NewTag { parent_id: None },
                                        "",
                                        window,
                                        cx,
                                    );
                                }
                                SidebarMode::Dirs => {
                                    let parent_dir = this.active_dir.clone().unwrap_or_default();
                                    this.start_inline_edit(
                                        InlineEditState::NewFolder { parent_dir },
                                        "",
                                        window,
                                        cx,
                                    );
                                }
                            })),
                    )
                }),
        )
        .child(
            div()
                .id("sidebar-body")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .py_1()
                .when(mode == SidebarMode::Tags, |el| {
                    tags::render_tags_section(
                        el,
                        app,
                        tag_count,
                        has_ws,
                        is_dragging_tag,
                        mono_for_tags.clone(),
                        p,
                        cx,
                    )
                })
                .when(mode == SidebarMode::Dirs, |el| {
                    folders::render_folders_section(el, app, dir_count, has_ws, p, cx)
                }),
        )
        .child(
            div()
                .id("sidebar-resize-handle")
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .w(px(4.0))
                .cursor_col_resize()
                .when(is_resizing, |s| s.bg(p.accent))
                .hover(move |s| s.bg(p.accent))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.start_resize(ResizeSide::Sidebar, ev.position.x.into());
                        cx.notify();
                    }),
                ),
        )
}

pub(super) fn render_indent_guides(
    count: usize,
    base_offset: f32,
    p: ThemePalette,
) -> Vec<AnyElement> {
    (0..count)
        .map(|d| {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(base_offset + (d as f32) * 12.0))
                .w(px(1.0))
                .bg(p.border_hairline.opacity(0.8))
                .into_any_element()
        })
        .collect()
}

struct SmartFilterRow {
    id: &'static str,
    icon: Icon,
    label: &'static str,
    active: bool,
    badge: Option<String>,
    warning: bool,
    mono_font: SharedString,
    p: ThemePalette,
}

fn smart_filter_row(
    row: SmartFilterRow,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let SmartFilterRow {
        id,
        icon,
        label,
        active,
        badge,
        warning,
        mono_font,
        p,
    } = row;
    let icon_color = if warning {
        p.warning
    } else if active {
        p.accent
    } else {
        p.text_muted
    };
    let text_color = if warning && active {
        p.warning
    } else if active {
        p.text_primary
    } else {
        p.text_secondary
    };

    div()
        .id(id)
        .flex()
        .items_center()
        .w_full()
        .h(px(ROW_H))
        .pl(px(10.0))
        .pr_2()
        .gap_2()
        .cursor_pointer()
        .bg(if active { p.selected } else { p.chrome })
        .when(!active, |s| s.hover(move |s| s.bg(p.control_hover)))
        .child(
            icon.with_size(Size::XSmall)
                .flex_shrink_0()
                .text_color(icon_color),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.5))
                .text_color(text_color)
                .truncate()
                .child(label),
        )
        .when_some(badge, |el, count| {
            el.child(
                div()
                    .flex_shrink_0()
                    .font_family(mono_font)
                    .text_size(px(11.5))
                    .text_color(if warning { p.warning } else { p.text_muted })
                    .child(count),
            )
        })
        .on_click(on_click)
}

fn tab_pill(
    id: &'static str,
    label: &'static str,
    active: bool,
    p: ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_2()
        .h(px(20.0))
        .flex()
        .items_center()
        .rounded(px(4.0))
        .cursor_pointer()
        .text_size(px(12.0))
        .bg(if active { p.control } else { p.chrome })
        .text_color(if active { p.text_primary } else { p.text_muted })
        .hover(move |s| {
            let s = s.text_color(p.text_primary);
            if active { s.bg(p.control_hover) } else { s }
        })
        .child(label)
        .on_click(on_click)
}
