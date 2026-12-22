# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
