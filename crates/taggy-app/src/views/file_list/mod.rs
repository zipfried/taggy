mod empty;
mod grid;
pub(crate) mod list;

use gpui_kit::component::{Icon, IconName};
use gpui_kit::{
    ClickEvent, Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, px,
};
use taggy_core::EntryKind;

use crate::model::ViewMode;
use crate::preview::PreviewKind;
use crate::state::TaggyApp;
use crate::theme::ThemePalette;
use crate::views::icons::{FILE_CODE_ICON_SVG, IMAGE_ICON_SVG, WAVEFORM_ICON_SVG};

pub(super) const MAX_LIST_TAGS: usize = 3;
pub(super) const GRID_FOOTER_H: f32 = 46.0;
pub(super) const LIST_HEADER_H: f32 = 22.0;
pub(super) const LIST_SIZE_COL_W: f32 = 58.0;
pub(super) const LIST_MODIFIED_COL_W: f32 = 112.0;
pub(super) const LIST_MIN_NAME_COL_W: f32 = 150.0;
pub fn render_main_pane(app: &mut TaggyApp, cx: &mut Context<TaggyApp>) -> impl IntoElement {
    if app.workspace.is_none() {
        return empty::render_empty_or_uninitialized(app, cx).into_any_element();
    }
    match app.view_mode {
        ViewMode::List => list::render_file_list(app, cx).into_any_element(),
        ViewMode::Grid => grid::render_thumbnail_grid(app, cx).into_any_element(),
    }
}

pub(super) fn mini_waveform_glyph(p: ThemePalette) -> impl IntoElement {
    const HEIGHTS: [f32; 7] = [8.0, 16.0, 26.0, 20.0, 28.0, 14.0, 10.0];
    div()
        .flex()
        .items_center()
        .gap(px(2.5))
        .h(px(30.0))
        .children(
            HEIGHTS
                .into_iter()
                .map(move |h| div().w(px(3.0)).h(px(h)).rounded(px(1.5)).bg(p.text_muted)),
        )
}

pub(super) fn action_btn(
    id: &'static str,
    label: &'static str,
    primary: bool,
    p: ThemePalette,
    on_click: impl Fn(&ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_3()
        .h(px(28.0))
        .flex()
        .items_center()
        .rounded(px(5.0))
        .cursor_pointer()
        .text_size(px(12.5))
        .font_weight(if primary {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .bg(if primary { p.accent } else { p.control })
        .border_1()
        .border_color(if primary { p.accent } else { p.border_control })
        .text_color(if primary {
            if p.is_dark {
                p.canvas
            } else {
                gpui_kit::rgb(0xffffff).into()
            }
        } else {
            p.text_primary
        })
        .hover(move |s| s.opacity(0.9))
        .child(label)
        .on_click(on_click)
}

pub(super) fn entry_icon(
    rel: &str,
    kind: EntryKind,
    is_missing: bool,
    p: ThemePalette,
) -> (Icon, gpui_kit::Hsla) {
    if is_missing {
        return (Icon::new(IconName::TriangleAlert), p.warning);
    }
    match PreviewKind::classify(rel, kind == EntryKind::Dir) {
        PreviewKind::Dir => (Icon::new(IconName::Folder), p.accent),
        PreviewKind::Image => (Icon::default().data(IMAGE_ICON_SVG), p.text_muted),
        PreviewKind::Video => (Icon::new(IconName::Play), p.text_muted),
        PreviewKind::Audio => (Icon::default().data(WAVEFORM_ICON_SVG), p.text_muted),
        PreviewKind::Text => {
            if is_code_like(rel) {
                (Icon::default().data(FILE_CODE_ICON_SVG), p.text_muted)
            } else {
                (Icon::new(IconName::FileText), p.text_muted)
            }
        }
        PreviewKind::Other => (Icon::new(IconName::File), p.text_muted),
    }
}

fn is_code_like(rel: &str) -> bool {
    let lower = rel.to_lowercase();
    matches!(
        lower.rsplit_once('.').map(|(_, ext)| ext),
        Some(
            "rs" | "toml"
                | "json"
                | "jsonl"
                | "yaml"
                | "yml"
                | "nix"
                | "sh"
                | "py"
                | "js"
                | "ts"
                | "html"
                | "css"
                | "xml"
        )
    )
}
