use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::library::{
    Library, LocalFile, MATCHES_FILE, Match, MatchRule, Place, Quality, parse_name, triage,
};
use crate::ratings::{Fetched, Ratings};
use crate::services::{CatalogService, LibraryService, PreferencesService, WatchService};
use crate::store::Store;
use crate::watch::{PlayItem, WatchState};

fn dir_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn file(path: &str, matched: Option<Match>) -> LocalFile {
    let stem = Path::new(path).file_stem().unwrap().to_str().unwrap();
    LocalFile {
        path: PathBuf::from(path),
        size: 1000,
        modified: 1_700_000_000,
        parsed: parse_name(stem),
        quality: Quality::default(),
        cluster: String::new(),
        matched,
        place: Place::default(),
        remote: None,
    }
}

fn item(id: &str) -> PlayItem {
    PlayItem {
        meta_id: id.split(':').next().unwrap_or(id).into(),
        kind: "series".into(),
        name: "Show".into(),
        poster: None,
        video_id: id.into(),
        episode_label: Some("S1 E1".into()),
    }
}

#[test]
fn preview_creates_no_wal_or_shm_sidecars() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    {
        let store = Store::new(root.clone());
        let mut watch = WatchService::load(&store);
        watch.record(&item("tt1:1:1"), 250.0, 1000.0);
    }
    assert_eq!(dir_names(&root), vec!["rlex.db"]);

    let preview = Store::new(root.clone()).read_only();
    let watch = WatchService::load(&preview);
    assert_eq!(watch.watch().resume_position("tt1:1:1"), Some(250.0));
    drop(watch);
    drop(preview);
    assert_eq!(dir_names(&root), vec!["rlex.db"]);
}

#[test]
fn preview_reads_active_wal_without_touching_profile_dir() {
    let store = Store::temporary();
    let mut watch = WatchService::load(&store);
    watch.record(&item("tt1:1:1"), 333.0, 1000.0);
    let before = dir_names(store.root());

    let preview = Store::new(store.root().to_owned()).read_only();
    let preview_watch = WatchService::load(&preview);
    assert_eq!(
        preview_watch.watch().resume_position("tt1:1:1"),
        Some(333.0)
    );
    assert_eq!(dir_names(store.root()), before);
}

#[test]
fn sqlite_error_during_migration_retries_on_next_launch() {
    let store = Store::temporary();
    let mut legacy = WatchState::default();
    legacy.record(&item("tt1:1:1"), 444.0, 1000.0);
    std::fs::write(
        store.root().join(WatchState::FILE),
        serde_json::to_vec(&legacy).unwrap(),
    )
    .unwrap();

    store
        .with_rw_db(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_import BEFORE INSERT ON watch_entries
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )?;
            Ok(())
        })
        .unwrap();

    let failed = WatchService::load(&store);
    assert!(failed.watch().entries.is_empty());

    store
        .with_rw_db(|conn| {
            conn.execute_batch("DROP TRIGGER fail_import;")?;
            Ok(())
        })
        .unwrap();

    let retried = WatchService::load(&Store::new(store.root().to_owned()));
    assert_eq!(retried.watch().resume_position("tt1:1:1"), Some(444.0));
}

#[test]
fn failed_scan_save_flushes_pending_watch_delta_on_same_session_retry() {
    let store = Store::temporary();
    let mut files = vec![file("/tv/Show/Show - 01.mkv", None)];
    triage(&mut files);
    let mut lib_svc = LibraryService::load(&store);
    let mut watch_svc = WatchService::load(&store);
    lib_svc.finish_scan(
        &mut watch_svc,
        Library {
            files: files.clone(),
            ..Default::default()
        },
    );
    let old_id = lib_svc.library().files[0].video_id();
    watch_svc.record(&item(&old_id), 500.0, 2000.0);

    let mut matched = files;
    matched[0].matched = Some(Match {
        id: "tt2".into(),
        kind: "series".into(),
        name: "Show".into(),
        poster: None,
        background: None,
        year: None,
    });
    let matched_lib = Library {
        files: matched,
        ..Default::default()
    };

    store
        .with_rw_db(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_scan BEFORE INSERT ON watch_entries
                 BEGIN SELECT RAISE(ABORT, 'io error'); END;",
            )?;
            Ok(())
        })
        .unwrap();

    lib_svc.set_library(&mut watch_svc, matched_lib.clone());
    assert_eq!(watch_svc.watch().resume_position("tt2:1:1"), Some(500.0));

    store
        .with_rw_db(|conn| {
            conn.execute_batch("DROP TRIGGER fail_scan;")?;
            Ok(())
        })
        .unwrap();

    lib_svc.finish_scan(&mut watch_svc, matched_lib);

    let final_watch = WatchService::load(&Store::new(store.root().to_owned()));
    assert_eq!(final_watch.watch().resume_position("tt2:1:1"), Some(500.0));
    assert!(final_watch.watch().get(&old_id).is_none());
}

#[test]
fn late_legacy_import_does_not_overwrite_newer_sqlite_progress() {
    let store = Store::temporary();
    let mut legacy = WatchState::default();
    legacy.record(&item("tt1:1:1"), 100.0, 1000.0);
    legacy.record(&item("tt1:1:2"), 200.0, 1000.0);
    std::fs::write(
        store.root().join(WatchState::FILE),
        serde_json::to_vec(&legacy).unwrap(),
    )
    .unwrap();

    store
        .upsert_watch_entry(&crate::watch::WatchEntry {
            meta_id: "tt1".into(),
            kind: "series".into(),
            name: "Show".into(),
            poster: None,
            video_id: "tt1:1:1".into(),
            episode_label: Some("S1 E1".into()),
            position: 700.0,
            duration: 1000.0,
            watched: false,
            updated: 999_999,
        })
        .unwrap();

    let loaded = WatchService::load(&Store::new(store.root().to_owned()));
    assert_eq!(loaded.watch().resume_position("tt1:1:1"), Some(700.0));
    assert_eq!(loaded.watch().resume_position("tt1:1:2"), Some(200.0));
}

#[test]
fn failed_rules_load_merges_existing_rules_when_readable_later() {
    let store = Store::temporary();
    let matches_path = store.root().join(MATCHES_FILE);
    std::fs::create_dir(&matches_path).unwrap();

    let mut lib_svc = LibraryService::load(&store);
    let mut watch_svc = WatchService::load(&store);
    let mut files = vec![file("/tv/Show/Show - 01.mkv", None)];
    triage(&mut files);
    lib_svc.set_library(
        &mut watch_svc,
        Library {
            files,
            ..Default::default()
        },
    );
    let target: HashSet<PathBuf> = [PathBuf::from("/tv/Show/Show - 01.mkv")].into();
    let new_rules = lib_svc.new_match_rules(&target, None, None);
    assert!(
        lib_svc
            .apply_match_rules(&mut watch_svc, new_rules.clone())
            .is_err()
    );

    std::fs::remove_dir(&matches_path).unwrap();
    let legacy_rules = vec![
        MatchRule::new("/tv/LegacyA".into(), "legacya", None),
        MatchRule::new("/tv/LegacyB".into(), "legacyb", None),
        MatchRule::new("/tv/LegacyC".into(), "legacyc", None),
    ];
    std::fs::write(&matches_path, serde_json::to_vec(&legacy_rules).unwrap()).unwrap();

    lib_svc
        .apply_match_rules(&mut watch_svc, new_rules)
        .unwrap();
    let reloaded = LibraryService::load(&Store::new(store.root().to_owned()));
    assert_eq!(reloaded.library().rules.len(), 4);
}

#[test]
fn corrupt_ratings_table_salvages_healthy_library_rules_and_watch() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let ratings_rootpage: i64;
    {
        let store = Store::new(root.clone());
        let prefs = PreferencesService::load(&store);
        let mut lib_svc = LibraryService::load(&store);
        let mut watch_svc = WatchService::load(&store);
        let mut catalog = CatalogService::load(&store);

        let mut files = vec![file("/tv/Show/Show - 01.mkv", None)];
        triage(&mut files);
        lib_svc.finish_scan(
            &mut watch_svc,
            Library {
                files,
                ..Default::default()
            },
        );
        let target: HashSet<PathBuf> = [PathBuf::from("/tv/Show/Show - 01.mkv")].into();
        let rules = lib_svc.new_match_rules(&target, None, None);
        lib_svc.apply_match_rules(&mut watch_svc, rules).unwrap();

        for i in 0..20 {
            watch_svc.record(&item(&format!("tt1:1:{i}")), 100.0 + i as f64, 1000.0);
        }
        for i in 0..100 {
            catalog.ratings_fetched(
                &prefs,
                &format!("tt{:07}", 5_000_000 + i),
                None,
                Ok(Fetched {
                    ratings: Ratings {
                        imdb: Some("8.1".into()),
                        imdb_votes: Some("100,000".into()),
                        rotten_tomatoes: Some(85),
                        metacritic: Some(75),
                    },
                    omdb_error: None,
                }),
            );
        }
        ratings_rootpage = store
            .with_rw_db(|conn| {
                Ok(conn.query_row(
                    "SELECT rootpage FROM sqlite_master WHERE type = 'table' AND name = 'ratings_cache'",
                    [],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .unwrap();
    }

    let db_path = root.join(Store::DB_FILE);
    let mut bytes = std::fs::read(&db_path).unwrap();
    let page_offset = ((ratings_rootpage - 1) as usize) * 4096;
    for b in &mut bytes[page_offset..page_offset + 4096] {
        *b = 0xFF;
    }
    std::fs::write(&db_path, bytes).unwrap();

    let live = Store::new(root.clone());
    let _lib = LibraryService::load(&live);
    let _watch = WatchService::load(&live);
    let _catalog = CatalogService::load(&live);
    drop(live);

    let after = Store::new(root);
    let after_lib = LibraryService::load(&after);
    let after_watch = WatchService::load(&after);
    assert_eq!(after_lib.library().files.len(), 1);
    assert_eq!(after_lib.library().rules.len(), 1);
    assert_eq!(after_watch.watch().entries.len(), 20);
}

#[test]
fn damaged_index_is_repaired_in_place_by_reindex_on_write() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let idx_rootpage: i64;
    {
        let store = Store::new(root.clone());
        let mut watch = WatchService::load(&store);
        for i in 0..20 {
            watch.record(&item(&format!("tt1:1:{i}")), 100.0 + i as f64, 1000.0);
        }
        idx_rootpage = store
            .with_rw_db(|conn| {
                Ok(conn.query_row(
                    "SELECT rootpage FROM sqlite_master WHERE type = 'index' AND name = 'idx_watch_entries_meta_updated'",
                    [],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .unwrap();
    }

    let db_path = root.join(Store::DB_FILE);
    let mut bytes = std::fs::read(&db_path).unwrap();
    let page_offset = ((idx_rootpage - 1) as usize) * 4096;
    for b in &mut bytes[page_offset..page_offset + 4096] {
        *b = 0xFF;
    }
    std::fs::write(&db_path, bytes).unwrap();

    let store = Store::new(root.clone());
    let mut watch = WatchService::load(&store);
    assert_eq!(watch.watch().entries.len(), 20);
    watch.record(&item("tt9:1:1"), 456.0, 1000.0);
    drop(watch);
    drop(store);

    let after = WatchService::load(&Store::new(root));
    assert_eq!(after.watch().entries.len(), 21);
    assert_eq!(after.watch().resume_position("tt9:1:1"), Some(456.0));
}

#[test]
fn rename_before_match_rule_and_scan_order_persist_accurately() {
    let store = Store::temporary();
    let mut lib_svc = LibraryService::load(&store);
    let mut watch_svc = WatchService::load(&store);

    let mut initial = vec![
        file("/tv/Show/B - 01.mkv", None),
        file("/tv/Show/A - 02.mkv", None),
    ];
    triage(&mut initial);
    lib_svc.finish_scan(
        &mut watch_svc,
        Library {
            files: initial,
            ..Default::default()
        },
    );

    let mut renamed = vec![
        file("/tv/Show/B - 01.mkv", None),
        file("/tv/Show/Renamed - 02.mkv", None),
    ];
    triage(&mut renamed);
    lib_svc.set_library(
        &mut watch_svc,
        Library {
            files: renamed,
            ..Default::default()
        },
    );

    let target: HashSet<PathBuf> = [PathBuf::from("/tv/Show/Renamed - 02.mkv")].into();
    let rules = lib_svc.new_match_rules(&target, None, None);
    lib_svc.apply_match_rules(&mut watch_svc, rules).unwrap();

    let reloaded = LibraryService::load(&Store::new(store.root().to_owned()));
    let paths: Vec<_> = reloaded
        .library()
        .files
        .iter()
        .map(|f| f.path.to_str().unwrap())
        .collect();
    assert_eq!(paths, ["/tv/Show/B - 01.mkv", "/tv/Show/Renamed - 02.mkv"]);
}
