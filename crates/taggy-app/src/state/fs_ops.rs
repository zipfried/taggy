use std::collections::HashSet;
use std::path::{Path, PathBuf};

use gpui_kit::{ClipboardEntry, ClipboardItem, Context, ExternalPaths, Window};
use taggy_core::{
    EntryId, EntryKind, EntryStatus, TagId,
    path::{join_rel_path, normalize_rel_path},
};

use super::TaggyApp;
use crate::model::{ConfirmAction, FlashSeverity, ModalKind};

#[derive(Debug, Default)]
pub(crate) struct ExternalCopyResult {
    /// All copied entries (including files nested inside copied folders) for indexing.
    pub imported: Vec<(String, EntryKind)>,
    /// Top-level copied entries (what gets tagged when dropped onto a sidebar tag row).
    pub tag_targets: Vec<(String, EntryKind)>,
    pub skipped: usize,
    pub errors: Vec<String>,
}

/// Computes a collision-safe destination path inside `dest_dir`.
/// For files with an extension, inserts ` (1)`, ` (2)`, ... before the extension.
/// Dotfiles without an extra extension (e.g. `.gitignore`) append the suffix at the end.
pub(crate) fn unique_dest_path(dest_dir: &Path, file_name: &str, is_dir: bool) -> PathBuf {
    let candidate = dest_dir.join(file_name);
    if !candidate.exists() && std::fs::symlink_metadata(&candidate).is_err() {
        return candidate;
    }
    let (stem, ext) = if is_dir {
        (file_name, None)
    } else if let Some((s, e)) = file_name.rsplit_once('.')
        && !s.is_empty()
        && !e.is_empty()
    {
        (s, Some(e))
    } else {
        (file_name, None)
    };
    for n in 1u64.. {
        let next_name = match ext {
            Some(e) => format!("{stem} ({n}).{e}"),
            None => format!("{stem} ({n})"),
        };
        let next = dest_dir.join(next_name);
        if !next.exists() && std::fs::symlink_metadata(&next).is_err() {
            return next;
        }
    }
    candidate
}

const MAX_COPY_DEPTH: usize = 64;

fn normalized_existing_path(p: &Path) -> PathBuf {
    if let Ok(c) = dunce::canonicalize(p) {
        return c;
    }
    let mut suffix = Vec::new();
    let mut cur = p;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            suffix.push(name.to_os_string());
        }
        if let Ok(canon_parent) = dunce::canonicalize(parent) {
            let mut out = canon_parent;
            for seg in suffix.into_iter().rev() {
                out.push(seg);
            }
            return out;
        }
        cur = parent;
    }
    p.to_path_buf()
}

/// Returns true if `dest_dir` is the same directory as `src_dir` or nested inside it.
pub(crate) fn is_same_or_descendant_dir(src_dir: &Path, dest_dir: &Path) -> bool {
    let src = normalized_existing_path(src_dir);
    let dest = normalized_existing_path(dest_dir);
    dest.starts_with(&src)
}

fn copy_dir_recursive(
    ws_root: &Path,
    src: &Path,
    dest: &Path,
    depth: usize,
    imported: &mut Vec<(String, EntryKind)>,
) -> std::io::Result<()> {
    if depth > MAX_COPY_DEPTH {
        return Err(std::io::Error::other("directory nesting too deep"));
    }
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".taggy" {
            continue;
        }
        let child_src = entry.path();
        let child_dest = dest.join(&name);
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            if let Ok(rel) = normalize_rel_path(ws_root, &child_dest) {
                imported.push((rel, EntryKind::Dir));
            }
            copy_dir_recursive(ws_root, &child_src, &child_dest, depth + 1, imported)?;
        } else if ft.is_file() {
            std::fs::copy(&child_src, &child_dest)?;
            if let Ok(rel) = normalize_rel_path(ws_root, &child_dest) {
                imported.push((rel, EntryKind::File));
            }
        }
    }
    Ok(())
}

/// Copies external files/directories into `ws_root/target_dir_rel` using collision-safe names,
/// skipping `.taggy`, skipping items already directly inside `dest_dir`, and rejecting
/// copying a directory into itself or any descendant.
pub(crate) fn copy_external_entries(
    ws_root: &Path,
    target_dir_rel: Option<&str>,
    sources: &[PathBuf],
) -> ExternalCopyResult {
    let mut out = ExternalCopyResult::default();
    let dest_dir_abs = match target_dir_rel {
        Some(rel) if !rel.is_empty() => join_rel_path(ws_root, rel),
        _ => ws_root.to_path_buf(),
    };
    let dest_dir_norm = normalized_existing_path(&dest_dir_abs);

    for src in sources {
        let Some(file_name_os) = src.file_name() else {
            out.errors
                .push(format!("Skipped invalid path: {}", src.display()));
            continue;
        };
        let file_name = file_name_os.to_string_lossy();
        if file_name == ".taggy" {
            out.skipped += 1;
            continue;
        }
        let meta = match std::fs::symlink_metadata(src) {
            Ok(m) => m,
            Err(err) => {
                out.errors.push(format!("{}: {err}", src.display()));
                continue;
            }
        };
        let is_dir = meta.is_dir();
        if !is_dir && !meta.is_file() {
            out.skipped += 1;
            continue;
        }
        if let Some(parent) = src.parent()
            && normalized_existing_path(parent) == dest_dir_norm
        {
            out.skipped += 1;
            continue;
        }
        if is_dir && is_same_or_descendant_dir(src, &dest_dir_abs) {
            out.errors.push(format!(
                "Cannot copy folder \"{file_name}\" into itself or a subfolder"
            ));
            continue;
        }
        let dest = unique_dest_path(&dest_dir_abs, &file_name, is_dir);
        let mut child_imported = Vec::new();
        let copy_res = if is_dir {
            copy_dir_recursive(ws_root, src, &dest, 0, &mut child_imported)
        } else {
            std::fs::create_dir_all(&dest_dir_abs)
                .and_then(|()| std::fs::copy(src, &dest).map(|_| ()))
        };
        match copy_res {
            Ok(()) => match normalize_rel_path(ws_root, &dest) {
                Ok(rel) => {
                    let kind = if is_dir {
                        EntryKind::Dir
                    } else {
                        EntryKind::File
                    };
                    out.tag_targets.push((rel.clone(), kind));
                    out.imported.push((rel, kind));
                    out.imported.extend(child_imported);
                }
                Err(err) => out.errors.push(format!("{file_name}: {err}")),
            },
            Err(err) => out.errors.push(format!("{file_name}: {err}")),
        }
    }
    out
}

impl TaggyApp {
    pub fn open_dropped_external_workspace(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if paths.len() == 1 && paths[0].is_dir() {
            self.open_workspace_path(&paths[0], cx);
        }
    }

    pub fn import_external_paths(
        &mut self,
        paths: &[PathBuf],
        tag_id: Option<TagId>,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let Some(root) = self.workspace.as_ref().map(|ws| ws.root().to_path_buf()) else {
            return;
        };
        let target_dir = self.active_dir.clone();
        let sources = paths.to_vec();
        let open_epoch = self.open_epoch;

        if !self.runtime.async_open {
            let res = copy_external_entries(&root, target_dir.as_deref(), &sources);
            self.finish_external_import(res, tag_id, cx);
            return;
        }

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { copy_external_entries(&root, target_dir.as_deref(), &sources) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.open_epoch != open_epoch {
                    return;
                }
                app.finish_external_import(res, tag_id, cx);
            });
        })
        .detach();
    }

    fn finish_external_import(
        &mut self,
        res: ExternalCopyResult,
        tag_id: Option<TagId>,
        cx: &mut Context<Self>,
    ) {
        let imported_count = res.tag_targets.len();
        let mut can_undo = false;
        let mut tag_label = None;
        let mut tag_err = None;
        let mut fp_jobs = Vec::new();
        let mut fp_seen = HashSet::new();

        if !res.imported.is_empty() {
            for (rel, kind) in &res.imported {
                self.index.add(rel.clone(), *kind, None);
            }
            if let Some(tid) = tag_id
                && let Some(ws) = &mut self.workspace
            {
                let is_valid_tag = ws.state().tags.get(&tid).is_some_and(|t| !t.is_divider);
                if is_valid_tag {
                    tag_label = self.display_tag_names.get(&tid).cloned();
                    let batch: Vec<(&str, EntryKind)> = res
                        .tag_targets
                        .iter()
                        .map(|(r, k)| (r.as_str(), *k))
                        .collect();
                    match ws.tag_paths_multi(&batch, &[tid]) {
                        Ok(ids) => {
                            can_undo = true;
                            for (id, (rel, kind)) in ids.into_iter().zip(res.tag_targets.iter()) {
                                if ws.entry_needs_fingerprint(id) && fp_seen.insert(id) {
                                    fp_jobs.push((id, *kind, rel.clone()));
                                }
                            }
                        }
                        Err(err) => {
                            crate::logging::warn(format!(
                                "tag after external import failed: {err}"
                            ));
                            tag_err = Some(err.to_string());
                        }
                    }
                }
            }
            self.reload_active_dir_children(cx);
            self.refresh_all(cx);
            self.sync_watcher_dirs(cx);
            if !fp_jobs.is_empty() {
                self.spawn_fingerprint_job(fp_jobs, cx);
            }
        }

        let item_word = if imported_count == 1 { "item" } else { "items" };
        if imported_count > 0 {
            let mut msg = format!("Imported {imported_count} {item_word}");
            if let Some(label) = tag_label.filter(|_| can_undo) {
                msg.push_str(&format!(" +{label}"));
            }
            if let Some(err) = tag_err {
                self.set_flash(
                    FlashSeverity::Warn,
                    format!("{msg} (tag failed: {err})"),
                    cx,
                );
            } else if !res.errors.is_empty() {
                self.set_flash(
                    FlashSeverity::Warn,
                    format!("{msg} ({} failed)", res.errors.len()),
                    cx,
                );
            } else if can_undo {
                self.set_undoable_flash(FlashSeverity::Info, msg, cx);
            } else {
                self.set_flash(FlashSeverity::Info, msg, cx);
            }
        } else if let Some(first_err) = res.errors.first() {
            self.set_flash(FlashSeverity::Error, first_err.clone(), cx);
        }
        cx.notify();
    }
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
                        app.prune_nav_history_on_remove(rel);
                        app.reload_dir_parent_children(rel, cx);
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
                        app.active_dir = next_dir;
                        app.marquee = None;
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
