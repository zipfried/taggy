pub(super) mod context_menu;
mod modal;
mod popover;

use gpui_kit::{IntoElement, ParentElement, Styled, div, px};

use crate::theme::ThemePalette;

pub use context_menu::render_context_menu;
pub use modal::render_overlay;
pub use popover::render_active_popover;

#[cfg(target_os = "macos")]
pub(super) const MOD: &str = "⌘";
#[cfg(not(target_os = "macos"))]
pub(super) const MOD: &str = "Ctrl+";
pub(super) fn empty_list_row(message: &'static str, p: ThemePalette) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_center()
        .h(px(36.0))
        .text_size(px(12.0))
        .text_color(p.text_muted)
        .child(message)
}
