use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use image::GenericImageView;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use taggy_core::workspace_fs::thumbs_dir;

const MAX_TEXT_PREVIEW_BYTES: usize = 16 * 1024;
const WAVEFORM_BARS: usize = 48;
const THUMB_MAX_DIM: u32 = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    Image,
    Audio,
    Text,
    Dir,
    Other,
}

impl PreviewKind {
    pub fn classify(rel_path: &str, is_dir: bool) -> Self {
        if is_dir {
            return Self::Dir;
        }
        let ext = rel_path
            .rsplit_once('.')
            .map(|(_, e)| e.to_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "gif" => Self::Image,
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

pub fn load_preview(abs_path: &Path, rel_path: &str, is_dir: bool) -> PreviewData {
    match PreviewKind::classify(rel_path, is_dir) {
        PreviewKind::Image => {
            let dimensions = image::image_dimensions(abs_path).ok();
            PreviewData::Image {
                path: abs_path.to_path_buf(),
                dimensions,
            }
        }
        PreviewKind::Text => load_text_preview(abs_path).unwrap_or(PreviewData::MetaOnly),
        PreviewKind::Audio => load_audio_preview(abs_path).unwrap_or(PreviewData::MetaOnly),
        PreviewKind::Dir | PreviewKind::Other => PreviewData::MetaOnly,
    }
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

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .ok()?;

    let mut format = probed.format;
    let track = format.default_track()?;
    let track_id = track.id;
    let sample_rate = track.codec_params.sample_rate.unwrap_or(44_100);
    let channels = track
        .codec_params
        .channels
        .map(|c| c.count() as u16)
        .unwrap_or(1);
    let n_frames_hint = track.codec_params.n_frames;

    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .ok()?;

    let mut bar_peaks = vec![0.0_f32; WAVEFORM_BARS];
    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut raw_samples: Vec<f32> = Vec::new();
    let mut total_frames: u64 = 0;
    const MAX_COLLECTED: usize = 480_000;

    while let Ok(packet) = format.next_packet() {
        if packet.track_id() != track_id {
            continue;
        }
        let Ok(decoded) = decoder.decode(&packet) else {
            continue;
        };
        let frames = decoded.frames() as u64;
        total_frames += frames;
        let spec = *decoded.spec();
        let ch = spec.channels.count().max(1);
        let sb = sample_buf
            .get_or_insert_with(|| SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
        if sb.capacity() < decoded.frames() * ch {
            *sb = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        }
        sb.copy_interleaved_ref(decoded);
        let data = sb.samples();
        if raw_samples.len() < MAX_COLLECTED {
            let step = (data.len() / ch).max(1);
            let stride = if raw_samples.len() + step > MAX_COLLECTED {
                ((step / 4).max(1)) * ch
            } else {
                ch
            };
            let mut i = 0;
            while i < data.len() && raw_samples.len() < MAX_COLLECTED {
                raw_samples.push(data[i].abs());
                i += stride;
            }
        }
    }

    if !raw_samples.is_empty() {
        let bucket = (raw_samples.len() as f32 / WAVEFORM_BARS as f32).max(1.0);
        for (b, peak) in bar_peaks.iter_mut().enumerate() {
            let start = (b as f32 * bucket) as usize;
            let end = (((b + 1) as f32 * bucket) as usize).min(raw_samples.len());
            if start < end {
                *peak = raw_samples[start..end]
                    .iter()
                    .copied()
                    .fold(0.0_f32, f32::max);
            }
        }
        let max_peak = bar_peaks.iter().copied().fold(0.0_f32, f32::max);
        if max_peak > 0.0001 {
            for p in &mut bar_peaks {
                *p = (*p / max_peak).clamp(0.05, 1.0);
            }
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
pub fn ensure_thumbnail(workspace_root: &Path, abs_path: &Path, cache_key: &str) -> Option<PathBuf> {
    let dir = thumbs_dir(workspace_root);
    let out = dir.join(format!("{cache_key}.png"));
    if out.is_file() {
        return Some(out);
    }
    std::fs::create_dir_all(&dir).ok()?;
    let img = image::open(abs_path).ok()?;
    let (w, h) = img.dimensions();
    let thumb = if w > THUMB_MAX_DIM || h > THUMB_MAX_DIM {
        img.thumbnail(THUMB_MAX_DIM, THUMB_MAX_DIM)
    } else {
        img
    };
    let tmp = dir.join(format!("{cache_key}.tmp.png"));
    thumb.save_with_format(&tmp, image::ImageFormat::Png).ok()?;
    std::fs::rename(&tmp, &out).ok()?;
    Some(out)
}

pub fn format_duration(secs: f32) -> String {
    let s = secs.max(0.0).round() as u32;
    let m = s / 60;
    let rem = s % 60;
    format!("{m:02}:{rem:02}")
}

/// Lightweight cross-platform non-blocking audio audition player using system playback tools
/// (avoids native C audio library build requirements like ALSA/pkg-config).
#[derive(Default)]
pub struct AudioPlayer {
    child: Option<Child>,
    playing_path: Option<PathBuf>,
}

impl AudioPlayer {
    pub fn play(&mut self, path: &Path) -> bool {
        self.stop();
        let child = spawn_player(path);
        if let Some(c) = child {
            self.child = Some(c);
            self.playing_path = Some(path.to_path_buf());
            true
        } else {
            false
        }
    }

    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.playing_path = None;
    }

    pub fn is_playing(&mut self, path: &Path) -> bool {
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(None) => return self.playing_path.as_deref() == Some(path),
                _ => {
                    self.child = None;
                    self.playing_path = None;
                }
            }
        }
        false
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn spawn_player(path: &Path) -> Option<Child> {
    #[cfg(target_os = "macos")]
    {
        return Command::new("afplay")
            .arg(path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
    }
    #[cfg(target_os = "linux")]
    {
        for bin in ["pw-play", "paplay", "aplay"] {
            if let Ok(c) = Command::new(bin)
                .arg(path)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                return Some(c);
            }
        }
        return Command::new("ffplay")
            .args(["-nodisp", "-autoexit", "-loglevel", "quiet"])
            .arg(path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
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
}
