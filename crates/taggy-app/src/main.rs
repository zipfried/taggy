#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod actions;
mod app_config;
mod model;
mod preview;
mod state;
mod state_index;
mod state_modals;
#[cfg(test)]
mod tests;
mod theme;
mod views;

use gpui_kit::component::scroll::ScrollbarMode;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{
    AppContext, Context, InteractiveElement, IntoElement, MouseButton, MouseMoveEvent,
    ParentElement, Render, Styled, TaskExt, TitlebarOptions, Window, WindowBounds, WindowOptions,
    bounds, div, point, prelude::FluentBuilder, px, size,
};
use model::ModalKind;
use state::TaggyApp;

impl Render for TaggyApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let desired_title = if self.workspace.is_some() {
            format!("{} — Taggy", self.workspace_name())
        } else {
            "Taggy".to_string()
        };
        if self.last_window_title != desired_title {
            window.set_window_title(&desired_title);
            self.last_window_title = desired_title;
        }
        if self.pending_clear_search {
            self.pending_clear_search = false;
            self.search_input
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        let has_ws = self.workspace.is_some();
        let show_sidebar = has_ws && self.sidebar_visible;
        let show_preview = has_ws && self.preview.open;
        let show_statusbar = has_ws || self.status_flash.is_some();
        let vp_w: f32 = window.viewport_size().width.into();
        let sb_w: f32 = if show_sidebar {
            self.sidebar_width.into()
        } else {
            0.0
        };
        let pv_w: f32 = if show_preview {
            self.preview_width.into()
        } else {
            0.0
        };
        let main_w = (vp_w - sb_w - pv_w).max(0.0);
        self.main_pane_width = main_w;
        let cell_w = self
            .grid_cell_w
            .clamp(theme::GRID_CELL_MIN_W, theme::GRID_CELL_MAX_W);
        let avail = (main_w - 16.0).max(cell_w);
        self.grid_cols = (((avail + theme::GRID_GAP) / (cell_w + theme::GRID_GAP)).floor()
            as usize)
            .clamp(2, 10);
        let overlay = views::overlays::render_overlay(self, cx);
        let context_menu = views::overlays::render_context_menu(self, window.viewport_size(), cx);

        div()
            .id("root")
            .key_context(actions::GLOBAL_CONTEXT)
            .on_action(cx.listener(|this, _: &actions::FocusSearch, window, cx| {
                if this.modal != ModalKind::None || this.workspace.is_none() {
                    return;
                }
                this.search_input.update(cx, |s, cx| s.focus(window, cx));
            }))
            .on_action(
                cx.listener(|this, _: &actions::OpenCommandPalette, window, cx| {
                    if this.modal != ModalKind::None {
                        return;
                    }
                    this.open_modal(ModalKind::CommandPalette, "", window, cx);
                }),
            )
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
                this.toggle_sidebar(cx);
            }))
            .on_action(cx.listener(|this, _: &actions::ToggleSidebarMode, _, cx| {
                if this.modal != ModalKind::None {
                    return;
                }
                this.toggle_sidebar_mode(cx);
            }))
            .on_action(cx.listener(|this, _: &actions::ToggleViewMode, _, cx| {
                if this.modal != ModalKind::None {
                    return;
                }
                this.toggle_view_mode(cx);
            }))
            .on_action(cx.listener(|this, _: &actions::GridZoomIn, _, cx| {
                if this.modal != ModalKind::None || this.view_mode != model::ViewMode::Grid {
                    return;
                }
                this.zoom_grid(theme::GRID_ZOOM_STEP, cx);
            }))
            .on_action(cx.listener(|this, _: &actions::GridZoomOut, _, cx| {
                if this.modal != ModalKind::None || this.view_mode != model::ViewMode::Grid {
                    return;
                }
                this.zoom_grid(-theme::GRID_ZOOM_STEP, cx);
            }))
            .on_action(cx.listener(|this, _: &actions::GridZoomReset, _, cx| {
                if this.modal != ModalKind::None || this.view_mode != model::ViewMode::Grid {
                    return;
                }
                this.reset_grid_zoom(cx);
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
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.active_resize.is_some() {
                    this.update_resize(ev.position.x.into(), cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.finish_resize(cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.finish_resize(cx);
                }),
            )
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
                    .on_action(cx.listener(|this, _: &actions::ExtendUp, _, cx| {
                        this.extend_vertical(-1, cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::ExtendDown, _, cx| {
                        this.extend_vertical(1, cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::MoveHome, _, cx| {
                        this.move_to_edge(false, cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::MoveEnd, _, cx| {
                        this.move_to_edge(true, cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::MovePageUp, _, cx| {
                        this.move_page(-1, cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::MovePageDown, _, cx| {
                        this.move_page(1, cx);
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
                        if this.workspace.is_some()
                            && !this.selected_or_focused_targets().is_empty()
                        {
                            this.open_modal(ModalKind::QuickTag, "", window, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &actions::TogglePreview, _, cx| {
                        this.handle_space_key(cx);
                    }))
                    .on_action(
                        cx.listener(|this, _: &actions::RenameSelected, window, cx| {
                            if let Some(item) = this.focused_item() {
                                let rel = item.rel_path.clone();
                                let name = taggy_core::path::rel_name(&rel).to_string();
                                this.open_modal(ModalKind::RenamePath(rel), &name, window, cx);
                            }
                        }),
                    )
                    .on_action(cx.listener(|this, _: &actions::TrashSelected, _, cx| {
                        this.trash_selected_entries(cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::CopySelectedPaths, _, cx| {
                        this.copy_selected_paths(cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::CopyPlainPaths, _, cx| {
                        this.copy_plain_paths(cx);
                    }))
                    .on_action(
                        cx.listener(|this, _: &actions::RevealInFileManager, _, cx| {
                            this.reveal_selected_in_file_manager(cx);
                        }),
                    )
                    .on_action(cx.listener(|this, _: &actions::Undo, _, cx| {
                        this.undo_action(cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::Redo, _, cx| {
                        this.redo_action(cx);
                    }))
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(show_sidebar, |el| {
                        el.child(views::sidebar::render_sidebar(self, cx))
                    })
                    .child(views::file_list::render_main_pane(self, cx))
                    .when(show_preview, |el| {
                        el.child(views::preview_drawer::render_preview_drawer(self, cx))
                    }),
            )
            .when(show_statusbar, |el| {
                el.child(views::statusbar::render_statusbar(self, cx))
            })
            .when(has_ws, |el| {
                el.child(views::topbar::render_query_syntax_hint(self))
            })
            .when_some(overlay, |el, modal| el.child(modal))
            .when_some(context_menu, |el, menu| el.child(menu))
    }
}

enum CliAction {
    Run(Option<std::path::PathBuf>),
    Exit,
}

fn parse_cli_args() -> CliAction {
    let mut args = std::env::args_os().skip(1);
    let Some(first) = args.next() else {
        return CliAction::Run(None);
    };
    match first.to_str() {
        Some("-V" | "--version") => {
            println!("taggy {}", env!("CARGO_PKG_VERSION"));
            CliAction::Exit
        }
        Some("-h" | "--help") => {
            println!(
                "taggy {}\n\nUsage: taggy [WORKSPACE_DIR]\n\nOptions:\n  -V, --version  Print version\n  -h, --help     Print help",
                env!("CARGO_PKG_VERSION")
            );
            CliAction::Exit
        }
        Some("--") => CliAction::Run(args.next().map(std::path::PathBuf::from)),
        _ => CliAction::Run(Some(std::path::PathBuf::from(first))),
    }
}

fn main() {
    let initial_path = match parse_cli_args() {
        CliAction::Run(path) => path,
        CliAction::Exit => return,
    };
    preview::init_decoders();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            Theme::set_scrollbar_mode(ScrollbarMode::Always, cx);
            theme::apply_gpui_theme(cx);
            actions::bind_keys(cx);
            let prefs = app_config::UiPrefs::load();
            let w = prefs.window_w.unwrap_or(1200.0).clamp(640.0, 4096.0);
            let h = prefs.window_h.unwrap_or(760.0).clamp(420.0, 2160.0);
            let x = prefs.window_x.unwrap_or(120.0).clamp(-200.0, 4096.0);
            let y = prefs.window_y.unwrap_or(80.0).clamp(-100.0, 2160.0);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds(
                    point(px(x), px(y)),
                    size(px(w), px(h)),
                ))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Taggy".into()),
                    ..Default::default()
                }),
                app_id: Some("dev.taggy.Taggy".to_string()),
                window_min_size: Some(size(px(640.0), px(420.0))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                let p = initial_path.clone();
                cx.new(|cx| TaggyApp::new(p, window, cx))
            })
            .detach_and_log_err(cx);
        });
}
