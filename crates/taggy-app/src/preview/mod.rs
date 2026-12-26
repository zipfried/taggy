mod cache;
mod image;
mod process;
mod video;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once, OnceLock};

pub use cache::{
    DEFAULT_THUMBS_MAX_BYTES, DEFAULT_THUMBS_MAX_FILES, ThumbCacheUsage, ThumbEvictionCounter,
    clear_thumbs_cache, evict_thumbs_cache_if_needed, measure_thumbs_cache,
};
pub use image::{
    ensure_thumbnail, load_lightbox_image_in_workspace, load_preview_in_workspace,
    probe_image_dimensions,
};
#[cfg(target_os = "linux")]
pub use process::run_command_with_timeout;
pub use video::{ensure_video_thumbnail, format_duration, format_duration_ms, probe_video_meta};

const MAX_TEXT_PREVIEW_BYTES: usize = 16 * 1024;
const PREVIEW_VIDEO_MAX_DIM: u32 = 640;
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalToolInfo {
    pub name: &'static str,
    pub role: &'static str,
    pub available: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExternalToolsStatus {
    pub tools: Vec<ExternalToolInfo>,
}

impl ExternalToolsStatus {
    pub fn available_count(&self) -> usize {
        self.tools.iter().filter(|t| t.available).count()
    }

    pub fn total_count(&self) -> usize {
        self.tools.len()
    }
}

/// Detect optional external media CLI tools on `PATH` (cached per tool name).
/// Run on a background thread when opening Settings to avoid blocking the UI.
pub fn detect_external_tools() -> ExternalToolsStatus {
    let defs: &[(&'static str, &'static str)] = &[
        ("ffmpeg", "Video thumbnails & decoding"),
        ("ffprobe", "Video duration & dimensions"),
        ("ffmpegthumbnailer", "Fast video poster generation"),
        ("magick", "RAW / HEIC / AVIF image decoding"),
        ("djxl", "JPEG XL fallback decoding"),
        #[cfg(target_os = "macos")]
        ("sips", "macOS native image conversion"),
        #[cfg(target_os = "macos")]
        ("qlmanage", "macOS QuickLook thumbnails"),
    ];
    let tools = defs
        .iter()
        .map(|&(name, role)| ExternalToolInfo {
            name,
            role,
            available: tool_available(name),
        })
        .collect();
    ExternalToolsStatus { tools }
}

pub(crate) fn tool_available(name: &'static str) -> bool {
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
