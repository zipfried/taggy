use std::fs::File;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use super::cache::{ThumbEvictionCounter, evict_thumbs_cache_if_needed};
use super::image::{
    LIGHTBOX_IMAGE_MAX_DIM, PREVIEW_IMAGE_MAX_BYTES, PREVIEW_IMAGE_MAX_DIM, ensure_thumbnail,
    load_lightbox_image_in_workspace, load_preview_in_workspace, probe_image_dimensions,
    stage_safe_magick_input,
};
use super::process::{MAX_SUBPROCESS_OUTPUT_BYTES, hidden_command, run_command_with_timeout};
use super::video::ensure_video_thumbnail;
use super::{
    MAX_TEXT_PREVIEW_BYTES, PreviewData, PreviewKind, fnv1a_64, init_decoders,
    is_gpui_native_image, load_text_preview,
};
use taggy_core::workspace_fs::thumbs_dir;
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

    let result = load_preview_in_workspace(Some(dir.path()), &src, rel, false, Some(cached_meta));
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
        "powershell -NoProfile -Command Start-Sleep -Seconds 30",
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

#[test]
fn measure_and_clear_thumbs_cache_safety() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let dot_taggy = root.join(".taggy");
    let local = dot_taggy.join("local");
    let thumbs = local.join("thumbs");
    std::fs::create_dir_all(&thumbs).unwrap();

    let db = dot_taggy.join("taggy.sqlite");
    let cfg = dot_taggy.join("config.toml");
    let lock = dot_taggy.join("workspace.lock");
    std::fs::write(&db, b"sqlite").unwrap();
    std::fs::write(&cfg, b"config").unwrap();
    std::fs::write(&lock, b"lock").unwrap();

    std::fs::write(thumbs.join("a.png"), vec![1u8; 100]).unwrap();
    std::fs::write(thumbs.join("b.jpg"), vec![2u8; 250]).unwrap();

    let usage = super::cache::measure_thumbs_cache(&thumbs);
    assert_eq!(usage.file_count, 2);
    assert_eq!(usage.total_bytes, 350);

    // Safety guard: clearing a non-`.taggy/local/thumbs` directory (even one named `thumbs`) is a no-op.
    let fake_thumbs = root.join("thumbs");
    std::fs::create_dir_all(&fake_thumbs).unwrap();
    let fake_file = fake_thumbs.join("keep.png");
    std::fs::write(&fake_file, b"keep").unwrap();
    let kept_fake = super::cache::clear_thumbs_cache(&fake_thumbs);
    assert!(fake_file.exists());
    assert_eq!(kept_fake.file_count, 1);

    let kept = super::cache::clear_thumbs_cache(&dot_taggy);
    assert!(db.exists() && cfg.exists() && lock.exists());
    assert!(kept.file_count >= 3);

    // Clearing `.taggy/local/thumbs/` removes only cached thumbnails.
    let after = super::cache::clear_thumbs_cache(&thumbs);
    assert_eq!(after.file_count, 0);
    assert_eq!(after.total_bytes, 0);
    assert!(db.exists() && cfg.exists() && lock.exists());
}

#[test]
fn format_duration_handles_minutes_and_hours() {
    assert_eq!(super::video::format_duration(0.0), "00:00");
    assert_eq!(super::video::format_duration(84.2), "01:24");
    assert_eq!(super::video::format_duration(3661.0), "1:01:01");
    assert_eq!(super::video::format_duration_ms(90_400), "01:30");
    assert_eq!(super::video::format_duration_ms(3_600_000), "1:00:00");
}

#[test]
fn synthetic_ffmpeg_video_thumbnail_probe_and_dur_query() {
    if !super::tool_available("ffmpeg") || !super::tool_available("ffprobe") {
        eprintln!("skipping synthetic_ffmpeg test: ffmpeg/ffprobe not found on PATH");
        return;
    }

    let dir = tempdir().unwrap();
    let mut ws = taggy_core::Workspace::init_and_open(dir.path()).unwrap();
    let video_path = dir.path().join("sample.mp4");
    let status = hidden_command("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=64x64:d=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-y",
        ])
        .arg(&video_path)
        .status()
        .expect("run ffmpeg");
    assert!(status.success(), "ffmpeg failed to generate sample.mp4");

    // 1. Verify poster thumbnail generation.
    let poster = ensure_video_thumbnail(dir.path(), &video_path, "sample_key", 128)
        .expect("expected generated video poster thumbnail");
    assert!(poster.is_file());

    // 2. Verify ffprobe metadata extraction.
    let meta = super::video::probe_video_meta(&video_path).expect("expected probed video meta");
    assert_eq!(meta.dimensions, Some((64, 64)));
    let dur_secs = meta.duration_secs.expect("expected duration");
    assert!(
        (0.5..=2.0).contains(&dur_secs),
        "unexpected duration {dur_secs}s"
    );

    // 3. Verify `dur:` query matching through Workspace SQLite `local_media_meta`.
    let fs_meta = std::fs::metadata(&video_path).unwrap();
    let mtime_ms = fs_meta
        .modified()
        .unwrap()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let duration_ms = (dur_secs as f64 * 1000.0).round() as u64;
    ws.upsert_media_meta(&[(
        "sample.mp4".to_string(),
        taggy_core::MediaMeta {
            size: fs_meta.len(),
            mtime_ms,
            width: meta.dimensions.map(|(w, _)| w),
            height: meta.dimensions.map(|(_, h)| h),
            duration_ms: Some(duration_ms),
        },
    )])
    .unwrap();

    let hit_spec = ws.parse_query_with_warnings("dur:500ms..2s").unwrap().0;
    let hit = ws.query(&hit_spec).unwrap();
    assert!(hit.iter().any(|i| i.rel_path == "sample.mp4"));

    let miss_spec = ws.parse_query_with_warnings("dur:>5s").unwrap().0;
    let miss = ws.query(&miss_spec).unwrap();
    assert!(!miss.iter().any(|i| i.rel_path == "sample.mp4"));
}
