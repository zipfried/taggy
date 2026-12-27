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
> **开发阶段声明**：这是一个 Vibe Coding 项目，目前正处于高速迭代期（`0.5.1`）。尽管 Taggy 的所有元数据均保存在独立的 `.taggy/` 目录中、不会主动移动或修改你的文件，**依然强烈建议谨慎用于重要文件，并做好备份**。

## 简介

Taggy 让你无需改动原有的文件夹结构，即可为本地音频采样、图片、视频及通用文件建立层级标签体系。任意本地目录都可初始化为一个工作区，所有标签库与索引数据均独立存放在该目录的 `.taggy/` 文件夹内。

## 核心特性

- **非侵入式本地存储**：权威标签数据、文件索引与本地缓存统一保存在 `.taggy/taggy.sqlite`，工作区忽略规则与配置保存在 `.taggy/config.toml`。
- **层级标签与反链语义**：支持树状父子标签、可折叠侧边栏分组线与可搜索的标签别名。给文件打上子标签时自动归属其祖先分类；按父标签筛选默认包含子孙标签，也可使用 `=tag` 仅匹配直接标签。
- **高效浏览、检视与预览灯箱**：支持虚拟化列表与可缩放网格缩略图视图、保存视图、按工作区持久化 UI 状态、实时扫描进度与智能视图计数、运行时跟随系统/深色/浅色主题切换、中英文界面（`en` / `zh-CN`）、后台并行扫描、文件系统监听、检视器抽屉（支持多选批量标签管理）以及支持滚轮缩放、拖拽平移与仅媒体步进的全屏 Lightbox 预览灯箱（`Space`），覆盖图片与 JPEG XL 原生解码、视频封面与时长/分辨率探针、文本片段预览。
- **稳健的文件追踪**：结合操作系统文件 ID 与 BLAKE3 哈希自动追踪重命名或移动的文件，支持路径通配 `ignore_patterns`，并标记缺失条目与智能重关联候选以便重新关联或清理。
- **键盘优先操作**：支持快速打标弹窗（`t`，优先推荐最近使用的标签）、键盘驱动的搜索补全浮层、行内新建与重命名、统一启动器（命令面板 `Ctrl+K` / `Cmd+K`，内置目录转标签、标签树 JSON 导入/导出与重复文件查找；快速跳转 `Ctrl+P` / `Cmd+P`；最近工作区）、设置浮层（`Ctrl+,` / `Cmd+,`）、桌面级选择与导航历史（框选、`Esc` 清空选择、`Alt+←`/`Alt+→` 与鼠标侧键）、多选原子批量打标、外部拖入/拖出以及多步撤销/重做。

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

文件浏览、打标、常见图片与 JPEG XL 解码均开箱即用，不依赖外部程序。若 `PATH` 中安装了以下工具，可启用更多媒体能力：

| 工具 | 用途 |
| :--- | :--- |
| `ffmpeg` / `ffprobe` | 视频缩略图、视频时长与分辨率读取、AVIF/HEIC 回退解码 |
| `ffmpegthumbnailer` | 更快的视频缩略图生成（存在时优先于 `ffmpeg`） |
| `magick` / `djxl` | 特殊图片格式（AVIF、HEIC、HEIF、JXL）的回退解码 |

macOS 下会自动使用 `sips`、`qlmanage` 作为回退。

## 搜索语法

搜索栏支持普通关键词、标签与结构化过滤条件组合（空格表示 AND，支持 `|` 或 `OR`、`(...)` 括号分组、任意条件/分组前加 `-` 取反，双引号 `"..."` 按纯文本字面匹配）：

| 语法 | 说明 |
| :--- | :--- |
| `drums` / `#drums` / `=drums` | 匹配标签子树 / 显式标签 / 仅匹配直接标签 |
| `-drums` / `-#drums` / `-=drums` | 排除标签子树 / 显式标签 / 排除直接标签 |
| `-(a \| b)` / `-ext:tmp` | 对括号分组或任意结构化过滤条件取反 |
| `path:audio` / `dir:kicks` / `name:snare` | 按相对路径、目录名或文件名匹配 |
| `tags:>2` / `tags:0` / `tagged` / `untagged` | 按标签数量、已打标或未打标条目过滤 |
| `ext:wav,flac` / `-ext:tmp` | 按扩展名包含或排除 |
| `size:>10m` / `size:100k..5m` | 按文件大小区间过滤 |
| `date:7d` / `date:2026` | 按修改时间过滤 |
| `res:>=1920x1080` / `res:4k` | 按图片分辨率过滤 |
| `orientation:landscape` | 按图片方向过滤（`portrait` / `landscape` / `square`） |
| `dur:<30s` / `dur:1m..5m` | 按视频时长过滤（支持 `ms`、`s`、`m`、`h` 及 `mm:ss` / `hh:mm:ss`） |
| `type:file` / `type:dir` | 按文件或目录类型过滤 |
| `is:duplicate` | 仅显示存在重复内容哈希的条目 |
| `status:missing` | 仅显示磁盘上已缺失的追踪条目 |

## 常用快捷键

macOS 下请将 `Ctrl` 替换为 `Cmd`。

| 快捷键 | 功能 |
| :--- | :--- |
| `Ctrl+K` | 命令面板 |
| `Ctrl+P` | 快速跳转（文件、目录、`#标签`） |
| `Ctrl+F` 或 `/` | 聚焦搜索栏 |
| `t` | 为选中项快速打标 |
| `Space` | 打开预览灯箱（图片/视频/文本）/ 进入目录 |
| `Ctrl+I` 或 `i` | 开关检视器抽屉 |
| `Enter` | 打开选中文件或进入目录 |
| `Backspace` | 返回上级目录 |
| `Alt+←` / `Alt+→` | 目录历史后退 / 前进（同时支持鼠标侧键） |
| `Shift+←` / `Shift+→` | 网格视图下横向扩展选择 |
| `Esc` | 关闭浮层或清空选择 |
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
      workspace.lock     # 防止多实例同时写入的工作区锁
```

## 开源协议

基于 [MIT License](LICENSE) 发布。

内置字体（`IBM Plex Sans`、`IBM Plex Mono` 与 `Source Han Sans SC`）基于 SIL Open Font License 1.1 协议分发，详见 [OFL-IBM-Plex.txt](assets/fonts/OFL-IBM-Plex.txt) 与 [OFL-Source-Han-Sans.txt](assets/fonts/OFL-Source-Han-Sans.txt)。
