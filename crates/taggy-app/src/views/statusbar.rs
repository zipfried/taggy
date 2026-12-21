use gpui_kit::{
    Context, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled,
    div, prelude::FluentBuilder, px,
};
use taggy_core::{EntryStatus, Term};

use crate::model::FlashSeverity;
use crate::state::TaggyApp;
use crate::theme::{
    BG_ELEVATED, BG_SURFACE, BORDER, DANGER, STATUSBAR_H, TEXT_MUTED, TEXT_SECONDARY, WARNING, c,
};
use crate::views::components::text_tooltip;

pub fn render_statusbar(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    let item_count = app.items.len();
    let truncated = app.query_truncated;
    let selected_count = app.selected_keys.len();
    let missing_count = app.missing_count;
    let scanning = app.scanning;
    let probing = app.probing_media;
    let flash = app.status_flash.clone();
    let count_label = if truncated {
        format!("{}+ items (truncated)", format_count(item_count))
    } else {
        format!("{} items", format_count(item_count))
    };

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
        .child(
            div()
                .flex_shrink_0()
                .when(truncated, |el| el.text_color(c(WARNING)))
                .child(count_label),
        )
        .when(scanning, |el| el.child(div().flex_shrink_0().child("scanning…")))
        .when(probing, |el| el.child(div().flex_shrink_0().child("indexing…")))
        .when(missing_count > 0, |el| {
            el.child(
                div()
                    .id("status-missing")
                    .flex_shrink_0()
                    .px_1()
                    .rounded(px(2.0))
                    .cursor_pointer()
                    .text_color(c(WARNING))
                    .hover(|s| s.bg(c(BG_ELEVATED)).underline())
                    .tooltip(text_tooltip("Filter missing entries"))
                    .child(format!("{missing_count} missing"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_special_term(Term::Status(EntryStatus::Missing), cx);
                    })),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .when_some(flash, |el, flash| {
                    let color = match flash.severity {
                        FlashSeverity::Info => TEXT_SECONDARY,
                        FlashSeverity::Warn => WARNING,
                        FlashSeverity::Error => DANGER,
                    };
                    el.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(c(color))
                            .child(flash.message),
                    )
                }),
        )
        .when(selected_count > 0, |el| {
            el.child(
                div()
                    .flex_shrink_0()
                    .child(format!("{selected_count} selected")),
            )
        })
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
