use std::fs::File;
use std::path::{Path, PathBuf};

use image::GenericImageView;
use taggy_core::workspace_fs::thumbs_dir;

use super::cache::{TempFileGuard, finalize_temp_file, next_temp_suffix};
use super::process::{SUBPROCESS_TIMEOUT, hidden_command, run_command_with_timeout};
use super::video::{ensure_video_thumbnail, probe_video_meta};
use super::{
    PREVIEW_VIDEO_MAX_DIM, PreviewData, PreviewKind, PreviewLoadResult, file_ext_lower, fnv1a_64,
    init_decoders, is_gpui_native_image, load_text_preview, tool_available,
};

const THUMB_MAX_DIM: u32 = 256;
pub(super) const PREVIEW_IMAGE_MAX_BYTES: u64 = 4 * 1024 * 1024;
const PREVIEW_IMAGE_DOWNSCALE_THRESHOLD: u32 = 2048;
pub(super) const PREVIEW_IMAGE_MAX_DIM: u32 = 1024;
pub(super) const LIGHTBOX_IMAGE_MAX_DIM: u32 = 4096;
const MAX_DECODE_IMAGE_DIM: u32 = 16_384;
const MAX_DECODE_IMAGE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
const MAX_MAGICK_STAGE_COPY_BYTES: u64 = 64 * 1024 * 1024;
fn image_decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODE_IMAGE_DIM);
    limits.max_image_height = Some(MAX_DECODE_IMAGE_DIM);
    limits.max_alloc = Some(MAX_DECODE_IMAGE_ALLOC_BYTES);
    limits
}

pub(super) fn dimensions_exceed_decode_limit(dims: Option<(u32, u32)>) -> bool {
    dims.is_some_and(|(w, h)| w > MAX_DECODE_IMAGE_DIM || h > MAX_DECODE_IMAGE_DIM)
}

fn jxl_dimensions_safe(w: u32, h: u32) -> bool {
    w > 0
        && h > 0
        && w <= MAX_DECODE_IMAGE_DIM
        && h <= MAX_DECODE_IMAGE_DIM
        && u64::from(w).saturating_mul(u64::from(h)).saturating_mul(4)
            <= MAX_DECODE_IMAGE_ALLOC_BYTES
}

/// Stage an input file under `stage_dir` with a strictly benign ASCII filename so
/// ImageMagick cannot interpret coder prefixes (`vid:`), frame selectors (`[0]`),
/// `@file` lists, globs (`*`/`?`), or leading `-` flags.
pub(super) fn stage_safe_magick_input(
    abs_path: &Path,
    stage_dir: &Path,
) -> Option<(TempFileGuard, String)> {
    let ext = abs_path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|e| !e.is_empty() && e.len() <= 8 && e.bytes().all(|b| b.is_ascii_alphanumeric()));

    let suffix = next_temp_suffix();
    let file_name = match ext {
        Some(ext) => format!("magick_in.{suffix}.{ext}"),
        None => format!("magick_in.{suffix}"),
    };
    let staged_path = stage_dir.join(&file_name);

    if std::fs::hard_link(abs_path, &staged_path).is_err() {
        let len = std::fs::metadata(abs_path).ok()?.len();
        if len > MAX_MAGICK_STAGE_COPY_BYTES {
            return None;
        }
        std::fs::copy(abs_path, &staged_path).ok()?;
    }

    Some((TempFileGuard::new(staged_path), file_name))
}

pub(super) fn open_image_with_limits(abs_path: &Path) -> Option<image::DynamicImage> {
    let ext = abs_path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    // Guard `jxl-oxide` before full decode because its `image` hook ignores `image::Limits`.
    if ext == "jxl" {
        let jxl = jxl_oxide::JxlImage::builder().open(abs_path).ok()?;
        if !jxl_dimensions_safe(jxl.width(), jxl.height()) {
            return None;
        }
    } else if let Ok(dims) = image::image_dimensions(abs_path)
        && dimensions_exceed_decode_limit(Some(dims))
    {
        return None;
    }

    let reader = image::ImageReader::open(abs_path).ok()?;
    let mut reader = reader.with_guessed_format().ok()?;
    reader.limits(image_decode_limits());
    reader.decode().ok()
}

/// Load a high-resolution image path for the in-app Lightbox.
/// Native GPUI formats within `LIGHTBOX_IMAGE_MAX_DIM` are returned directly without
/// downsampling; oversized images (`> 4096` px) and non-native formats (e.g. `.jxl`,
/// `.avif`, `.heic`) are downscaled/transcoded up to 4096px. Images exceeding the
/// maximum safe decode dimension (`16_384` px) are rejected to prevent OOM/GPU crashes.
pub fn load_lightbox_image_in_workspace(
    workspace_root: Option<&Path>,
    abs_path: &Path,
    rel_path: &str,
) -> (PathBuf, Option<(u32, u32)>) {
    init_decoders();
    let ext = file_ext_lower(rel_path);
    let needs_transcode = !is_gpui_native_image(&ext);
    let mut dimensions = probe_image_dimensions(abs_path);
    if dimensions_exceed_decode_limit(dimensions) {
        return (PathBuf::new(), dimensions);
    }
    let dims_too_large =
        dimensions.is_some_and(|(w, h)| w > LIGHTBOX_IMAGE_MAX_DIM || h > LIGHTBOX_IMAGE_MAX_DIM);
    let display_path = if let Some(root) = workspace_root
        && (needs_transcode || dims_too_large)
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
            None if dims_too_large || needs_transcode => PathBuf::new(),
            None => abs_path.to_path_buf(),
        }
    } else if dims_too_large {
        PathBuf::new()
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
            let mut dimensions = probe_image_dimensions(abs_path);
            if dimensions_exceed_decode_limit(dimensions) {
                return PreviewLoadResult {
                    data: PreviewData::MetaOnly,
                    probed_meta: None,
                };
            }
            let meta = std::fs::symlink_metadata(abs_path).ok();
            let too_large = meta
                .as_ref()
                .is_some_and(|m| m.len() > PREVIEW_IMAGE_MAX_BYTES);
            let dims_too_large = dimensions.is_some_and(|(w, h)| {
                w > PREVIEW_IMAGE_DOWNSCALE_THRESHOLD || h > PREVIEW_IMAGE_DOWNSCALE_THRESHOLD
            });

            let display_path = if let Some(root) = workspace_root
                && (needs_transcode || too_large || dims_too_large)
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
                    None if dims_too_large || needs_transcode => {
                        return PreviewLoadResult {
                            data: PreviewData::MetaOnly,
                            probed_meta: None,
                        };
                    }
                    None => abs_path.to_path_buf(),
                }
            } else if dims_too_large {
                return PreviewLoadResult {
                    data: PreviewData::MetaOnly,
                    probed_meta: None,
                };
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
        if tool_available("magick") {
            let stage_dir = std::env::temp_dir();
            if let Some((_guard, safe_name)) = stage_safe_magick_input(abs_path, &stage_dir)
                && let Some(out) = run_command_with_timeout(
                    hidden_command("magick")
                        .current_dir(&stage_dir)
                        .args(["identify", "-format", "%w %h", "--", &safe_name]),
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
    }
    None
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

    if dimensions_exceed_decode_limit(probe_image_dimensions(abs_path)) {
        return None;
    }

    if let Some(img) = open_image_with_limits(abs_path) {
        return Some(img);
    }

    let ext = abs_path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_lowercase)
        .unwrap_or_default();

    // Direct jxl-oxide fallback in case hook resolution failed.
    if ext == "jxl" {
        let jxl = jxl_oxide::JxlImage::builder().open(abs_path).ok()?;
        if !jxl_dimensions_safe(jxl.width(), jxl.height()) {
            return None;
        }
        if let Ok(file) = File::open(abs_path)
            && let Ok(decoder) = jxl_oxide::integration::JxlDecoder::new(file)
            && let Ok(img) = image::DynamicImage::from_decoder(decoder)
        {
            return Some(img);
        }
    }

    // External CLI fallback for exotic/codec-dependent formats (AVIF/HEIC/HEIF/JXL).
    let tmp_png_guard = TempFileGuard::new(
        temp_dir.join(format!("{cache_key}.cli_dec.{}.png", next_temp_suffix())),
    );
    let tmp_png = tmp_png_guard.path();

    let ok = try_cli_decode_to_png(abs_path, &ext, temp_dir, tmp_png);
    if ok && tmp_png.is_file() {
        open_image_with_limits(tmp_png)
    } else {
        None
    }
}

fn try_cli_decode_to_png(abs_path: &Path, ext: &str, temp_dir: &Path, out_png: &Path) -> bool {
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
    if tool_available("magick")
        && let Some((_in_guard, safe_in_name)) = stage_safe_magick_input(abs_path, temp_dir)
    {
        let safe_out_name = format!("magick_out.{}.png", next_temp_suffix());
        let safe_out_guard = TempFileGuard::new(temp_dir.join(&safe_out_name));
        let ok = run_command_with_timeout(
            hidden_command("magick")
                .current_dir(temp_dir)
                .args([safe_in_name.as_str(), safe_out_name.as_str()]),
            SUBPROCESS_TIMEOUT,
        )
        .is_some_and(|o| o.status.success());
        if ok && safe_out_guard.path().is_file() {
            if std::fs::rename(safe_out_guard.path(), out_png).is_ok() {
                return true;
            }
            if std::fs::copy(safe_out_guard.path(), out_png).is_ok() {
                return true;
            }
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
    let tmp = dir.join(format!("{cache_key}.{}.{ext}", next_temp_suffix()));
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
    finalize_temp_file(&tmp, &out)
}
