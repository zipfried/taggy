mod actions;
mod app_config;
mod model;
mod state;
mod theme;

use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{AppContext, Context, IntoElement, Render, Styled, TaskExt, Window, div};
use state::TaggyApp;

impl Render for TaggyApp {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme::c(theme::BG_BASE))
            .text_color(theme::c(theme::TEXT_PRIMARY))
    }
}

fn main() {
    let initial_path = std::env::args().nth(1).map(std::path::PathBuf::from);
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            actions::bind_keys(cx);
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, move |window, cx| {
                let p = initial_path.clone();
                cx.new(|cx| TaggyApp::new(p, window, cx))
            })
            .detach_and_log_err(cx);
        });
}
