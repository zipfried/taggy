mod actions;
mod app_config;
mod theme;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::label::Label;
use gpui_kit::prelude::*;

struct Taggy;

impl Render for Taggy {
    fn render(&mut self, _: &mut gpui_kit::Window, _: &mut Context<Self>) -> impl IntoElement {
        let _ = (theme::BG_BASE, actions::CONTEXT, app_config::RecentWorkspaces::default());
        gpui_kit::div()
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(Label::new("Taggy"))
            .child(Button::new("hello").primary().label("Open"))
    }
}

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            actions::bind_keys(cx);
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |_, cx| {
                cx.new(|_| Taggy)
            })
            .detach_and_log_err(cx);
        });
}
