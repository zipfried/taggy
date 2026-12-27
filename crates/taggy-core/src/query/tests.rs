use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

use super::parse::{MS_PER_HOUR, parse_date_bounds};
use super::*;
use crate::scanner::{ScannedItem, scan_workspace_parallel};
use crate::workspace::Workspace;
use tempfile::tempdir;

#[test]
fn query_subtree_vs_direct_and_exclusions() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("drums")).unwrap();
    std::fs::write(root.join("drums/misc.wav"), b"0123456789").unwrap();
    std::fs::write(root.join("drums/kick_01.wav"), b"kick-bytes").unwrap();
    std::fs::write(root.join("drums/snare_01.wav"), b"snare-bytes").unwrap();
    std::fs::write(root.join("readme.txt"), b"hello").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    let drums = ws.ensure_tag_path("drums").unwrap();
    let kick = ws.ensure_tag_path("drums/kick").unwrap();
    let snare = ws.ensure_tag_path("drums/snare").unwrap();
    let wip = ws.ensure_tag_path("wip").unwrap();

    ws.tag_path("drums/misc.wav", EntryKind::File, drums)
        .unwrap();
    let e_kick = ws
        .tag_path("drums/kick_01.wav", EntryKind::File, kick)
        .unwrap();
    ws.tag_entry(e_kick, wip).unwrap();
    ws.tag_path("drums/snare_01.wav", EntryKind::File, snare)
        .unwrap();
    ws.tag_path("drums", EntryKind::Dir, drums).unwrap();

    let paths = |q: &str| -> Vec<String> {
        let spec = ws.parse_query(q).unwrap();
        ws.query(&spec)
            .unwrap()
            .into_iter()
            .map(|r| r.rel_path)
            .collect()
    };

    assert_eq!(paths("drums").len(), 4);
    assert_eq!(paths("=drums"), vec!["drums", "drums/misc.wav"]);
    assert_eq!(
        paths("drums -wip"),
        vec!["drums", "drums/misc.wav", "drums/snare_01.wav"]
    );
    assert_eq!(
        paths("drums -=drums"),
        vec!["drums/kick_01.wav", "drums/snare_01.wav"]
    );
    assert_eq!(
        paths("drums =-drums"),
        vec!["drums/kick_01.wav", "drums/snare_01.wav"]
    );
    assert_eq!(
        paths("drums/kick | drums/snare"),
        vec!["drums/kick_01.wav", "drums/snare_01.wav"]
    );
    assert_eq!(paths("type:dir"), vec!["drums"]);
    assert_eq!(paths("untagged"), vec!["readme.txt"]);
    assert_eq!(paths("kick_01"), vec!["drums/kick_01.wav"]);
}

#[test]
fn query_ext_size_date_res_orientation_and_stale_cache_invalidation() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("wide.png"), vec![0u8; 2048]).unwrap();
    std::fs::write(root.join("tall.jxl"), vec![0u8; 512]).unwrap();
    std::fs::write(root.join("sq.webp"), vec![0u8; 1024]).unwrap();
    std::fs::write(root.join("notes.md"), vec![0u8; 128]).unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    let disk = scan_workspace_parallel(root, ws.config(), &AtomicBool::new(false));

    let t_2024 = parse_date_bounds("2024-06-15").unwrap().0 + 1000;
    let t_2025 = parse_date_bounds("2025-03-20").unwrap().0 + 1000;

    let mut meta_cache = HashMap::new();
    meta_cache.insert("wide.png".into(), (2 * 1024 * 1024, t_2025));
    meta_cache.insert("tall.jxl".into(), (500 * 1024, t_2024));
    meta_cache.insert("sq.webp".into(), (1024, t_2025));
    meta_cache.insert("notes.md".into(), (128, t_2024));

    ws.upsert_media_dims(&[
        (
            "wide.png".into(),
            2 * 1024 * 1024,
            t_2025,
            Some((3840, 2160)),
        ),
        ("tall.jxl".into(), 500 * 1024, t_2024, Some((1080, 1920))),
        ("sq.webp".into(), 1024, t_2025, Some((800, 800))),
    ])
    .unwrap();
    let media = ws.load_media_dims_cache().unwrap();

    let paths = |q: &str, mc: &HashMap<String, (u64, i64)>, md: &MediaDimsCache| -> Vec<String> {
        let spec = ws.parse_query(q).unwrap();
        ws.eval_query(&spec, &disk, mc, md)
            .into_iter()
            .map(|r| r.rel_path)
            .collect()
    };

    assert_eq!(paths("ext:png", &meta_cache, &media), vec!["wide.png"]);
    assert_eq!(
        paths("ext:.png,jxl", &meta_cache, &media),
        vec!["tall.jxl", "wide.png"]
    );
    assert_eq!(
        paths("-ext:png,jxl,webp", &meta_cache, &media),
        vec!["notes.md"]
    );
    assert_eq!(paths("size:>1m", &meta_cache, &media), vec!["wide.png"]);
    assert_eq!(
        paths("size:100k..1m", &meta_cache, &media),
        vec!["tall.jxl"]
    );
    assert_eq!(paths("size:<1k", &meta_cache, &media), vec!["notes.md"]);
    assert_eq!(paths("size:1k", &meta_cache, &media), vec!["sq.webp"]);
    assert_eq!(
        paths("date:2024", &meta_cache, &media),
        vec!["notes.md", "tall.jxl"]
    );
    assert_eq!(
        paths("date:2025-03", &meta_cache, &media),
        vec!["sq.webp", "wide.png"]
    );
    assert_eq!(
        paths("date:2025-03-20", &meta_cache, &media),
        vec!["sq.webp", "wide.png"]
    );
    assert_eq!(
        paths("date:>=2025-01-01", &meta_cache, &media),
        vec!["sq.webp", "wide.png"]
    );
    assert_eq!(
        paths("date:2024-01-01..2024-12-31", &meta_cache, &media),
        vec!["notes.md", "tall.jxl"]
    );
    assert_eq!(paths("res:4k", &meta_cache, &media), vec!["wide.png"]);
    assert_eq!(
        paths("res:>=1080x1080", &meta_cache, &media),
        vec!["tall.jxl", "wide.png"]
    );
    assert_eq!(paths("res:800x800", &meta_cache, &media), vec!["sq.webp"]);
    assert_eq!(paths("width:>2000", &meta_cache, &media), vec!["wide.png"]);
    assert_eq!(
        paths("height:1000..2000", &meta_cache, &media),
        vec!["tall.jxl"]
    );
    assert_eq!(
        paths("orientation:landscape", &meta_cache, &media),
        vec!["wide.png"]
    );
    assert_eq!(paths("is:portrait", &meta_cache, &media), vec!["tall.jxl"]);
    assert_eq!(paths("aspect:square", &meta_cache, &media), vec!["sq.webp"]);
    assert_eq!(
        paths(
            "-orientation:landscape ext:png,jxl,webp",
            &meta_cache,
            &media
        ),
        vec!["sq.webp", "tall.jxl"]
    );

    // Changing file size invalidates cached media dimensions (never returns stale 4k).
    meta_cache.insert("wide.png".into(), (9999, t_2025));
    assert!(paths("res:4k", &meta_cache, &media).is_empty());

    // rename_path migrates local_media_meta.
    ws.rename_path("tall.jxl", "portrait.jxl").unwrap();
    let renamed_cache = ws.load_media_dims_cache().unwrap();
    assert!(!renamed_cache.contains_key("tall.jxl"));
    assert_eq!(
        renamed_cache.get("portrait.jxl"),
        Some(&(500 * 1024, t_2024, Some((1080, 1920))))
    );

    // Incomplete structured token while typing does not break.
    assert!(ws.parse_query("ext:").unwrap().groups.is_empty());
    assert!(ws.parse_query("size:>").unwrap().groups.is_empty());
    assert!(ws.parse_query("date:2025-").unwrap().groups.is_empty());
    assert!(ws.parse_query("res:").unwrap().groups.is_empty());
    assert!(ws.parse_query("orientation:").unwrap().groups.is_empty());
}

#[test]
fn query_unknown_negated_tag_warns_and_is_consistent() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("a.wav"), b"a").unwrap();
    std::fs::write(root.join("b.wav"), b"b").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    let drums = ws.ensure_tag_path("drums").unwrap();
    ws.tag_path("a.wav", EntryKind::File, drums).unwrap();

    let (spec_alone, warns_alone) = ws.parse_query_with_warnings("-nonexistent").unwrap();
    assert_eq!(warns_alone, vec!["Unknown tag '-nonexistent'"]);
    assert_eq!(spec_alone.warnings, warns_alone);
    assert_eq!(
        spec_alone.groups,
        vec![vec![Term::UnknownNegatedTag("nonexistent".into())]]
    );
    let out_alone = ws.query_output(&spec_alone).unwrap();
    assert_eq!(out_alone.total_matched, 2);
    assert!(!out_alone.truncated);
    assert_eq!(out_alone.warnings, warns_alone);

    let (spec_and, warns_and) = ws.parse_query_with_warnings("drums -=missing_tag").unwrap();
    assert_eq!(warns_and, vec!["Unknown tag '-=missing_tag'"]);
    let out_and = ws.query_output(&spec_and).unwrap();
    let paths_and: Vec<String> = out_and.items.into_iter().map(|r| r.rel_path).collect();
    assert_eq!(paths_and, vec!["a.wav"]);
    assert_eq!(out_and.warnings, warns_and);

    let (spec_or, warns_or) = ws
        .parse_query_with_warnings("drums | -nonexistent")
        .unwrap();
    assert_eq!(warns_or, vec!["Unknown tag '-nonexistent'"]);
    let out_or = ws.query_output(&spec_or).unwrap();
    assert_eq!(out_or.total_matched, 2);

    // Malformed structured filters surface warnings; incomplete ones do not.
    let (_, w_bad) = ws
        .parse_query_with_warnings("size:abc res:nope orientation:diag")
        .unwrap();
    assert_eq!(w_bad.len(), 3);
    let (_, w_inc) = ws
        .parse_query_with_warnings("ext: size:> date:2025- res:")
        .unwrap();
    assert!(w_inc.is_empty());
}

#[test]
fn query_output_reports_truncation_metadata() {
    let dir = tempdir().unwrap();
    let ws = Workspace::init_and_open(dir.path()).unwrap();
    let total = MAX_QUERY_RESULTS + 5;
    let disk_items: Vec<ScannedItem> = (0..total)
        .map(|i| ScannedItem {
            rel_path: format!("f_{i:05}.bin"),
            kind: EntryKind::File,
            ino: None,
        })
        .collect();

    let spec = ws.parse_query("").unwrap();
    let out = ws.eval_query_output(&spec, &disk_items, &HashMap::new(), &MediaDimsCache::new());
    assert!(out.truncated);
    assert_eq!(out.total_matched, total);
    assert_eq!(out.items.len(), MAX_QUERY_RESULTS);
    assert!(out.warnings.is_empty());
}

#[test]
fn query_or_keyword_and_explicit_hash_tag_prefixes() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("drums")).unwrap();
    std::fs::write(root.join("drums/misc.wav"), b"m").unwrap();
    std::fs::write(root.join("drums/kick.wav"), b"k").unwrap();
    std::fs::write(root.join("synth.wav"), b"s").unwrap();
    std::fs::write(root.join("catalog.pdf"), b"c").unwrap();
    std::fs::write(root.join("order_OR_log.txt"), b"o").unwrap();
    std::fs::write(root.join("wip.wav"), b"w").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    let drums = ws.ensure_tag_path("drums").unwrap();
    let kick = ws.ensure_tag_path("drums/kick").unwrap();
    let synth = ws.ensure_tag_path("synth").unwrap();
    let cat = ws.ensure_tag_path("cat").unwrap();

    ws.tag_path("drums/misc.wav", EntryKind::File, drums)
        .unwrap();
    ws.tag_path("drums/kick.wav", EntryKind::File, kick)
        .unwrap();
    ws.tag_path("synth.wav", EntryKind::File, synth).unwrap();
    ws.tag_path("wip.wav", EntryKind::File, cat).unwrap();

    let paths = |q: &str| -> Vec<String> {
        let spec = ws.parse_query(q).unwrap();
        ws.query(&spec)
            .unwrap()
            .into_iter()
            .map(|r| r.rel_path)
            .collect()
    };

    // OR keyword behaves identically to `|` when unquoted and uppercase.
    assert_eq!(
        paths("drums OR synth"),
        vec!["drums/kick.wav", "drums/misc.wav", "synth.wav"]
    );
    assert_eq!(paths("drums/kick OR synth"), paths("drums/kick | synth"));
    assert_eq!(
        paths("drums OR synth -kick"),
        vec!["drums/misc.wav", "synth.wav"]
    );
    // Normal words containing "or" / "OR" are unaffected.
    assert_eq!(paths("order"), vec!["order_OR_log.txt"]);
    assert_eq!(paths("order_OR_log"), vec!["order_OR_log.txt"]);
    // Lowercase `or` is not treated as the disjunction operator.
    assert_eq!(paths("drums or synth"), Vec::<String>::new());
    // Quoted `"OR"` forces literal filename substring search.
    assert_eq!(paths("\"OR\""), vec!["order_OR_log.txt"]);
    assert_eq!(
        paths("synth OR \"OR\""),
        vec!["order_OR_log.txt", "synth.wav"]
    );
    // Quoted `"cat"` forces filename substring search even though tag `cat` exists.
    assert_eq!(paths("cat"), vec!["wip.wav"]);
    assert_eq!(paths("\"cat\""), vec!["catalog.pdf"]);

    // Explicit `#tag`, `=#tag`, `#=tag`, `-#tag`, `-=#tag`, `=-#tag`, `-#=tag`.
    assert_eq!(paths("#cat"), vec!["wip.wav"]);
    assert_eq!(paths("#drums"), vec!["drums/kick.wav", "drums/misc.wav"]);
    assert_eq!(paths("=#drums"), vec!["drums/misc.wav"]);
    assert_eq!(paths("#=drums"), vec!["drums/misc.wav"]);
    assert_eq!(paths("#drums -#kick"), vec!["drums/misc.wav"]);
    assert_eq!(paths("#drums -=#drums"), vec!["drums/kick.wav"]);
    assert_eq!(paths("#drums =-#drums"), vec!["drums/kick.wav"]);
    assert_eq!(paths("#drums -#=drums"), vec!["drums/kick.wav"]);
    assert_eq!(
        paths("#drums OR #synth"),
        vec!["drums/kick.wav", "drums/misc.wav", "synth.wav"]
    );
    assert_eq!(paths("#drums/kick"), vec!["drums/kick.wav"]);

    // Unknown explicit positive `#tag` warns and matches nothing (never falls back to text).
    let (spec_unk, warns_unk) = ws.parse_query_with_warnings("#catalog").unwrap();
    assert_eq!(warns_unk, vec!["Unknown tag '#catalog'"]);
    assert_eq!(
        spec_unk.groups,
        vec![vec![Term::UnknownTag("catalog".into())]]
    );
    assert!(ws.query(&spec_unk).unwrap().is_empty());

    // In OR with a valid tag, unknown `#tag` yields the valid tag results.
    let (spec_or_unk, warns_or_unk) = ws.parse_query_with_warnings("#synth OR #nope").unwrap();
    assert_eq!(warns_or_unk, vec!["Unknown tag '#nope'"]);
    let or_unk_paths: Vec<String> = ws
        .query(&spec_or_unk)
        .unwrap()
        .into_iter()
        .map(|r| r.rel_path)
        .collect();
    assert_eq!(or_unk_paths, vec!["synth.wav"]);

    // Unknown negated `-#tag` / `-=#tag` warn with the exact prefix and preserve matches.
    let (spec_neg_unk, warns_neg_unk) = ws.parse_query_with_warnings("#synth -#nope").unwrap();
    assert_eq!(warns_neg_unk, vec!["Unknown tag '-#nope'"]);
    let neg_unk_paths: Vec<String> = ws
        .query(&spec_neg_unk)
        .unwrap()
        .into_iter()
        .map(|r| r.rel_path)
        .collect();
    assert_eq!(neg_unk_paths, vec!["synth.wav"]);

    let (_, warns_neg_dir_unk) = ws.parse_query_with_warnings("-=#nope").unwrap();
    assert_eq!(warns_neg_dir_unk, vec!["Unknown tag '-=#nope'"]);
}

#[test]
fn date_bounds_respect_non_utc_timezones_and_dst() {
    // Invalid leap day still rejected.
    assert!(parse_date_bounds("2025-02-29").is_none());

    // UTC+8 (fixed +08:00): 2025-06-15 17:00:00Z is already 2025-06-16 01:00:00+08:00.
    let tz_plus8 = jiff::tz::TimeZone::fixed(jiff::tz::offset(8));
    let now_utc: jiff::Timestamp = "2025-06-15T17:00:00Z".parse().unwrap();
    let (today_start, today_end) =
        parse_date_bounds_in_tz("today", now_utc.as_millisecond(), &tz_plus8).unwrap();
    let expected_start: jiff::Timestamp = "2025-06-15T16:00:00Z".parse().unwrap();
    let expected_end: jiff::Timestamp = "2025-06-16T15:59:59.999Z".parse().unwrap();
    assert_eq!(today_start, expected_start.as_millisecond());
    assert_eq!(today_end, expected_end.as_millisecond());

    let (yday_start, yday_end) =
        parse_date_bounds_in_tz("yesterday", now_utc.as_millisecond(), &tz_plus8).unwrap();
    let exp_yday_start: jiff::Timestamp = "2025-06-14T16:00:00Z".parse().unwrap();
    let exp_yday_end: jiff::Timestamp = "2025-06-15T15:59:59.999Z".parse().unwrap();
    assert_eq!(yday_start, exp_yday_start.as_millisecond());
    assert_eq!(yday_end, exp_yday_end.as_millisecond());

    // UTC-7 (fixed -07:00): 2025-06-16 02:00:00Z is still 2025-06-15 19:00:00-07:00.
    let tz_minus7 = jiff::tz::TimeZone::fixed(jiff::tz::offset(-7));
    let now_utc2: jiff::Timestamp = "2025-06-16T02:00:00Z".parse().unwrap();
    let (t2_start, t2_end) =
        parse_date_bounds_in_tz("today", now_utc2.as_millisecond(), &tz_minus7).unwrap();
    let exp2_start: jiff::Timestamp = "2025-06-15T07:00:00Z".parse().unwrap();
    let exp2_end: jiff::Timestamp = "2025-06-16T06:59:59.999Z".parse().unwrap();
    assert_eq!(t2_start, exp2_start.as_millisecond());
    assert_eq!(t2_end, exp2_end.as_millisecond());

    // DST spring-forward day in America/New_York (2025-03-09 has 23 hours).
    if let Ok(ny_tz) = jiff::tz::TimeZone::get("America/New_York") {
        let (s, e) = parse_date_bounds_in_tz("2025-03-09", 0, &ny_tz).unwrap();
        assert_eq!(e - s + 1, 23 * MS_PER_HOUR);
        // Fall-back day (2025-11-02 has 25 hours).
        let (s2, e2) = parse_date_bounds_in_tz("2025-11-02", 0, &ny_tz).unwrap();
        assert_eq!(e2 - s2 + 1, 25 * MS_PER_HOUR);
    }
}

#[test]
fn collect_unprobed_candidates_streams_lazily_and_stops_at_max_batch() {
    let dir = tempdir().unwrap();
    let ws = Workspace::init_and_open(dir.path()).unwrap();
    let disk_items: Vec<ScannedItem> = (0..500)
        .map(|i| ScannedItem {
            rel_path: if i % 2 == 0 {
                format!("img/photo_{i:04}.png")
            } else {
                format!("other/doc_{i:04}.txt")
            },
            kind: EntryKind::File,
            ino: None,
        })
        .collect();

    let mut meta_cache = HashMap::new();
    meta_cache.insert("img/photo_0000.png".to_string(), (100, 1000));
    let mut dims_cache = MediaDimsCache::new();
    dims_cache.insert(
        "img/photo_0000.png".to_string(),
        (100, 1000, Some((1920, 1080))),
    );

    // `res:4k` needs image dims + meta; `photo_0000.png` is already cached, so batch starts at `0002`.
    let spec = ws.parse_query("ext:png res:4k").unwrap();
    let batch = ws.collect_unprobed_candidates(
        &spec,
        &disk_items,
        &meta_cache,
        &dims_cache,
        |p| p.ends_with(".png"),
        5,
    );
    assert_eq!(
        batch,
        vec![
            "img/photo_0002.png",
            "img/photo_0004.png",
            "img/photo_0006.png",
            "img/photo_0008.png",
            "img/photo_0010.png",
        ]
    );
}

#[test]
fn duration_filter_parsing_units_colon_ranges_and_warnings() {
    use super::parse::parse_duration_bounds;

    assert_eq!(parse_duration_bounds("500ms"), Some((500, 500)));
    assert_eq!(parse_duration_bounds("1.5s"), Some((1_500, 1_500)));
    assert_eq!(parse_duration_bounds("10s"), Some((10_000, 10_999)));
    assert_eq!(parse_duration_bounds("2m"), Some((120_000, 120_999)));
    assert_eq!(parse_duration_bounds("1h"), Some((3_600_000, 3_600_999)));
    assert_eq!(parse_duration_bounds("1m30s"), Some((90_000, 90_999)));
    assert_eq!(
        parse_duration_bounds("1h2m3s500ms"),
        Some((3_723_500, 3_723_500))
    );
    assert_eq!(parse_duration_bounds("01:30"), Some((90_000, 90_999)));
    assert_eq!(parse_duration_bounds("0:10"), Some((10_000, 10_999)));
    assert_eq!(
        parse_duration_bounds("1:00:00"),
        Some((3_600_000, 3_600_999))
    );
    assert_eq!(parse_duration_bounds("1:65"), None);
    assert_eq!(parse_duration_bounds("1:60:00"), None);
    assert_eq!(parse_duration_bounds("10"), None);
    assert_eq!(parse_duration_bounds("abc"), None);
    assert_eq!(parse_duration_bounds("10x"), None);

    let dir = tempdir().unwrap();
    let ws = Workspace::init_and_open(dir.path()).unwrap();

    // Case-insensitive `dur:` / `duration:` prefixes, comparators, ranges, compound & colon.
    let (spec, warns) = ws.parse_query_with_warnings("DUR:<30s").unwrap();
    assert!(warns.is_empty());
    assert!(spec.needs_duration());
    assert!(spec.needs_meta());
    assert!(!spec.needs_image_dims());
    assert_eq!(
        spec.groups,
        vec![vec![Term::Duration(RangeFilter {
            min: None,
            max: Some((30_000, false)),
        })]]
    );

    let (spec, warns) = ws.parse_query_with_warnings("DURATION:>=2m").unwrap();
    assert!(warns.is_empty());
    assert_eq!(
        spec.groups,
        vec![vec![Term::Duration(RangeFilter {
            min: Some((120_000, true)),
            max: None,
        })]]
    );

    let (spec, warns) = ws.parse_query_with_warnings("dur:500ms..10s").unwrap();
    assert!(warns.is_empty());
    assert_eq!(
        spec.groups,
        vec![vec![Term::Duration(RangeFilter {
            min: Some((500, true)),
            max: Some((10_999, true)),
        })]]
    );

    let (spec, warns) = ws.parse_query_with_warnings("dur:10s..1m30s").unwrap();
    assert!(warns.is_empty());
    assert_eq!(
        spec.groups,
        vec![vec![Term::Duration(RangeFilter {
            min: Some((10_000, true)),
            max: Some((90_999, true)),
        })]]
    );

    let (spec, warns) = ws.parse_query_with_warnings("dur:0:10..2:00").unwrap();
    assert!(warns.is_empty());
    assert_eq!(
        spec.groups,
        vec![vec![Term::Duration(RangeFilter {
            min: Some((10_000, true)),
            max: Some((120_999, true)),
        })]]
    );

    let (spec, warns) = ws.parse_query_with_warnings("dur:>=1:00:00").unwrap();
    assert!(warns.is_empty());
    assert_eq!(
        spec.groups,
        vec![vec![Term::Duration(RangeFilter {
            min: Some((3_600_000, true)),
            max: None,
        })]]
    );

    // Invalid syntax warns cleanly and never panics; incomplete typing does not warn.
    let (bad_spec, bad_warns) = ws.parse_query_with_warnings("dur:bogus").unwrap();
    assert!(bad_spec.groups.is_empty());
    assert_eq!(bad_warns.len(), 1);
    assert!(bad_warns[0].contains("Invalid duration filter"));

    let (bare_spec, bare_warns) = ws.parse_query_with_warnings("dur:15").unwrap();
    assert!(bare_spec.groups.is_empty());
    assert_eq!(bare_warns.len(), 1);

    let (_, inc_warns) = ws.parse_query_with_warnings("dur:01:").unwrap();
    assert!(inc_warns.is_empty());
    let (_, inc2_warns) = ws.parse_query_with_warnings("dur:10s..").unwrap();
    assert!(inc2_warns.is_empty());
    let (empty_dur, empty_warns) = ws.parse_query_with_warnings("dur:").unwrap();
    assert!(empty_dur.groups.is_empty());
    assert!(empty_warns.is_empty());

    // Edge cases: zero, colon overflow, integer & float overflow, fractional minutes, inverted range.
    assert_eq!(parse_duration_bounds("0s"), Some((0, 999)));
    assert_eq!(parse_duration_bounds("0:00"), Some((0, 999)));
    assert_eq!(parse_duration_bounds("1:60"), None);
    assert_eq!(parse_duration_bounds("9999999999999999999h"), None);
    assert_eq!(parse_duration_bounds("18446744073709551616.0ms"), None);
    assert_eq!(parse_duration_bounds("1.5m"), Some((90_000, 90_000)));
    let (inv_spec, inv_warns) = ws.parse_query_with_warnings("dur:10s..5s").unwrap();
    assert!(inv_warns.is_empty());
    let inv_hits = ws.eval_query(
        &inv_spec,
        &[ScannedItem {
            rel_path: "a.mp4".into(),
            kind: EntryKind::File,
            ino: None,
        }],
        &HashMap::from([("a.mp4".to_string(), (10u64, 100i64))]),
        &crate::db::MediaMetaCache::from([(
            "a.mp4".to_string(),
            crate::db::MediaMeta {
                size: 10,
                mtime_ms: 100,
                duration_ms: Some(7_000),
                ..Default::default()
            },
        )]),
    );
    assert!(inv_hits.is_empty());
}

#[test]
fn duration_query_eval_stale_invalidation_and_video_probe_candidates() {
    use crate::db::MediaMeta;

    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("short.mp4"), b"s").unwrap();
    std::fs::write(dir.path().join("exact.mp4"), b"e").unwrap();
    std::fs::write(dir.path().join("long.mp4"), b"l").unwrap();
    std::fs::write(dir.path().join("stale.mp4"), b"x").unwrap();
    std::fs::write(dir.path().join("unprobed.mp4"), b"u").unwrap();
    std::fs::write(dir.path().join("unavailable.mp4"), b"n").unwrap();
    std::fs::write(dir.path().join("notes.txt"), b"t").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let disk_items = scan_workspace_parallel(ws.root(), ws.config(), &AtomicBool::new(false));
    let mut meta_cache = HashMap::new();
    for name in [
        "short.mp4",
        "exact.mp4",
        "long.mp4",
        "stale.mp4",
        "unprobed.mp4",
        "unavailable.mp4",
        "notes.txt",
    ] {
        meta_cache.insert(name.to_string(), (100u64, 1000i64));
    }

    let mut media_meta = crate::db::MediaMetaCache::new();
    media_meta.insert(
        "short.mp4".into(),
        MediaMeta {
            size: 100,
            mtime_ms: 1000,
            duration_ms: Some(500),
            ..Default::default()
        },
    );
    media_meta.insert(
        "exact.mp4".into(),
        MediaMeta {
            size: 100,
            mtime_ms: 1000,
            duration_ms: Some(10_450),
            ..Default::default()
        },
    );
    media_meta.insert(
        "long.mp4".into(),
        MediaMeta {
            size: 100,
            mtime_ms: 1000,
            duration_ms: Some(125_000),
            ..Default::default()
        },
    );
    // Stale mtime (999 != 1000) must not match.
    media_meta.insert(
        "stale.mp4".into(),
        MediaMeta {
            size: 100,
            mtime_ms: 999,
            duration_ms: Some(500),
            ..Default::default()
        },
    );
    // Already probed with unavailable duration (matches size/mtime).
    media_meta.insert(
        "unavailable.mp4".into(),
        MediaMeta {
            size: 100,
            mtime_ms: 1000,
            duration_ms: None,
            ..Default::default()
        },
    );

    let eval_names = |q: &str| -> Vec<String> {
        let spec = ws.parse_query(q).unwrap();
        ws.eval_query(&spec, &disk_items, &meta_cache, &media_meta)
            .into_iter()
            .map(|b| b.rel_path)
            .collect()
    };

    assert_eq!(eval_names("dur:500ms"), vec!["short.mp4"]);
    assert_eq!(eval_names("dur:10s"), vec!["exact.mp4"]);
    assert_eq!(eval_names("dur:<30s"), vec!["exact.mp4", "short.mp4"]);
    assert_eq!(eval_names("dur:>=2m"), vec!["long.mp4"]);
    assert_eq!(eval_names("dur:0:01..02:00"), vec!["exact.mp4"]);

    // Verify synchronous `ws.query()` reads `duration_ms` from SQLite `local_media_meta`.
    let sz_short = std::fs::metadata(dir.path().join("short.mp4"))
        .unwrap()
        .len();
    let mt_short = std::fs::metadata(dir.path().join("short.mp4"))
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    ws.upsert_media_meta(&[(
        "short.mp4".into(),
        MediaMeta {
            size: sz_short,
            mtime_ms: mt_short,
            width: Some(64),
            height: Some(64),
            duration_ms: Some(1_000),
        },
    )])
    .unwrap();
    let sync_hits: Vec<String> = ws
        .query(&ws.parse_query("dur:1s").unwrap())
        .unwrap()
        .into_iter()
        .map(|b| b.rel_path)
        .collect();
    assert_eq!(sync_hits, vec!["short.mp4"]);

    // `collect_unprobed_candidates_with_videos` returns only `unprobed.mp4` and `stale.mp4`
    // (skips `short`/`exact`/`long` with valid duration, `unavailable` already probed, and `notes.txt`).
    let dur_spec = ws.parse_query("dur:<30s").unwrap();
    let mut to_probe = ws.collect_unprobed_candidates_with_videos(
        &dur_spec,
        &disk_items,
        &meta_cache,
        &media_meta,
        |_| false,
        |p| p.ends_with(".mp4"),
        100,
    );
    to_probe.sort();
    assert_eq!(to_probe, vec!["stale.mp4", "unprobed.mp4"]);

    // Also works on `requires_managed()` queries with tags.
    let vid_tag = ws.create_tag(None, "clip", None).unwrap();
    ws.tag_path("unprobed.mp4", EntryKind::File, vid_tag)
        .unwrap();
    ws.tag_path("short.mp4", EntryKind::File, vid_tag).unwrap();
    let managed_spec = ws.parse_query("clip dur:<30s").unwrap();
    let managed_probe = ws.collect_unprobed_candidates_with_videos(
        &managed_spec,
        &disk_items,
        &meta_cache,
        &media_meta,
        |_| false,
        |p| p.ends_with(".mp4"),
        100,
    );
    assert_eq!(managed_probe, vec!["unprobed.mp4"]);

    // Combined `res:` + `dur:` collects both unprobed images and unprobed videos,
    // and matches only videos whose cached dims and duration both satisfy the query.
    let mut combined_items = disk_items.clone();
    combined_items.push(ScannedItem {
        rel_path: "unprobed.png".into(),
        kind: EntryKind::File,
        ino: None,
    });
    let mut combined_meta = meta_cache.clone();
    combined_meta.insert("unprobed.png".into(), (50, 1000));
    let mut combined_media = media_meta.clone();
    combined_media.insert(
        "exact.mp4".into(),
        MediaMeta {
            size: 100,
            mtime_ms: 1000,
            width: Some(1920),
            height: Some(1080),
            duration_ms: Some(10_450),
        },
    );
    let combined_spec = ws.parse_query("res:>=1920x1080 dur:<30s").unwrap();
    assert!(combined_spec.needs_image_dims());
    assert!(combined_spec.needs_duration());
    let mut combined_probe = ws.collect_unprobed_candidates_with_videos(
        &combined_spec,
        &combined_items,
        &combined_meta,
        &combined_media,
        |p| p.ends_with(".png"),
        |p| p.ends_with(".mp4"),
        100,
    );
    combined_probe.sort();
    assert_eq!(
        combined_probe,
        vec!["stale.mp4", "unprobed.mp4", "unprobed.png"]
    );
    let combined_hits: Vec<String> = ws
        .eval_query(
            &combined_spec,
            &combined_items,
            &combined_meta,
            &combined_media,
        )
        .into_iter()
        .map(|b| b.rel_path)
        .collect();
    assert_eq!(combined_hits, vec!["exact.mp4"]);
}

#[test]
fn query_resolves_tag_aliases_with_exact_name_precedence() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("kick.wav"), b"k").unwrap();
    std::fs::write(dir.path().join("bass.wav"), b"b").unwrap();
    std::fs::write(dir.path().join("exact_bd.wav"), b"e").unwrap();

    let mut ws = Workspace::init_and_open(dir.path()).unwrap();
    let kick = ws.ensure_tag_path("kick").unwrap();
    let bass = ws.ensure_tag_path("bass").unwrap();
    ws.set_tag_aliases(kick, &["bd".into(), "low".into()])
        .unwrap();
    ws.set_tag_aliases(bass, &["sub".into(), "low".into()])
        .unwrap();

    ws.tag_path("kick.wav", EntryKind::File, kick).unwrap();
    ws.tag_path("bass.wav", EntryKind::File, bass).unwrap();

    let disk = vec![
        ScannedItem {
            rel_path: "kick.wav".into(),
            kind: EntryKind::File,
            ino: None,
        },
        ScannedItem {
            rel_path: "bass.wav".into(),
            kind: EntryKind::File,
            ino: None,
        },
        ScannedItem {
            rel_path: "exact_bd.wav".into(),
            kind: EntryKind::File,
            ino: None,
        },
    ];
    let meta = HashMap::new();
    let media = MediaMetaCache::new();

    let run = |ws: &Workspace, q: &str| -> Vec<String> {
        let spec = ws.parse_query(q).unwrap();
        assert!(
            spec.warnings.is_empty(),
            "warnings for {q}: {:?}",
            spec.warnings
        );
        let mut paths: Vec<String> = ws
            .eval_query(&spec, &disk, &meta, &media)
            .into_iter()
            .map(|b| b.rel_path)
            .collect();
        paths.sort();
        paths
    };

    // Plain, `#`, `=`, `-` and case-insensitive alias lookup
    assert_eq!(run(&ws, "bd"), vec!["kick.wav"]);
    assert_eq!(run(&ws, "#BD"), vec!["kick.wav"]);
    assert_eq!(run(&ws, "=bd"), vec!["kick.wav"]);
    assert_eq!(run(&ws, "#sub"), vec!["bass.wav"]);
    assert_eq!(run(&ws, "-bd"), vec!["bass.wav", "exact_bd.wav"]);

    // Shared alias matches entries across both tags
    assert_eq!(run(&ws, "#low"), vec!["bass.wav", "kick.wav"]);

    // Exact canonical tag name takes precedence over alias when both exist
    let real_bd = ws.ensure_tag_path("bd").unwrap();
    ws.tag_path("exact_bd.wav", EntryKind::File, real_bd)
        .unwrap();
    assert_eq!(run(&ws, "bd"), vec!["exact_bd.wav"]);
    assert_eq!(run(&ws, "#bd"), vec!["exact_bd.wav"]);
}

#[test]
fn query_expr_parens_negated_groups_and_uniform_filter_negation() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("kick.wav"), b"k").unwrap();
    std::fs::write(root.join("kick.flac"), b"k").unwrap();
    std::fs::write(root.join("snare.flac"), b"s").unwrap();
    std::fs::write(root.join("snare.wav"), b"s").unwrap();
    std::fs::write(root.join("bass.mp3"), b"b").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    let kick = ws.ensure_tag_path("kick").unwrap();
    let snare = ws.ensure_tag_path("snare").unwrap();
    let bass = ws.ensure_tag_path("bass").unwrap();
    ws.tag_path("kick.wav", EntryKind::File, kick).unwrap();
    ws.tag_path("kick.flac", EntryKind::File, kick).unwrap();
    ws.tag_path("snare.flac", EntryKind::File, snare).unwrap();
    ws.tag_path("snare.wav", EntryKind::File, snare).unwrap();
    ws.tag_path("bass.mp3", EntryKind::File, bass).unwrap();

    let disk = vec![
        ScannedItem {
            rel_path: "sub".into(),
            kind: EntryKind::Dir,
            ino: None,
        },
        ScannedItem {
            rel_path: "kick.wav".into(),
            kind: EntryKind::File,
            ino: None,
        },
        ScannedItem {
            rel_path: "kick.flac".into(),
            kind: EntryKind::File,
            ino: None,
        },
        ScannedItem {
            rel_path: "snare.flac".into(),
            kind: EntryKind::File,
            ino: None,
        },
        ScannedItem {
            rel_path: "snare.wav".into(),
            kind: EntryKind::File,
            ino: None,
        },
        ScannedItem {
            rel_path: "bass.mp3".into(),
            kind: EntryKind::File,
            ino: None,
        },
    ];
    let mut meta = HashMap::new();
    meta.insert("kick.wav".into(), (100_u64, 1_000_i64));
    meta.insert("kick.flac".into(), (2_000_000_u64, 1_700_000_000_000_i64));
    meta.insert("snare.flac".into(), (500_u64, 1_000_i64));
    meta.insert("snare.wav".into(), (500_u64, 1_000_i64));
    meta.insert("bass.mp3".into(), (500_u64, 1_700_000_000_000_i64));
    let mut media = MediaMetaCache::new();
    media.insert(
        "kick.wav".into(),
        crate::db::MediaMeta {
            size: 100,
            mtime_ms: 1_000,
            width: Some(1920),
            height: Some(1080),
            duration_ms: Some(15_000),
        },
    );
    media.insert(
        "snare.flac".into(),
        crate::db::MediaMeta {
            size: 500,
            mtime_ms: 1_000,
            width: Some(640),
            height: Some(480),
            duration_ms: Some(2_000),
        },
    );

    let run = |q: &str| -> Vec<String> {
        let spec = ws.parse_query(q).unwrap();
        assert!(
            spec.warnings.is_empty(),
            "unexpected warnings for {q}: {:?}",
            spec.warnings
        );
        let mut out: Vec<String> = ws
            .eval_query(&spec, &disk, &meta, &media)
            .into_iter()
            .map(|b| b.rel_path)
            .collect();
        out.sort();
        out
    };

    // Parentheses & nested grouping
    assert_eq!(
        run("(kick ext:wav) OR (snare ext:flac)"),
        vec!["kick.wav", "snare.flac"]
    );
    assert_eq!(
        run("((kick OR snare) ext:wav) OR (bass ext:mp3)"),
        vec!["bass.mp3", "kick.wav", "snare.wav"]
    );

    // Negated groups
    assert_eq!(run("-(kick OR snare) type:file"), vec!["bass.mp3"]);
    assert_eq!(
        run("-(kick ext:flac) type:file"),
        vec!["bass.mp3", "kick.wav", "snare.flac", "snare.wav"]
    );

    // Uniform `-` negation on structured filters
    assert_eq!(
        run("-type:dir -size:>1m"),
        vec!["bass.mp3", "kick.wav", "snare.flac", "snare.wav"]
    );
    assert_eq!(
        run("-type:dir -date:2023"),
        vec!["kick.wav", "snare.flac", "snare.wav"]
    );
    assert_eq!(
        run("type:file -res:>=1920x1080"),
        vec!["bass.mp3", "kick.flac", "snare.flac", "snare.wav"]
    );
    assert_eq!(
        run("type:file -dur:>=10s"),
        vec!["bass.mp3", "kick.flac", "snare.flac", "snare.wav"]
    );
    assert_eq!(run("-type:file"), vec!["sub"]);
    assert_eq!(
        run("-untagged"),
        vec![
            "bass.mp3",
            "kick.flac",
            "kick.wav",
            "snare.flac",
            "snare.wav"
        ]
    );

    // Unmatched parens warn and recover gracefully without panicking
    let (u1, w1) = ws.parse_query_with_warnings("(kick ext:wav").unwrap();
    assert_eq!(w1, vec!["Unmatched '(' in query"]);
    assert_eq!(
        ws.eval_query(&u1, &disk, &meta, &media)
            .into_iter()
            .map(|b| b.rel_path)
            .collect::<Vec<_>>(),
        vec!["kick.wav"]
    );
    let (u2, w2) = ws.parse_query_with_warnings("bass )").unwrap();
    assert_eq!(w2, vec!["Unmatched ')' in query"]);
    assert_eq!(
        ws.eval_query(&u2, &disk, &meta, &media)
            .into_iter()
            .map(|b| b.rel_path)
            .collect::<Vec<_>>(),
        vec!["bass.mp3"]
    );

    // Soundness of `requires_managed` and `can_match_missing` under Not / Or / And
    assert!(ws.parse_query("-untagged").unwrap().requires_managed());
    assert!(
        ws.parse_query("-status:present")
            .unwrap()
            .requires_managed()
    );
    assert!(!ws.parse_query("-kick").unwrap().requires_managed());
    assert!(
        !ws.parse_query("kick OR ext:wav")
            .unwrap()
            .requires_managed()
    );
    assert!(
        ws.parse_query("(kick OR snare)")
            .unwrap()
            .requires_managed()
    );
    assert!(
        ws.parse_query("-(kick OR untagged)")
            .unwrap()
            .requires_managed()
    );
    assert!(
        !ws.parse_query("-(kick ext:wav)")
            .unwrap()
            .requires_managed()
    );

    assert!(
        !ws.parse_query("status:present")
            .unwrap()
            .can_match_missing()
    );
    assert!(
        !ws.parse_query("-status:missing")
            .unwrap()
            .can_match_missing()
    );
    assert!(
        ws.parse_query("-status:present")
            .unwrap()
            .can_match_missing()
    );
    assert!(
        ws.parse_query("status:present OR status:missing")
            .unwrap()
            .can_match_missing()
    );
    assert!(
        ws.parse_query("-(status:present OR kick)")
            .unwrap()
            .can_match_missing()
    );
    assert!(
        !ws.parse_query("-(status:missing OR kick)")
            .unwrap()
            .can_match_missing()
    );
}

#[test]
fn query_path_dir_name_tags_and_duplicate_filters() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("my folder/kicks")).unwrap();
    std::fs::create_dir_all(root.join("kicks_old")).unwrap();
    std::fs::write(root.join("my folder/kicks/a.wav"), b"same-content").unwrap();
    std::fs::write(root.join("kicks_old/b.wav"), b"same-content").unwrap();
    std::fs::write(root.join("kicks_old/c.wav"), b"unique-copy").unwrap();
    std::fs::write(root.join("kicks.wav"), b"root-file").unwrap();
    std::fs::write(root.join("missing_dup.wav"), b"same-content").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    let t1 = ws.ensure_tag_path("drums").unwrap();
    let t2 = ws.ensure_tag_path("fav").unwrap();
    let ea = ws
        .tag_path("my folder/kicks/a.wav", EntryKind::File, t1)
        .unwrap();
    ws.tag_entry(ea, t2).unwrap();
    let eb = ws.tag_path("kicks_old/b.wav", EntryKind::File, t1).unwrap();
    let em = ws.tag_path("missing_dup.wav", EntryKind::File, t1).unwrap();
    std::fs::remove_file(root.join("missing_dup.wav")).unwrap();

    // Set content_hash directly on entries (ea + eb share hash, em is missing, c.wav is unmanaged).
    ws.conn_mut()
        .execute(
            "UPDATE entries SET content_hash = 'hash_dup' WHERE id IN (?1, ?2, ?3)",
            rusqlite::params![ea.to_string(), eb.to_string(), em.to_string()],
        )
        .unwrap();
    ws.conn_mut()
        .execute(
            "UPDATE entries SET status = 'missing' WHERE id = ?1",
            rusqlite::params![em.to_string()],
        )
        .unwrap();
    ws.reload_state().unwrap();

    let disk = vec![
        ScannedItem {
            rel_path: "my folder/kicks/a.wav".into(),
            kind: EntryKind::File,
            ino: None,
        },
        ScannedItem {
            rel_path: "kicks_old/b.wav".into(),
            kind: EntryKind::File,
            ino: None,
        },
        ScannedItem {
            rel_path: "kicks_old/c.wav".into(),
            kind: EntryKind::File,
            ino: None,
        },
        ScannedItem {
            rel_path: "kicks.wav".into(),
            kind: EntryKind::File,
            ino: None,
        },
    ];
    let meta = HashMap::new();
    let media = MediaMetaCache::new();

    let run = |q: &str| -> Vec<String> {
        let spec = ws.parse_query(q).unwrap();
        assert!(
            spec.warnings.is_empty(),
            "unexpected warnings for {q}: {:?}",
            spec.warnings
        );
        let mut out: Vec<String> = ws
            .eval_query(&spec, &disk, &meta, &media)
            .into_iter()
            .map(|b| b.rel_path)
            .collect();
        out.sort();
        out
    };

    // `path:` matches substring of normalized rel_path (including quoted spaces and negation)
    assert_eq!(run("path:\"my folder\""), vec!["my folder/kicks/a.wav"]);
    assert_eq!(
        run("path:\"my folder/kicks\""),
        vec!["my folder/kicks/a.wav"]
    );
    assert_eq!(
        run("status:present -path:kicks_old"),
        vec!["kicks.wav", "my folder/kicks/a.wav"]
    );

    // `dir:` matches parent directory segments/prefixes only (not basename or partial segment)
    assert_eq!(run("dir:kicks"), vec!["my folder/kicks/a.wav"]);
    assert_eq!(run("dir:\"my folder\""), vec!["my folder/kicks/a.wav"]);
    assert_eq!(
        run("dir:\"my folder/kicks\""),
        vec!["my folder/kicks/a.wav"]
    );
    assert_eq!(
        run("status:present -dir:kicks"),
        vec!["kicks.wav", "kicks_old/b.wav", "kicks_old/c.wav"]
    );

    // `name:` matches basename only (NOT parent directory names)
    assert_eq!(run("name:kicks"), vec!["kicks.wav"]);
    assert_eq!(run("name:A.WAV"), vec!["my folder/kicks/a.wav"]);
    assert_eq!(
        run("status:present -name:kicks"),
        vec![
            "kicks_old/b.wav",
            "kicks_old/c.wav",
            "my folder/kicks/a.wav"
        ]
    );

    // `tags:` and `tagged` + negations
    assert_eq!(run("tags:0"), vec!["kicks.wav", "kicks_old/c.wav"]);
    assert_eq!(
        run("tagged"),
        vec![
            "kicks_old/b.wav",
            "missing_dup.wav",
            "my folder/kicks/a.wav"
        ]
    );
    assert_eq!(run("tags:>=2"), vec!["my folder/kicks/a.wav"]);
    assert_eq!(run("tags:1..1"), vec!["kicks_old/b.wav", "missing_dup.wav"]);
    assert_eq!(run("-tagged"), vec!["kicks.wav", "kicks_old/c.wav"]);
    assert_eq!(
        run("-tags:0"),
        vec![
            "kicks_old/b.wav",
            "missing_dup.wav",
            "my folder/kicks/a.wav"
        ]
    );
    assert!(ws.parse_query("tagged").unwrap().requires_managed());
    assert!(ws.parse_query("tags:>=1").unwrap().requires_managed());
    assert!(!ws.parse_query("tags:0").unwrap().requires_managed());
    assert!(ws.parse_query("-tags:0").unwrap().requires_managed());
    assert!(!ws.parse_query("-tagged").unwrap().requires_managed());

    // `is:duplicate` / `is:dup` matches only present managed files sharing content_hash >= 2
    assert_eq!(
        run("is:duplicate"),
        vec!["kicks_old/b.wav", "my folder/kicks/a.wav"]
    );
    assert_eq!(
        run("is:dup"),
        vec!["kicks_old/b.wav", "my folder/kicks/a.wav"]
    );
    assert_eq!(
        run("status:present -is:duplicate"),
        vec!["kicks.wav", "kicks_old/c.wav"]
    );
    assert!(ws.parse_query("is:duplicate").unwrap().requires_managed());
    assert!(!ws.parse_query("is:duplicate").unwrap().can_match_missing());
    assert!(!ws.parse_query("-is:duplicate").unwrap().requires_managed());
    assert!(ws.parse_query("-is:duplicate").unwrap().can_match_missing());
}

#[test]
fn query_reviewer_regressions_dir_bounds_neg_alias_or_gaps_and_dup_probe() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("fooo/bar")).unwrap();
    std::fs::create_dir_all(root.join("2000")).unwrap();
    std::fs::create_dir_all(root.join("baa")).unwrap();
    std::fs::write(root.join("fooo/bar/file.wav"), b"1").unwrap();
    std::fs::write(root.join("2000/file.wav"), b"2").unwrap();
    std::fs::write(root.join("baa/file.wav"), b"3").unwrap();
    std::fs::write(root.join("kick.wav"), b"dup").unwrap();
    std::fs::write(root.join("bass.wav"), b"dup").unwrap();
    std::fs::write(root.join("snare.wav"), b"uniq").unwrap();
    std::fs::write(root.join("other.txt"), b"x").unwrap();

    let mut ws = Workspace::init_and_open(root).unwrap();
    let kick = ws.ensure_tag_path("kick").unwrap();
    let bass = ws.ensure_tag_path("bass").unwrap();
    let snare = ws.ensure_tag_path("snare").unwrap();
    ws.set_tag_aliases(kick, &["low".into()]).unwrap();
    ws.set_tag_aliases(bass, &["low".into()]).unwrap();

    let ek = ws.tag_path("kick.wav", EntryKind::File, kick).unwrap();
    let eb = ws.tag_path("bass.wav", EntryKind::File, bass).unwrap();
    ws.tag_path("snare.wav", EntryKind::File, snare).unwrap();
    ws.conn_mut()
        .execute(
            "UPDATE entries SET content_hash = 'same_h' WHERE id IN (?1, ?2)",
            rusqlite::params![ek.to_string(), eb.to_string()],
        )
        .unwrap();
    ws.reload_state().unwrap();

    let disk = vec![
        ScannedItem {
            rel_path: "fooo/bar/file.wav".into(),
            kind: EntryKind::File,
            ino: None,
        },
        ScannedItem {
            rel_path: "2000/file.wav".into(),
            kind: EntryKind::File,
            ino: None,
        },
        ScannedItem {
            rel_path: "baa/file.wav".into(),
            kind: EntryKind::File,
            ino: None,
        },
        ScannedItem {
            rel_path: "kick.wav".into(),
            kind: EntryKind::File,
            ino: None,
        },
        ScannedItem {
            rel_path: "bass.wav".into(),
            kind: EntryKind::File,
            ino: None,
        },
        ScannedItem {
            rel_path: "snare.wav".into(),
            kind: EntryKind::File,
            ino: None,
        },
        ScannedItem {
            rel_path: "other.txt".into(),
            kind: EntryKind::File,
            ino: None,
        },
    ];
    let meta = HashMap::new();
    let media = MediaMetaCache::new();
    let run = |q: &str| -> Vec<String> {
        let spec = ws.parse_query(q).unwrap();
        let mut out: Vec<String> = ws
            .eval_query(&spec, &disk, &meta, &media)
            .into_iter()
            .map(|b| b.rel_path)
            .collect();
        out.sort();
        out
    };

    // Bug #1: mid-segment dir matches must NOT hit
    assert!(run("dir:oo").is_empty());
    assert!(run("dir:0").is_empty());
    assert!(run("dir:a").is_empty());
    assert_eq!(run("dir:bar"), vec!["fooo/bar/file.wav"]);

    // Bug #2: negated multi-match alias must exclude ALL matching tags (AND, not OR)
    assert_eq!(
        run("name:.wav -low"),
        vec![
            "baa/file.wav",
            "2000/file.wav",
            "fooo/bar/file.wav",
            "snare.wav"
        ]
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
    );
    assert!(!run("-low").contains(&"kick.wav".to_string()));
    assert!(!run("-low").contains(&"bass.wav".to_string()));
    assert!(!run("-#low").contains(&"kick.wav".to_string()));
    assert!(!run("-#low").contains(&"bass.wav".to_string()));
    assert!(run("-low").contains(&"snare.wav".to_string()));

    // Bug #6: OR across empty parens or consecutive OR tokens stays disjunction
    assert_eq!(run("kick OR () OR snare"), vec!["kick.wav", "snare.wav"]);
    assert_eq!(run("kick OR OR snare"), vec!["kick.wav", "snare.wav"]);

    // Bug #3: probe prefilter must preserve duplicate candidates inside OR expressions
    let dup_spec = ws
        .parse_query("(is:duplicate OR ext:png) size:>1m")
        .unwrap();
    assert!(!dup_spec.requires_managed());
    let mut probed = ws.collect_unprobed_candidates_with_videos(
        &dup_spec,
        &disk,
        &meta,
        &media,
        |p| p.ends_with(".png"),
        |_| false,
        100,
    );
    probed.sort();
    assert_eq!(probed, vec!["bass.wav", "kick.wav"]);
}
