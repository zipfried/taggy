<p align="center">
  <img src="assets/icon.png" alt="Taggy" width="96" height="96">
</p>

<h1 align="center">Taggy</h1>

<p align="center">
  基于 Rust 与 GPUI 构建的本地优先桌面文件与媒体标签管理工具。
</p>

<p align="center">
  <a href="README.md">English</a> | 简体中文
</p>

---

> [!CAUTION]
> **开发阶段声明**：这是一个 Vibe Coding 项目，目前正处于高速迭代期（`0.3.0`）。尽管 Taggy 的所有元数据均保存在独立的 `.taggy/` 目录中、不会主动移动或修改你的文件，**依然强烈建议谨慎用于重要文件，并做好备份**。

## 简介

Taggy 让你无需改动原有的文件夹结构，即可为本地音频采样、图片、视频及通用文件建立层级标签体系。任意本地目录都可初始化为一个工作区，所有标签库与索引数据均独立存放在该目录的 `.taggy/` 文件夹内。

## 核心特性

- **非侵入式本地存储**：权威标签数据、文件索引与本地缓存统一保存在 `.taggy/taggy.sqlite`，工作区忽略规则与配置保存在 `.taggy/config.toml`。
- **层级标签与反链语义**：支持树状父子标签与可折叠侧边栏分组线。给文件打上子标签时自动归属其祖先分类；按父标签筛选默认包含子孙标签，也可使用 `=tag` 仅匹配直接标签。
- **高效浏览、检视与预览灯箱**：支持虚拟化列表与可缩放网格缩略图视图、运行时跟随系统/深色/浅色主题切换、后台并行扫描、文件系统监听、检视器抽屉（支持多选批量标签管理）以及全屏 Lightbox 预览灯箱（`Space`），覆盖图片与 JPEG XL 原生解码、视频封面与时长/分辨率探针、音频波形与内联试听、文本片段预览。
- **稳健的文件追踪**：结合操作系统文件 ID 与 BLAKE3 哈希自动追踪重命名或移动的文件，并标记缺失条目以便重新关联或清理。
- **键盘优先操作**：支持快速打标弹窗（`t`，优先推荐最近使用的标签）、行内新建与重命名、统一启动器（命令面板 `Ctrl+K` / `Cmd+K`、快速跳转 `Ctrl+P` / `Cmd+P`、最近工作区）、设置浮层（`Ctrl+,` / `Cmd+,`）、多选原子批量打标、外部拖拽以及多步撤销/重做。

## 从源码构建

需要支持 Rust Edition 2024 的较新稳定版 Rust 工具链。

```sh
git clone https://github.com/zipfried/taggy.git
cd taggy
cargo build --release
```

编译产物位于 `target/release/taggy`（Windows 下为 `target\release\taggy.exe`）。

### Nix (Linux)

支持通过 Nix Flakes 直接运行，或进入已配置好图形/字体开发依赖与 `ffmpeg` 的开发环境：

```sh
nix run github:zipfried/taggy
# 或本地构建
nix build
# 或进入开发环境
nix develop
```

### 运行方式

直接启动，或传入目录路径打开指定工作区：

```sh
taggy
taggy /path/to/workspace
taggy --version
```

## 可选外部依赖

文件浏览、打标、常见图片与 JPEG XL 解码、音频波形生成均开箱即用，不依赖外部程序。若 `PATH` 中安装了以下工具，可启用更多媒体能力：

| 工具 | 用途 |
| :--- | :--- |
| `ffmpeg` / `ffprobe` | 视频缩略图、视频时长与分辨率读取、AVIF/HEIC 回退解码 |
| `ffmpegthumbnailer` | 更快的视频缩略图生成（存在时优先于 `ffmpeg`） |
| `ffplay` | 音频试听进度条拖动，以及 Windows 下非 WAV 格式音频试听 |
| `magick` / `djxl` | 特殊图片格式（AVIF、HEIC、HEIF、JXL）的回退解码 |

macOS 下会自动使用 `afplay`、`sips`、`qlmanage` 作为回退；Linux 下音频试听会依次尝试 `pw-play`、`paplay`、`aplay`，最后回退到 `ffplay`。

## 搜索语法

搜索栏支持普通关键词、标签与结构化过滤条件组合（空格表示 AND，支持 `|` 或 `OR`，双引号 `"..."` 按纯文本字面匹配）：

| 语法 | 说明 |
| :--- | :--- |
| `drums` / `#drums` / `=drums` | 匹配标签子树 / 显式标签 / 仅匹配直接标签 |
| `-drums` / `-#drums` / `-=drums` | 排除标签子树 / 显式标签 / 排除直接标签 |
| `ext:wav,flac` / `-ext:tmp` | 按扩展名包含或排除 |
| `size:>10m` / `size:100k..5m` | 按文件大小区间过滤 |
| `date:7d` / `date:2026` | 按修改时间过滤 |
| `res:>=1920x1080` / `res:4k` | 按图片分辨率过滤 |
| `orientation:landscape` | 按图片方向过滤（`portrait` / `landscape` / `square`） |
| `type:file` / `type:dir` | 按文件或目录类型过滤 |
| `untagged` | 仅显示未打标条目 |
| `status:missing` | 仅显示磁盘上已缺失的追踪条目 |

## 常用快捷键

macOS 下请将 `Ctrl` 替换为 `Cmd`。

| 快捷键 | 功能 |
| :--- | :--- |
| `Ctrl+K` | 命令面板 |
| `Ctrl+P` | 快速跳转（文件、目录、`#标签`） |
| `Ctrl+F` 或 `/` | 聚焦搜索栏 |
| `t` | 为选中项快速打标 |
| `Space` | 打开预览灯箱（图片/视频/文本）/ 音频播放暂停 / 进入目录 |
| `Ctrl+I` 或 `i` | 开关检视器抽屉 |
| `Enter` | 打开选中文件或进入目录 |
| `Backspace` | 返回上级目录 |
| `F2` | 行内重命名选中文件或目录 |
| `Delete`（macOS 为 `Cmd+Backspace`） | 将选中项移入回收站 |
| `Ctrl+Z` / `Ctrl+Shift+Z`（`Ctrl+Y`） | 撤销 / 重做标签操作 |
| `Ctrl+1` / `Ctrl+2` | 切换列表视图 / 网格视图 |
| `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | 网格缩略图放大 / 缩小 / 重置 |
| `Ctrl+B` | 开关侧边栏 |
| `[` / `]` | 切换标签侧边栏 / 目录侧边栏 |
| `Ctrl+,` | 打开设置浮层 |
| `Ctrl+Shift+N` / `Ctrl+Shift+T` | 新建目录 / 新建标签 |
| `Ctrl+C` / `Ctrl+Shift+C` | 复制文件到剪贴板 / 复制纯文本路径 |
| `Ctrl+Alt+R` | 在系统文件管理器中定位 |
| `Ctrl+R` 或 `F5` | 重新扫描并校验工作区 |

## 工作区目录结构

```text
<workspace>/
  .taggy/
    config.toml          # 工作区配置与忽略规则
    taggy.sqlite         # 权威标签库、追踪条目与本地缓存
    local/
      thumbs/            # 带容量上限的缩略图缓存
```

## 开源协议

基于 [MIT License](LICENSE) 发布。
