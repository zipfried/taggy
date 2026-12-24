use gpui_kit::component::input::Input;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, IconName, Sizable, Size};
use gpui_kit::{
    Context, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use taggy_core::SortOrder;

use crate::app_config::ThemePreference;
use crate::model::{FlashSeverity, ViewMode};
use crate::state::TaggyApp;
use crate::theme::{GRID_CELL_MAX_W, GRID_CELL_MIN_W, GRID_ZOOM_STEP, STATUSBAR_H, palette};
use crate::views::components::{text_tooltip, text_tooltip_with_kbd};

const FIT_CONTAIN_ICON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2"/><rect x="7" y="7" width="10" height="10" rx="1" fill="currentColor" fill-opacity="0.25"/></svg>"#;
const FILL_COVER_ICON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2" fill="currentColor" fill-opacity="0.25"/><path d="M8 4v16M16 4v16" stroke-dasharray="2 2"/></svg>"#;
const SETTINGS_ICON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9c.26.604.852.997 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"/></svg>"#;

#[cfg(target_os = "macos")]
const MOD: &str = "⌘";
#[cfg(not(target_os = "macos"))]
const MOD: &str = "Ctrl+";

pub fn render_statusbar(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    let p = palette(cx);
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
    let cell_w = app
        .grid_cell_w
        .clamp(GRID_CELL_MIN_W, GRID_CELL_MAX_W);
    let can_zoom_out = cell_w > GRID_CELL_MIN_W + 0.5;
    let can_zoom_in = cell_w < GRID_CELL_MAX_W - 0.5;
    let zoom_frac = ((cell_w - GRID_CELL_MIN_W) / (GRID_CELL_MAX_W - GRID_CELL_MIN_W)).clamp(0.0, 1.0);
    let settings_open = app.settings_open;

    let count_label = if truncated {
        format!("{}+ items", format_count(item_count))
    } else if !app.is_browse_mode(cx) && total_matched > item_count {
        format!(
            "{} / {} items",
            format_count(item_count),
            format_count(total_matched)
        )
    } else if item_count == 1 {
        "1 item".to_string()
    } else {
        format!("{} items", format_count(item_count))
    };

    let sort_label = match sort_order {
        SortOrder::NameAsc => "A-Z",
        SortOrder::NameDesc => "Z-A",
        SortOrder::SizeDesc => "Size",
        SortOrder::ModifiedDesc => "Date",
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
                    .child(format!("{selected_count} selected")),
            )
        })
        .when(is_busy, |el| {
            let label = if scanning {
                "Scanning…"
            } else {
                "Indexing…"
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
                    .cursor_pointer()
                    .text_color(p.accent)
                    .hover(move |s| s.bg(p.control_hover))
                    .tooltip(text_tooltip_with_kbd(
                        "Rescan & reconcile workspace",
                        reconcile_kbd,
                    ))
                    .child(
                        Spinner::new()
                            .icon(IconName::LoaderCircle)
                            .with_size(Size::Size(px(11.0)))
                            .color(p.accent),
                    )
                    .child(label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reconcile_now(cx);
                    })),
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
                            .id("btn-sort-order")
                            .flex()
                            .items_center()
                            .px(px(6.0))
                            .h(px(20.0))
                            .rounded(px(3.0))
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
                            .child(
                                div()
                                    .id("grid-zoom-track")
                                    .relative()
                                    .w(px(56.0))
                                    .h(px(4.0))
                                    .rounded_full()
                                    .bg(p.border_control)
                                    .child(
                                        div()
                                            .absolute()
                                            .left_0()
                                            .top_0()
                                            .bottom_0()
                                            .w(px(56.0 * zoom_frac))
                                            .rounded_full()
                                            .bg(p.accent),
                                    ),
                            )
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
                .tooltip(text_tooltip("Settings"))
                .child(Icon::default().data(SETTINGS_ICON_SVG).with_size(Size::XSmall))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_settings(window, cx);
                })),
        )
}

/// Floating bottom-center toast anchored inside the main canvas above the statusbar.
/// Renders an `Undo` action strictly when `flash.can_undo` is true.
pub fn render_toast(
    app: &TaggyApp,
    cx: &mut Context<TaggyApp>,
) -> Option<gpui_kit::AnyElement> {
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
/// Manages Theme (System / Dark / Light), Audio auto-audition, and workspace
/// `.taggy/config.toml` (`ignore_patterns` and `eager_hash_max_bytes`).
pub fn render_settings_popover(
    app: &TaggyApp,
    cx: &mut Context<TaggyApp>,
) -> Option<gpui_kit::AnyElement> {
    if !app.settings_open {
        return None;
    }
    let p = palette(cx);
    let theme_pref = app.theme_pref;
    let auto_audition = app.preview.auto_audition;
    let has_ws = app.workspace.is_some();
    let hash_mb = app.eager_hash_mb;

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
                                    .child("Theme"),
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
                                            (ThemePreference::System, "System"),
                                            (ThemePreference::Dark, "Dark"),
                                            (ThemePreference::Light, "Light"),
                                        ]
                                        .into_iter()
                                        .map(|(pref, label)| {
                                            let active = theme_pref == pref;
                                            div()
                                                .id(SharedString::from(format!("theme-{label}")))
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
                                                    s.bg(p.control_hover).text_color(p.text_primary)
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
                                        }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-auto-audition")
                            .flex()
                            .items_center()
                            .justify_between()
                            .h(px(26.0))
                            .px_2()
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .bg(p.control)
                            .border_1()
                            .border_color(p.border_hairline)
                            .text_size(px(12.0))
                            .text_color(p.text_primary)
                            .hover(move |s| s.bg(p.control_hover))
                            .child("Auto-play audio")
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(if auto_audition {
                                        p.accent
                                    } else {
                                        p.text_muted
                                    })
                                    .child(if auto_audition { "On" } else { "Off" }),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_auto_audition(cx);
                            })),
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
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(p.text_muted)
                                        .child("Ignore patterns"),
                                )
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
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(p.text_muted)
                                        .child("Eager hash limit"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .children(
                                            [(16_u64, "16M"), (64, "64M"), (256, "256M"), (1024, "1G")]
                                                .into_iter()
                                                .map(|(mb, label)| {
                                                    let active = hash_mb == mb;
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "hash-limit-{mb}"
                                                        )))
                                                        .flex_1()
                                                        .h(px(22.0))
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .rounded(px(3.0))
                                                        .cursor_pointer()
                                                        .text_size(px(11.0))
                                                        .bg(if active {
                                                            p.accent_subtle
                                                        } else {
                                                            p.control
                                                        })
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
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.eager_hash_mb = mb;
                                                                cx.notify();
                                                            },
                                                        ))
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
                    }),
            )
            .into_any_element(),
    )
}

fn format_count(n: usize) -> String {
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
