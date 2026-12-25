# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
