use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::Connection;
use tear_pbt::prelude::*;

use crate::episode_ratings::{CachedEpisodeRatings, EpisodeRatings, EpisodeRatingsCache};
use crate::library::{
    Library, LocalFile, MATCHER_VERSION, MATCHES_FILE, Match, MatchRule, Place, Quality,
    parse_name, triage,
};
use crate::ratings::{CachedRatings, Ratings, RatingsCache, TTL_SECS};
use crate::services::{CatalogService, LibraryService, PreferencesService, WatchService};
use crate::store::db::{SCHEMA_VERSION, open_memory, open_ro_live};
use crate::store::{Store, now};
use crate::tracks::{Subtitles, Track, TrackChoices, TrackKind, Wanted};
use crate::watch::{PlayItem, WatchDelta, WatchEntry, WatchState};

fn play_item(id: &str, name: &str) -> PlayItem {
    PlayItem {
        meta_id: id.split(':').next().unwrap_or(id).into(),
        kind: if id.contains(':') { "series" } else { "movie" }.into(),
        name: name.into(),
        poster: Some(format!(
            "https://images.metahub.space/poster/small/{id}/img"
        )),
        video_id: id.into(),
        episode_label: id.contains(':').then(|| "S1 E1".into()),
    }
}

fn local_file(path: &str, matched: Option<Match>) -> LocalFile {
    let stem = std::path::Path::new(path)
        .file_stem()
        .unwrap()
        .to_str()
        .unwrap();
    LocalFile {
        path: PathBuf::from(path),
        size: 1_500_000_000,
        modified: 1_700_000_000,
        parsed: parse_name(stem),
        quality: Quality::default(),
        cluster: String::new(),
        matched,
        place: Place::default(),
        remote: None,
    }
}

#[test]
fn database_configures_wal_pragmas_and_schema_version() {
    let store = Store::temporary();
    let _ = WatchService::load(&store);
    store
        .with_rw_db(|conn| {
            let journal: String = conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
            let sync: i64 = conn.pragma_query_value(None, "synchronous", |r| r.get(0))?;
            let fk: i64 = conn.pragma_query_value(None, "foreign_keys", |r| r.get(0))?;
            let busy: i64 = conn.pragma_query_value(None, "busy_timeout", |r| r.get(0))?;
            let version: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
            assert_eq!(journal.to_ascii_lowercase(), "wal");
            assert_eq!(sync, 1);
            assert_eq!(fk, 1);
            assert_eq!(busy, 5000);
            assert_eq!(version, SCHEMA_VERSION);
            Ok(())
        })
        .unwrap();

    let conn = open_memory().unwrap();
    conn.execute(
        "INSERT INTO episode_ratings_series (meta_id, source, fetched_at) VALUES ('tt1', 'TVmaze', 100)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO episode_ratings (meta_id, video_id, score) VALUES ('tt1', 'tt1:1:1', 8.5)",
        [],
    )
    .unwrap();
    conn.execute(
        "DELETE FROM episode_ratings_series WHERE meta_id = 'tt1'",
        [],
    )
    .unwrap();
    let left: i64 = conn
        .query_row("SELECT COUNT(*) FROM episode_ratings", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn newer_schema_version_is_rejected_without_corrupting_db() {
    let store = Store::temporary();
    let _ = WatchService::load(&store);
    let conn = Connection::open(store.db_path()).unwrap();
    conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    drop(conn);

    let fresh = Store::new(store.root().to_owned());
    let err = fresh.with_rw_db(|_| Ok(())).unwrap_err();
    assert!(err.to_string().contains("newer"), "{err:#}");
    assert!(store.db_path().exists());
}

#[test]
fn migrates_v0017_json_fixtures_once_preserves_legacy_files_and_reloads() {
    let store = Store::temporary();
    let root = store.root();
    let ts = now();

    std::fs::write(
        root.join("settings.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "library_folders": ["/media/tv"],
            "quick_play_movies": true
        }))
        .unwrap(),
    )
    .unwrap();

    let mut legacy_watch = WatchState::default();
    legacy_watch.entries.insert(
        "tt0903747:1:1".into(),
        WatchEntry {
            meta_id: "tt0903747".into(),
            kind: "series".into(),
            name: "Breaking Bad".into(),
            poster: Some("https://images.metahub.space/poster/small/tt0903747/img".into()),
            video_id: "tt0903747:1:1".into(),
            episode_label: Some("S1 E1".into()),
            position: 1234.5,
            duration: 3000.0,
            watched: false,
            updated: ts - 60,
        },
    );
    std::fs::write(
        root.join(WatchState::FILE),
        serde_json::to_vec_pretty(&legacy_watch).unwrap(),
    )
    .unwrap();

    let legacy_tracks = TrackChoices {
        audio: Some(Wanted::from_parts(
            Some("jpn".into()),
            Some("Stereo".into()),
            false,
            1,
        )),
        subtitles: Some(Subtitles::On(Wanted::from_parts(
            Some("eng".into()),
            Some("Signs".into()),
            true,
            0,
        ))),
    };
    std::fs::write(
        root.join(TrackChoices::FILE),
        serde_json::to_vec_pretty(&legacy_tracks).unwrap(),
    )
    .unwrap();

    let mut files = vec![
        local_file(
            "/media/tv/Show/Show.S01E01.1080p.BluRay.mkv",
            Some(Match {
                id: "tt0903747".into(),
                kind: "series".into(),
                name: "Breaking Bad".into(),
                poster: Some("https://images.metahub.space/poster/small/tt0903747/img".into()),
                background: None,
                year: Some("2008".into()),
            }),
        ),
        local_file("/media/tv/Unknown/Zorbl.S01E01.mkv", None),
    ];
    triage(&mut files);
    let legacy_library = Library {
        files,
        shared: Vec::new(),
        misses: HashSet::from(["series:zorbl\u{1f}zorbl".to_string()]),
        matcher: MATCHER_VERSION,
        rules: Vec::new(),
    };
    std::fs::write(
        root.join(Library::FILE),
        serde_json::to_vec_pretty(&legacy_library).unwrap(),
    )
    .unwrap();

    let legacy_rules = vec![MatchRule {
        folder: PathBuf::from("/media/tv/Unknown"),
        name: "zorbl".into(),
        to: Some(Match {
            id: "tt9999999".into(),
            kind: "series".into(),
            name: "Manual Show".into(),
            poster: None,
            background: None,
            year: Some("2024".into()),
        }),
        season: Some(2),
        part: false,
        at: ts - 10,
    }];
    std::fs::write(
        root.join(MATCHES_FILE),
        serde_json::to_vec_pretty(&legacy_rules).unwrap(),
    )
    .unwrap();

    let mut legacy_ratings = RatingsCache::default();
    legacy_ratings.entries.insert(
        "tt1375666".into(),
        CachedRatings {
            fetched_at: ts - 100,
            ratings: Ratings {
                imdb: Some("8.8".into()),
                imdb_votes: Some("2,000,000".into()),
                rotten_tomatoes: Some(87),
                metacritic: Some(74),
            },
        },
    );
    legacy_ratings.entries.insert(
        "tt0000001".into(),
        CachedRatings {
            fetched_at: ts.saturating_sub(TTL_SECS + 100),
            ratings: Ratings {
                imdb: Some("5.0".into()),
                ..Default::default()
            },
        },
    );
    std::fs::write(
        root.join(RatingsCache::FILE),
        serde_json::to_vec_pretty(&legacy_ratings).unwrap(),
    )
    .unwrap();

    let mut legacy_ep = EpisodeRatingsCache::default();
    legacy_ep.entries.insert(
        "tt0903747".into(),
        CachedEpisodeRatings {
            fetched_at: ts - 100,
            ratings: EpisodeRatings {
                source: "TVmaze".into(),
                scores: HashMap::from([("tt0903747:1:1".into(), 9.1)]),
            },
        },
    );
    std::fs::write(
        root.join(EpisodeRatingsCache::FILE),
        serde_json::to_vec_pretty(&legacy_ep).unwrap(),
    )
    .unwrap();

    let prefs = PreferencesService::load(&store);
    let mut watch = WatchService::load(&store);
    let library = LibraryService::load(&store);
    let catalog = CatalogService::load(&store);

    assert!(prefs.settings().quick_play_movies);
    assert_eq!(watch.watch().resume_position("tt0903747:1:1"), Some(1234.5));
    assert_eq!(watch.tracks(), &legacy_tracks);
    assert_eq!(library.library().files.len(), 2);
    assert_eq!(library.library().rules, legacy_rules);
    assert!(library.library().misses.contains("series:zorbl\u{1f}zorbl"));
    assert_eq!(
        catalog.ratings("tt1375666").and_then(|r| r.rotten_tomatoes),
        Some(87)
    );
    assert!(catalog.ratings("tt0000001").is_none());
    assert_eq!(
        catalog
            .episode_ratings("tt0903747")
            .and_then(|r| r.get("tt0903747:1:1")),
        Some(9.1)
    );
    assert!(store.db_path().exists());

    for file in [
        "settings.json",
        WatchState::FILE,
        TrackChoices::FILE,
        Library::FILE,
        MATCHES_FILE,
        RatingsCache::FILE,
        EpisodeRatingsCache::FILE,
    ] {
        assert!(root.join(file).exists(), "legacy {file} must remain");
    }

    let updated_item = play_item("tt0903747:1:1", "Breaking Bad");
    watch.record(&updated_item, 2222.0, 3000.0);
    watch.choose(&[], TrackKind::Sub, None);

    let restarted = Store::new(root.to_owned());
    let watch2 = WatchService::load(&restarted);
    let library2 = LibraryService::load(&restarted);
    let catalog2 = CatalogService::load(&restarted);

    assert_eq!(
        watch2.watch().resume_position("tt0903747:1:1"),
        Some(2222.0)
    );
    assert_eq!(watch2.tracks().subtitles, Some(Subtitles::Off));
    assert_eq!(library2.library().files.len(), 2);
    assert_eq!(library2.library().rules, legacy_rules);
    assert_eq!(
        catalog2.ratings("tt1375666").and_then(|r| r.metacritic),
        Some(74)
    );
}

#[test]
fn corrupt_legacy_json_never_blocks_launch_and_stays_intact() {
    let store = Store::temporary();
    let root = store.root();
    for file in [
        WatchState::FILE,
        TrackChoices::FILE,
        Library::FILE,
        MATCHES_FILE,
        RatingsCache::FILE,
        EpisodeRatingsCache::FILE,
    ] {
        std::fs::write(root.join(file), b"{corrupt json").unwrap();
    }

    let mut watch = WatchService::load(&store);
    let library = LibraryService::load(&store);
    let catalog = CatalogService::load(&store);
    assert!(watch.watch().entries.is_empty());
    assert!(library.library().files.is_empty());
    assert!(library.library().rules.is_empty());
    assert!(catalog.ratings("tt1375666").is_none());

    for file in [WatchState::FILE, Library::FILE, MATCHES_FILE] {
        assert_eq!(std::fs::read(root.join(file)).unwrap(), b"{corrupt json");
    }
    watch.record(&play_item("tt1", "Film"), 400.0, 1000.0);
    let reloaded = WatchService::load(&Store::new(root.to_owned()));
    assert_eq!(reloaded.watch().resume_position("tt1"), Some(400.0));
}

#[test]
fn read_only_preview_never_creates_or_mutates_rlex_db() {
    let store = Store::temporary();
    let root = store.root();

    let mut legacy_watch = WatchState::default();
    legacy_watch.record(&play_item("tt1", "Film"), 321.0, 1000.0);
    std::fs::write(
        root.join(WatchState::FILE),
        serde_json::to_vec_pretty(&legacy_watch).unwrap(),
    )
    .unwrap();

    let ro = store.clone().read_only();
    let mut preview_watch = WatchService::load(&ro);
    assert_eq!(preview_watch.watch().resume_position("tt1"), Some(321.0));
    preview_watch.record(&play_item("tt1", "Film"), 900.0, 1000.0);
    assert!(!store.db_path().exists());

    let mut live_watch = WatchService::load(&store);
    assert_eq!(live_watch.watch().resume_position("tt1"), Some(321.0));
    live_watch.record(&play_item("tt1", "Film"), 555.0, 1000.0);
    drop(live_watch);

    let ro2 = Store::new(root.to_owned()).read_only();
    let mut preview_watch2 = WatchService::load(&ro2);
    assert_eq!(preview_watch2.watch().resume_position("tt1"), Some(555.0));
    preview_watch2.record(&play_item("tt1", "Film"), 888.0, 1000.0);
    preview_watch2.choose(&[], TrackKind::Sub, None);

    let after = WatchService::load(&Store::new(root.to_owned()));
    assert_eq!(after.watch().resume_position("tt1"), Some(555.0));
    assert!(after.tracks().subtitles.is_none());
}

#[test]
fn corrupt_db_is_ignored_in_preview_and_backed_up_in_live_mode() {
    let store = Store::temporary();
    std::fs::write(store.db_path(), b"not a sqlite database").unwrap();

    let preview = WatchService::load(&store.clone().read_only());
    assert!(preview.watch().entries.is_empty());
    assert_eq!(
        std::fs::read(store.db_path()).unwrap(),
        b"not a sqlite database"
    );

    let mut live = WatchService::load(&store);
    live.record(&play_item("tt2", "Recovered"), 200.0, 1000.0);
    let backups: Vec<_> = std::fs::read_dir(store.root())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains("broken-"))
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(
        WatchService::load(&Store::new(store.root().to_owned()))
            .watch()
            .resume_position("tt2"),
        Some(200.0)
    );
}

#[test]
fn match_rule_failure_rolls_back_rules_library_and_watch_atomically() {
    let store = Store::temporary();
    let mut files = vec![local_file("/tv/Wrong/Spinoff - 01.mkv", None)];
    triage(&mut files);
    let mut collection = LibraryService::load(&store);
    let mut history = WatchService::load(&store);
    collection.finish_scan(
        &mut history,
        Library {
            files,
            ..Default::default()
        },
    );
    let old_video_id = collection.library().files[0].video_id();
    let old_item = PlayItem {
        meta_id: collection.library().files[0].meta_id(),
        kind: "series".into(),
        name: "Spinoff".into(),
        poster: None,
        video_id: old_video_id.clone(),
        episode_label: Some("S1 E1".into()),
    };
    history.record(&old_item, 420.0, 2400.0);

    store
        .with_rw_db(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_watch_move BEFORE INSERT ON watch_entries
                 BEGIN SELECT RAISE(ABORT, 'simulated mid-tx failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();

    let target: HashSet<PathBuf> = [PathBuf::from("/tv/Wrong/Spinoff - 01.mkv")].into();
    let matched = Match {
        id: "tt2".into(),
        kind: "series".into(),
        name: "Right Show".into(),
        poster: None,
        background: None,
        year: Some("2020".into()),
    };
    let rules = collection.new_match_rules(&target, Some(&matched), None);
    let err = collection
        .apply_match_rules(&mut history, rules)
        .unwrap_err();
    assert!(
        err.to_string().contains("simulated mid-tx failure"),
        "{err:#}"
    );

    assert!(collection.library().rules.is_empty());
    assert!(collection.library().files[0].matched.is_none());
    assert_eq!(history.watch().resume_position(&old_video_id), Some(420.0));
    assert!(history.watch().get("tt2:1:1").is_none());

    let reloaded_store = Store::new(store.root().to_owned());
    let reloaded_lib = LibraryService::load(&reloaded_store);
    let reloaded_watch = WatchService::load(&reloaded_store);
    assert!(reloaded_lib.library().rules.is_empty());
    assert!(reloaded_lib.library().files[0].matched.is_none());
    assert_eq!(
        reloaded_watch.watch().resume_position(&old_video_id),
        Some(420.0)
    );
    assert!(reloaded_watch.watch().get("tt2:1:1").is_none());
}

#[test]
fn wal_allows_concurrent_reads_during_writes() {
    let store = Store::temporary();
    let initial = Library {
        files: (0..20)
            .map(|i| local_file(&format!("/media/movie-{i}.mkv"), None))
            .collect(),
        ..Default::default()
    };
    store
        .save_library_scan(&initial, &WatchDelta::default())
        .unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let reader_stop = stop.clone();
    let db_path = store.db_path();
    let reader = std::thread::spawn(move || {
        let conn = open_ro_live(&db_path).unwrap().unwrap();
        let mut reads = 0usize;
        while !reader_stop.load(Ordering::Relaxed) || reads < 20 {
            let files = crate::store::library::read_library_files(&conn).unwrap();
            assert!(!files.is_empty());
            assert!(
                crate::store::library::db_lists_video(
                    &conn,
                    std::path::Path::new("/media/movie-0.mkv")
                )
                .unwrap()
            );
            reads += 1;
        }
        reads
    });

    let mut watch = WatchService::load(&store);
    for tick in 0..100 {
        watch.record(&play_item("tt1", "Film"), 100.0 + tick as f64, 3000.0);
        if tick % 25 == 0 {
            store
                .save_library_scan(&initial, &WatchDelta::default())
                .unwrap();
        }
    }
    stop.store(true, Ordering::Relaxed);
    let reads = reader.join().unwrap();
    assert!(reads >= 20);
}

#[tear_pbt::test]
fn prop_watch_and_tracks_round_trip_matches_in_memory_model() {
    let op = gens::one_of([
        gens::tuple((
            gens::usize_range(0..=5),
            gens::usize_range(0..=3000),
            gens::usize_range(100..=3000),
        ))
        .map(|(idx, pos, dur)| (0u8, idx, pos, dur)),
        gens::usize_range(0..=5).map(|idx| (1u8, idx, 0, 0)),
        gens::usize_range(0..=2).map(|choice| (2u8, choice, 0, 0)),
    ]);

    property(gens::vec(op, 1..=20), |_cx, ops| {
        let store = Store::temporary();
        let mut svc = WatchService::load(&store);
        let mut model_watch = WatchState::default();
        let mut model_tracks = TrackChoices::default();
        let tracks = [
            Track {
                id: 1,
                kind: TrackKind::Audio,
                title: Some("Main".into()),
                lang: Some("eng".into()),
                selected: true,
                forced: false,
            },
            Track {
                id: 2,
                kind: TrackKind::Audio,
                title: None,
                lang: Some("jpn".into()),
                selected: false,
                forced: false,
            },
            Track {
                id: 1,
                kind: TrackKind::Sub,
                title: Some("English".into()),
                lang: Some("eng".into()),
                selected: false,
                forced: false,
            },
        ];

        for (kind, a, pos, dur) in ops {
            match kind {
                0 => {
                    let item = play_item(&format!("tt1:1:{}", a + 1), "Show");
                    svc.record(&item, pos as f64, dur as f64);
                    model_watch.record(&item, pos as f64, dur as f64);
                }
                1 => {
                    let item = play_item(&format!("tt1:1:{}", a + 1), "Show");
                    svc.started(&item);
                    model_watch.started(&item);
                }
                _ => match a {
                    0 => {
                        svc.choose(&tracks, TrackKind::Audio, Some(2));
                        model_tracks.choose(&tracks, TrackKind::Audio, Some(2));
                    }
                    1 => {
                        svc.choose(&tracks, TrackKind::Sub, Some(1));
                        model_tracks.choose(&tracks, TrackKind::Sub, Some(1));
                    }
                    _ => {
                        svc.choose(&tracks, TrackKind::Sub, None);
                        model_tracks.choose(&tracks, TrackKind::Sub, None);
                    }
                },
            }
        }

        let reloaded = WatchService::load(&Store::new(store.root().to_owned()));
        prop_assert_eq!(reloaded.tracks(), &model_tracks);
        prop_assert_eq!(reloaded.watch().entries.len(), model_watch.entries.len());
        for (id, expected) in &model_watch.entries {
            let actual = reloaded.watch().get(id).unwrap();
            prop_assert_eq!(actual.position, expected.position);
            prop_assert_eq!(actual.duration, expected.duration);
            prop_assert_eq!(actual.watched, expected.watched);
            prop_assert_eq!(&actual.meta_id, &expected.meta_id);
        }
    })
    .check();
}
