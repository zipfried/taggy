# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.5.1] - 2026-12-27

Bundled cross-platform CFF/OTF typography for softer, consistent font rendering across Windows, macOS, and Linux. Stays on SQLite schema v6 (fully compatible with `0.5.0` workspaces).

### Added

- **Bundled cross-platform CFF/OTF UI & monospace fonts**: Bundled `Taggy Sans` (Regular + Medium, merged from official GitHub releases of IBM Plex Sans `1.3.6` and Source Han Sans SC `2.005R` GB2312/CJK punctuation subset) and `IBM Plex Mono` (`2.5.0` Regular Latin/UI subset) as zero-copy embedded OTFs (~3.58 MiB total, SIL OFL 1.1), along with the reproducible `scripts/build_fonts.py` build script and official license files. Delivers consistent, softer font rendering on Windows DirectWrite, macOS, and Linux without requiring local font installation, while falling back to system fonts for rare characters outside the subset.

## [0.5.0] - 2026-12-27

Saved views, tag aliases, recursive query AST, desktop selection/navigation/drag-in upgrades, lightbox zoom/pan, smart relink candidates, search completion, persisted workspace UI state, folded `Ctrl+K` power tools, and `en`/`zh-CN` localization.

### Changed

- **SQLite schema v6 (one-way migration with automatic backup)**: Adds `saved_views` and `tag_aliases` tables with automatic pre-migration `taggy.sqlite.v5.bak` backup. Existing v5 workspaces migrate automatically on open, and **v6 workspaces cannot be opened by `0.4.x` or earlier**.
- **Recursive query AST**: Supports parenthesized grouping `(...)`, uniform `-` negation on any filter or group, `path:` / `dir:` / `name:` matching, `tags:` count filters / `tagged`, and `is:duplicate`, alongside proper quoting and negation in search completion.
- **Path-glob `ignore_patterns`**: Enhanced workspace ignore pattern matching to support path-glob rules and cooperative scan cancellation (`scan_workspace_parallel_with_controls`).

### Added

- **Saved Views & Tag Aliases**: Save and rename active filter views in the sidebar (visible only when active or saved), and attach searchable aliases to tags (supported in QuickTag, QuickJump, and search completion).
- **External Drag-IN**: Drop a single directory onto the welcome screen or topbar to open it as a workspace, drop files/folders onto the list/grid canvas to copy and index them safely off-thread, or drop onto a sidebar tag row to copy and tag in one undoable batch.
- **Desktop selection, navigation history & context menus**: `Esc` clears selection after dismissing overlays; rubber-band marquee selection on empty canvas space; Grid `Shift+←/→` selection extension; bounded directory navigation Back/Forward history via `Alt+←`/`Alt+→` (macOS `Cmd+[`/`Cmd+]`) and mouse side buttons; completed context menus (`Entry`: Open; `Dir`: Tag…, Rename, Trash; `CanvasEmpty`: New Folder, Refresh).
- **Lightbox wheel zoom, drag pan & media-only stepping**: Smooth wheel zoom (`0.25x`–`8x` with soft snaps to `100%`/`150%`), `+`/`=`/`-` keys, clamped left-drag pan, and media-only stepping across images, videos, and text files.
- **Smart Relink candidates**: Relink modal surfaces the original file context and ranks up to 5 likely matches by size, extension, filename, and tokens with keyboard navigation.
- **Keyboard-driven search completion popover**: `↑`/`↓`/`Tab`/`Enter` completion for tags, aliases, filter keys, and values (`orientation:`, `type:`, `status:`, `is:`, and top frequency-ranked `ext:`), plus `type:`/`status:` quick-filter chips.
- **Per-workspace UI state & live scan counts**: Persists view mode, sort, zoom, and sidebar/drawer layout to `.taggy/local/ui_state.toml`, streams live scan counts, and shows cached counts on **All Files** and **Untagged** sidebar views.
- **Folded `Ctrl+K` power tools**: Added **Folder to Tags**, **Export Tags JSON**, **Import Tags JSON**, and **Find Duplicates** in the command palette.
- **`en`/`zh-CN` localization**: Runtime System / English / 简体中文 language switcher in Settings with bilingual command palette search.

## [0.4.2] - 2026-12-26

Video duration filtering, direct ascending/descending sorting, lightbox metadata, interactive grid zoom scrubbing, settings diagnostics/cache controls, OS integration metadata, and codebase modularization. Stays on SQLite schema v5 (fully compatible with `0.4.0`/`0.4.1` workspaces).

### Added

- **`dur:` / `duration:` video duration query filter**: Supports comparators (`<`, `<=`, `>`, `>=`), exact values, and `..` ranges using `ms`/`s`/`m`/`h` (including decimals and compound values like `1m30s`) and colon notation (`mm:ss`, `hh:mm:ss`). Backed by existing `local_media_meta.duration_ms` with background `ffprobe` probing when `ffprobe` is installed (gracefully skips when absent without writing empty rows).
- **Lightbox header media info**: Displays quiet muted image dimensions (`{w} × {h}`) and video dimensions/duration (`{w} × {h} · mm:ss` or `h:mm:ss`) next to the index counter in the lightbox header.
- **Interactive statusbar zoom scrubber**: Click or drag the 56px statusbar zoom track to adjust grid thumbnail size smoothly (double-click to reset; tooltip shows current pixel size; persists UI preferences on mouse-up only).
- **Settings popover diagnostics & thumbnail cache controls**: Added a collapsed-by-default **Media tools** row (async detection of `ffmpeg`, `ffprobe`, `ffmpegthumbnailer`, `magick`, `djxl`, plus `sips`/`qlmanage` on macOS, with summary count and expandable per-tool status), async thumbnail cache usage display with a safety-guarded **Clear** action (strictly scoped to `.taggy/local/thumbs/`), and preservation/display of custom non-preset `eager_hash_mb` values.
- **OS integration metadata & CI `ffmpeg`**: Added Windows `VERSIONINFO` (synced to `Cargo.toml`) and a merged `taggy.manifest` (`longPathAware`, `PerMonitorV2, PerMonitor`, preserving `gpui`'s `SegmentHeap` and Common-Controls v6, applied via `mt.exe` on release builds), Linux `.desktop` `MimeType=inode/directory;`, macOS `Info.plist` `LSApplicationCategoryType` and `public.folder` `CFBundleDocumentTypes`, and `ffmpeg` in Ubuntu CI for real synthetic video thumbnail/probe/query tests.

### Changed

- **Direct ascending/descending sorting for Name, Size, and Modified**: Extended `SortOrder` to 6 variants (`NameAsc`/`NameDesc`, `SizeAsc`/`SizeDesc`, `ModifiedAsc`/`ModifiedDesc`) with `Option`-aware comparisons keeping directories/missing entries cleanly separated from 0-byte files and negative timestamps. List column headers and the inline Grid statusbar sort strip (`Name`, `Size`, `Date`) now toggle direction directly with `↑`/`↓` on the active column, replacing the cycling `A-Z`/`Z-A`/`Size`/`Date` button.
- **Query quick-filter chips**: Added `dur:` to the search bar quick-filter chips.

### Refactored

- **Codebase modularization**: Split oversized monoliths in `taggy-core` (`db`, `query`, `reconciler`, `workspace`) and `taggy-app` (`state`, `preview`, `views/{overlays,file_list,sidebar,preview_drawer}`) into cohesive submodules with zero behavior change, centralized inline SVG icon constants into `views/icons.rs`, and moved the global `TAG_DRAG_ACTIVE` static onto `TaggyApp.dragging_tag`.

## [0.4.1] - 2026-12-26

Cross-platform path handling, L2 inode-reuse reconciliation hardening, and CI test reliability fixes.

### Fixed

- **L2 OS file ID inode-reuse corroboration**: Replaced the negative collision check in `reconciler.rs` with positive `is_valid_l2_move_candidate` verification across `Missing`/`Present` entries, large files without `content_hash`, rename+edit affinity, and directory signatures so OS inode reuse (e.g., Linux `ext4`/`tmpfs`) cannot steal tags onto unrelated unmanaged files or resurrect `Missing` entries.
- **Host-OS vs. Windows path prefix separation**: Extracted host-independent `strip_windows_prefix_str` in `path.rs` (gated with `#[cfg(any(windows, test))]`) while keeping POSIX `strip_workspace_prefix` strictly native so Unix filenames containing `:` or `\` are preserved cleanly.
- **Test user-config isolation**: Added `AppRuntimeConfig::persist_user_config` (`true` in production, `false` in tests) so parallel `taggy-app` tests no longer share and overwrite on-disk `test-ui.toml` / `test-recent.toml`, fixing the `thumbnail_pool_bounds_concurrency_and_drops_stale_off_viewport_jobs` flake across Windows, macOS, and Linux.
- **Canonical poster path assertion**: Compared the preview video poster path against `thumbs_dir(ws.root())` instead of uncanonicalized `dir.path()` in `refresh_preview_uses_ram_media_meta_cache_first_and_debounces_rapid_navigation`, fixing failures on Windows (`RUNNER~1` vs `runneradmin`) and macOS (`/var` vs `/private/var`).

## [0.4.0] - 2026-12-26

Removed audio playback and waveform previews, migrated to SQLite schema v5 with workspace advisory locking, and landed comprehensive data integrity, cross-platform, media safety, performance, and UI/UX fixes.

### Removed

- **Audio playback, auto-audition, and waveform preview**: Removed `AudioPlayer`, external audio player subprocess backends (`ffplay`, `afplay`, `pw-play`, `paplay`, `aplay`, and Windows PowerShell `Media.SoundPlayer`), the auto-audition setting/command, static waveform decoding, and the `symphonia` dependency tree (18 crates removed from `Cargo.lock`). Audio files remain visually distinguishable via icons and still open in the system default app on `Enter`; `Space` on audio files is now a no-op.

### Added

- **Zero-dependency local logging and crash diagnostics**: Added a rolling local file logger (`taggy.log`) and panic hook (`crash.log`), and surfaced warning/error toasts for workspace lock contention, watcher startup/limit failures, database errors, and config save errors.

### Changed

- **SQLite schema v5 (one-way migration with automatic backup)**: Recreated `local_file_ids` with `FOREIGN KEY (entry_id) REFERENCES entries(id) ON DELETE CASCADE`, dropped 4 unused secondary `entries` indexes (`idx_entries_rel_path`, `idx_entries_status`, `idx_entries_quick_hash`, `idx_entries_content_hash`), and added automatic pre-migration `VACUUM INTO` `.bak` snapshots plus post-migration `PRAGMA foreign_key_check`. Existing v4 workspaces migrate automatically on open (saving `taggy.sqlite.v4.bak`), and **cannot be opened by `0.3.0` or earlier**.
- **Workspace advisory lock & WAL safety**: Opening a workspace now acquires an exclusive lock (`.taggy/local/workspace.lock`) via `std::fs::File::try_lock()` and refuses concurrent Taggy instances on the same workspace; checks `PRAGMA data_version` before writes to reload external DB changes; checkpoints WAL (`TRUNCATE`) on clean close; and ignores `taggy.sqlite-wal` / `taggy.sqlite-shm` in `.taggy/.gitignore`.
- **CI**: Enforced `--locked` builds/tests and `clippy -- -D warnings` in `.github/workflows/ci.yml`.

### Fixed

- **SQLite & reconciler integrity**: Set `PRAGMA busy_timeout = 5000` before `WAL`, switched write transactions to `BEGIN IMMEDIATE`, made reconciler `entries` / `local_file_ids` / `local_media_meta` updates atomic inside `apply_domain_patch`, fixed `relink_missing` antichain pruning and target ID validation, switched TOML config saves to atomic temp-file writes, rebased Undo/Redo paths on reconciler/move updates, added orphan `local_media_meta` pruning, and guarded async `verify_managed` against concurrent renames.
- **Windows & cross-platform paths/platform**: Normalized Windows `\\?\` verbatim canonical paths via `dunce` (fixing Relink picker, clipboard copy, external drag, and recent workspaces), replaced `explorer /select` with Win32 `SHOpenFolderAndSelectItems`, attached the parent console for Windows release `--version` / `--help` output, validated restored window bounds against active displays (fixing negative-coordinate, 5K, and disconnected monitors), and guarded against descendant self-moves, invalid/reserved filenames, and case-sensitivity mismatches on Windows/macOS.
- **Watcher & reconciler resilience**: Added `WatchEvent::RescanNeeded` recovery on overflow/errors, enabled native recursive FSEvents on macOS, cached nested-workspace prefixes, prioritized Windows L2 OS file ID candidates instead of full-workspace handle scans, made `DirSignature` resilient to broken symlinks and permission errors, and restarted the watcher/rescan when `ignore_patterns` change.
- **Media preview & subprocess safety**: Added pixel-dimension header checks and dimension-based downscaling for preview and lightbox decoding, 1 MiB subprocess pipe caps, Win32 Job Object / Unix process-group termination on timeout, safe temporary filename staging for `magick`, unique thumbnail temp suffixes, and stale temp-file cleanup.
- **Performance & responsiveness**: Made `probe_new_entry` stat-only, eliminated `sort_browse_items` comparator allocations, added an incremental fast path for `DomainState::apply_patch`, deduplicated `IndexStore` caches with precomputed folder child counts and CoW patch buffering, added a bounded LIFO thumbnail worker pool with LRU thumbnail caching and debounced previews, and offloaded blocking filesystem, reveal, and trash operations from the UI thread.
- **Query & UI/UX fixes**: Evaluated `date:` query bounds in local timezone via `jiff`, made clicking the active directory idempotent, synced modal scroll position with keyboard cursor movement, stopped status bar reconcile clicks from wiping valid thumbnail caches, standardized Undo toasts across all undoable mutations (with 8s error toast duration), guarded async preview metadata writes and thumb tracking by epoch, and replaced `#[cfg(test)]` pipeline forks with injectable runtime config.

## [0.3.0] - 2026-12-25

Identity-first reconciliation, content-addressed thumbnail caching, SQLite schema v4, dependency updates, and Nix packaging fixes.

### Changed

- **SQLite schema v4 (one-way migration)**: Replaced the table-level `UNIQUE(rel_path)` constraint on `entries` with a partial unique index `WHERE status = 'present'` so a `present` entry and a `missing` entry can coexist at the same path. Existing v3 workspaces migrate automatically on open and preserve `entry_tags`, but **cannot be opened by `0.2.0` or earlier**.
- **Content-addressed thumbnails**: Keyed disk thumbnail caches by `BLAKE3` quick hash (`th_<hash>` for images, `vt_<hash>` for videos, with fallback on read error) and validated in-memory thumbnail cache entries against `(size, mtime_ms)`.
- **Dependencies**: Updated `gpui-kit` to `1.1.0` and refreshed compatible crate dependencies (`notify`, `thiserror`, `uuid`, and transitive crates); updated Nix `fenix` and `rust-analyzer-src` inputs in `flake.lock`.

### Fixed

- **Identity-first reconciliation**: Verified managed entries by OS file ID ownership and content/structure fingerprints (`size` + `quick_hash` + `content_hash` / `DirSignature`) instead of trusting `rel_path` alone. Removed blind path matching before L2/L3 tracking so deleting `2` and renaming `3 → 2` (or swapping two managed files) preserves each file's identity and tags, and prevents `missing` entries from resurrecting onto unrelated files. Atomic in-place saves remain preserved via a fallback only for previously `present` entries whose path is unclaimed.
- **Present/missing coexistence and media metadata swaps**: Kept `present` and `missing` entries separated in directory browsing, queries, and undo path-conflict checks, and renamed `local_media_meta` via a two-phase temporary sentinel during multi-file moves so swaps do not overwrite each other's metadata. Recomputed fingerprints on `relink_missing`.
- **Watcher, rescan, and thumbnail invalidation**: Invalidated thumbnail and media caches on filesystem events, reconciles, renames, moves, and deletes; prevented stale in-flight scans from consuming a pending reconcile; and triggered recovery reconciliation when new files appear while `missing` entries exist.
- **Nix flake packaging**: Added `pkgs.sqlite` to `buildInputs` and disabled rustc's bundled `rust-lld` (`-C linker-features=-lld`) so dynamic libraries receive Nix store `RUNPATH` entries.

## [0.2.0] - 2026-12-24

Runtime dark/light theme system, integrated titlebar and UI redesign, media lightbox, inline editing, settings popover, and query/batch tagging upgrades.

### Added

- **Runtime dark/light theme system**: Switch between **System**, **Dark**, and **Light** themes at runtime via the settings popover or command palette, persisted in UI preferences.
- **Media lightbox**: Full-screen overlay viewer (`Space` on images, videos, or text files) with previous/next navigation, image zoom modes (`Fit` / `100%` / `150%`), and inline tag pills.
- **Settings popover (`Ctrl+,` / `Cmd+,`)**: Quick status bar access to theme preference, audio auto-audition toggle, workspace ignore patterns, and eager hash size limit.
- **Inline editing, popovers, and toasts**: Create and rename tags, files, and folders inline; manage tag colors, tag filter chips, and recent workspaces through lightweight popovers; added toast notifications with quick Undo actions.
- **Query `OR` keyword, `#tag` prefix, and atomic batch tag operations**: Support uppercase `OR` alongside `|`, quoted literal text search (`"..."`), explicit `#tag` / `=#tag` / `-#tag` / `-=#tag` syntax, and single-transaction/single-Undo multi-tag, batch untag, and batch tag-promotion operations in `taggy-core`.

### Changed

- **Integrated titlebar, responsive panes, and steady statusbar**: Adopted an integrated window titlebar, responsive overlay drawers for narrow windows, and a redesigned status bar with workspace counts and settings trigger.
- **Comprehensive UI redesign**: Redesigned the welcome screen, sidebar, file list, thumbnail grid cards, and inspector drawer (including multi-select tag editing).
- **Streamlined launcher and updated shortcuts**: Unified Commands, Quick Jump, and Recent Workspaces in the launcher modal, and updated navigation and view shortcuts (`Ctrl/Cmd+1` List View, `Ctrl/Cmd+2` Grid View, `[` / `]` Tags/Folders sidebar, `Ctrl/Cmd+I` or `i` Toggle Inspector, `Ctrl/Cmd+,` Settings, `Space` Lightbox / audio audition, plus `h`/`j`/`k`/`l` navigation).

### Fixed

- **Hover control prepaint panic**: Fixed a GPUI prepaint panic triggered by hover-revealed tag pill actions and sidebar divider controls.
- **Subfolder preview sync and layout polish**: Keep preview and lightbox synced with the focused entry when entering subfolders or changing queries, and fixed search bar width and folder card tone.
- **Interaction and focus audit fixes**: Resolved edge cases across inline editing, popover dismissal, lightbox navigation, titlebar controls, and shortcut isolation while text inputs are focused.

## [0.1.1] - 2026-12-22

UI polish, grid browsing enhancements, and post-0.1.0 bug fixes.

### Added

- **Grid zoom and thumbnail fit controls**: Adjust grid card size via topbar controls or `Ctrl/Cmd` + `=` / `-` / `0`, and toggle between Contain (fit) and Cover (fill) thumbnail modes, persisted in UI preferences.
- **Vertical scrollbars**: Added vertical scrollbars across the file list, thumbnail grid, sidebar tag/folder trees, preview drawer, and modals.
- **Grid media badges and interactive tag dots**: Show media format badges and interactive tag dots directly on grid cards.
- **Sidebar smart views and folder expand detection**: Added **All Files**, **Untagged**, and **Missing** smart filter entries in the tag sidebar, and check subdirectory presence for accurate folder tree chevrons.

### Changed

- **Topbar and preview drawer polish**: Replaced the view toggle with a segmented List/Grid control, refined filter chips, and polished the preview header, audio transport, metadata layout, tags footer, and loading spinners.
- **Sidebar and file list typography**: Refined typography, monospace item counts, tag count formatting, and tree indent guides.
- **Modals, menus, and theme tokens**: Synced `gpui_kit` theme tokens with the Taggy palette, lightened menu shortcut styling, streamlined launcher modals, and refined QuickTag indicators, missing-entry menu actions, and command labels.

### Fixed

- **Local timezone timestamps**: Format file modification times in the local timezone instead of UTC.
- **QuickTag `Tab` autocompletion**: Handle `Tab` / `Shift+Tab` through a dedicated modal action so autocompletion no longer moves focus away from the input.
- **File list and grid layout**: Keep filenames visible and align the tags column, remove permanent trailing gaps in tag pills, and align the grid scrollbar flush with the pane edge.
- **Empty workspace and visual glitches**: Clean up the topbar and pane layout when no workspace is open, render the query syntax hint above the workspace pane, replace the hashtag-like image icon with a picture glyph, and show a live color swatch instead of a double `#` in the recolor modal.

## [0.1.0] - 2026-12-21

Initial public release of Taggy.

### Added

- **Local-first SQLite workspaces**: Self-contained `.taggy/` workspace storage (`taggy.sqlite` + `config.toml`) with schema version protection and multi-step Undo/Redo for tag operations.
- **Hierarchical tag library**: Tree-structured tags with antichain semantics, custom tag colors, collapsible sibling dividers, tag merge/reparent/reorder, and recently used tag prioritization in the quick tag modal.
- **Search and filter engine**: Structured query syntax supporting tag subtrees, direct/negated tags, extensions, file size ranges, modification dates, image resolutions and orientations, entry types, untagged items, and missing entries.
- **Virtualized desktop UI (GPUI)**: Dark-themed list and thumbnail grid views, tag and folder sidebar modes, recent workspace switcher, command palette, quick jump, context menus, and external file drag-and-drop.
- **Integrated media preview drawer**: Native image and JPEG XL previews, text snippets, audio waveform rendering with inline playback/seeking, and video thumbnails/metadata via optional external media tools (`ffmpeg`, `ffprobe`, `ffplay`, `ffmpegthumbnailer`, `magick`, `djxl`).
- **Filesystem watcher and reconciler**: Background parallel workspace scanning, live file watching, and move/rename reconciliation using OS file IDs and BLAKE3 hashes.
- **Packaging and polish**: `taggy` binary target, `--version`/`--help` CLI flags, dynamic window titles, desktop app icon assets (`.svg`, `.png`, `.ico`) with embedded Windows icon resource, and MIT licensing.

### Notes

- Prebuilt binaries (when distributed) are currently unsigned; Windows SmartScreen or macOS Gatekeeper may prompt on first launch.
- Taggy is an early-stage, rapidly iterating project. Back up important files before relying on it for critical workflows.
