use gpui_kit::{
    Context, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled,
    div, prelude::FluentBuilder, px,
};
use taggy_core::{EntryStatus, Term};

use crate::state::TaggyApp;
use crate::theme::{BG_SURFACE, BORDER, STATUSBAR_H, TEXT_MUTED, WARNING, c};

pub fn render_statusbar(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    let item_count = app.items.len();
    let selected_count = app.selected_keys.len();
    let missing_count = app.missing_count;
    let scanning = app.scanning;
    let probing = app.probing_media;
    let flash = app.status_flash.clone();

    div()
        .id("statusbar")
        .flex()
        .items_center()
        .h(px(STATUSBAR_H))
        .w_full()
        .px_2()
        .gap_3()
        .bg(c(BG_SURFACE))
        .border_t_1()
        .border_color(c(BORDER))
        .text_xs()
        .text_color(c(TEXT_MUTED))
        .child(format!("{item_count} items"))
        .when(scanning, |el| el.child("scanning…"))
        .when(probing, |el| el.child("indexing…"))
        .when(missing_count > 0, |el| {
            el.child(
                div()
                    .id("status-missing")
                    .cursor_pointer()
                    .text_color(c(WARNING))
                    .child(format!("{missing_count} missing"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_special_term(Term::Status(EntryStatus::Missing), cx);
                    })),
            )
        })
        .when_some(flash, |el, msg| el.child(msg))
        .child(div().flex_1())
        .when(selected_count > 0, |el| {
            el.child(format!("{selected_count} selected"))
        })
}
