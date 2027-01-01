use std::path::Path;

use super::*;
use crate::addons::Stream;
use crate::library::{LocalFile, parse_name, parse_quality};
use crate::services::{FoundStream, StreamResults};
use crate::tracks::{Subtitles, Track, TrackChoices, TrackKind};

fn stream(json: serde_json::Value) -> FoundStream {
    FoundStream {
        source: "Source".into(),
        stream: serde_json::from_value(json).unwrap(),
    }
}

fn direct(id: &str, title: &str) -> FoundStream {
    stream(serde_json::json!({
        "url": format!("https://cdn.example/{id}.mkv"),
        "title": title,
    }))
}

fn direct_hinted(
    id: &str,
    title: &str,
    filename: Option<&str>,
    video_size: Option<u64>,
) -> FoundStream {
    stream(serde_json::json!({
        "url": format!("https://cdn.example/{id}.mkv"),
        "title": title,
        "behaviorHints": {
            "filename": filename,
            "videoSize": video_size,
        }
    }))
}

fn p2p(hash_byte: &str, title: &str) -> FoundStream {
    stream(serde_json::json!({
        "infoHash": hash_byte.repeat(20),
        "title": title,
    }))
}

fn results(streams: Vec<FoundStream>) -> StreamResults {
    StreamResults {
        streams,
        asked: 1,
        ..Default::default()
    }
}

fn picked_id(
    streams: Vec<FoundStream>,
    prefs: PlaybackQuality,
    runtime_secs: Option<u32>,
    is_series: bool,
) -> Option<String> {
    let r = results(streams);
    pick_stream(&r, prefs, runtime_secs, is_series).map(|f| f.stream.dedupe_key())
}

fn local_file(path: &str, size: u64) -> LocalFile {
    let p = Path::new(path);
    let name = p.file_stem().unwrap().to_str().unwrap();
    LocalFile {
        path: p.to_path_buf(),
        size,
        modified: 0,
        parsed: parse_name(name),
        quality: parse_quality(name),
        cluster: String::new(),
        matched: None,
        place: Default::default(),
        remote: None,
    }
}

#[test]
fn minimum_resolution_prefers_meeting_streams_and_falls_back_to_closest() {
    let prefs = PlaybackQuality {
        min_resolution: MinResolution::P1080,
        picture_quality: PictureQuality::Any,
    };

    let picked = picked_id(
        vec![
            direct("sd720", "Movie 720p WEB-DL"),
            p2p("11", "Movie 4K BluRay"),
            direct("fhd", "Movie 1080p WEB-DL"),
            direct("uhd", "Movie 2160p BluRay"),
        ],
        prefs,
        None,
        false,
    );
    assert_eq!(picked.as_deref(), Some("https://cdn.example/fhd.mkv"));

    let picked = picked_id(
        vec![
            direct("sd720", "Movie 720p WEB-DL"),
            p2p("22", "Movie 1080p WEB-DL"),
        ],
        prefs,
        None,
        false,
    );
    assert_eq!(
        picked.as_deref(),
        Some(format!("{}:None", "22".repeat(20))).as_deref()
    );

    let uhd = PlaybackQuality {
        min_resolution: MinResolution::Uhd4k,
        picture_quality: PictureQuality::Any,
    };
    let picked = picked_id(
        vec![
            direct("unknown", "Movie BluRay"),
            direct("sd480", "Movie 480p"),
            direct("hd720", "Movie 720p"),
            direct("fhd", "Movie 1080p"),
        ],
        uhd,
        None,
        false,
    );
    assert_eq!(picked.as_deref(), Some("https://cdn.example/fhd.mkv"));

    let picked = picked_id(vec![direct("unknown", "Mystery clip")], uhd, None, false);
    assert_eq!(picked.as_deref(), Some("https://cdn.example/unknown.mkv"));
}

#[test]
fn picture_quality_scales_with_resolution_and_codec_and_falls_back() {
    let two_hours = Some(7200);
    let standard = PlaybackQuality {
        min_resolution: MinResolution::P1080,
        picture_quality: PictureQuality::Standard,
    };

    let picked = picked_id(
        vec![
            direct("tiny", "Movie 1080p x264\n💾 1.5 GB"),
            direct("solid", "Movie 1080p x264\n💾 5.0 GB"),
        ],
        standard,
        two_hours,
        false,
    );
    assert_eq!(picked.as_deref(), Some("https://cdn.example/solid.mkv"));

    let picked = picked_id(
        vec![
            direct("h264", "Movie 1080p x264\n💾 3.0 GB"),
            direct("hevc", "Movie 1080p HEVC\n💾 3.0 GB"),
        ],
        standard,
        two_hours,
        false,
    );
    assert_eq!(picked.as_deref(), Some("https://cdn.example/hevc.mkv"));

    let picked = picked_id(
        vec![
            direct("h264", "Movie 1080p H264\n💾 3.0 GB"),
            direct("av1", "Movie 1080p AV1\n💾 3.0 GB"),
        ],
        standard,
        two_hours,
        false,
    );
    assert_eq!(picked.as_deref(), Some("https://cdn.example/av1.mkv"));

    let picked = picked_id(
        vec![
            direct("bad4k", "Movie 2160p HEVC\n💾 4.0 GB"),
            direct("good1080", "Movie 1080p x264\n💾 5.0 GB"),
        ],
        standard,
        two_hours,
        false,
    );
    assert_eq!(picked.as_deref(), Some("https://cdn.example/good1080.mkv"));

    let picked = picked_id(
        vec![
            direct("unknown", "Movie 1080p x264"),
            direct("good", "Movie 1080p x264\n💾 5.0 GB"),
        ],
        standard,
        two_hours,
        false,
    );
    assert_eq!(picked.as_deref(), Some("https://cdn.example/good.mkv"));

    let picked = picked_id(
        vec![
            direct("bad", "Movie 1080p x264\n💾 1.2 GB"),
            direct("unknown", "Movie 1080p x264"),
        ],
        standard,
        two_hours,
        false,
    );
    assert_eq!(picked.as_deref(), Some("https://cdn.example/unknown.mkv"));

    let high = PlaybackQuality {
        min_resolution: MinResolution::P1080,
        picture_quality: PictureQuality::High,
    };
    let picked = picked_id(
        vec![
            direct("worst", "Movie 1080p x264\n💾 1.5 GB"),
            direct("closer", "Movie 1080p x264\n💾 5.5 GB"),
        ],
        high,
        two_hours,
        false,
    );
    assert_eq!(picked.as_deref(), Some("https://cdn.example/closer.mkv"));
}

#[test]
fn behavior_hints_video_size_and_text_sizes_are_parsed() {
    let hinted: Stream = serde_json::from_value(serde_json::json!({
        "url": "https://cdn.example/a.mkv",
        "title": "Movie 1080p x264",
        "behaviorHints": { "videoSize": 5_000_000_000u64 }
    }))
    .unwrap();
    assert_eq!(stream_size_bytes(&hinted, false), Some(5_000_000_000));

    let str_hinted: Stream = serde_json::from_value(serde_json::json!({
        "url": "https://cdn.example/b.mkv",
        "behaviorHints": { "videoSize": "2500000000" }
    }))
    .unwrap();
    assert_eq!(stream_size_bytes(&str_hinted, false), Some(2_500_000_000));

    assert_eq!(parse_size_bytes("👤 42 💾 2.1 GB ⚙️"), Some(2_100_000_000));
    assert_eq!(parse_size_bytes("💾 850 MB"), Some(850_000_000));
    assert_eq!(parse_size_bytes("💾 2,5 GiB"), Some(2_684_354_560));
    assert_eq!(parse_size_bytes("💾 1,200 MB"), Some(1_200_000_000));
    assert_eq!(parse_size_bytes("💾 32.4 GB / 1.8 GB"), None);
}

#[test]
fn season_packs_do_not_use_pack_size_as_episode_bitrate() {
    let episode_runtime = Some(2700);
    let high = PlaybackQuality {
        min_resolution: MinResolution::P1080,
        picture_quality: PictureQuality::High,
    };

    let pack = direct(
        "pack",
        "Show.S01.1080p.BluRay.x264\nShow.S01E01.1080p.BluRay.x264.mkv\n👤 90 💾 35.0 GB",
    );
    assert!(is_season_pack(&pack.stream, true));
    assert_eq!(stream_size_bytes(&pack.stream, true), None);

    let single = direct("ep", "Show.S01E01.1080p.BluRay.x264\n👤 10 💾 3.5 GB");
    assert!(!is_season_pack(&single.stream, true));
    assert_eq!(stream_size_bytes(&single.stream, true), Some(3_500_000_000));

    let picked = picked_id(vec![pack, single], high, episode_runtime, true);
    assert_eq!(picked.as_deref(), Some("https://cdn.example/ep.mkv"));

    let hinted_pack = direct_hinted(
        "hinted-pack",
        "Show.S01.Complete.1080p.BluRay\n💾 35.0 GB",
        Some("Show.S01E01.1080p.BluRay.x264.mkv"),
        Some(3_600_000_000),
    );
    assert_eq!(
        stream_size_bytes(&hinted_pack.stream, true),
        Some(3_600_000_000)
    );

    let unnamed_pack = direct_hinted(
        "unnamed-pack",
        "Show.S01-S03.1080p.Complete",
        None,
        Some(80_000_000_000),
    );
    assert_eq!(stream_size_bytes(&unnamed_pack.stream, true), None);

    for title in [
        "[SubsPlease] Show (01-12) [1080p] [Batch]\n💾 16.2 GB",
        "Show.Season.1.1080p.WEB-DL\n💾 20 GB",
        "Show.S01E01-E10.1080p.WEB-DL\n💾 18 GB",
    ] {
        let s = direct("p", title);
        assert!(is_season_pack(&s.stream, true), "{title}");
        assert_eq!(stream_size_bytes(&s.stream, true), None, "{title}");
    }

    let movie = direct("movie", "A.Complete.Unknown.2024.1080p.WEB-DL\n💾 5.2 GB");
    assert!(!is_season_pack(&movie.stream, false));
    assert_eq!(stream_size_bytes(&movie.stream, false), Some(5_200_000_000));
}

#[test]
fn local_files_are_ordered_by_preferences_without_dropping_any() {
    let runtime = Some(7200);
    let mut files = vec![
        local_file("/movies/Film.2024.2160p.WEBRip.HEVC.mkv", 4_000_000_000),
        local_file("/movies/Film.2024.1080p.BluRay.x264.mkv", 12_000_000_000),
        local_file("/movies/Film.2024.720p.WEB-DL.mkv", 3_000_000_000),
    ];

    let mut default_order = files.clone();
    order_local_files(&mut default_order, PlaybackQuality::default(), runtime);
    assert_eq!(default_order[0].quality.resolution, 2160);

    let prefs = PlaybackQuality {
        min_resolution: MinResolution::P1080,
        picture_quality: PictureQuality::High,
    };
    order_local_files(&mut files, prefs, runtime);
    assert_eq!(files.len(), 3);
    assert_eq!(files[0].quality.resolution, 1080);

    let mut lone = vec![local_file("/movies/Film.2024.720p.mkv", 2_000_000_000)];
    order_local_files(
        &mut lone,
        PlaybackQuality {
            min_resolution: MinResolution::Uhd4k,
            picture_quality: PictureQuality::Best,
        },
        runtime,
    );
    assert_eq!(lone.len(), 1);
}

#[test]
fn default_language_matching_and_precedence() {
    let track = |id: i64, kind: TrackKind, lang: &str, selected: bool| Track {
        id,
        kind,
        title: None,
        lang: (!lang.is_empty()).then(|| lang.to_string()),
        selected,
        forced: false,
    };

    let tracks = vec![
        track(1, TrackKind::Audio, "eng", true),
        track(2, TrackKind::Audio, "fra", false),
        track(1, TrackKind::Sub, "eng", false),
        track(2, TrackKind::Sub, "fre", false),
    ];

    let empty = TrackChoices::default();
    assert_eq!(
        empty.pick_with_default(&tracks, TrackKind::Audio, None),
        None
    );
    assert_eq!(empty.pick_with_default(&tracks, TrackKind::Sub, None), None);

    for code in ["fr", "fre", "fra", "fr-CA"] {
        assert_eq!(
            empty.pick_with_default(&tracks, TrackKind::Audio, Some(code)),
            Some(Some(2)),
            "{code}"
        );
        assert_eq!(
            empty.pick_with_default(&tracks, TrackKind::Sub, Some(code)),
            None,
            "{code}"
        );
    }

    let anime = vec![
        track(1, TrackKind::Audio, "jpn", true),
        track(1, TrackKind::Sub, "spa", false),
        track(2, TrackKind::Sub, "fra", false),
    ];
    assert_eq!(
        empty.pick_with_default(&anime, TrackKind::Audio, Some("fr")),
        None
    );
    assert_eq!(
        empty.pick_with_default(&anime, TrackKind::Sub, Some("fr")),
        Some(Some(2))
    );

    let anime_no_fr = vec![
        track(1, TrackKind::Audio, "jpn", true),
        track(1, TrackKind::Sub, "spa", false),
    ];
    assert_eq!(
        empty.pick_with_default(&anime_no_fr, TrackKind::Sub, Some("fr")),
        None
    );
    assert_eq!(
        empty
            .missing_subtitles_with_default(&anime_no_fr, Some("fr"), "en")
            .and_then(|w| Some(w.lang()?.to_string())),
        Some("fr".to_string())
    );
    assert_eq!(
        empty.missing_subtitles_with_default(&anime_no_fr, None, "en"),
        None
    );

    let sub_on = vec![
        track(1, TrackKind::Audio, "eng", true),
        track(1, TrackKind::Sub, "spa", true),
        track(2, TrackKind::Sub, "eng", false),
    ];
    assert_eq!(
        empty.pick_with_default(&sub_on, TrackKind::Sub, Some("en")),
        Some(Some(2))
    );

    let mut remembered = TrackChoices::default();
    remembered.choose(&tracks, TrackKind::Audio, Some(1));
    assert_eq!(
        remembered.pick_with_default(&tracks, TrackKind::Audio, Some("fr")),
        Some(Some(1))
    );
    let french_only = vec![
        track(1, TrackKind::Audio, "jpn", true),
        track(2, TrackKind::Audio, "fre", false),
    ];
    assert_eq!(
        remembered.pick_with_default(&french_only, TrackKind::Audio, Some("fr")),
        Some(Some(2))
    );

    remembered.choose(&anime, TrackKind::Sub, None);
    assert_eq!(remembered.subtitles, Some(Subtitles::Off));
    assert_eq!(
        remembered.pick_with_default(&anime, TrackKind::Sub, Some("fr")),
        Some(None)
    );
    assert_eq!(
        remembered.missing_subtitles_with_default(&anime_no_fr, Some("fr"), "en"),
        None
    );
}

#[tear_pbt::test]
fn prop_default_prefs_match_legacy_pick_and_never_refuse_playable() {
    use tear_pbt::prelude::*;

    let res = gens::constant_from(["", "480p", "720p", "1080p", "2160p"]);
    let codec = gens::constant_from(["", "x264", "HEVC", "AV1"]);
    let size = gens::constant_from(["", "💾 1.2 GB", "💾 5.0 GB", "💾 20 GB"]);
    let spec = gens::tuple((gens::bool(), res, codec, size));
    let specs = gens::vec(spec, 1..=8);
    let min_res = gens::constant_from(MinResolution::ALL);
    let qual = gens::constant_from(PictureQuality::ALL);
    let runtime = gens::option(gens::constant_from([1800u32, 3600, 7200]));
    let is_series = gens::bool();

    property(
        (specs, min_res, qual, runtime, is_series),
        |_cx, (specs, min_res, qual, runtime, is_series)| {
            let streams: Vec<FoundStream> = specs
                .iter()
                .enumerate()
                .map(|(i, &(is_p2p, res, codec, size))| {
                    let title = format!("Title {res} {codec}\n{size}");
                    if is_p2p {
                        p2p(&format!("{:02x}", i + 10), &title)
                    } else {
                        direct(&format!("s{i}"), &title)
                    }
                })
                .collect();
            let r = results(streams);

            let legacy = r
                .playable()
                .find(|f| !f.stream.is_p2p())
                .or_else(|| r.playable().next())
                .map(|f| f.stream.dedupe_key());
            let default_pick = pick_stream(&r, PlaybackQuality::default(), runtime, is_series)
                .map(|f| f.stream.dedupe_key());
            prop_assert_eq!(default_pick, legacy);

            let configured = PlaybackQuality {
                min_resolution: min_res,
                picture_quality: qual,
            };
            let picked = pick_stream(&r, configured, runtime, is_series);
            prop_assert!(picked.is_some());
        },
    )
    .check();
}
