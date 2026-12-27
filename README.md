<p align="center">
  <img src="assets/icon.png" alt="Taggy" width="88" height="88">
</p>

<h1 align="center">Taggy</h1>

<p align="center">
  <strong>A fast, local-first desktop file and media tagger built with Rust and GPUI.</strong>
</p>

<p align="center">
  <a href="https://github.com/zipfried/taggy/releases"><img src="https://img.shields.io/github/v/release/zipfried/taggy?style=flat-square" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue?style=flat-square" alt="MIT License"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-lightgrey?style=flat-square" alt="Platforms">
</p>

<p align="center">
  English | <a href="README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/hero-en-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/screenshots/hero-en-light.png">
    <img src="assets/screenshots/hero-en-dark.png" alt="Taggy main workspace view with hierarchical tags, thumbnail grid, and inspector" width="100%">
  </picture>
</p>

> [!CAUTION]
> **Early-stage, vibe-coded project**: Taggy is being built through rapid AI-assisted iteration and is currently at `0.5.1`. Although all workspace metadata is stored separately inside `.taggy/` (Taggy does not move or modify your files unless you explicitly rename or trash them), **please be cautious when using it on important files and keep backups**.

---

## Overview

Taggy lets you organize local directories of audio samples, images, videos, and general files with **hierarchical tags** without restructuring your folders. Any directory can be initialized as a self-contained workspace, storing its tag library, index, and thumbnail cache in a single `.taggy/` folder alongside your files.

## Highlights

### Hierarchical Tags & Non-Invasive Storage
- **Antichain tag trees**: Organize tags into trees with collapsible sidebar dividers and searchable tag aliases. Tagging a file with a specific child tag automatically implies its ancestors; filtering a parent tag includes its subtree, or use `=tag` for direct matches only.
- **Local-first & resilient**: Authoritative tags, tracked entries, and caches live in `.taggy/taggy.sqlite` with per-workspace `.taggy/config.toml` ignore rules. Renamed or moved files are reconciled automatically via OS file IDs and BLAKE3 hashes, with smart relink candidates for missing entries.

### Fast Media Browsing, Inspector & Lightbox
- Virtualized **List** and resizable **Grid** views, saved views, persisted per-workspace UI state, live scan progress, background scanning, and file-system watching.
- An **Inspector** drawer with metadata and multi-select batch tag editing, plus a full-screen **Lightbox** viewer (`Space`) with wheel zoom, drag pan, and media-only stepping across images (including native JPEG XL, AVIF/HEIC via CLI fallback), video posters/metadata, and text previews.
- Runtime **System / Dark / Light** themes and **English / 简体中文** (`en` / `zh-CN`) localization.

### Structured Search & Saved Views
Combine plain text, tags, boolean grouping, negation, and rich metadata filters in the search bar with keyboard-driven completion, then pin frequent queries as **Saved Views**:

```text
#photo orientation:landscape res:>=1920x1080
drums -loop ext:wav,flac size:<10m
-(draft | archive) tagged date:7d
```

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/search-en-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/screenshots/search-en-light.png">
    <img src="assets/screenshots/search-en-dark.png" alt="Structured search query with live completion popover" width="92%">
  </picture>
</p>

<details>
<summary><strong>Full Query Syntax Reference</strong></summary>

Space-separated AND, `|` or `OR`, `(...)` grouping, uniform `-` negation on any filter or group, and `"..."` for literal text:

| Syntax | Description |
| :--- | :--- |
| `drums` / `#drums` / `=drums` | Match tag subtree / explicit tag / direct tag only |
| `-drums` / `-#drums` / `-=drums` | Exclude tag subtree / explicit tag / direct tag |
| `-(a \| b)` / `-ext:tmp` | Negate a grouped expression or any structured filter |
| `path:audio` / `dir:kicks` / `name:snare` | Match relative path, directory, or filename |
| `tags:>2` / `tags:0` / `tagged` / `untagged` | Filter by tag count, tagged entries, or untagged entries |
| `ext:wav,flac` / `-ext:tmp` | Include or exclude file extensions |
| `size:>10m` / `size:100k..5m` | Filter by file size |
| `date:7d` / `date:2026` | Filter by modification time |
| `res:>=1920x1080` / `res:4k` | Filter by image resolution |
| `orientation:landscape` | Filter by image orientation (`portrait`, `landscape`, `square`) |
| `dur:<30s` / `dur:1m..5m` | Filter by video duration (`ms`, `s`, `m`, `h`, or `mm:ss` / `hh:mm:ss`) |
| `type:file` / `type:dir` | Filter by entry kind |
| `is:duplicate` | Show entries sharing duplicate content hashes |
| `status:missing` | Show tracked entries missing from disk |

</details>

### Keyboard-First Workflow
- **Quick Tag** modal (`t`) with recently used tag prioritization, multi-select atomic batch tagging, inline rename (`F2`), and multi-step **Undo / Redo**.
- Unified launcher for **Command Palette** (`Ctrl+K` / `Cmd+K` — including Folder-to-Tag, Tag Tree JSON export/import, and Find Duplicates), **Quick Jump** (`Ctrl+P` / `Cmd+P`), and recent workspaces.
- Desktop-grade marquee selection, directory navigation history (`Alt+←` / `Alt+→` and mouse side buttons), and external drag-in / drag-out.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/quicktag-en-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/screenshots/quicktag-en-light.png">
    <img src="assets/screenshots/quicktag-en-dark.png" alt="Quick Tag modal for keyboard-driven tagging" width="92%">
  </picture>
</p>

<details>
<summary><strong>Full Keyboard Shortcuts Reference</strong></summary>

On macOS, replace `Ctrl` with `Cmd`.

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+K` | Command palette |
| `Ctrl+P` | Quick jump (files, folders, `#tags`) |
| `Ctrl+F` or `/` | Focus search bar |
| `t` | Quick tag selected items |
| `Space` | Open lightbox (image/video/text) / enter folder |
| `Ctrl+I` or `i` | Toggle inspector drawer |
| `Enter` | Open selected file or enter folder |
| `Backspace` | Go to parent directory |
| `Alt+←` / `Alt+→` | Navigate directory history back / forward (also mouse side buttons) |
| `Shift+←` / `Shift+→` | Extend selection horizontally in Grid view |
| `Esc` | Close overlay or clear selection |
| `F2` | Rename selected file or folder inline |
| `Delete` (`Cmd+Backspace` on macOS) | Move selected items to trash |
| `Ctrl+Z` / `Ctrl+Shift+Z` (`Ctrl+Y`) | Undo / Redo tag operations |
| `Ctrl+1` / `Ctrl+2` | Switch to List view / Grid view |
| `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Grid zoom in / out / reset |
| `Ctrl+B` | Toggle sidebar |
| `[` / `]` | Switch sidebar to Tags / Folders |
| `Ctrl+,` | Open settings popover |
| `Ctrl+Shift+N` / `Ctrl+Shift+T` | New folder / New tag |
| `Ctrl+C` / `Ctrl+Shift+C` | Copy files to clipboard / Copy plain paths |
| `Ctrl+Alt+R` | Reveal in system file manager |
| `Ctrl+R` or `F5` | Rescan and reconcile workspace |

</details>

---

## Installation

### Prebuilt Binaries

Download the latest release for **Windows** (`.zip`), **macOS (Apple Silicon)** (`.dmg`), or **Linux** (`.tar.gz`) from [GitHub Releases](https://github.com/zipfried/taggy/releases).

### Nix (Linux)

Run directly with Nix Flakes, or enter the development shell (with Wayland/X11/Vulkan/font libraries and `ffmpeg`):

```sh
nix run github:zipfried/taggy
# or build locally
nix build
# or enter the dev shell
nix develop
```

### Building from Source

Taggy requires a recent stable Rust toolchain supporting Rust Edition 2024.

```sh
git clone https://github.com/zipfried/taggy.git
cd taggy
cargo build --release
```

The compiled binary is output to `target/release/taggy` (`target\release\taggy.exe` on Windows).

### Usage

Launch the app directly or pass a directory path:

```sh
taggy
taggy /path/to/workspace
taggy --version
```

## Optional Runtime Tools

Core file browsing, tagging, standard image previews, and JPEG XL decoding work out of the box with no external dependencies. Installing the following optional CLI tools on your `PATH` enables additional media features:

| Tool | Purpose |
| :--- | :--- |
| `ffmpeg` / `ffprobe` | Video thumbnails, video duration and resolution probing, fallback decoding for AVIF/HEIC |
| `ffmpegthumbnailer` | Faster video thumbnail generation (preferred over `ffmpeg` when available) |
| `magick` / `djxl` | Fallback decoding for exotic image formats (AVIF, HEIC, HEIF, JXL) |

On macOS, `sips` and `qlmanage` are used automatically as fallbacks.

## Workspace Layout

```text
<workspace>/
  .taggy/
    config.toml          # Workspace settings and ignore patterns
    taggy.sqlite         # Authoritative tags, tracked entries, and local caches
    local/
      thumbs/            # Bounded LRU thumbnail cache
      workspace.lock     # Advisory single-instance lock
```

## License

Released under the [MIT License](LICENSE).

Bundled fonts (`IBM Plex Sans`, `IBM Plex Mono`, and `Source Han Sans SC`) are licensed under the SIL Open Font License 1.1; see [OFL-IBM-Plex.txt](assets/fonts/OFL-IBM-Plex.txt) and [OFL-Source-Han-Sans.txt](assets/fonts/OFL-Source-Han-Sans.txt).
