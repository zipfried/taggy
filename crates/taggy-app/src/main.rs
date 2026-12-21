#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod actions;
mod app_config;
mod model;
mod preview;
mod state;
#[cfg(test)]
mod tests;
mod theme;
mod views;

use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{
    AppContext, Context, InteractiveElement, IntoElement, MouseButton, ParentElement, Render,
    Styled, TaskExt, Window, WindowBounds, WindowOptions, bounds, div, point,
    prelude::FluentBuilder, px, size,
};
use model::ModalKind;
use state::TaggyApp;

impl Render for TaggyApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.pending_clear_search {
            self.pending_clear_search = false;
            self.search_input
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        let sidebar_visible = self.sidebar_visible;
        let preview_open = self.preview.open;
        let vp_w: f32 = window.viewport_size().width.into();
        let sb_w: f32 = if sidebar_visible {
            self.sidebar_width.into()
        } else {
            0.0
        };
        let pv_w: f32 = if preview_open {
            self.preview_width.into()
        } else {
            0.0
        };
        let avail = (vp_w - sb_w - pv_w - 16.0).max(theme::GRID_CELL_W);
        self.grid_cols = (((avail + theme::GRID_GAP) / (theme::GRID_CELL_W + theme::GRID_GAP))
            .floor() as usize)
            .clamp(2, 10);
        let overlay = views::overlays::render_overlay(self, cx);
        let context_menu = views::overlays::render_context_menu(self, window.viewport_size(), cx);

        div()
            .id("root")
            .key_context(actions::GLOBAL_CONTEXT)
            .on_action(cx.listener(|this, _: &actions::FocusSearch, window, cx| {
                if this.modal != ModalKind::None {
                    return;
                }
                this.search_input.update(cx, |s, cx| s.focus(window, cx));
            }))
            .on_action(cx.listener(|this, _: &actions::OpenCommandPalette, window, cx| {
                if this.modal != ModalKind::None {
                    return;
                }
                this.open_modal(ModalKind::CommandPalette, "", window, cx);
            }))
            .on_action(cx.listener(|this, _: &actions::OpenQuickJump, window, cx| {
                if this.modal != ModalKind::None {
                    return;
                }
                if this.workspace.is_some() {
                    this.open_modal(ModalKind::QuickJump, "", window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &actions::ToggleSidebar, _, cx| {
                if this.modal != ModalKind::None {
                    return;
                }
                this.sidebar_visible = !this.sidebar_visible;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &actions::ToggleSidebarMode, _, cx| {
                if this.modal != ModalKind::None {
                    return;
                }
                this.sidebar_mode = match this.sidebar_mode {
                    model::SidebarMode::Tags => model::SidebarMode::Dirs,
                    model::SidebarMode::Dirs => model::SidebarMode::Tags,
                };
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &actions::ToggleViewMode, _, cx| {
                if this.modal != ModalKind::None {
                    return;
                }
                this.view_mode = match this.view_mode {
                    model::ViewMode::List => model::ViewMode::Grid,
                    model::ViewMode::Grid => model::ViewMode::List,
                };
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &actions::NewFolder, window, cx| {
                if this.modal != ModalKind::None {
                    return;
                }
                if this.workspace.is_some() {
                    this.open_modal(ModalKind::NewFolder, "", window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &actions::NewTag, window, cx| {
                if this.modal != ModalKind::None {
                    return;
                }
                if this.workspace.is_some() {
                    this.open_modal(ModalKind::NewTag(None), "", window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &actions::RefreshReconcile, _, cx| {
                if this.modal != ModalKind::None {
                    return;
                }
                this.reconcile_now(cx);
            }))
            .on_action(cx.listener(|this, _: &actions::CloseModal, window, cx| {
                this.close_modal(window, cx);
            }))
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme::c(theme::BG_BASE))
            .text_color(theme::c(theme::TEXT_PRIMARY))
            .child(views::topbar::render_topbar(self, cx))
            .child(
                div()
                    .id("workspace-pane")
                    .track_focus(&self.focus_handle)
                    .key_context(actions::CONTEXT)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.focus_handle.focus(window, cx);
                        }),
                    )
                    .on_action(cx.listener(|this, _: &actions::MoveUp, _, cx| {
                        this.move_vertical(-1, cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::MoveDown, _, cx| {
                        this.move_vertical(1, cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::MoveLeft, _, cx| {
                        this.move_horizontal(-1, cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::MoveRight, _, cx| {
                        this.move_horizontal(1, cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::GoParentDir, _, cx| {
                        if this.active_dir.is_some() {
                            this.go_parent_dir(cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &actions::SelectAll, _, cx| {
                        this.select_all(cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::OpenSelected, _, cx| {
                        this.open_selected_entry(cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::OpenQuickTag, window, cx| {
                        if this.workspace.is_some() && !this.selected_or_focused_targets().is_empty()
                        {
                            this.open_modal(ModalKind::QuickTag, "", window, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &actions::TogglePreview, _, cx| {
                        this.toggle_preview_drawer(cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::RenameSelected, window, cx| {
                        if let Some(item) = this.focused_item() {
                            let rel = item.rel_path.clone();
                            let name = taggy_core::path::rel_name(&rel).to_string();
                            this.open_modal(ModalKind::RenamePath(rel), &name, window, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &actions::TrashSelected, _, cx| {
                        this.trash_selected_entries(cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::CopySelectedPaths, _, cx| {
                        this.copy_selected_paths(cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::CopyPlainPaths, _, cx| {
                        this.copy_plain_paths(cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::RevealInFileManager, _, cx| {
                        this.reveal_selected_in_file_manager(cx);
                    }))
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(sidebar_visible, |el| {
                        el.child(views::sidebar::render_sidebar(self, cx))
                    })
                    .child(views::file_list::render_main_pane(self, cx))
                    .when(preview_open, |el| {
                        el.child(views::preview_drawer::render_preview_drawer(self, cx))
                    }),
            )
            .child(views::statusbar::render_statusbar(self, cx))
            .when_some(overlay, |el, modal| el.child(modal))
            .when_some(context_menu, |el, menu| el.child(menu))
    }
}

fn main() {
    preview::init_decoders();
    let initial_path = std::env::args().nth(1).map(std::path::PathBuf::from);
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            actions::bind_keys(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds(
                    point(px(120.0), px(80.0)),
                    size(px(1200.0), px(760.0)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                let p = initial_path.clone();
                cx.new(|cx| TaggyApp::new(p, window, cx))
            })
            .detach_and_log_err(cx);
        });
}
