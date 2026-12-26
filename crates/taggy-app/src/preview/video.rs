use std::path::{Path, PathBuf};

use taggy_core::workspace_fs::thumbs_dir;

use super::cache::{finalize_temp_file, next_temp_suffix};
use super::process::{SUBPROCESS_TIMEOUT, hidden_command, run_command_with_timeout};
use super::tool_available;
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
pub struct VideoMeta {
    pub duration_secs: Option<f32>,
    pub dimensions: Option<(u32, u32)>,
}

pub fn probe_video_meta(abs_path: &Path) -> Option<VideoMeta> {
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
    let h = s / 3600;
    let m = (s % 3600) / 60;
    let rem = s % 60;
    if h > 0 {
        format!("{h}:{m:02}:{rem:02}")
    } else {
        format!("{m:02}:{rem:02}")
    }
}

pub fn format_duration_ms(ms: u64) -> String {
    format_duration(ms as f32 / 1000.0)
}
