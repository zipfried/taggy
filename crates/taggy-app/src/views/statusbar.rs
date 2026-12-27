use gpui_kit::component::input::Input;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    Context, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, canvas, div, prelude::FluentBuilder, px,
};
use taggy_core::SortOrder;

use crate::app_config::{MAX_RECENT_TAGS_LIMIT, MIN_RECENT_TAGS_LIMIT, ThemePreference};
use crate::i18n::{
    LanguagePreference, Locale, items_count_label, scanning_label, selected_count_label, t,
};
use crate::model::{FlashSeverity, ViewMode, format_bytes};
use crate::state::TaggyApp;
use crate::theme::{GRID_CELL_MAX_W, GRID_CELL_MIN_W, GRID_ZOOM_STEP, STATUSBAR_H, palette};
use crate::views::components::{text_tooltip, text_tooltip_with_kbd};
use crate::views::icons::{FILL_COVER_ICON_SVG, FIT_CONTAIN_ICON_SVG, SETTINGS_ICON_SVG};

const ZOOM_TRACK_W: f32 = 56.0;

#[cfg(target_os = "macos")]
const MOD: &str = "⌘";
#[cfg(not(target_os = "macos"))]
const MOD: &str = "Ctrl+";

pub fn render_statusbar(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    let p = palette(cx);
    let loc = app.locale();
    let item_count = app.items.len();
    let total_matched = app.query_total_matched;
    let truncated = app.query_truncated;
    let selected_count = app.selected_keys.len();
    let scanning = app.scanning;
    let probing = app.probing_media;
    let is_busy = scanning || probing;
    let is_grid = app.view_mode == ViewMode::Grid;
    let sort_order = app.sort_order;
    let grid_cover = app.grid_cover;
    let cell_w = app.grid_cell_w.clamp(GRID_CELL_MIN_W, GRID_CELL_MAX_W);
    let can_zoom_out = cell_w > GRID_CELL_MIN_W + 0.5;
    let can_zoom_in = cell_w < GRID_CELL_MAX_W - 0.5;
    let zoom_frac =
        ((cell_w - GRID_CELL_MIN_W) / (GRID_CELL_MAX_W - GRID_CELL_MIN_W)).clamp(0.0, 1.0);
    let settings_open = app.settings_open;

    let count_label = items_count_label(
        loc,
        item_count,
        total_matched,
        truncated,
        !app.is_browse_mode(cx),
        format_count,
    );

    let name_active = matches!(sort_order, SortOrder::NameAsc | SortOrder::NameDesc);
    let size_active = matches!(sort_order, SortOrder::SizeAsc | SortOrder::SizeDesc);
    let date_active = matches!(sort_order, SortOrder::ModifiedAsc | SortOrder::ModifiedDesc);
    let name_ind = match sort_order {
        SortOrder::NameAsc => " ↑",
        SortOrder::NameDesc => " ↓",
        _ => "",
    };
    let size_ind = match sort_order {
        SortOrder::SizeAsc => " ↑",
        SortOrder::SizeDesc => " ↓",
        _ => "",
    };
    let date_ind = match sort_order {
        SortOrder::ModifiedAsc => " ↑",
        SortOrder::ModifiedDesc => " ↓",
        _ => "",
    };

    let zoom_out_kbd = format!("{MOD}-");
    let zoom_in_kbd = format!("{MOD}=");
    let reconcile_kbd = format!("{MOD}R");

    div()
        .id("statusbar")
        .flex()
        .flex_shrink_0()
        .items_center()
        .h(px(STATUSBAR_H))
        .w_full()
        .px_2()
        .gap_3()
        .bg(p.chrome)
        .border_t_1()
        .border_color(p.border_hairline)
        .text_size(px(11.5))
        .text_color(p.text_muted)
        // Left: count, selected, busy spinner
        .child(
            div()
                .flex_shrink_0()
                .when(truncated, |el| el.text_color(p.warning))
                .child(count_label),
        )
        .when(selected_count > 0, |el| {
            el.child(
                div()
                    .flex_shrink_0()
                    .text_color(p.text_secondary)
                    .child(selected_count_label(loc, selected_count)),
            )
        })
        .when(is_busy, |el| {
            let label = if scanning {
                let count = app.scan_progress.load(std::sync::atomic::Ordering::Relaxed);
                scanning_label(loc, count, format_count)
            } else {
                t(loc, "Indexing…", "索引中…").to_string()
            };
            el.child(
                div()
                    .id("status-busy")
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .rounded(px(3.0))
                    .text_color(p.accent)
                    .when(scanning, |s| {
                        s.tooltip(text_tooltip(t(
                            loc,
                            "Workspace scan in progress…",
                            "正在扫描工作区…",
                        )))
                    })
                    .when(!scanning, |s| {
                        s.cursor_pointer()
                            .hover(move |h| h.bg(p.control_hover))
                            .tooltip(text_tooltip_with_kbd(
                                t(loc, "Rescan & reconcile workspace", "重新扫描并校准工作区"),
                                reconcile_kbd,
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reconcile_now(cx);
                            }))
                    })
                    .child(
                        Spinner::new()
                            .icon(IconName::LoaderCircle)
                            .with_size(Size::Size(px(11.0)))
                            .color(p.accent),
                    )
                    .child(label),
            )
        })
        .child(div().flex_1())
        // Right: Grid controls (when in Grid mode) + Settings gear
        .when(is_grid, |el| {
            el.child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("sort-strip")
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .children(
                                [
                                    (
                                        "btn-sort-name",
                                        t(loc, "Name", "名称"),
                                        name_active,
                                        name_ind,
                                        0u8,
                                    ),
                                    (
                                        "btn-sort-size",
                                        t(loc, "Size", "大小"),
                                        size_active,
                                        size_ind,
                                        1u8,
                                    ),
                                    (
                                        "btn-sort-date",
                                        t(loc, "Date", "日期"),
                                        date_active,
                                        date_ind,
                                        2u8,
                                    ),
                                ]
                                .into_iter()
                                .map(
                                    |(id, label, active, ind, kind)| {
                                        div()
                                            .id(id)
                                            .flex()
                                            .items_center()
                                            .px(px(5.0))
                                            .h(px(20.0))
                                            .rounded(px(3.0))
                                            .cursor_pointer()
                                            .text_size(px(11.5))
                                            .text_color(if active {
                                                p.text_primary
                                            } else {
                                                p.text_muted
                                            })
                                            .hover(move |s| {
                                                s.bg(p.control_hover).text_color(p.text_primary)
                                            })
                                            .child(format!("{label}{ind}"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let next = match kind {
                                                    0 => match this.sort_order {
                                                        SortOrder::NameAsc => SortOrder::NameDesc,
                                                        _ => SortOrder::NameAsc,
                                                    },
                                                    1 => match this.sort_order {
                                                        SortOrder::SizeDesc => SortOrder::SizeAsc,
                                                        _ => SortOrder::SizeDesc,
                                                    },
                                                    _ => match this.sort_order {
                                                        SortOrder::ModifiedDesc => {
                                                            SortOrder::ModifiedAsc
                                                        }
                                                        _ => SortOrder::ModifiedDesc,
                                                    },
                                                };
                                                this.set_sort_order(next, cx);
                                            }))
                                    },
                                ),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-grid-fit")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(20.0))
                            .h(px(20.0))
                            .rounded(px(3.0))
                            .cursor_pointer()
                            .text_color(if grid_cover {
                                p.accent
                            } else {
                                p.text_secondary
                            })
                            .hover(move |s| s.bg(p.control_hover).text_color(p.text_primary))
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
                                    .with_size(Size::Size(px(12.0))),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_grid_fit(cx);
                            })),
                    )
                    // Compact thumbnail zoom control (− [bar] +)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .id("btn-grid-zoom-out")
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(18.0))
                                    .h(px(18.0))
                                    .rounded(px(3.0))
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
                            .child({
                                let track_bounds = app.zoom_track_bounds.clone();
                                div()
                                    .id("grid-zoom-track")
                                    .group("zoom-track")
                                    .relative()
                                    .flex()
                                    .items_center()
                                    .w(px(ZOOM_TRACK_W))
                                    .h(px(16.0))
                                    .cursor_pointer()
                                    .tooltip(text_tooltip(format!(
                                        "Thumbnail size: {}px",
                                        cell_w.round() as u32
                                    )))
                                    .child(
                                        canvas(
                                            move |bounds, _, _| {
                                                track_bounds.set(Some((
                                                    bounds.origin.x.into(),
                                                    bounds.size.width.into(),
                                                )));
                                            },
                                            |_, _, _, _| {},
                                        )
                                        .absolute()
                                        .inset_0(),
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, ev: &MouseDownEvent, _window, cx| {
                                            cx.stop_propagation();
                                            if ev.click_count >= 2 {
                                                this.reset_grid_zoom(cx);
                                            } else if let Some((track_left, track_w)) =
                                                this.zoom_track_bounds.get()
                                            {
                                                this.start_zoom_drag(
                                                    ev.position.x.into(),
                                                    track_left,
                                                    track_w,
                                                    cx,
                                                );
                                            }
                                        }),
                                    )
                                    .child(
                                        div()
                                            .relative()
                                            .w(px(ZOOM_TRACK_W))
                                            .h(px(4.0))
                                            .rounded_full()
                                            .bg(p.border_control)
                                            .child(
                                                div()
                                                    .absolute()
                                                    .left_0()
                                                    .top_0()
                                                    .bottom_0()
                                                    .w(px(ZOOM_TRACK_W * zoom_frac))
                                                    .rounded_full()
                                                    .bg(p.accent),
                                            )
                                            .child(
                                                div()
                                                    .absolute()
                                                    .left(px(ZOOM_TRACK_W * zoom_frac - 4.0))
                                                    .top(px(-2.0))
                                                    .w(px(8.0))
                                                    .h(px(8.0))
                                                    .rounded_full()
                                                    .bg(p.accent)
                                                    .opacity(if app.zoom_dragging {
                                                        1.0
                                                    } else {
                                                        0.0
                                                    })
                                                    .group_hover("zoom-track", |s| s.opacity(1.0)),
                                            ),
                                    )
                            })
                            .child(
                                div()
                                    .id("btn-grid-zoom-in")
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(18.0))
                                    .h(px(18.0))
                                    .rounded(px(3.0))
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
                    ),
            )
        })
        // Settings button (far right)
        .child(
            div()
                .id("btn-settings")
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .w(px(20.0))
                .h(px(20.0))
                .rounded(px(3.0))
                .cursor_pointer()
                .bg(if settings_open { p.control } else { p.chrome })
                .text_color(if settings_open {
                    p.accent
                } else {
                    p.text_muted
                })
                .hover(move |s| s.bg(p.control_hover).text_color(p.text_primary))
                .tooltip(text_tooltip(t(loc, "Settings", "设置")))
                .child(
                    Icon::default()
                        .data(SETTINGS_ICON_SVG)
                        .with_size(Size::XSmall),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_settings(window, cx);
                })),
        )
}

/// Floating bottom-center toast anchored inside the main canvas above the statusbar.
/// Renders an `Undo` action strictly when `flash.can_undo` is true.
pub fn render_toast(app: &TaggyApp, cx: &mut Context<TaggyApp>) -> Option<gpui_kit::AnyElement> {
    let flash = app.status_flash.clone()?;
    let p = palette(cx);
    let (dot_color, border_color) = match flash.severity {
        FlashSeverity::Info => (p.accent, p.border_control),
        FlashSeverity::Warn => (p.warning, p.warning),
        FlashSeverity::Error => (p.danger, p.danger),
    };

    Some(
        div()
            .id("toast-anchor")
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(12.0))
            .flex()
            .justify_center()
            .child(
                div()
                    .id("toast-card")
                    .occlude()
                    .flex()
                    .items_center()
                    .gap_2()
                    .max_w(px(460.0))
                    .px_3()
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(p.overlay)
                    .border_1()
                    .border_color(border_color)
                    .shadow_lg()
                    .text_size(px(12.5))
                    .text_color(p.text_primary)
                    .child(
                        div()
                            .w(px(6.0))
                            .h(px(6.0))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(dot_color),
                    )
                    .child(div().min_w_0().truncate().child(flash.message))
                    .when(flash.can_undo, |el| {
                        el.child(
                            div()
                                .id("toast-undo")
                                .flex_shrink_0()
                                .px_2()
                                .h(px(20.0))
                                .flex()
                                .items_center()
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .bg(p.accent_subtle)
                                .text_size(px(11.5))
                                .text_color(p.accent)
                                .hover(move |s| s.opacity(0.85))
                                .child("Undo")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.undo_action(cx);
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("toast-dismiss")
                            .flex_shrink_0()
                            .px(px(2.0))
                            .cursor_pointer()
                            .text_color(p.text_muted)
                            .hover(move |s| s.text_color(p.text_primary))
                            .child("×")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.clear_flash(cx);
                            })),
                    ),
            )
            .into_any_element(),
    )
}

/// Expanded Settings popover anchored above the bottom-right Settings button.
/// Manages global preferences (Theme, Language, recent tags history limit) and
/// workspace `.taggy/config.toml` (`ignore_patterns` and `eager_hash_max_bytes`).
pub fn render_settings_popover(
    app: &TaggyApp,
    cx: &mut Context<TaggyApp>,
) -> Option<gpui_kit::AnyElement> {
    if !app.settings_open {
        return None;
    }
    let p = palette(cx);
    let loc = app.locale();
    let theme_pref = app.theme_pref;
    let lang_pref = app.lang_pref;
    let recent_tags_limit_error = app.recent_tags_limit_error;
    let has_ws = app.workspace.is_some();
    let hash_mb = app.eager_hash_mb;
    let hash_options = eager_hash_options(hash_mb);
    let cache_usage = app.thumb_cache_usage;
    let clearing_cache = app.clearing_thumbs_cache;
    let tools_expanded = app.settings_tools_expanded;
    let external_tools = app.external_tools.as_ref();

    Some(
        div()
            .id("settings-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.close_settings(window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, window, cx| {
                    this.close_settings(window, cx);
                }),
            )
            .child(
                div()
                    .id("settings-popover")
                    .occlude()
                    .absolute()
                    .right(px(8.0))
                    .bottom(px(STATUSBAR_H + 6.0))
                    .w(px(280.0))
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .rounded(px(6.0))
                    .bg(p.overlay)
                    .border_1()
                    .border_color(p.border_control)
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_mouse_down(MouseButton::Right, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(p.text_muted)
                                    .child(t(loc, "Theme", "主题")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .p(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(p.canvas)
                                    .border_1()
                                    .border_color(p.border_hairline)
                                    .children(
                                        [
                                            (ThemePreference::System, t(loc, "System", "跟随系统")),
                                            (ThemePreference::Dark, t(loc, "Dark", "深色")),
                                            (ThemePreference::Light, t(loc, "Light", "浅色")),
                                        ]
                                        .into_iter()
                                        .map(
                                            |(pref, label)| {
                                                let active = theme_pref == pref;
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "theme-{label}"
                                                    )))
                                                    .flex_1()
                                                    .h(px(22.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .rounded(px(3.0))
                                                    .cursor_pointer()
                                                    .text_size(px(11.5))
                                                    .bg(if active { p.control } else { p.canvas })
                                                    .text_color(if active {
                                                        p.text_primary
                                                    } else {
                                                        p.text_muted
                                                    })
                                                    .hover(move |s| {
                                                        s.bg(p.control_hover)
                                                            .text_color(p.text_primary)
                                                    })
                                                    .child(label)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.set_theme_preference(
                                                                pref,
                                                                Some(window),
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                            },
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(p.text_muted)
                                    .child(t(loc, "Language", "语言")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .p(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(p.canvas)
                                    .border_1()
                                    .border_color(p.border_hairline)
                                    .children(
                                        [
                                            (LanguagePreference::System, t(loc, "System", "系统")),
                                            (LanguagePreference::En, "EN"),
                                            (LanguagePreference::ZhCn, "中文"),
                                        ]
                                        .into_iter()
                                        .map(
                                            |(pref, label)| {
                                                let active = lang_pref == pref;
                                                div()
                                                    .id(SharedString::from(format!("lang-{label}")))
                                                    .flex_1()
                                                    .h(px(22.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .rounded(px(3.0))
                                                    .cursor_pointer()
                                                    .text_size(px(11.5))
                                                    .bg(if active { p.control } else { p.canvas })
                                                    .text_color(if active {
                                                        p.text_primary
                                                    } else {
                                                        p.text_muted
                                                    })
                                                    .hover(move |s| {
                                                        s.bg(p.control_hover)
                                                            .text_color(p.text_primary)
                                                    })
                                                    .child(label)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.set_language_preference(
                                                                pref, window, cx,
                                                            );
                                                        },
                                                    ))
                                            },
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(p.text_muted)
                                            .child(t(
                                                loc,
                                                "Recent tags history",
                                                "最近标签保存数量",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(if recent_tags_limit_error {
                                                p.danger
                                            } else {
                                                p.text_muted
                                            })
                                            .child(if recent_tags_limit_error {
                                                match loc {
                                                    Locale::En => format!(
                                                        "Enter {MIN_RECENT_TAGS_LIMIT}–{MAX_RECENT_TAGS_LIMIT}"
                                                    ),
                                                    Locale::ZhCn => format!(
                                                        "请输入 {MIN_RECENT_TAGS_LIMIT}–{MAX_RECENT_TAGS_LIMIT}"
                                                    ),
                                                }
                                            } else {
                                                format!(
                                                    "{MIN_RECENT_TAGS_LIMIT}–{MAX_RECENT_TAGS_LIMIT}"
                                                )
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(68.0))
                                    .flex_shrink_0()
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(p.canvas)
                                    .border_1()
                                    .border_color(if recent_tags_limit_error {
                                        p.danger
                                    } else {
                                        p.border_hairline
                                    })
                                    .child(
                                        Input::new(&app.recent_tags_limit_input)
                                            .appearance(false)
                                            .small()
                                            .text_size(px(11.5)),
                                    ),
                            ),
                    )
                    .when(has_ws, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .pt_2()
                                .border_t_1()
                                .border_color(p.border_hairline)
                                .child(div().text_size(px(11.5)).text_color(p.text_muted).child(t(
                                    loc,
                                    "Ignore patterns",
                                    "忽略规则",
                                )))
                                .child(
                                    div()
                                        .px_2()
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .bg(p.canvas)
                                        .border_1()
                                        .border_color(p.border_hairline)
                                        .child(
                                            Input::new(&app.ignore_patterns_input)
                                                .appearance(false)
                                                .small()
                                                .text_size(px(11.5)),
                                        ),
                                )
                                .child(div().text_size(px(11.5)).text_color(p.text_muted).child(t(
                                    loc,
                                    "Eager hash limit",
                                    "预计算哈希上限",
                                )))
                                .child(div().flex().items_center().gap_1().children(
                                    hash_options.into_iter().map(|(mb, label)| {
                                        let active = hash_mb == mb;
                                        div()
                                            .id(SharedString::from(format!("hash-limit-{mb}")))
                                            .flex_1()
                                            .h(px(22.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(3.0))
                                            .cursor_pointer()
                                            .text_size(px(11.0))
                                            .bg(if active { p.accent_subtle } else { p.control })
                                            .border_1()
                                            .border_color(if active {
                                                p.accent
                                            } else {
                                                p.border_hairline
                                            })
                                            .text_color(if active {
                                                p.accent
                                            } else {
                                                p.text_secondary
                                            })
                                            .child(label)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.eager_hash_mb = mb;
                                                cx.notify();
                                            }))
                                    }),
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .pt_1()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .min_w_0()
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_size(px(11.5))
                                                        .text_color(p.text_muted)
                                                        .child(t(
                                                            loc,
                                                            "Thumbnail cache",
                                                            "缩略图缓存",
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(px(11.0))
                                                        .text_color(p.text_secondary)
                                                        .child(format_thumb_cache_label(
                                                            loc,
                                                            cache_usage,
                                                        )),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .id("btn-clear-thumbs-cache")
                                                .flex_shrink_0()
                                                .px_2()
                                                .h(px(20.0))
                                                .flex()
                                                .items_center()
                                                .rounded(px(3.0))
                                                .text_size(px(11.0))
                                                .border_1()
                                                .border_color(p.border_hairline)
                                                .bg(p.control)
                                                .text_color(if clearing_cache {
                                                    p.text_muted
                                                } else {
                                                    p.text_secondary
                                                })
                                                .when(!clearing_cache, |s| {
                                                    s.cursor_pointer()
                                                        .hover(move |h| {
                                                            h.bg(p.control_hover)
                                                                .text_color(p.text_primary)
                                                        })
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.clear_thumbs_cache_action(cx);
                                                        }))
                                                })
                                                .child(if clearing_cache {
                                                    t(loc, "Clearing…", "清理中…")
                                                } else {
                                                    t(loc, "Clear", "清理")
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("btn-save-ws-config")
                                        .h(px(24.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(4.0))
                                        .cursor_pointer()
                                        .bg(p.accent_subtle)
                                        .border_1()
                                        .border_color(p.accent)
                                        .text_size(px(11.5))
                                        .text_color(p.accent)
                                        .hover(move |s| s.opacity(0.88))
                                        .child("Save .taggy/config.toml")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.save_workspace_config(cx);
                                        })),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .pt_2()
                            .border_t_1()
                            .border_color(p.border_hairline)
                            .child(
                                div()
                                    .id("btn-toggle-media-tools")
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .h(px(20.0))
                                    .px_1()
                                    .rounded(px(3.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(p.control_hover))
                                    .tooltip(text_tooltip(format_tools_tooltip(external_tools)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_settings_tools(cx);
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(p.text_muted)
                                            .child(t(loc, "Media tools", "媒体工具")),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .text_size(px(11.0))
                                            .text_color(p.text_secondary)
                                            .child(match external_tools {
                                                Some(s) => format!(
                                                    "{}/{}",
                                                    s.available_count(),
                                                    s.total_count()
                                                ),
                                                None => "…".to_string(),
                                            })
                                            .child(if tools_expanded { "▾" } else { "›" }),
                                    ),
                            )
                            .when(tools_expanded, |el| {
                                el.when_some(external_tools, |el, status| {
                                    el.child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .px_1()
                                            .pt(px(2.0))
                                            .children(status.tools.iter().map(|tool| {
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "media-tool-{}",
                                                        tool.name
                                                    )))
                                                    .flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .h(px(18.0))
                                                    .tooltip(text_tooltip(tool.role))
                                                    .child(
                                                        div()
                                                            .w(px(6.0))
                                                            .h(px(6.0))
                                                            .rounded_full()
                                                            .flex_shrink_0()
                                                            .bg(if tool.available {
                                                                gpui_kit::rgb(0x4caf50).into()
                                                            } else {
                                                                p.border_control
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .text_color(if tool.available {
                                                                p.text_primary
                                                            } else {
                                                                p.text_muted
                                                            })
                                                            .child(tool.name),
                                                    )
                                            })),
                                    )
                                })
                            }),
                    ),
            )
            .into_any_element(),
    )
}

/// Returns the eager hash limit presets in ascending order, preserving any custom
/// non-preset value configured in `.taggy/config.toml`.
pub(crate) fn eager_hash_options(current_mb: u64) -> Vec<(u64, String)> {
    const PRESETS: &[(u64, &str)] = &[(16, "16M"), (64, "64M"), (256, "256M"), (1024, "1G")];
    let mut out: Vec<(u64, String)> = PRESETS.iter().map(|&(m, l)| (m, l.to_string())).collect();
    if current_mb > 0 && !PRESETS.iter().any(|&(m, _)| m == current_mb) {
        let label = if current_mb >= 1024 && current_mb.is_multiple_of(1024) {
            format!("{}G", current_mb / 1024)
        } else {
            format!("{current_mb}M")
        };
        out.push((current_mb, label));
        out.sort_by_key(|(m, _)| *m);
    }
    out
}

fn format_thumb_cache_label(loc: Locale, usage: Option<crate::preview::ThumbCacheUsage>) -> String {
    match usage {
        None => "…".to_string(),
        Some(u) if u.file_count == 0 => t(loc, "Empty", "空").to_string(),
        Some(u) => {
            let files = match loc {
                Locale::En => {
                    if u.file_count == 1 {
                        "1 file".to_string()
                    } else {
                        format!("{} files", format_count(u.file_count))
                    }
                }
                Locale::ZhCn => format!("{} 个文件", format_count(u.file_count)),
            };
            format!("{files} · {}", format_bytes(u.total_bytes))
        }
    }
}

fn format_tools_tooltip(status: Option<&crate::preview::ExternalToolsStatus>) -> String {
    let Some(s) = status else {
        return "Scanning external media tools…".to_string();
    };
    let found: Vec<&str> = s
        .tools
        .iter()
        .filter(|t| t.available)
        .map(|t| t.name)
        .collect();
    let missing: Vec<&str> = s
        .tools
        .iter()
        .filter(|t| !t.available)
        .map(|t| t.name)
        .collect();
    match (found.is_empty(), missing.is_empty()) {
        (true, _) => format!("Missing: {}", missing.join(", ")),
        (_, true) => format!("All detected: {}", found.join(", ")),
        (false, false) => format!(
            "Detected: {} | Missing: {}",
            found.join(", "),
            missing.join(", ")
        ),
    }
}

pub(crate) fn format_count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}
