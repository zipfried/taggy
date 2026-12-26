use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use image::GenericImageView;
use taggy_core::workspace_fs::thumbs_dir;

const MAX_TEXT_PREVIEW_BYTES: usize = 16 * 1024;
const THUMB_MAX_DIM: u32 = 256;
const PREVIEW_IMAGE_MAX_BYTES: u64 = 4 * 1024 * 1024;
const PREVIEW_IMAGE_DOWNSCALE_THRESHOLD: u32 = 2048;
const PREVIEW_IMAGE_MAX_DIM: u32 = 1024;
const LIGHTBOX_IMAGE_MAX_DIM: u32 = 4096;
const MAX_DECODE_IMAGE_DIM: u32 = 16_384;
const MAX_DECODE_IMAGE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
const MAX_SUBPROCESS_OUTPUT_BYTES: u64 = 1024 * 1024;
const MAX_MAGICK_STAGE_COPY_BYTES: u64 = 64 * 1024 * 1024;
const PREVIEW_VIDEO_MAX_DIM: u32 = 640;
const SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(10);
const STALE_TEMP_MAX_AGE: Duration = Duration::from_secs(60 * 60);
pub const DEFAULT_THUMBS_MAX_BYTES: u64 = 256 * 1024 * 1024;
pub const DEFAULT_THUMBS_MAX_FILES: usize = 2_000;
#[allow(dead_code)] // Wired by Wave 2b (state.rs).
pub const THUMBS_EVICT_INTERVAL: usize = 200;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

fn next_temp_suffix() -> String {
    let pid = std::process::id();
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("tmp.{pid}.{seq}")
}

struct TempFileGuard(PathBuf);

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Tracks generated thumbnails so callers (e.g. `state.rs`) can schedule periodic
/// cache eviction every `THUMBS_EVICT_INTERVAL` (~200) thumbnails.
#[allow(dead_code)] // Wired by Wave 2b (state.rs).
#[derive(Debug, Default)]
pub struct ThumbEvictionCounter(AtomicUsize);

#[allow(dead_code)] // Wired by Wave 2b (state.rs).
impl ThumbEvictionCounter {
    pub const fn new() -> Self {
        Self(AtomicUsize::new(0))
    }

    /// Increment the counter and return `true` whenever a periodic eviction should run.
    pub fn record_and_should_evict(&self) -> bool {
        self.record_and_should_evict_every(THUMBS_EVICT_INTERVAL)
    }

    pub fn record_and_should_evict_every(&self, interval: usize) -> bool {
        let interval = interval.max(1);
        let n = self.0.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        n.is_multiple_of(interval)
    }

    /// Increment the counter and run `evict_thumbs_cache_if_needed` when due.
    pub fn record_and_maybe_evict(
        &self,
        thumbs_dir: &Path,
        max_bytes: u64,
        max_files: usize,
    ) -> bool {
        if self.record_and_should_evict() {
            evict_thumbs_cache_if_needed(thumbs_dir, max_bytes, max_files);
            true
        } else {
            false
        }
    }
}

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

#[cfg(windows)]
struct ProcessJob {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl ProcessJob {
    fn create_kill_on_close() -> Option<Self> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };

        // SAFETY: Passing null pointers creates an anonymous job object with default security.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return None;
        }
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `handle` is valid and `info` matches `JobObjectExtendedLimitInformation`.
        let ok = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            // SAFETY: `handle` is a valid Win32 handle owned by this function.
            unsafe {
                CloseHandle(handle);
            }
            return None;
        }
        Some(Self { handle })
    }

    fn assign_child(&self, child: &std::process::Child) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;

        let proc_handle = child.as_raw_handle() as HANDLE;
        // SAFETY: Both `self.handle` and `proc_handle` are valid kernel handles.
        let _ = unsafe { AssignProcessToJobObject(self.handle, proc_handle) };
    }
}

#[cfg(windows)]
impl Drop for ProcessJob {
    fn drop(&mut self) {
        // SAFETY: `self.handle` is owned by `ProcessJob` and closed once on drop.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

fn spawn_capped_pipe_reader<R: Read + Send + 'static>(
    mut pipe: R,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut pipe)
            .take(MAX_SUBPROCESS_OUTPUT_BYTES)
            .read_to_end(&mut buf);
        // Drain any remaining bytes into a sink so noisy tools don't abort with broken pipe
        // while keeping memory bounded to `MAX_SUBPROCESS_OUTPUT_BYTES`.
        let _ = std::io::copy(&mut pipe, &mut std::io::sink());
        buf
    })
}

/// Run an external command with a wall-clock timeout, killing the entire subprocess tree
/// and reaping it if it hangs. Captures stdout and stderr up to 1 MiB each while avoiding
/// pipe deadlocks.
pub fn run_command_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
) -> Option<std::process::Output> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setpgid` is async-signal-safe and isolates the child in its own
        // process group so timeout termination can kill the entire process tree.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    #[cfg(windows)]
    let job = ProcessJob::create_kill_on_close();

    let mut child = cmd.spawn().ok()?;

    #[cfg(windows)]
    if let Some(ref j) = job {
        j.assign_child(&child);
    }

    let stdout_handle = child.stdout.take().map(spawn_capped_pipe_reader);
    let stderr_handle = child.stderr.take().map(spawn_capped_pipe_reader);

    let terminate_tree = |child: &mut std::process::Child,
                          #[cfg(windows)] job: Option<ProcessJob>| {
        #[cfg(windows)]
        {
            // Dropping the job closes its handle with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`,
            // terminating the child and every descendant process.
            drop(job);
        }
        #[cfg(unix)]
        {
            let pgid = child.id() as libc::pid_t;
            if pgid > 0 {
                // SAFETY: `pgid` is the child's own process group from `setpgid(0, 0)`.
                unsafe {
                    libc::kill(-pgid, libc::SIGKILL);
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    };

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    terminate_tree(
                        &mut child,
                        #[cfg(windows)]
                        job,
                    );
                    if let Some(h) = stdout_handle {
                        let _ = h.join();
                    }
                    if let Some(h) = stderr_handle {
                        let _ = h.join();
                    }
                    return None;
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(remaining.min(Duration::from_millis(10)));
            }
            Err(_) => {
                terminate_tree(
                    &mut child,
                    #[cfg(windows)]
                    job,
                );
                if let Some(h) = stdout_handle {
                    let _ = h.join();
                }
                if let Some(h) = stderr_handle {
                    let _ = h.join();
                }
                return None;
            }
        }
    };

    // Ensure any lingering grandchildren are terminated before joining pipe readers.
    #[cfg(windows)]
    drop(job);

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
/// fits within both `max_bytes` and `max_files`, and clean up stale temp files older than 1 hour.
/// Safe to call from a background thread.
pub fn evict_thumbs_cache_if_needed(thumbs_dir: &Path, max_bytes: u64, max_files: usize) {
    let Ok(read_dir) = std::fs::read_dir(thumbs_dir) else {
        return;
    };

    struct EntryInfo {
        path: PathBuf,
        size: u64,
        mtime: SystemTime,
    }

    let now = SystemTime::now();
    let mut entries: Vec<EntryInfo> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in read_dir.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let path = entry.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if name.contains(".tmp.") || name.contains(".cli_dec.") || name.contains(".ql_tmp") {
            let is_stale = now
                .duration_since(mtime)
                .is_ok_and(|age| age >= STALE_TEMP_MAX_AGE);
            if is_stale {
                if meta.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let size = meta.len();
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

fn image_decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODE_IMAGE_DIM);
    limits.max_image_height = Some(MAX_DECODE_IMAGE_DIM);
    limits.max_alloc = Some(MAX_DECODE_IMAGE_ALLOC_BYTES);
    limits
}

fn dimensions_exceed_decode_limit(dims: Option<(u32, u32)>) -> bool {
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
fn stage_safe_magick_input(abs_path: &Path, stage_dir: &Path) -> Option<(TempFileGuard, String)> {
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

fn open_image_with_limits(abs_path: &Path) -> Option<image::DynamicImage> {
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

fn finalize_temp_file(tmp: &Path, out: &Path) -> Option<PathBuf> {
    match std::fs::rename(tmp, out) {
        Ok(()) => Some(out.to_path_buf()),
        Err(_) => {
            let _ = std::fs::remove_file(tmp);
            // Another worker racing on the same cache key may have already placed `out`.
            if out.is_file() {
                Some(out.to_path_buf())
            } else {
                None
            }
        }
    }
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

    let tmp_jpg = dir.join(format!("{cache_key}.{}.jpg", next_temp_suffix()));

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
            return finalize_temp_file(&tmp_jpg, &out_jpg);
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
                return finalize_temp_file(&tmp_jpg, &out_jpg);
            }
            let _ = std::fs::remove_file(&tmp_jpg);
        }
    }

    // Tier 3: macOS QuickLook
    #[cfg(target_os = "macos")]
    if tool_available("qlmanage") {
        let tmp_dir = dir.join(format!("{cache_key}.ql_tmp.{}", next_temp_suffix()));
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
                let res = finalize_temp_file(&generated, &out_png);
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

        let write_with_time = |name: &str, size: usize, mtime: SystemTime| {
            let p = dir.path().join(name);
            let f = File::create(&p).unwrap();
            f.set_len(size as u64).unwrap();
            f.set_modified(mtime).unwrap();
            p
        };

        let old = write_with_time("old.png", 10, base + Duration::from_secs(1));
        let mid = write_with_time("mid.png", 10, base + Duration::from_secs(2));
        let new = write_with_time("new.png", 10, base + Duration::from_secs(3));
        // Fresh in-flight temp file should not be evicted.
        let tmp = write_with_time("wip.tmp.123.0.png", 100, SystemTime::now());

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
    fn evict_thumbs_cache_deletes_stale_temp_files_and_counter_triggers() {
        let dir = tempdir().unwrap();
        let stale_time = SystemTime::now() - Duration::from_secs(7200);
        let fresh_time = SystemTime::now();

        let make = |name: &str, mtime: SystemTime| {
            let p = dir.path().join(name);
            let f = File::create(&p).unwrap();
            f.set_len(16).unwrap();
            f.set_modified(mtime).unwrap();
            p
        };

        let stale_tmp = make("abc.tmp.99.1.png", stale_time);
        let stale_cli = make("abc.cli_dec.tmp.99.2.png", stale_time);
        let fresh_tmp = make("abc.tmp.99.3.png", fresh_time);
        let keep = make("keep.png", stale_time);

        evict_thumbs_cache_if_needed(dir.path(), 10_000, 100);
        assert!(!stale_tmp.exists(), "stale .tmp. file should be removed");
        assert!(
            !stale_cli.exists(),
            "stale .cli_dec. file should be removed"
        );
        assert!(fresh_tmp.exists(), "fresh .tmp. file should be kept");
        assert!(keep.exists(), "regular cached thumbnail should be kept");

        let counter = ThumbEvictionCounter::new();
        assert!(!counter.record_and_should_evict_every(3));
        assert!(!counter.record_and_should_evict_every(3));
        assert!(counter.record_and_should_evict_every(3));
        assert!(!counter.record_and_should_evict_every(3));
    }

    fn write_minimal_png_header(path: &Path, width: u32, height: u32) {
        // Start from a genuine 1x1 PNG so signature, IDAT, and IEND are valid, then
        // patch IHDR width/height + CRC32 to simulate a 20k×20k image bomb header.
        image::RgbImage::new(1, 1).save(path).unwrap();
        let mut bytes = std::fs::read(path).unwrap();
        assert_eq!(&bytes[12..16], b"IHDR");
        bytes[16..20].copy_from_slice(&width.to_be_bytes());
        bytes[20..24].copy_from_slice(&height.to_be_bytes());
        let mut crc: u32 = 0xffff_ffff;
        for &b in &bytes[12..29] {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if (crc & 1) != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        bytes[29..33].copy_from_slice(&(!crc).to_be_bytes());
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn oversized_png_downscales_and_rejects_above_decode_limit() {
        let dir = tempdir().unwrap();

        // 1. Small file size (< 4 MiB) but width > PREVIEW_IMAGE_DOWNSCALE_THRESHOLD (2048):
        //    must trigger downscaling in inspector preview.
        let wide_preview = dir.path().join("wide_preview.png");
        image::RgbImage::new(2200, 16).save(&wide_preview).unwrap();
        assert!(std::fs::metadata(&wide_preview).unwrap().len() < PREVIEW_IMAGE_MAX_BYTES);

        match load_preview_in_workspace(
            Some(dir.path()),
            &wide_preview,
            "wide_preview.png",
            false,
            None,
        )
        .data
        {
            PreviewData::Image { path, dimensions } => {
                assert_ne!(path, wide_preview, "oversized preview must be downscaled");
                assert!(path.is_file());
                assert_eq!(dimensions, Some((2200, 16)));
                let (cw, ch) = image::image_dimensions(&path).unwrap();
                assert!(cw <= PREVIEW_IMAGE_MAX_DIM && ch <= PREVIEW_IMAGE_MAX_DIM);
            }
            other => panic!("expected downscaled Image preview, got {other:?}"),
        }

        // 2. Small file size but width > LIGHTBOX_IMAGE_MAX_DIM (4096):
        //    must trigger downscaling in lightbox.
        let wide_lb = dir.path().join("wide_lb.png");
        image::RgbImage::new(4200, 16).save(&wide_lb).unwrap();
        let (lb_path, lb_dims) =
            load_lightbox_image_in_workspace(Some(dir.path()), &wide_lb, "wide_lb.png");
        assert_ne!(
            lb_path, wide_lb,
            "oversized lightbox image must be downscaled"
        );
        assert!(lb_path.is_file());
        assert_eq!(lb_dims, Some((4200, 16)));
        let (lw, lh) = image::image_dimensions(&lb_path).unwrap();
        assert!(lw <= LIGHTBOX_IMAGE_MAX_DIM && lh <= LIGHTBOX_IMAGE_MAX_DIM);

        // 3. Header dimensions > MAX_DECODE_IMAGE_DIM (16_384):
        //    must be rejected safely without full decode or raw path passthrough.
        let bomb = dir.path().join("bomb.png");
        write_minimal_png_header(&bomb, 20_000, 20_000);
        assert_eq!(probe_image_dimensions(&bomb), Some((20_000, 20_000)));
        assert!(ensure_thumbnail(dir.path(), &bomb, "bomb_key").is_none());
        match load_preview_in_workspace(Some(dir.path()), &bomb, "bomb.png", false, None).data {
            PreviewData::MetaOnly => {}
            other => panic!("expected MetaOnly for >16384px image, got {other:?}"),
        }
        let (bomb_lb_path, bomb_lb_dims) =
            load_lightbox_image_in_workspace(Some(dir.path()), &bomb, "bomb.png");
        assert!(bomb_lb_path.as_os_str().is_empty());
        assert_eq!(bomb_lb_dims, Some((20_000, 20_000)));
    }

    #[test]
    fn run_command_with_timeout_caps_output_at_1mib_and_kills_tree() {
        // 1. Verify stdout is strictly capped at 1 MiB.
        #[cfg(windows)]
        let mut noisy = hidden_command("powershell");
        #[cfg(windows)]
        noisy.args([
            "-NoProfile",
            "-Command",
            "[Console]::Out.Write(('A' * 1300000))",
        ]);
        #[cfg(not(windows))]
        let mut noisy = hidden_command("sh");
        #[cfg(not(windows))]
        noisy.args(["-c", "head -c 1300000 /dev/zero | tr '\\0' 'A'"]);

        let out = run_command_with_timeout(&mut noisy, Duration::from_secs(10)).unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), MAX_SUBPROCESS_OUTPUT_BYTES as usize);

        // 2. Verify timeout terminates grandchild processes holding inherited stdout pipes.
        #[cfg(windows)]
        let mut tree = hidden_command("cmd");
        #[cfg(windows)]
        tree.args([
            "/C",
            "powershell -NoProfile -Command \"Start-Sleep -Seconds 30\"",
        ]);
        #[cfg(not(windows))]
        let mut tree = hidden_command("sh");
        #[cfg(not(windows))]
        tree.args(["-c", "sleep 30 & wait"]);

        let started = Instant::now();
        let res = run_command_with_timeout(&mut tree, Duration::from_millis(250));
        assert!(res.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "process tree termination took too long: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn concurrent_ensure_thumbnail_has_no_temp_file_collision() {
        use std::sync::{Arc, Barrier};

        let dir = tempdir().unwrap();
        let src = dir.path().join("shared.png");
        image::RgbImage::new(64, 64).save(&src).unwrap();

        let workers = 8;
        let barrier = Arc::new(Barrier::new(workers));
        let root = Arc::new(dir.path().to_path_buf());
        let src = Arc::new(src);

        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let b = Arc::clone(&barrier);
                let r = Arc::clone(&root);
                let s = Arc::clone(&src);
                std::thread::spawn(move || {
                    b.wait();
                    ensure_thumbnail(&r, &s, "shared_concurrent_key")
                })
            })
            .collect();

        for h in handles {
            let p = h.join().unwrap().expect("thumbnail generation failed");
            assert!(p.is_file());
        }

        let leftover_temps: Vec<_> = std::fs::read_dir(thumbs_dir(dir.path()))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(
            leftover_temps.is_empty(),
            "leftover temp files found: {leftover_temps:?}"
        );
    }

    #[test]
    fn stage_safe_magick_input_sanitizes_special_filenames() {
        let dir = tempdir().unwrap();
        let stage_dir = tempdir().unwrap();
        let weird = dir.path().join("@list [0] a,b 'c'.png");
        std::fs::write(&weird, b"fake-png-bytes").unwrap();

        let staged_path = {
            let (guard, safe_name) = stage_safe_magick_input(&weird, stage_dir.path()).unwrap();
            assert!(safe_name.starts_with("magick_in.tmp."));
            assert!(safe_name.ends_with(".png"));
            assert!(
                safe_name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.'),
                "unsafe staged name: {safe_name}"
            );
            assert_eq!(std::fs::read(guard.path()).unwrap(), b"fake-png-bytes");
            guard.path().to_path_buf()
        };
        assert!(
            !staged_path.exists(),
            "TempFileGuard must clean up staged file"
        );
    }
}
