use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use image::GenericImageView;
use taggy_core::workspace_fs::thumbs_dir;

const MAX_TEXT_PREVIEW_BYTES: usize = 16 * 1024;
const THUMB_MAX_DIM: u32 = 256;
const PREVIEW_IMAGE_MAX_BYTES: u64 = 4 * 1024 * 1024;
const PREVIEW_IMAGE_MAX_DIM: u32 = 1024;
const LIGHTBOX_IMAGE_MAX_DIM: u32 = 4096;
const PREVIEW_VIDEO_MAX_DIM: u32 = 640;
const SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_THUMBS_MAX_BYTES: u64 = 256 * 1024 * 1024;
pub const DEFAULT_THUMBS_MAX_FILES: usize = 2_000;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Media helpers are console programs; suppress their console windows when
/// launched from this GUI-subsystem app on Windows.
fn hidden_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;

        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Run an external command with a wall-clock timeout, killing and reaping it if it hangs.
/// Captures stdout and stderr like `Command::output()` while avoiding pipe deadlocks.
pub fn run_command_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
) -> Option<std::process::Output> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;

    let stdout_handle = child.stdout.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(remaining.min(Duration::from_millis(10)));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };

    let stdout = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    Some(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

/// Lazily evict the oldest cached thumbnails (by modification time) until the cache directory
/// fits within both `max_bytes` and `max_files`. Safe to call from a background thread.
pub fn evict_thumbs_cache_if_needed(thumbs_dir: &Path, max_bytes: u64, max_files: usize) {
    let Ok(read_dir) = std::fs::read_dir(thumbs_dir) else {
        return;
    };

    struct EntryInfo {
        path: PathBuf,
        size: u64,
        mtime: SystemTime,
    }

    let mut entries: Vec<EntryInfo> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in read_dir.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let path = entry.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if name.contains(".tmp.") || name.contains(".cli_dec.") {
            continue;
        }
        let size = meta.len();
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        total_bytes = total_bytes.saturating_add(size);
        entries.push(EntryInfo { path, size, mtime });
    }

    let mut file_count = entries.len();
    if total_bytes <= max_bytes && file_count <= max_files {
        return;
    }

    entries.sort_by(|a, b| a.mtime.cmp(&b.mtime).then_with(|| a.path.cmp(&b.path)));

    for entry in entries {
        if total_bytes <= max_bytes && file_count <= max_files {
            break;
        }
        if std::fs::remove_file(&entry.path).is_ok() {
            total_bytes = total_bytes.saturating_sub(entry.size);
            file_count = file_count.saturating_sub(1);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    Image,
    Video,
    Audio,
    Text,
    Dir,
    Other,
}

static INIT_DECODERS: Once = Once::new();
static TOOL_CACHE: OnceLock<Mutex<HashMap<&'static str, bool>>> = OnceLock::new();

fn tool_available(name: &'static str) -> bool {
    let cache = TOOL_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(&ok) = guard.get(name)
    {
        return ok;
    }
    let found = std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| {
            let candidate = dir.join(name);
            #[cfg(windows)]
            {
                candidate.is_file() || dir.join(format!("{name}.exe")).is_file()
            }
            #[cfg(not(windows))]
            {
                candidate.is_file()
            }
        })
    });
    if let Ok(mut guard) = cache.lock() {
        guard.insert(name, found);
    }
    found
}

/// Register extra pure-Rust image format decoders (JPEG XL via `jxl-oxide`) once.
pub fn init_decoders() {
    INIT_DECODERS.call_once(|| {
        jxl_oxide::integration::register_image_decoding_hook();
    });
}

fn is_gpui_native_image(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "tif" | "tiff"
    )
}

fn file_ext_lower(path: &str) -> String {
    path.rsplit_once('.')
        .map(|(_, e)| e.to_lowercase())
        .unwrap_or_default()
}

impl PreviewKind {
    pub fn classify(rel_path: &str, is_dir: bool) -> Self {
        if is_dir {
            return Self::Dir;
        }
        let ext = file_ext_lower(rel_path);
        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "jxl" | "avif" | "heic" | "heif" | "bmp"
            | "ico" | "tif" | "tiff" | "tga" | "qoi" | "pnm" | "ppm" | "pgm" | "pbm" | "hdr"
            | "exr" => Self::Image,
            "mp4" | "mkv" | "mov" | "webm" | "avi" | "m4v" | "wmv" | "flv" | "mts" | "m2ts"
            | "mpg" | "mpeg" | "ogv" | "3gp" => Self::Video,
            "wav" | "flac" | "mp3" | "ogg" | "m4a" | "aac" => Self::Audio,
            "md" | "txt" | "rs" | "toml" | "json" | "jsonl" | "yaml" | "yml" | "csv" | "log"
            | "nix" | "sh" | "py" | "js" | "ts" | "html" | "css" | "xml" | "ini" | "cfg" => {
                Self::Text
            }
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone)]
pub enum PreviewData {
    Image {
        path: PathBuf,
        dimensions: Option<(u32, u32)>,
    },
    Video {
        path: PathBuf,
        poster: Option<PathBuf>,
        duration_secs: Option<f32>,
        dimensions: Option<(u32, u32)>,
    },
    Text {
        snippet: String,
        truncated: bool,
    },
    MetaOnly,
}

#[derive(Debug, Clone)]
pub struct PreviewLoadResult {
    pub data: PreviewData,
    /// Newly probed metadata to persist in `.taggy/taggy.sqlite` (`local_media_meta`) on the UI thread.
    pub probed_meta: Option<taggy_core::MediaMeta>,
}

/// Load a high-resolution image path for the in-app Lightbox.
/// Native GPUI formats are returned directly without downsampling; non-native
/// formats (e.g. `.jxl`, `.avif`, `.heic`) are transcoded up to 4096px.
pub fn load_lightbox_image_in_workspace(
    workspace_root: Option<&Path>,
    abs_path: &Path,
    rel_path: &str,
) -> (PathBuf, Option<(u32, u32)>) {
    init_decoders();
    let ext = file_ext_lower(rel_path);
    let needs_transcode = !is_gpui_native_image(&ext);
    let mut dimensions = image::image_dimensions(abs_path).ok();
    let display_path = if let Some(root) = workspace_root
        && needs_transcode
    {
        let (len, mtime) = std::fs::symlink_metadata(abs_path)
            .ok()
            .map(|m| {
                let mt = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                (m.len(), mt)
            })
            .unwrap_or((0, 0));
        let hash = fnv1a_64(rel_path);
        let key = format!("lb_{hash}_{len}_{mtime}");
        match ensure_scaled_image(
            root,
            abs_path,
            &key,
            LIGHTBOX_IMAGE_MAX_DIM,
            image::ImageFormat::Png,
            "png",
        ) {
            Some(cached) => {
                if dimensions.is_none() {
                    dimensions = image::image_dimensions(&cached).ok();
                }
                cached
            }
            None => abs_path.to_path_buf(),
        }
    } else {
        abs_path.to_path_buf()
    };
    (display_path, dimensions)
}

pub fn load_preview_in_workspace(
    workspace_root: Option<&Path>,
    abs_path: &Path,
    rel_path: &str,
    is_dir: bool,
    cached_meta: Option<taggy_core::MediaMeta>,
) -> PreviewLoadResult {
    match PreviewKind::classify(rel_path, is_dir) {
        PreviewKind::Image => {
            init_decoders();
            let ext = file_ext_lower(rel_path);
            let needs_transcode = !is_gpui_native_image(&ext);
            let mut dimensions = image::image_dimensions(abs_path).ok();
            let meta = std::fs::symlink_metadata(abs_path).ok();
            let too_large = meta
                .as_ref()
                .is_some_and(|m| m.len() > PREVIEW_IMAGE_MAX_BYTES);

            let display_path = if let Some(root) = workspace_root
                && (needs_transcode || too_large)
            {
                let (len, mtime) = meta
                    .as_ref()
                    .map(|m| {
                        let mt = m
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_millis() as i64)
                            .unwrap_or(0);
                        (m.len(), mt)
                    })
                    .unwrap_or((0, 0));
                let hash = fnv1a_64(rel_path);
                let key = format!("pv_{hash}_{len}_{mtime}");
                let (fmt, out_ext) = if needs_transcode {
                    (image::ImageFormat::Png, "png")
                } else {
                    (image::ImageFormat::Jpeg, "jpg")
                };
                match ensure_scaled_image(root, abs_path, &key, PREVIEW_IMAGE_MAX_DIM, fmt, out_ext)
                {
                    Some(cached) => {
                        if dimensions.is_none() {
                            dimensions = image::image_dimensions(&cached).ok();
                        }
                        cached
                    }
                    None => abs_path.to_path_buf(),
                }
            } else {
                abs_path.to_path_buf()
            };
            PreviewLoadResult {
                data: PreviewData::Image {
                    path: display_path,
                    dimensions,
                },
                probed_meta: None,
            }
        }
        PreviewKind::Video => {
            let meta = std::fs::symlink_metadata(abs_path).ok();
            let (len, mtime) = meta
                .as_ref()
                .map(|m| {
                    let mt = m
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    (m.len(), mt)
                })
                .unwrap_or((0, 0));
            let hash = fnv1a_64(rel_path);
            let key = format!("vpv_{hash}_{len}_{mtime}");
            let poster = workspace_root.and_then(|root| {
                ensure_video_thumbnail(root, abs_path, &key, PREVIEW_VIDEO_MAX_DIM)
            });
            let cache_hit = cached_meta.filter(|m| m.size == len && m.mtime_ms == mtime);
            let (duration_secs, dimensions, probed_meta) = if let Some(m) = cache_hit {
                let dur = m.duration_ms.map(|ms| ms as f32 / 1000.0);
                let dims = match (m.width, m.height) {
                    (Some(w), Some(h)) if w > 0 && h > 0 => Some((w, h)),
                    _ => None,
                };
                (dur, dims, None)
            } else if let Some(probed) = probe_video_meta(abs_path) {
                let duration_ms = probed
                    .duration_secs
                    .filter(|d| d.is_finite() && *d >= 0.0)
                    .map(|d| (d as f64 * 1000.0).round() as u64);
                let (width, height) = match probed.dimensions {
                    Some((w, h)) if w > 0 && h > 0 => (Some(w), Some(h)),
                    _ => (None, None),
                };
                let media_meta = taggy_core::MediaMeta {
                    size: len,
                    mtime_ms: mtime,
                    width,
                    height,
                    duration_ms,
                };
                (probed.duration_secs, probed.dimensions, Some(media_meta))
            } else {
                (None, None, None)
            };
            PreviewLoadResult {
                data: PreviewData::Video {
                    path: abs_path.to_path_buf(),
                    poster,
                    duration_secs,
                    dimensions,
                },
                probed_meta,
            }
        }
        PreviewKind::Text => PreviewLoadResult {
            data: load_text_preview(abs_path).unwrap_or(PreviewData::MetaOnly),
            probed_meta: None,
        },
        PreviewKind::Audio | PreviewKind::Dir | PreviewKind::Other => PreviewLoadResult {
            data: PreviewData::MetaOnly,
            probed_meta: None,
        },
    }
}

/// Fast header-only image dimension probe (never decodes pixels).
/// Uses `jxl-oxide` header parsing for `.jxl`, `image::image_dimensions` for standard formats,
/// and falls back to `ffprobe` / `magick identify` for `.avif`/`.heic`/`.heif`.
pub fn probe_image_dimensions(abs_path: &Path) -> Option<(u32, u32)> {
    init_decoders();
    let ext = abs_path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_lowercase)
        .unwrap_or_default();
    if ext == "jxl" {
        if let Ok(img) = jxl_oxide::JxlImage::builder().open(abs_path) {
            return Some((img.width(), img.height()));
        }
        return None;
    }
    if let Ok(dims) = image::image_dimensions(abs_path) {
        return Some(dims);
    }
    if matches!(ext.as_str(), "avif" | "heic" | "heif") {
        if let Some(dims) = probe_video_meta(abs_path).and_then(|meta| meta.dimensions) {
            return Some(dims);
        }
        if tool_available("magick")
            && let Some(out) = run_command_with_timeout(
                hidden_command("magick")
                    .args(["identify", "-format", "%w %h"])
                    .arg(abs_path),
                SUBPROCESS_TIMEOUT,
            )
            && out.status.success()
        {
            let txt = String::from_utf8_lossy(&out.stdout);
            let mut it = txt.split_whitespace();
            if let (Some(w), Some(h)) = (it.next(), it.next())
                && let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>())
            {
                return Some((w, h));
            }
        }
    }
    None
}

pub fn fnv1a_64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn load_text_preview(abs_path: &Path) -> Option<PreviewData> {
    let mut file = File::open(abs_path).ok()?;
    let meta_len = file.metadata().ok()?.len();
    let mut buf = vec![0_u8; (meta_len as usize).min(MAX_TEXT_PREVIEW_BYTES)];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    if buf.contains(&0) {
        return None;
    }
    let snippet = String::from_utf8_lossy(&buf).into_owned();
    let truncated = meta_len > MAX_TEXT_PREVIEW_BYTES as u64;
    Some(PreviewData::Text { snippet, truncated })
}

/// Generate (or reuse cached) 256×256 PNG thumbnail under `.taggy/local/thumbs/<cache_key>.png`.
pub fn ensure_thumbnail(
    workspace_root: &Path,
    abs_path: &Path,
    cache_key: &str,
) -> Option<PathBuf> {
    ensure_scaled_image(
        workspace_root,
        abs_path,
        cache_key,
        THUMB_MAX_DIM,
        image::ImageFormat::Png,
        "png",
    )
}

fn decode_image_with_fallback(
    abs_path: &Path,
    temp_dir: &Path,
    cache_key: &str,
) -> Option<image::DynamicImage> {
    init_decoders();
    if let Ok(img) = image::open(abs_path) {
        return Some(img);
    }

    let ext = abs_path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_lowercase)
        .unwrap_or_default();

    // Direct jxl-oxide fallback in case hook resolution failed.
    if ext == "jxl"
        && let Ok(file) = File::open(abs_path)
        && let Ok(decoder) = jxl_oxide::integration::JxlDecoder::new(file)
        && let Ok(img) = image::DynamicImage::from_decoder(decoder)
    {
        return Some(img);
    }

    // External CLI fallback for exotic/codec-dependent formats (AVIF/HEIC/HEIF/JXL).
    let tmp_png = temp_dir.join(format!("{cache_key}.cli_dec.png"));
    let _ = std::fs::remove_file(&tmp_png);

    let ok = try_cli_decode_to_png(abs_path, &ext, &tmp_png);
    let result = if ok && tmp_png.is_file() {
        image::open(&tmp_png).ok()
    } else {
        None
    };
    let _ = std::fs::remove_file(&tmp_png);
    result
}

fn try_cli_decode_to_png(abs_path: &Path, ext: &str, out_png: &Path) -> bool {
    if ext == "jxl"
        && tool_available("djxl")
        && run_command_with_timeout(
            hidden_command("djxl").arg(abs_path).arg(out_png),
            SUBPROCESS_TIMEOUT,
        )
        .is_some_and(|o| o.status.success())
    {
        return true;
    }
    if tool_available("magick")
        && run_command_with_timeout(
            hidden_command("magick").arg(abs_path).arg(out_png),
            SUBPROCESS_TIMEOUT,
        )
        .is_some_and(|o| o.status.success())
    {
        return true;
    }
    if tool_available("ffmpeg")
        && run_command_with_timeout(
            hidden_command("ffmpeg")
                .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
                .arg(abs_path)
                .args(["-frames:v", "1"])
                .arg(out_png),
            SUBPROCESS_TIMEOUT,
        )
        .is_some_and(|o| o.status.success())
    {
        return true;
    }
    #[cfg(target_os = "macos")]
    {
        if tool_available("sips")
            && run_command_with_timeout(
                hidden_command("sips")
                    .args(["-s", "format", "png"])
                    .arg(abs_path)
                    .args(["--out"])
                    .arg(out_png),
                SUBPROCESS_TIMEOUT,
            )
            .is_some_and(|o| o.status.success())
        {
            return true;
        }
    }
    false
}

fn ensure_scaled_image(
    workspace_root: &Path,
    abs_path: &Path,
    cache_key: &str,
    max_dim: u32,
    format: image::ImageFormat,
    ext: &str,
) -> Option<PathBuf> {
    let dir = thumbs_dir(workspace_root);
    let out = dir.join(format!("{cache_key}.{ext}"));
    if out.is_file() {
        return Some(out);
    }
    std::fs::create_dir_all(&dir).ok()?;
    let img = decode_image_with_fallback(abs_path, &dir, cache_key)?;
    let (w, h) = img.dimensions();
    let scaled = if w > max_dim || h > max_dim {
        img.thumbnail(max_dim, max_dim)
    } else {
        img
    };
    let tmp = dir.join(format!("{cache_key}.tmp.{ext}"));
    let saved = match format {
        image::ImageFormat::Jpeg => scaled.to_rgb8().save_with_format(&tmp, format),
        _ => {
            if scaled.save_with_format(&tmp, format).is_ok() {
                Ok(())
            } else {
                scaled.to_rgba8().save_with_format(&tmp, format)
            }
        }
    };
    if saved.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    std::fs::rename(&tmp, &out).ok()?;
    Some(out)
}

/// Generate (or reuse cached) video poster thumbnail under `.taggy/local/thumbs/<cache_key>.jpg|png`.
pub fn ensure_video_thumbnail(
    workspace_root: &Path,
    abs_path: &Path,
    cache_key: &str,
    max_dim: u32,
) -> Option<PathBuf> {
    let dir = thumbs_dir(workspace_root);
    let out_jpg = dir.join(format!("{cache_key}.jpg"));
    if out_jpg.is_file() {
        return Some(out_jpg);
    }
    let out_png = dir.join(format!("{cache_key}.png"));
    if out_png.is_file() {
        return Some(out_png);
    }
    std::fs::create_dir_all(&dir).ok()?;

    let tmp_jpg = dir.join(format!("{cache_key}.tmp.jpg"));
    let _ = std::fs::remove_file(&tmp_jpg);

    // Tier 1: ffmpegthumbnailer (fastest, smart seek)
    if tool_available("ffmpegthumbnailer") {
        let ok_t1 = run_command_with_timeout(
            hidden_command("ffmpegthumbnailer")
                .arg("-i")
                .arg(abs_path)
                .arg("-o")
                .arg(&tmp_jpg)
                .args(["-s", &max_dim.to_string(), "-q", "8"]),
            SUBPROCESS_TIMEOUT,
        )
        .is_some_and(|o| o.status.success());
        if ok_t1 && tmp_jpg.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
            return std::fs::rename(&tmp_jpg, &out_jpg).ok().map(|_| out_jpg);
        }
        let _ = std::fs::remove_file(&tmp_jpg);
    }

    // Tier 2: ffmpeg (try -ss 1 first, fall back to -ss 0 for short clips)
    if tool_available("ffmpeg") {
        let vf = format!(
            "scale='min({max_dim},iw)':'min({max_dim},ih)':force_original_aspect_ratio=decrease"
        );
        for seek in ["1", "0"] {
            let ok = run_command_with_timeout(
                hidden_command("ffmpeg")
                    .args(["-hide_banner", "-loglevel", "error", "-ss", seek, "-i"])
                    .arg(abs_path)
                    .args(["-frames:v", "1", "-vf", &vf, "-q:v", "4", "-y"])
                    .arg(&tmp_jpg),
                SUBPROCESS_TIMEOUT,
            )
            .is_some_and(|o| o.status.success());
            if ok && tmp_jpg.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
                return std::fs::rename(&tmp_jpg, &out_jpg).ok().map(|_| out_jpg);
            }
            let _ = std::fs::remove_file(&tmp_jpg);
        }
    }

    // Tier 3: macOS QuickLook
    #[cfg(target_os = "macos")]
    if tool_available("qlmanage") {
        let tmp_dir = dir.join(format!("{cache_key}.ql_tmp"));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        if std::fs::create_dir_all(&tmp_dir).is_ok() {
            let ok = run_command_with_timeout(
                hidden_command("qlmanage")
                    .args(["-t", "-s", &max_dim.to_string(), "-o"])
                    .arg(&tmp_dir)
                    .arg(abs_path),
                SUBPROCESS_TIMEOUT,
            )
            .is_some_and(|o| o.status.success());
            if ok
                && let Ok(rd) = std::fs::read_dir(&tmp_dir)
                && let Some(generated) = rd
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .find(|p| p.extension().and_then(|s| s.to_str()) == Some("png"))
            {
                let res = std::fs::rename(&generated, &out_png).ok().map(|_| out_png);
                let _ = std::fs::remove_dir_all(&tmp_dir);
                if res.is_some() {
                    return res;
                }
            }
            let _ = std::fs::remove_dir_all(&tmp_dir);
        }
    }

    None
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct VideoMeta {
    duration_secs: Option<f32>,
    dimensions: Option<(u32, u32)>,
}

fn probe_video_meta(abs_path: &Path) -> Option<VideoMeta> {
    if !tool_available("ffprobe") {
        return None;
    }
    let out = run_command_with_timeout(
        hidden_command("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=width,height:format=duration",
                "-of",
                "default=noprint_wrappers=1",
            ])
            .arg(abs_path),
        SUBPROCESS_TIMEOUT,
    )?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut duration: Option<f32> = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("width=") {
            width = v.trim().parse().ok();
        } else if let Some(v) = line.strip_prefix("height=") {
            height = v.trim().parse().ok();
        } else if let Some(v) = line.strip_prefix("duration=") {
            duration = v.trim().parse().ok();
        }
    }
    Some(VideoMeta {
        duration_secs: duration,
        dimensions: width.zip(height),
    })
}

pub fn format_duration(secs: f32) -> String {
    let s = secs.max(0.0).round() as u32;
    let m = s / 60;
    let rem = s % 60;
    format!("{m:02}:{rem:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn text_preview_truncates_and_rejects_binary() {
        let dir = tempdir().unwrap();
        let big = dir.path().join("big.txt");
        let content = "a".repeat(MAX_TEXT_PREVIEW_BYTES + 100);
        std::fs::write(&big, content).unwrap();
        match load_text_preview(&big).unwrap() {
            PreviewData::Text { snippet, truncated } => {
                assert!(truncated);
                assert_eq!(snippet.len(), MAX_TEXT_PREVIEW_BYTES);
            }
            _ => panic!("expected text preview"),
        }

        let bin = dir.path().join("bin.txt");
        std::fs::write(&bin, b"hello\0world").unwrap();
        assert!(load_text_preview(&bin).is_none());
    }

    #[test]
    fn thumbnail_generates_and_reuses_cache() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("img.png");
        let mut buf = image::RgbImage::new(32, 32);
        for pixel in buf.pixels_mut() {
            *pixel = image::Rgb([200, 120, 40]);
        }
        buf.save(&src).unwrap();

        let p1 = ensure_thumbnail(dir.path(), &src, "abc123").unwrap();
        assert!(p1.is_file());
        let p2 = ensure_thumbnail(dir.path(), &src, "abc123").unwrap();
        assert_eq!(p1, p2);
    }

    #[test]
    fn classifies_jxl_and_extra_image_formats() {
        for name in ["a.jxl", "b.JXL", "c.avif", "d.heic", "e.tiff", "f.bmp"] {
            assert_eq!(
                PreviewKind::classify(name, false),
                PreviewKind::Image,
                "{name}"
            );
        }
        assert!(!is_gpui_native_image("jxl"));
        assert!(!is_gpui_native_image("avif"));
        assert!(is_gpui_native_image("png"));
    }

    #[test]
    fn jxl_decoder_generates_cached_thumbnail_and_preview() {
        // Minimal valid 1x1 grayscale lossless JPEG XL codestream.
        let tiny_jxl: &[u8] = &[
            0xff, 0x0a, 0x00, 0x10, 0x10, 0x00, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00,
        ];
        let dir = tempdir().unwrap();
        let src = dir.path().join("tiny.jxl");
        std::fs::write(&src, tiny_jxl).unwrap();

        init_decoders();
        if image::open(&src).is_ok() {
            let thumb = ensure_thumbnail(dir.path(), &src, "jxl_test").unwrap();
            assert!(thumb.is_file());
            match load_preview_in_workspace(Some(dir.path()), &src, "tiny.jxl", false, None).data {
                PreviewData::Image { path, .. } => {
                    assert_eq!(path.extension().and_then(|s| s.to_str()), Some("png"));
                    assert!(path.is_file());
                }
                _ => panic!("expected image preview for jxl"),
            }
        }
    }

    #[test]
    fn classifies_video_and_reuses_cached_poster() {
        for name in ["a.mp4", "b.MKV", "c.mov", "d.webm", "e.avi"] {
            assert_eq!(
                PreviewKind::classify(name, false),
                PreviewKind::Video,
                "{name}"
            );
        }
        let dir = tempdir().unwrap();
        let td = thumbs_dir(dir.path());
        std::fs::create_dir_all(&td).unwrap();
        let cached = td.join("vid_key.jpg");
        std::fs::write(&cached, b"cached-jpg").unwrap();
        let fake_vid = dir.path().join("clip.mp4");
        let hit = ensure_video_thumbnail(dir.path(), &fake_vid, "vid_key", 256).unwrap();
        assert_eq!(hit, cached);
    }

    #[test]
    fn cached_video_preview_uses_media_meta_without_meta_sidecar() {
        let dir = tempdir().unwrap();
        let rel = "clip.mp4";
        let src = dir.path().join(rel);
        // Deliberately not a real video: only passed MediaMeta can provide these values.
        std::fs::write(&src, b"not-a-real-video").unwrap();
        let meta = std::fs::symlink_metadata(&src).unwrap();
        let mtime = meta
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let key = format!("vpv_{}_{}_{}", fnv1a_64(rel), meta.len(), mtime);
        let td = thumbs_dir(dir.path());
        std::fs::create_dir_all(&td).unwrap();
        let cached = td.join(format!("{key}.jpg"));
        std::fs::write(&cached, b"cached-jpg").unwrap();

        let cached_meta = taggy_core::MediaMeta {
            size: meta.len(),
            mtime_ms: mtime,
            width: Some(640),
            height: Some(360),
            duration_ms: Some(9_500),
        };

        let result =
            load_preview_in_workspace(Some(dir.path()), &src, rel, false, Some(cached_meta));
        assert!(result.probed_meta.is_none());
        match result.data {
            PreviewData::Video {
                poster,
                duration_secs,
                dimensions,
                ..
            } => {
                assert_eq!(poster.as_deref(), Some(cached.as_path()));
                assert_eq!(duration_secs, Some(9.5));
                assert_eq!(dimensions, Some((640, 360)));
            }
            other => panic!("expected video preview, got {other:?}"),
        }

        // Ensure no `.meta` sidecar file is written alongside the poster cache.
        assert!(!td.join(format!("{key}.meta")).exists());
        let has_meta_sidecar = std::fs::read_dir(&td)
            .unwrap()
            .flatten()
            .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("meta"));
        assert!(!has_meta_sidecar);

        // Stale MediaMeta (mismatched size) is ignored rather than returned.
        let stale = taggy_core::MediaMeta {
            size: meta.len() + 10,
            ..cached_meta
        };
        let stale_res = load_preview_in_workspace(Some(dir.path()), &src, rel, false, Some(stale));
        if let PreviewData::Video {
            duration_secs,
            dimensions,
            ..
        } = stale_res.data
        {
            assert_eq!(duration_secs, None);
            assert_eq!(dimensions, None);
        } else {
            panic!("expected video preview");
        }
        assert!(!td.join(format!("{key}.meta")).exists());
    }

    #[test]
    fn probes_image_dimensions_landscape_and_portrait() {
        let dir = tempdir().unwrap();
        let wide = dir.path().join("wide.png");
        let tall = dir.path().join("tall.png");
        image::RgbImage::new(32, 16).save(&wide).unwrap();
        image::RgbImage::new(16, 32).save(&tall).unwrap();
        assert_eq!(probe_image_dimensions(&wide), Some((32, 16)));
        assert_eq!(probe_image_dimensions(&tall), Some((16, 32)));
    }

    #[test]
    fn run_command_with_timeout_captures_output() {
        #[cfg(windows)]
        let mut cmd = hidden_command("cmd");
        #[cfg(windows)]
        cmd.args(["/C", "echo", "hello"]);
        #[cfg(not(windows))]
        let mut cmd = hidden_command("sh");
        #[cfg(not(windows))]
        cmd.args(["-c", "echo hello"]);

        let out = run_command_with_timeout(&mut cmd, Duration::from_secs(5)).unwrap();
        assert!(out.status.success());
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("hello"), "unexpected stdout: {stdout:?}");
    }

    #[test]
    fn run_command_with_timeout_kills_slow_process() {
        #[cfg(windows)]
        let mut cmd = hidden_command("powershell");
        #[cfg(windows)]
        cmd.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 10"]);
        #[cfg(not(windows))]
        let mut cmd = hidden_command("sh");
        #[cfg(not(windows))]
        cmd.args(["-c", "sleep 10"]);

        let started = Instant::now();
        let out = run_command_with_timeout(&mut cmd, Duration::from_millis(200));
        assert!(out.is_none());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn evict_thumbs_cache_evicts_oldest_by_mtime() {
        let dir = tempdir().unwrap();
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        let write_with_age = |name: &str, size: usize, secs_offset: u64| {
            let p = dir.path().join(name);
            let f = File::create(&p).unwrap();
            f.set_len(size as u64).unwrap();
            f.set_modified(base + Duration::from_secs(secs_offset))
                .unwrap();
            p
        };

        let old = write_with_age("old.png", 10, 1);
        let mid = write_with_age("mid.png", 10, 2);
        let new = write_with_age("new.png", 10, 3);
        let tmp = write_with_age("wip.tmp.png", 100, 0);

        // Under limits: nothing deleted.
        evict_thumbs_cache_if_needed(dir.path(), 30, 3);
        assert!(old.exists() && mid.exists() && new.exists() && tmp.exists());

        // Over max_files: oldest regular file evicted, active temp file ignored.
        evict_thumbs_cache_if_needed(dir.path(), 100, 2);
        assert!(!old.exists());
        assert!(mid.exists());
        assert!(new.exists());
        assert!(tmp.exists());

        // Over max_bytes: next oldest evicted.
        evict_thumbs_cache_if_needed(dir.path(), 10, 10);
        assert!(!mid.exists());
        assert!(new.exists());
        assert!(tmp.exists());

        // Missing directory: safe no-op.
        evict_thumbs_cache_if_needed(&dir.path().join("does-not-exist"), 10, 1);
    }
}
