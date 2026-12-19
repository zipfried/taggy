mod actions;
mod app_config;
mod model;
mod state;
mod theme;
mod views;

use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{
    AppContext, Context, InteractiveElement, IntoElement, ParentElement, Render, Styled, TaskExt,
    Window, div, prelude::FluentBuilder,
};
use state::TaggyApp;

impl Render for TaggyApp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sidebar_visible = self.sidebar_visible;
        div()
            .id("root")
            .track_focus(&self.focus_handle)
            .key_context(actions::CONTEXT)
            .flex()
            .flex_col()
            .size_full()
            .bg(theme::c(theme::BG_BASE))
            .text_color(theme::c(theme::TEXT_PRIMARY))
            .child(views::topbar::render_topbar(self, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(sidebar_visible, |el| {
                        el.child(views::sidebar::render_sidebar(self, cx))
                    })
                    .child(div().flex_1().h_full()),
            )
            .child(views::statusbar::render_statusbar(self, cx))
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
