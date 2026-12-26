mod multi;
mod single;

use gpui_kit::component::{Icon, Sizable, Size};
use gpui_kit::{
    ClickEvent, Context, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};

use crate::state::{ResizeSide, TaggyApp};
use crate::theme::{ThemePalette, palette};
use crate::views::components::text_tooltip;
pub fn render_preview_drawer(
    app: &mut TaggyApp,
    is_overlay: bool,
    cx: &mut Context<TaggyApp>,
) -> impl IntoElement {
    let p = palette(cx);
    let drawer_width = app.preview_width;
    let is_resizing = app
        .active_resize
        .is_some_and(|r| r.side == ResizeSide::Preview);

    let drawer = div()
        .id("preview-drawer")
        .when(is_overlay, |s| {
            s.occlude()
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .shadow_lg()
        })
        .when(!is_overlay, |s| s.relative())
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w(drawer_width)
        .h_full()
        .bg(p.chrome)
        .border_l_1()
        .border_color(p.border_hairline)
        .overflow_hidden()
        .child(
            div()
                .id("preview-resize-handle")
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(px(4.0))
                .cursor_col_resize()
                .when(is_resizing, |s| s.bg(p.accent))
                .hover(move |s| s.bg(p.accent))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.start_resize(ResizeSide::Preview, ev.position.x.into());
                        cx.notify();
                    }),
                ),
        );

    // Multi-select inspector
    if app.selected_keys.len() > 1 {
        return multi::render_multi_select_inspector(drawer, app, p, cx);
    }

    single::render_single_inspector(drawer, app, p, cx)
}
pub(super) fn header_icon_btn(
    id: &'static str,
    icon: Icon,
    tip: &'static str,
    p: ThemePalette,
    on_click: impl Fn(&ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .w(px(22.0))
        .h(px(22.0))
        .rounded(px(4.0))
        .cursor_pointer()
        .text_color(p.text_muted)
        .hover(move |s| s.bg(p.control_hover).text_color(p.text_primary))
        .tooltip(text_tooltip(tip))
        .child(icon.with_size(Size::XSmall))
        .on_click(on_click)
}
