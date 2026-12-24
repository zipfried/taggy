use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, Once, OnceLock, mpsc};
use std::time::{Duration, Instant, SystemTime};

use image::GenericImageView;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Timestamp;
use taggy_core::workspace_fs::thumbs_dir;

const MAX_TEXT_PREVIEW_BYTES: usize = 16 * 1024;
const WAVEFORM_BARS: usize = 48;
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
    Audio {
        path: PathBuf,
        duration_secs: f32,
        sample_rate: u32,
        channels: u16,
        peaks: Vec<f32>,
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
        PreviewKind::Audio => PreviewLoadResult {
            data: load_audio_preview(abs_path).unwrap_or(PreviewData::MetaOnly),
            probed_meta: None,
        },
        PreviewKind::Dir | PreviewKind::Other => PreviewLoadResult {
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

pub fn load_audio_preview(abs_path: &Path) -> Option<PreviewData> {
    let file = File::open(abs_path).ok()?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = abs_path.extension().and_then(|s| s.to_str()) {
        hint.with_extension(ext);
    }

    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .ok()?;

    let track = format.default_track(TrackType::Audio)?;
    let track_id = track.id;
    let audio_params = track.codec_params.as_ref()?.audio()?;
    let sample_rate = audio_params.sample_rate.unwrap_or(44_100);
    let channels = audio_params
        .channels
        .as_ref()
        .map(|c| c.count() as u16)
        .unwrap_or(1);
    let n_frames_hint = track.num_frames;

    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(audio_params, &AudioDecoderOptions::default())
        .ok()?;

    let mut bar_peaks = vec![0.0_f32; WAVEFORM_BARS];
    let mut sample_buf: Vec<f32> = Vec::new();
    let mut total_frames: u64 = 0;

    const SEEK_THRESHOLD_FRAMES: u64 = 1_500_000; // ~30s at 48kHz
    const MAX_PACKETS: usize = 4_096;

    if let Some(expected_frames) = n_frames_hint
        && expected_frames > SEEK_THRESHOLD_FRAMES
    {
        // Fast seek-sampling for long audio files: probe 48 evenly spaced positions.
        for (b, bar) in bar_peaks.iter_mut().enumerate() {
            let ts = ((expected_frames as f64) * (b as f64 + 0.5) / (WAVEFORM_BARS as f64)) as i64;
            if format
                .seek(
                    SeekMode::Coarse,
                    SeekTo::Timestamp {
                        ts: Timestamp::new(ts),
                        track_id,
                    },
                )
                .is_err()
            {
                continue;
            }
            decoder.reset();
            let mut local_peak = 0.0_f32;
            for _ in 0..2 {
                let Ok(Some(packet)) = format.next_packet() else {
                    break;
                };
                if packet.track_id != track_id {
                    continue;
                }
                let Ok(decoded) = decoder.decode(&packet) else {
                    continue;
                };
                let ch = decoded.spec().channels().count().max(1);
                decoded.copy_to_vec_interleaved(&mut sample_buf);
                let mut i = 0;
                while i < sample_buf.len() {
                    let v = sample_buf[i].abs();
                    if v > local_peak {
                        local_peak = v;
                    }
                    i += ch;
                }
            }
            *bar = local_peak;
        }
        total_frames = expected_frames;
    } else if let Some(expected_frames) = n_frames_hint.filter(|&f| f > 0) {
        // Streaming bucketed decode directly into the 48 waveform bars.
        let mut packets = 0usize;
        while packets < MAX_PACKETS {
            let Ok(Some(packet)) = format.next_packet() else {
                break;
            };
            if packet.track_id != track_id {
                continue;
            }
            packets += 1;
            let Ok(decoded) = decoder.decode(&packet) else {
                continue;
            };
            let frames = decoded.frames() as u64;
            let bar_idx = (((total_frames + frames / 2) as f64 / expected_frames as f64)
                * WAVEFORM_BARS as f64) as usize;
            let bar_idx = bar_idx.min(WAVEFORM_BARS - 1);
            total_frames += frames;

            let ch = decoded.spec().channels().count().max(1);
            decoded.copy_to_vec_interleaved(&mut sample_buf);
            let mut local_peak = 0.0_f32;
            let mut i = 0;
            while i < sample_buf.len() {
                let v = sample_buf[i].abs();
                if v > local_peak {
                    local_peak = v;
                }
                i += ch;
            }
            if local_peak > bar_peaks[bar_idx] {
                bar_peaks[bar_idx] = local_peak;
            }
        }
    } else {
        // Unknown total length: collect per-packet peaks up to MAX_PACKETS and resample.
        let mut packet_peaks: Vec<f32> = Vec::new();
        while packet_peaks.len() < MAX_PACKETS {
            let Ok(Some(packet)) = format.next_packet() else {
                break;
            };
            if packet.track_id != track_id {
                continue;
            }
            let Ok(decoded) = decoder.decode(&packet) else {
                continue;
            };
            total_frames += decoded.frames() as u64;
            let ch = decoded.spec().channels().count().max(1);
            decoded.copy_to_vec_interleaved(&mut sample_buf);
            let mut local_peak = 0.0_f32;
            let mut i = 0;
            while i < sample_buf.len() {
                let v = sample_buf[i].abs();
                if v > local_peak {
                    local_peak = v;
                }
                i += ch;
            }
            packet_peaks.push(local_peak);
        }
        if !packet_peaks.is_empty() {
            let bucket = (packet_peaks.len() as f32 / WAVEFORM_BARS as f32).max(1.0);
            for (b, peak) in bar_peaks.iter_mut().enumerate() {
                let start = (b as f32 * bucket) as usize;
                let end = (((b + 1) as f32 * bucket) as usize).min(packet_peaks.len());
                if start < end {
                    *peak = packet_peaks[start..end]
                        .iter()
                        .copied()
                        .fold(0.0_f32, f32::max);
                }
            }
        }
    }

    let max_peak = bar_peaks.iter().copied().fold(0.0_f32, f32::max);
    if max_peak > 0.0001 {
        for p in &mut bar_peaks {
            *p = (*p / max_peak).clamp(0.05, 1.0);
        }
    }

    let final_frames = n_frames_hint.unwrap_or(total_frames).max(total_frames);
    let duration_secs = final_frames as f32 / sample_rate.max(1) as f32;

    Some(PreviewData::Audio {
        path: abs_path.to_path_buf(),
        duration_secs,
        sample_rate,
        channels,
        peaks: bar_peaks,
    })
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

/// Lightweight cross-platform non-blocking audio audition player using system playback tools
/// (avoids native C audio library build requirements like ALSA/pkg-config).
/// Spawns a waiter thread only while audio is actively playing, emitting completion on an
/// `async_channel::Receiver<()>` so the UI resets Play/Pause automatically with zero idle polling.
#[derive(Default)]
pub struct AudioPlayer {
    stop_tx: Option<mpsc::Sender<()>>,
    playing_path: Option<PathBuf>,
    started_at: Option<Instant>,
    start_offset_ms: u64,
    duration_ms: Option<u64>,
}

impl AudioPlayer {
    pub fn play_with_duration(
        &mut self,
        path: &Path,
        duration_ms: Option<u64>,
    ) -> Option<async_channel::Receiver<()>> {
        self.play_internal(path, 0, duration_ms)
    }

    pub fn set_duration_ms(&mut self, duration_ms: Option<u64>) {
        self.duration_ms = duration_ms;
    }

    pub fn can_seek(&self) -> bool {
        tool_available("ffplay")
    }

    pub fn seek_to(&mut self, path: &Path, offset_ms: u64) -> Option<async_channel::Receiver<()>> {
        if offset_ms > 0 && !tool_available("ffplay") {
            return None;
        }
        let duration_ms = if self.playing_path.as_deref() == Some(path) {
            self.duration_ms
        } else {
            None
        };
        let clamped_offset = duration_ms.map_or(offset_ms, |d| offset_ms.min(d));
        self.play_internal(path, clamped_offset, duration_ms)
    }

    fn play_internal(
        &mut self,
        path: &Path,
        offset_ms: u64,
        duration_ms: Option<u64>,
    ) -> Option<async_channel::Receiver<()>> {
        self.stop();
        // Avoid spawning external audio processes and OS waiter threads inside GPUI tests.
        if cfg!(test) {
            return None;
        }
        let mut child = spawn_player_from(path, offset_ms)?;
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = async_channel::bounded::<()>(1);
        self.stop_tx = Some(stop_tx);
        self.playing_path = Some(path.to_path_buf());
        self.started_at = Some(Instant::now());
        self.start_offset_ms = offset_ms;
        self.duration_ms = duration_ms;

        std::thread::spawn(move || {
            loop {
                match stop_rx.recv_timeout(Duration::from_millis(80)) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if !matches!(child.try_wait(), Ok(None)) {
                            break;
                        }
                    }
                }
            }
            let _ = done_tx.send_blocking(());
        });

        Some(done_rx)
    }

    pub fn position_ms(&self) -> Option<u64> {
        self.stop_tx.as_ref()?;
        let elapsed = self.started_at?.elapsed().as_millis() as u64;
        let pos = self.start_offset_ms.saturating_add(elapsed);
        Some(match self.duration_ms {
            Some(dur) => pos.min(dur),
            None => pos,
        })
    }

    pub fn progress(&self) -> Option<f32> {
        let dur = self.duration_ms.filter(|&d| d > 0)?;
        let pos = self.position_ms()?;
        Some((pos as f32 / dur as f32).clamp(0.0, 1.0))
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        self.playing_path = None;
        self.started_at = None;
        self.start_offset_ms = 0;
        self.duration_ms = None;
    }

    pub fn clear_finished(&mut self, path: &Path) {
        if self.playing_path.as_deref() == Some(path) {
            self.stop_tx = None;
            self.playing_path = None;
            self.started_at = None;
            self.start_offset_ms = 0;
            self.duration_ms = None;
        }
    }

    pub fn is_playing(&self, path: &Path) -> bool {
        self.stop_tx.is_some() && self.playing_path.as_deref() == Some(path)
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn spawn_player_from(path: &Path, offset_ms: u64) -> Option<Child> {
    if offset_ms == 0 {
        return spawn_player(path);
    }
    if !tool_available("ffplay") {
        return None;
    }
    let ss = format!("{:.3}", offset_ms as f64 / 1000.0);
    hidden_command("ffplay")
        .args(["-nodisp", "-autoexit", "-loglevel", "quiet", "-ss", &ss])
        .arg(path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

fn spawn_player(path: &Path) -> Option<Child> {
    #[cfg(target_os = "macos")]
    {
        if !tool_available("afplay") {
            return None;
        }
        return hidden_command("afplay")
            .arg(path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
    }
    #[cfg(target_os = "linux")]
    {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_lowercase)
            .unwrap_or_default();
        let tools: &[&str] = if ext == "wav" {
            &["pw-play", "paplay", "aplay"]
        } else {
            &["pw-play", "paplay"]
        };
        for &bin in tools {
            if tool_available(bin)
                && let Ok(c) = hidden_command(bin)
                    .arg(path)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
            {
                return Some(c);
            }
        }
        if !tool_available("ffplay") {
            return None;
        }
        hidden_command("ffplay")
            .args(["-nodisp", "-autoexit", "-loglevel", "quiet"])
            .arg(path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()
    }
    #[cfg(target_os = "windows")]
    {
        if tool_available("ffplay")
            && let Ok(c) = hidden_command("ffplay")
                .args(["-nodisp", "-autoexit", "-loglevel", "quiet"])
                .arg(path)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        {
            return Some(c);
        }
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_lowercase)
            .unwrap_or_default();
        if ext == "wav" {
            let escaped = path.display().to_string().replace('\'', "''");
            return hidden_command("powershell")
                .args([
                    "-NoProfile",
                    "-Command",
                    &format!("(New-Object Media.SoundPlayer '{escaped}').PlaySync()"),
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok();
        }
        None
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = path;
        None
    }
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
    fn symphonia_extracts_waveform_from_synthetic_wav() {
        let dir = tempdir().unwrap();
        let wav = dir.path().join("tone.wav");
        let sample_rate: u32 = 8_000;
        let num_samples: u32 = 800; // 0.1s
        let data_len = num_samples * 2;
        let mut bytes = Vec::with_capacity(44 + data_len as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes()); // PCM chunk size
        bytes.extend_from_slice(&1_u16.to_le_bytes()); // PCM format
        bytes.extend_from_slice(&1_u16.to_le_bytes()); // mono
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..num_samples {
            let s = ((i as f32 * 0.25).sin() * 16000.0) as i16;
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        std::fs::write(&wav, &bytes).unwrap();

        match load_audio_preview(&wav).unwrap() {
            PreviewData::Audio {
                sample_rate: sr,
                channels,
                peaks,
                duration_secs,
                ..
            } => {
                assert_eq!(sr, 8_000);
                assert_eq!(channels, 1);
                assert_eq!(peaks.len(), WAVEFORM_BARS);
                assert!(duration_secs > 0.05);
            }
            _ => panic!("expected audio preview"),
        }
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

    #[test]
    fn audio_player_progress_and_position_tracking() {
        let mut player = AudioPlayer::default();
        assert_eq!(player.position_ms(), None);
        assert_eq!(player.progress(), None);

        let (tx, _rx) = mpsc::channel();
        player.stop_tx = Some(tx);
        player.playing_path = Some(PathBuf::from("test.wav"));
        player.started_at = Some(Instant::now() - Duration::from_millis(500));
        player.start_offset_ms = 1_000;
        player.duration_ms = Some(4_000);

        let pos = player.position_ms().unwrap();
        assert!((1_450..=4_000).contains(&pos), "unexpected pos: {pos}");
        let prog = player.progress().unwrap();
        assert!((0.35..=1.0).contains(&prog), "unexpected progress: {prog}");

        // Clamps to duration_ms / 1.0 when elapsed exceeds duration.
        player.start_offset_ms = 10_000;
        assert_eq!(player.position_ms(), Some(4_000));
        assert_eq!(player.progress(), Some(1.0));

        // Unknown duration gives position_ms but None progress.
        player.duration_ms = None;
        assert!(player.position_ms().is_some());
        assert_eq!(player.progress(), None);

        // Stopping clears tracking state.
        player.stop();
        assert_eq!(player.position_ms(), None);
        assert_eq!(player.progress(), None);
    }
}
