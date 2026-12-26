#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod actions;
mod app_config;
mod logging;
mod model;
mod preview;
mod state;
mod state_index;
mod state_modals;
#[cfg(test)]
mod tests;
mod theme;
mod views;

use gpui_kit::component::TitleBar;
use gpui_kit::{
    AppContext, Context, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseMoveEvent, ParentElement, Render, Styled, TaskExt, Window, WindowBounds, WindowOptions,
    bounds, div, point, prelude::FluentBuilder, px, size,
};
use model::ModalKind;
use state::{ResizeSide, TaggyApp};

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
        let show_statusbar = has_ws;
        let vp_w: f32 = window.viewport_size().width.into();

        // Responsive 3-pane breakpoints:
        // - W >= 1040: standard 3-pane side-by-side
        // - 800 <= W < 1040: if both open, Inspector overlays on the right
        // - W < 800: Sidebar and Inspector are mutually exclusive overlays
        let (show_sidebar, sidebar_overlay, show_preview, preview_overlay) = if !has_ws {
            (false, false, false, false)
        } else if vp_w >= theme::BREAKPOINT_THREE_PANE {
            (self.sidebar_visible, false, self.preview.open, false)
        } else if vp_w >= theme::BREAKPOINT_TWO_PANE {
            let sb = self.sidebar_visible;
            let pv = self.preview.open;
            let pv_overlay = sb && pv;
            (sb, false, pv, pv_overlay)
        } else {
            match (self.sidebar_visible, self.preview.open) {
                (true, true) => {
                    if self.narrow_overlay_pane == Some(ResizeSide::Preview) {
                        (false, true, true, true)
                    } else {
                        (true, true, false, true)
                    }
                }
                (true, false) => (true, true, false, false),
                (false, true) => (false, false, true, true),
                (false, false) => (false, false, false, false),
            }
        };

        let sb_docked_w: f32 = if show_sidebar && !sidebar_overlay {
            self.sidebar_width.into()
        } else {
            0.0
        };
        let pv_docked_w: f32 = if show_preview && !preview_overlay {
            self.preview_width.into()
        } else {
            0.0
        };
        let main_w = (vp_w - sb_docked_w - pv_docked_w).max(0.0);
        self.main_pane_width = main_w;
        let cell_w = self
            .grid_cell_w
            .clamp(theme::GRID_CELL_MIN_W, theme::GRID_CELL_MAX_W);
        let avail = (main_w - 16.0).max(cell_w);
        self.grid_cols = (((avail + theme::GRID_GAP) / (cell_w + theme::GRID_GAP)).floor()
            as usize)
            .clamp(2, 10);
        let toast = views::statusbar::render_toast(self, cx);
        let settings_popover = views::statusbar::render_settings_popover(self, cx);
        let lightbox = views::lightbox::render_lightbox(self, cx);
        let overlay = views::overlays::render_overlay(self, cx);
        let context_menu = views::overlays::render_context_menu(self, window.viewport_size(), cx);
        let p = theme::palette(cx);

        div()
            .id("root")
            .key_context(actions::GLOBAL_CONTEXT)
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if !this.lightbox.open || this.modal != ModalKind::None {
                    return;
                }
                match ev.keystroke.key.as_str() {
                    "escape" => {
                        this.close_lightbox(cx);
                        cx.stop_propagation();
                    }
                    "left" => {
                        this.step_lightbox(-1, cx);
                        cx.stop_propagation();
                    }
                    "right" => {
                        this.step_lightbox(1, cx);
                        cx.stop_propagation();
                    }
                    "t" => {
                        this.open_modal(ModalKind::QuickTag, "", window, cx);
                        cx.stop_propagation();
                    }
                    "0" => {
                        this.set_lightbox_zoom(state::LightboxZoom::Fit, cx);
                        cx.stop_propagation();
                    }
                    "1" => {
                        this.set_lightbox_zoom(state::LightboxZoom::Pct100, cx);
                        cx.stop_propagation();
                    }
                    "2" => {
                        this.set_lightbox_zoom(state::LightboxZoom::Pct150, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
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
                    this.open_modal(
                        ModalKind::Launcher(model::LauncherMode::Commands),
                        "",
                        window,
                        cx,
                    );
                }),
            )
            .on_action(cx.listener(|this, _: &actions::OpenQuickJump, window, cx| {
                if this.modal != ModalKind::None {
                    return;
                }
                if this.workspace.is_some() {
                    this.open_modal(
                        ModalKind::Launcher(model::LauncherMode::QuickJump),
                        "",
                        window,
                        cx,
                    );
                }
            }))
            .on_action(cx.listener(|this, _: &actions::ToggleSidebar, _, cx| {
                if this.modal != ModalKind::None || this.inline_edit.is_some() {
                    return;
                }
                this.toggle_sidebar(cx);
            }))
            .on_action(cx.listener(|this, _: &actions::ToggleInspector, _, cx| {
                if this.modal != ModalKind::None || this.inline_edit.is_some() {
                    return;
                }
                this.toggle_preview_drawer(cx);
            }))
            .on_action(cx.listener(|this, _: &actions::SetListView, _, cx| {
                if this.modal != ModalKind::None || this.inline_edit.is_some() {
                    return;
                }
                this.set_view_mode(model::ViewMode::List, cx);
            }))
            .on_action(cx.listener(|this, _: &actions::SetGridView, _, cx| {
                if this.modal != ModalKind::None || this.inline_edit.is_some() {
                    return;
                }
                this.set_view_mode(model::ViewMode::Grid, cx);
            }))
            .on_action(
                cx.listener(|this, _: &actions::ToggleSettings, window, cx| {
                    if this.modal != ModalKind::None {
                        return;
                    }
                    this.toggle_settings(window, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &actions::Undo, _, cx| {
                if this.modal != ModalKind::None || this.inline_edit.is_some() {
                    return;
                }
                this.undo_action(cx);
            }))
            .on_action(cx.listener(|this, _: &actions::Redo, _, cx| {
                if this.modal != ModalKind::None || this.inline_edit.is_some() {
                    return;
                }
                this.redo_action(cx);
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
                    let parent_dir = this.active_dir.clone().unwrap_or_default();
                    this.start_inline_edit(
                        model::InlineEditState::NewFolder { parent_dir },
                        "",
                        window,
                        cx,
                    );
                }
            }))
            .on_action(cx.listener(|this, _: &actions::NewTag, window, cx| {
                if this.modal != ModalKind::None {
                    return;
                }
                if this.workspace.is_some() {
                    this.start_inline_edit(
                        model::InlineEditState::NewTag { parent_id: None },
                        "",
                        window,
                        cx,
                    );
                }
            }))
            .on_action(cx.listener(|this, _: &actions::RefreshReconcile, _, cx| {
                if this.modal != ModalKind::None {
                    return;
                }
                this.reconcile_now(cx);
            }))
            .on_action(cx.listener(|this, _: &actions::CloseModal, window, cx| {
                if this.modal != ModalKind::None {
                    this.close_modal(window, cx);
                } else if this.inline_edit.is_some() {
                    this.cancel_inline_edit(window, cx);
                } else if this.active_popover != model::ActivePopover::None {
                    this.close_active_popover(window, cx);
                } else if this.settings_open {
                    this.close_settings(window, cx);
                } else if this.lightbox.open {
                    this.close_lightbox(cx);
                } else {
                    this.close_modal(window, cx);
                }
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
            .bg(p.canvas)
            .text_color(p.text_primary)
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
                        if this.inline_edit.is_some() {
                            return;
                        }
                        this.move_vertical(-1, cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::MoveDown, _, cx| {
                        if this.inline_edit.is_some() {
                            return;
                        }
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
                        if this.inline_edit.is_some() {
                            return;
                        }
                        if this.active_dir.is_some() {
                            this.go_parent_dir(cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &actions::SelectAll, _, cx| {
                        if this.inline_edit.is_some() {
                            return;
                        }
                        this.select_all(cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::OpenSelected, _, cx| {
                        if this.inline_edit.is_some() {
                            return;
                        }
                        this.open_selected_entry(cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::OpenQuickTag, window, cx| {
                        if this.inline_edit.is_some() {
                            return;
                        }
                        if this.workspace.is_some()
                            && !this.selected_or_focused_targets().is_empty()
                        {
                            this.open_modal(ModalKind::QuickTag, "", window, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &actions::TogglePreview, _, cx| {
                        if this.inline_edit.is_some() {
                            return;
                        }
                        this.handle_space_key(cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::SetTagsSidebar, _, cx| {
                        this.set_sidebar_mode(model::SidebarMode::Tags, cx);
                    }))
                    .on_action(cx.listener(|this, _: &actions::SetFoldersSidebar, _, cx| {
                        this.set_sidebar_mode(model::SidebarMode::Dirs, cx);
                    }))
                    .on_action(
                        cx.listener(|this, _: &actions::RenameSelected, window, cx| {
                            if let Some(item) = this.focused_item() {
                                let rel = item.rel_path.clone();
                                let name = taggy_core::path::rel_name(&rel).to_string();
                                this.start_inline_edit(
                                    model::InlineEditState::RenamePath(rel),
                                    &name,
                                    window,
                                    cx,
                                );
                            }
                        }),
                    )
                    .on_action(cx.listener(|this, _: &actions::TrashSelected, window, cx| {
                        if this.inline_edit.is_some() {
                            return;
                        }
                        this.trash_selected_entries(window, cx);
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
                    .relative()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(show_sidebar && !sidebar_overlay, |el| {
                        el.child(views::sidebar::render_sidebar(self, false, cx))
                    })
                    .child(
                        div()
                            .relative()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(views::file_list::render_main_pane(self, cx))
                            .when_some(toast, |el, t| el.child(t)),
                    )
                    .when(show_preview && !preview_overlay, |el| {
                        el.child(views::preview_drawer::render_preview_drawer(
                            self, false, cx,
                        ))
                    })
                    .when(show_sidebar && sidebar_overlay, |el| {
                        el.child(views::sidebar::render_sidebar(self, true, cx))
                    })
                    .when(show_preview && preview_overlay, |el| {
                        el.child(views::preview_drawer::render_preview_drawer(self, true, cx))
                    }),
            )
            .when(show_statusbar, |el| {
                el.child(views::statusbar::render_statusbar(self, cx))
            })
            .when_some(settings_popover, |el, sp| el.child(sp))
            .when_some(lightbox, |el, lb| el.child(lb))
            .when_some(
                views::overlays::render_active_popover(self, window.viewport_size(), cx),
                |el, pop| el.child(pop),
            )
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
    logging::init();
    logging::install_panic_hook();
    logging::info(format!("starting taggy {}", env!("CARGO_PKG_VERSION")));
    preview::init_decoders();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let prefs = app_config::UiPrefs::load();
            theme::apply_theme_preference(prefs.theme, None, cx);
            actions::bind_keys(cx);
            let w = prefs.window_w.unwrap_or(1200.0).clamp(640.0, 4096.0);
            let h = prefs.window_h.unwrap_or(760.0).clamp(420.0, 2160.0);
            let x = prefs.window_x.unwrap_or(120.0).clamp(-200.0, 4096.0);
            let y = prefs.window_y.unwrap_or(80.0).clamp(-100.0, 2160.0);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds(
                    point(px(x), px(y)),
                    size(px(w), px(h)),
                ))),
                app_id: Some("dev.taggy.Taggy".to_string()),
                window_min_size: Some(size(px(640.0), px(420.0))),
                ..TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                theme::apply_theme_preference(prefs.theme, Some(window), cx);
                let p = initial_path.clone();
                cx.new(|cx| TaggyApp::new(p, window, cx))
            })
            .detach_and_log_err(cx);
        });
}
