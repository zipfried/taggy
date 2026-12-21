# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
