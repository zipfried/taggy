use std::sync::{Arc, OnceLock};

use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    Context, ExternalPaths, FontWeight, Image, ImageFormat, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, img,
    prelude::FluentBuilder, px,
};

use crate::i18n::t;
use crate::state::TaggyApp;
use crate::theme::palette;
use crate::views::components::{empty_state, text_tooltip};

use super::action_btn;

const APP_ICON_PNG: &[u8] = include_bytes!("../../../../../assets/icon.png");
fn brand_icon_image() -> Arc<Image> {
    static ICON: OnceLock<Arc<Image>> = OnceLock::new();
    ICON.get_or_init(|| Arc::new(Image::from_bytes(ImageFormat::Png, APP_ICON_PNG.to_vec())))
        .clone()
}

pub(super) fn render_empty_or_uninitialized(
    app: &mut TaggyApp,
    cx: &mut Context<TaggyApp>,
) -> impl IntoElement {
    let p = palette(cx);
    let loc = app.locale();
    let uninit = app.uninitialized_dir.clone();
    let recent = app.recent.recent.clone();

    div()
        .id("welcome-drop-zone")
        .flex()
        .flex_col()
        .flex_1()
        .h_full()
        .items_center()
        .justify_center()
        .gap_4()
        .bg(p.canvas)
        .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(p.selected))
        .on_drop(cx.listener(|this, ext: &ExternalPaths, _, cx| {
            this.open_dropped_external_workspace(ext.paths(), cx);
        }))
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .child(img(brand_icon_image()).w(px(56.0)).h(px(56.0)))
                .child(
                    div()
                        .text_size(px(18.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child("Taggy"),
                ),
        )
        .when_some(uninit, |el, dir| {
            let label = dir.display().to_string();
            el.child(
                div()
                    .px_3()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(p.chrome)
                    .border_1()
                    .border_color(p.border_hairline)
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child(label),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(action_btn(
                        "btn-init-ws",
                        t(loc, "Initialize Workspace", "初始化工作区"),
                        true,
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.init_current_dir(cx);
                        }),
                    ))
                    .child(action_btn(
                        "btn-open-other",
                        t(loc, "Open Folder…", "打开文件夹…"),
                        false,
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.prompt_open_workspace(cx);
                        }),
                    )),
            )
        })
        .when(app.uninitialized_dir.is_none(), |el| {
            el.child(action_btn(
                "btn-open-ws",
                t(loc, "Open Folder…", "打开文件夹…"),
                true,
                p,
                cx.listener(|this, _, _, cx| {
                    this.prompt_open_workspace(cx);
                }),
            ))
            .when(!recent.is_empty(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .w(px(400.0))
                        .mt_1()
                        .border_1()
                        .border_color(p.border_hairline)
                        .rounded(px(6.0))
                        .bg(p.chrome)
                        .overflow_hidden()
                        .children(recent.into_iter().enumerate().map(|(i, path)| {
                            let exists = path.is_dir();
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string());
                            let path_str = path.display().to_string();
                            let open_path = path.clone();
                            let remove_path = path.clone();
                            let recent_group = SharedString::from(format!("recent-row-{i}"));
                            div()
                                .id(SharedString::from(format!("recent-{i}")))
                                .group(recent_group.clone())
                                .flex()
                                .items_center()
                                .h(px(34.0))
                                .px_3()
                                .gap_2()
                                .cursor_pointer()
                                .when(i > 0, |s| s.border_t_1().border_color(p.border_hairline))
                                .hover(move |s| s.bg(p.control_hover))
                                .child(
                                    Icon::new(IconName::Folder)
                                        .with_size(Size::XSmall)
                                        .flex_shrink_0()
                                        .text_color(if exists {
                                            p.text_muted
                                        } else {
                                            p.text_muted.opacity(0.55)
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(13.0))
                                        .text_color(if exists {
                                            p.text_primary
                                        } else {
                                            p.text_muted
                                        })
                                        .when(!exists, |s| s.line_through())
                                        .child(name),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(11.5))
                                        .text_color(p.text_muted)
                                        .when(!exists, |s| s.opacity(0.65))
                                        .truncate()
                                        .child(path_str),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("recent-delete-{i}")))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .flex_shrink_0()
                                        .w(px(20.0))
                                        .h(px(20.0))
                                        .rounded(px(3.0))
                                        .cursor_pointer()
                                        .text_color(p.text_muted)
                                        .opacity(0.0)
                                        .group_hover(recent_group, |s| s.opacity(1.0))
                                        .hover(move |s| {
                                            s.bg(p.control_hover).text_color(p.text_primary)
                                        })
                                        .tooltip(text_tooltip("Remove from recent"))
                                        .child("×")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.remove_recent_workspace(&remove_path, cx);
                                        })),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_workspace_path(&open_path, cx);
                                }))
                        })),
                )
            })
        })
}

pub(super) fn render_no_items_state(
    browse_mode: bool,
    loc: crate::i18n::Locale,
    cx: &mut Context<TaggyApp>,
) -> impl IntoElement {
    div()
        .flex()
        .flex_1()
        .items_center()
        .justify_center()
        .child(if browse_mode {
            empty_state(
                IconName::FolderOpen,
                t(loc, "Empty folder", "空文件夹"),
                None,
            )
        } else {
            empty_state(
                IconName::Search,
                t(loc, "No matching files", "无匹配文件"),
                None,
            )
            .action(
                "btn-clear-filters",
                t(loc, "Clear filters", "清除筛选"),
                cx.listener(|this, _, window, cx| {
                    this.clear_all_filters(window, cx);
                }),
            )
        })
}
