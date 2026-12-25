<p align="center">
  <img src="assets/icon.png" alt="Taggy" width="96" height="96">
</p>

<h1 align="center">Taggy</h1>

<p align="center">
  A fast, local-first desktop file and media tagger built with Rust and GPUI.
</p>

<p align="center">
  English | <a href="README.zh-CN.md">简体中文</a>
</p>

---

> [!CAUTION]
> **Early-stage, vibe-coded project**: Taggy is being built through rapid AI-assisted iteration and is currently at `0.3.0`. Although all workspace metadata is stored separately inside `.taggy/` (Taggy does not move or modify your files unless you explicitly rename or trash them), **please be cautious when using it on important files and keep backups**.

## Overview

Taggy lets you organize local directories of audio samples, images, videos, and general files with hierarchical tags without restructuring your folders. Any directory can be initialized as a workspace, storing its tag library and index in a single self-contained `.taggy/` folder.

## Features

- **Non-invasive local storage**: Stores authoritative tags, entries, and caches in `.taggy/taggy.sqlite` alongside your files, with a per-workspace `.taggy/config.toml`.
- **Hierarchical tags with antichain semantics**: Organize tags into trees and collapsible sidebar dividers. Tagging a file with a more specific child tag automatically implies its ancestors; filtering a parent tag includes its subtree, or use `=tag` for direct matches only.
- **Fast browsing, previews, and lightbox**: Virtualized list and resizable thumbnail grid views, runtime System/Dark/Light themes, background directory scanning, file-system watching, an inspector drawer (including multi-select tag editing), and a full-screen lightbox viewer (`Space`) alongside image (including JPEG XL, AVIF/HEIC via CLI fallback), video poster/metadata, audio waveform/audition, and text previews.
- **Resilient file tracking**: Reconciles renamed or moved files using OS file IDs and BLAKE3 hashes, and surfaces missing entries for relinking or cleanup.
- **Keyboard-first workflow**: Quick tag modal (`t`) with recently used tag prioritization, inline rename/create, unified launcher for command palette (`Ctrl+K` / `Cmd+K`), quick jump (`Ctrl+P` / `Cmd+P`), and recent workspaces, settings popover (`Ctrl+,` / `Cmd+,`), multi-select atomic batch tagging, external drag-and-drop, and multi-step Undo/Redo.

## Building from Source

Taggy requires a recent stable Rust toolchain supporting Rust Edition 2024.

```sh
git clone https://github.com/zipfried/taggy.git
cd taggy
cargo build --release
```

The compiled binary is output to `target/release/taggy` (`target\release\taggy.exe` on Windows).

### Nix (Linux)

Run directly with Nix Flakes, or enter the development shell (with Wayland/X11/Vulkan/font libraries and `ffmpeg`):

```sh
nix run github:zipfried/taggy
# or build locally
nix build
# or enter the dev shell
nix develop
```

### Usage

Launch the app directly or pass a directory path:

```sh
taggy
taggy /path/to/workspace
taggy --version
```

## Optional Runtime Tools

Core file browsing, tagging, standard image previews, JPEG XL decoding, and audio waveform rendering work out of the box with no external dependencies. Installing the following optional CLI tools on your `PATH` enables additional media features:

| Tool | Purpose |
| :--- | :--- |
| `ffmpeg` / `ffprobe` | Video thumbnails, video duration and resolution probing, fallback decoding for AVIF/HEIC |
| `ffmpegthumbnailer` | Faster video thumbnail generation (preferred over `ffmpeg` when available) |
| `ffplay` | Seeking during audio preview playback, and non-WAV audio audition on Windows |
| `magick` / `djxl` | Fallback decoding for exotic image formats (AVIF, HEIC, HEIF, JXL) |

On macOS, `afplay`, `sips`, and `qlmanage` are used automatically as fallbacks. On Linux, `pw-play`, `paplay`, and `aplay` are used before falling back to `ffplay`.

## Query Syntax

Combine plain text, tags, and structured filters in the search bar (space-separated AND, `|` or `OR` supported, `"..."` for literal text):

| Syntax | Description |
| :--- | :--- |
| `drums` / `#drums` / `=drums` | Match tag subtree / explicit tag / direct tag only |
| `-drums` / `-#drums` / `-=drums` | Exclude tag subtree / explicit tag / direct tag |
| `ext:wav,flac` / `-ext:tmp` | Include or exclude file extensions |
| `size:>10m` / `size:100k..5m` | Filter by file size |
| `date:7d` / `date:2026` | Filter by modification time |
| `res:>=1920x1080` / `res:4k` | Filter by image resolution |
| `orientation:landscape` | Filter by image orientation (`portrait`, `landscape`, `square`) |
| `type:file` / `type:dir` | Filter by entry kind |
| `untagged` | Show entries with no tags |
| `status:missing` | Show tracked entries missing from disk |

## Keyboard Shortcuts

On macOS, replace `Ctrl` with `Cmd`.

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+K` | Command palette |
| `Ctrl+P` | Quick jump (files, folders, `#tags`) |
| `Ctrl+F` or `/` | Focus search bar |
| `t` | Quick tag selected items |
| `Space` | Open lightbox (image/video/text) / play-pause audio / enter folder |
| `Ctrl+I` or `i` | Toggle inspector drawer |
| `Enter` | Open selected file or enter folder |
| `Backspace` | Go to parent directory |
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

## Workspace Layout

```text
<workspace>/
  .taggy/
    config.toml          # Workspace settings and ignore patterns
    taggy.sqlite         # Authoritative tags, tracked entries, and local caches
    local/
      thumbs/            # Bounded LRU thumbnail cache
```

## License

Released under the [MIT License](LICENSE).
