use std::path::PathBuf;

use gpui_kit::{ClipboardEntry, ClipboardItem, Context, ExternalPaths, Window};
use taggy_core::{EntryId, EntryKind, EntryStatus, path::join_rel_path};

use super::TaggyApp;
use crate::model::{ConfirmAction, FlashSeverity, ModalKind};

impl TaggyApp {
    pub fn open_selected_entry(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let Some(item) = self.focused_item().cloned() else {
            return;
        };
        if item.status == EntryStatus::Missing {
            self.set_flash(FlashSeverity::Warn, "missing", cx);
            cx.notify();
            return;
        }
        if item.kind == EntryKind::Dir {
            self.set_active_dir(Some(item.rel_path), cx);
            return;
        }
        let abs = crate::platform::display_path(&join_rel_path(ws.root(), &item.rel_path));
        if let Err(err) = open::that(&abs) {
            crate::logging::warn(format!("open::that failed for {}: {err}", abs.display()));
            self.set_flash(FlashSeverity::Error, err.to_string(), cx);
            cx.notify();
        }
    }

    pub fn trash_selected_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let targets = self.selected_or_focused_browse_items();
        if targets.is_empty() {
            return;
        }
        let mut trash_paths = Vec::new();
        let mut purge_ids = Vec::new();
        for item in targets {
            if item.status == EntryStatus::Missing {
                if let Some(eid) = item.entry_id {
                    purge_ids.push(eid);
                }
            } else {
                trash_paths.push(item.rel_path);
            }
        }
        if !purge_ids.is_empty() {
            let detail = if trash_paths.is_empty() {
                if purge_ids.len() == 1 {
                    "Purge 1 missing record and its tag metadata permanently?".to_string()
                } else {
                    format!(
                        "Purge {} missing records and their tag metadata permanently?",
                        purge_ids.len()
                    )
                }
            } else {
                format!(
                    "Move {} file(s) to trash and purge {} missing record(s)?",
                    trash_paths.len(),
                    purge_ids.len()
                )
            };
            let confirm_label = if trash_paths.is_empty() {
                "Purge"
            } else {
                "Trash & Purge"
            };
            self.open_modal(
                ModalKind::Confirm {
                    title: if trash_paths.is_empty() {
                        "Purge Missing".to_string()
                    } else {
                        "Confirm Delete".to_string()
                    },
                    detail,
                    confirm_label: confirm_label.to_string(),
                    action: ConfirmAction::TrashAndPurge {
                        trash_paths,
                        purge_ids,
                    },
                },
                "",
                window,
                cx,
            );
            return;
        }
        self.execute_trash_and_purge(trash_paths, Vec::new(), cx);
    }

    pub fn execute_trash_and_purge(
        &mut self,
        trash_paths: Vec<String>,
        purge_ids: Vec<EntryId>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = &mut self.workspace else {
            return;
        };
        let root = ws.root().to_path_buf();
        let mut purged = 0usize;
        let mut purge_failed = 0usize;
        let mut last_purge_err: Option<String> = None;
        for eid in purge_ids {
            match ws.purge_missing(eid) {
                Ok(()) => purged += 1,
                Err(err) => {
                    crate::logging::warn(format!("purge_missing({eid}) failed: {err}"));
                    purge_failed += 1;
                    last_purge_err = Some(err.to_string());
                }
            }
        }

        if trash_paths.is_empty() {
            if purged > 0 {
                self.reconcile_now(cx);
                self.refresh_all(cx);
            }
            if purge_failed > 0 {
                let msg = format!(
                    "completed {purged}, failed {purge_failed}: {}",
                    last_purge_err.unwrap_or_default()
                );
                self.set_flash(FlashSeverity::Error, msg, cx);
            } else if purged > 0 {
                self.set_undoable_flash(
                    FlashSeverity::Info,
                    if purged == 1 {
                        "purged 1 missing record".to_string()
                    } else {
                        format!("purged {purged} missing records")
                    },
                    cx,
                );
            }
            cx.notify();
            return;
        }

        let epoch = self.open_epoch;
        cx.spawn(async move |this, cx| {
            let (removed_paths, trash_failed, last_trash_err) = cx
                .background_executor()
                .spawn(async move {
                    let mut removed = Vec::new();
                    let mut failed = 0usize;
                    let mut last_err = None;
                    for rel in trash_paths {
                        let abs = join_rel_path(&root, &rel);
                        match trash::delete(&abs) {
                            Ok(()) => removed.push(rel),
                            Err(err) => {
                                crate::logging::warn(format!(
                                    "trash::delete failed for {}: {err}",
                                    abs.display()
                                ));
                                failed += 1;
                                last_err = Some(err.to_string());
                            }
                        }
                    }
                    (removed, failed, last_err)
                })
                .await;

            let _ = this.update(cx, |app, cx| {
                if app.open_epoch != epoch {
                    return;
                }
                let trashed = removed_paths.len();
                let failed = purge_failed + trash_failed;
                let last_err = last_trash_err.or(last_purge_err);
                if trashed > 0 || purged > 0 {
                    let mut reset_active_dir = None;
                    for rel in &removed_paths {
                        app.index.remove(rel);
                        app.index.invalidate_media_caches(rel);
                        app.preview.invalidate_path(rel);
                        if let Some(cur) = app.active_dir.as_deref() {
                            let prefix = format!("{rel}/");
                            if cur == rel || cur.starts_with(&prefix) {
                                reset_active_dir = Some(
                                    taggy_core::path::rel_parent(rel).map(ToString::to_string),
                                );
                            }
                        }
                    }
                    if let Some(next_dir) = reset_active_dir {
                        app.record_nav_transition(next_dir);
                        app.preview.cancel_pending_thumbs();
                        app.reload_root_dirs(cx);
                    }
                    app.reload_active_dir_children(cx);
                    app.reconcile_now(cx);
                    app.refresh_all(cx);
                }
                if failed > 0 {
                    let msg = format!(
                        "completed {}, failed {failed}: {}",
                        trashed + purged,
                        last_err.unwrap_or_default()
                    );
                    app.set_flash(FlashSeverity::Error, msg, cx);
                } else if trashed > 0 && purged > 0 {
                    app.set_flash(
                        FlashSeverity::Info,
                        format!("trashed {trashed}, purged {purged}"),
                        cx,
                    );
                } else if purged > 0 {
                    app.set_undoable_flash(
                        FlashSeverity::Info,
                        if purged == 1 {
                            "purged 1 missing record".to_string()
                        } else {
                            format!("purged {purged} missing records")
                        },
                        cx,
                    );
                } else if trashed > 0 {
                    app.set_flash(
                        FlashSeverity::Info,
                        if trashed == 1 {
                            "trashed 1 item".to_string()
                        } else {
                            format!("trashed {trashed} items")
                        },
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn copy_selected_paths(&mut self, cx: &mut Context<Self>) {
        let targets = self.selected_or_focused_browse_items();
        let Some(ws) = &self.workspace else {
            return;
        };
        let paths: Vec<PathBuf> = targets
            .into_iter()
            .filter(|i| i.status == EntryStatus::Present)
            .map(|i| crate::platform::display_path(&join_rel_path(ws.root(), &i.rel_path)))
            .collect();
        if paths.is_empty() {
            return;
        }
        let count = paths.len();
        let item = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                paths.into_iter().collect(),
            ))],
        };
        cx.write_to_clipboard(item);
        self.set_flash(
            FlashSeverity::Info,
            if count == 1 {
                "copied".to_string()
            } else {
                format!("copied {count} items")
            },
            cx,
        );
        cx.notify();
    }

    pub fn copy_plain_paths(&mut self, cx: &mut Context<Self>) {
        let targets = self.selected_or_focused_targets();
        let Some(ws) = &self.workspace else {
            return;
        };
        let paths: Vec<String> = targets
            .into_iter()
            .map(|(_, rel, _)| {
                crate::platform::display_path(&join_rel_path(ws.root(), &rel))
                    .display()
                    .to_string()
            })
            .collect();
        if paths.is_empty() {
            return;
        }
        let count = paths.len();
        cx.write_to_clipboard(ClipboardItem::new_string(paths.join("\n")));
        self.set_flash(
            FlashSeverity::Info,
            if count == 1 {
                "copied path".to_string()
            } else {
                format!("copied {count} paths")
            },
            cx,
        );
        cx.notify();
    }

    pub fn reveal_path_in_file_manager(&mut self, abs: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { crate::platform::reveal_path_on_disk(&abs) })
                .await;
            if let Err(err) = res {
                crate::logging::warn(format!("reveal in file manager failed: {err}"));
                let _ = this.update(cx, |app, cx| {
                    app.set_flash(FlashSeverity::Error, err, cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn reveal_selected_in_file_manager(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.focused_item().cloned() else {
            return;
        };
        let Some(ws) = &self.workspace else {
            return;
        };
        if item.status == EntryStatus::Missing {
            self.set_flash(FlashSeverity::Warn, "cannot reveal missing file", cx);
            cx.notify();
            return;
        }
        let abs = join_rel_path(ws.root(), &item.rel_path);
        self.reveal_path_in_file_manager(abs, cx);
    }

    // -------------------------------------------------------------------------
    // Undo / Redo
    // -------------------------------------------------------------------------
}
