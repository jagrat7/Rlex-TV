use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::addons::{self, Meta};

use super::matching::best_match;
use super::parse::{parse_path, split_name};
use super::quality::quality_of_path;
use super::*;

fn p(title: &str, year: Option<u16>, season: Option<u32>, episode: Option<u32>) -> Parsed {
    Parsed {
        title: title.into(),
        year,
        season,
        episode,
        extra: None,
        alt_title: None,
        folder_hint: None,
        shared_arc: None,
    }
}

#[test]
fn parses_release_names() {
    assert_eq!(
        parse_name("Breaking.Bad.S01E02.720p.BluRay.x264-GRP"),
        p("Breaking Bad", None, Some(1), Some(2))
    );
    assert_eq!(
        parse_name("The.Matrix.1999.1080p.BluRay.x264"),
        p("The Matrix", Some(1999), None, None)
    );
    assert_eq!(
        parse_name("Blade Runner 2049 (2017) [2160p]"),
        p("Blade Runner 2049", Some(2017), None, None)
    );
    assert_eq!(parse_name("1917"), p("1917", None, None, None));
    assert_eq!(
        parse_name("1917.2019.1080p"),
        p("1917", Some(2019), None, None)
    );
    assert_eq!(
        parse_name("2001.A.Space.Odyssey.1968.REMASTERED"),
        p("2001 A Space Odyssey", Some(1968), None, None)
    );
    assert_eq!(
        parse_name("Doctor.Who.2005.S03E08.HDTV"),
        p("Doctor Who", Some(2005), Some(3), Some(8))
    );
    assert_eq!(
        parse_name("friends 2x05"),
        p("friends", None, Some(2), Some(5))
    );
    assert_eq!(
        parse_name("[SubsPlease] Sousou no Frieren - 03 (1080p) [ABCD1234]"),
        p("Sousou no Frieren", None, None, Some(3))
    );
    assert_eq!(
        parse_name("Show Name Season 2 Episode 10"),
        p("Show Name", None, Some(2), Some(10))
    );
    assert_eq!(
        parse_name("One Piece - 1122"),
        p("One Piece", None, None, Some(1122))
    );
    assert_eq!(
        parse_name("Spy x Family S2"),
        p("Spy x Family", None, Some(2), None)
    );
    assert_eq!(
        parse_name("Tensei Shitara Slime Datta Ken - NCED 02a"),
        Parsed {
            extra: Some("NCED 02a".into()),
            ..p("Tensei Shitara Slime Datta Ken", None, Some(0), Some(2))
        }
    );
}

#[test]
fn reads_quality_from_release_tags() {
    let q = |name: &str| split_name(name).1;
    assert_eq!(
        q("The.Matrix.1999.2160p.UHD.BluRay.REMUX.HDR.HEVC").label(),
        "4K · Remux · HEVC · HDR"
    );
    assert_eq!(
        q("Show.S01E01.1080p.WEB.H264-GRP").label(),
        "1080p · WEB-DL · H.264"
    );
    assert_eq!(q("[SubsPlease] Frieren - 03 (720p) [ABCD]").resolution, 720);
    // Words in the title aren't tags.
    assert_eq!(q("Charlotte's Web 2006 DVDRip").source, Some(Source::Dvd));
    assert_eq!(q("Home Video").label(), "");
    assert_eq!(
        quality_of_path(Path::new(
            "/m/Inception (2010) [1080p BluRay]/Inception.mkv"
        ))
        .label(),
        "1080p · BluRay"
    );
}

#[test]
fn uses_folders_for_context() {
    assert_eq!(
        parse_path(Path::new("/tv/The Wire/Season 2/03 - Hot Shots.mkv")),
        p("The Wire", None, Some(2), Some(3))
    );
    assert_eq!(
        parse_path(Path::new("/tv/The Wire (2002)/Season 01/S01E01.mkv")),
        p("The Wire", Some(2002), Some(1), Some(1))
    );
    assert_eq!(
        parse_path(Path::new("/tv/Show/Specials/01.mkv")),
        p("Show", None, Some(0), Some(1))
    );
    assert_eq!(
        parse_path(Path::new("/movies/Inception (2010)/movie.mkv")),
        p("Inception", Some(2010), None, None)
    );
    assert_eq!(
        parse_path(Path::new("/movies/Inception.2010.1080p.mkv")),
        p("Inception", Some(2010), None, None)
    );
    // The show folder names the show; the file's own title is the fallback.
    assert_eq!(
        parse_path(Path::new(
            "/tv/The Office (US)/Season 2/The.Office.S02E01.mkv"
        )),
        Parsed {
            alt_title: Some("The Office".into()),
            ..p("The Office US", None, Some(2), Some(1))
        }
    );
    // A generic folder says nothing.
    assert_eq!(
        parse_path(Path::new("/media/TV/Season 1/Breaking.Bad.S01E01.mkv")),
        p("Breaking Bad", None, Some(1), Some(1))
    );
    assert_eq!(
        parse_path(Path::new(
            "/tv/Demon Slayer/Kimetsu no Yaiba - Katanakaji no Sato-hen - 01.mkv"
        )),
        Parsed {
            title: "Demon Slayer".into(),
            alt_title: Some("Kimetsu no Yaiba - Katanakaji no Sato-hen".into()),
            ..p("", None, None, Some(1))
        }
    );
}

fn file(path: &str, size: u64) -> LocalFile {
    LocalFile {
        path: path.into(),
        size,
        modified: 0,
        parsed: parse_path(Path::new(path)),
        quality: quality_of_path(Path::new(path)),
        cluster: String::new(),
        matched: None,
        remote: None,
    }
}

#[test]
fn triage_groups_one_show_across_folders_and_names() {
    let mut files = vec![
        file("/tv/Breaking Bad/Season 1/Breaking.Bad.S01E01.720p.mkv", 1),
        file("/downloads/breaking_bad_s01e02_1080p.mkv", 1),
        file("/downloads/Breaking Bad (2008) S01E03.mkv", 1),
        file("/tv/Doctor Who (1963)/Season 1/01.mkv", 1),
        file("/tv/Doctor Who (2005)/Season 1/01.mkv", 1),
        file("/tv/Doctor.Who.2005.S01E02.mkv", 1),
    ];
    triage(&mut files);
    let clusters: Vec<&str> = files.iter().map(|f| f.cluster.as_str()).collect();
    assert_eq!(clusters[0], "series:breakingbad:2008");
    assert_eq!(clusters[1], clusters[0]);
    assert_eq!(clusters[2], clusters[0]);
    assert_eq!(clusters[3], "series:doctorwho:1963");
    assert_eq!(clusters[4], "series:doctorwho:2005");
    assert_eq!(clusters[5], clusters[4]);
}

#[test]
fn copies_of_a_video_are_versions_best_first() {
    let mut files = vec![
        file("/a/The.Matrix.1999.720p.WEB.mkv", 2_000),
        file(
            "/b/The Matrix (1999)/The.Matrix.1999.1080p.BluRay.x264.mkv",
            9_000,
        ),
        file("/c/The.Matrix.1999.1080p.WEBRip.mkv", 3_000),
        file("/c/The.Matrix.mkv", 1_000),
        file("/tv/Show/Season 1/Show.S01E01.720p.mkv", 1),
        file("/tv/Show/Season 1/Show.S01E01.1080p.mkv", 1),
        file("/tv/Show/Season 1/Show.S01E02.1080p.mkv", 1),
    ];
    triage(&mut files);
    let library = Library {
        files,
        ..Default::default()
    };
    let titles = library.titles();
    assert_eq!(titles.len(), 2, "one movie and one show");

    let matrix = titles.iter().find(|t| t.kind == "movie").unwrap();
    assert_eq!(matrix.meta_id, "local:movie:thematrix:1999");
    let videos = matrix.videos();
    assert_eq!(videos.len(), 1);
    let paths: Vec<&str> = videos[0]
        .versions
        .iter()
        .map(|f| f.path.to_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        [
            "/b/The Matrix (1999)/The.Matrix.1999.1080p.BluRay.x264.mkv",
            "/c/The.Matrix.1999.1080p.WEBRip.mkv",
            "/a/The.Matrix.1999.720p.WEB.mkv",
            "/c/The.Matrix.mkv",
        ]
    );

    let show = titles.iter().find(|t| t.kind == "series").unwrap();
    let episodes = show.videos();
    assert_eq!(episodes.len(), 2);
    assert_eq!(episodes[0].versions.len(), 2);
    assert_eq!(episodes[0].versions[0].quality.resolution, 1080);
    let best = library.files_for(&show.meta_id, Some(&episodes[0].video_id));
    assert_eq!(best[0].quality.resolution, 1080);
}


#[test]
fn release_folder_quality_reaches_extras_without_replacing_the_file_name() {
    let root = std::env::temp_dir().join(format!("rlex-quality-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    let release = root.join(
        "That Time I Got Reincarnated as a Slime/[Judas] That Time I Got Reincarnated as a Slime (Season 1 + OADs) [BD 1080p][HEVC x265 10bit]",
    );
    let extras = release.join("Extras");
    std::fs::create_dir_all(&extras).unwrap();
    std::fs::write(
        extras.join("[Judas] Tensei Shitara Slime Datta Ken - OAD 01.mkv"),
        b"x",
    )
    .unwrap();

    let files = scan(std::slice::from_ref(&root), &Library::default());
    assert_eq!(files.len(), 1);
    let file = &files[0];
    assert_eq!(file.quality.label(), "1080p · BluRay · HEVC");
    assert_eq!(file.parsed.season, Some(0));
    assert_eq!(file.parsed.episode, Some(1));
    assert_eq!(file.parsed.title, "Tensei Shitara Slime Datta Ken");
    assert_eq!(
        file.parsed.folder_hint.as_deref(),
        Some("That Time I Got Reincarnated as a Slime")
    );

    let mut extra = file.clone();
    extra.matched = Some(Match {
        id: "tt9054364".into(),
        kind: "series".into(),
        name: "That Time I Got Reincarnated as a Slime".into(),
        poster: None,
        background: None,
        year: None,
    });
    let library = Library {
        files: vec![extra],
        ..Default::default()
    };
    assert!(library.files_for("tt9054364", None).is_empty());
    assert_eq!(library.title("tt9054364").unwrap().videos().len(), 1);
    std::fs::remove_dir_all(root).ok();
}


#[test]
fn unnumbered_extras_are_series_or_movie_by_library_context() {
    let root = std::env::temp_dir().join(format!("rlex-extras-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    for path in [
        root.join("Shows/Show/Extras/Behind the scenes.mkv"),
        root.join("Movies/Inception/Extras/Making of.mkv"),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }
    let shows = scan(&[root.join("Shows")], &Library::default());
    let movies = scan(&[root.join("Movies")], &Library::default());
    assert_eq!(shows[0].parsed.extra.as_deref(), Some("Behind the scenes"));
    assert_eq!(shows[0].parsed.season, Some(0));
    assert_eq!(movies[0].parsed.extra.as_deref(), Some("Making of"));
    assert_eq!(movies[0].parsed.season, None);
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn scan_lists_a_file_once_however_it_is_reached() {
    let root = std::env::temp_dir().join(format!("rlex-dedupe-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    let movies = root.join("Movies");
    std::fs::create_dir_all(&movies).unwrap();
    let original = movies.join("The.Matrix.1999.1080p.mkv");
    std::fs::write(&original, b"x").unwrap();
    std::fs::hard_link(&original, root.join("hardlink.mkv")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&original, root.join("symlink.mkv")).unwrap();
    std::fs::write(root.join("copy.1999.mkv"), b"x").unwrap();

    // `Movies` overlaps `root`; the hardlink and symlink are the same file.
    let files = scan(&[root.clone(), movies], &Library::default());
    let names: Vec<String> = files.iter().map(LocalFile::file_name).collect();
    assert_eq!(files.len(), 2, "{names:?}");
    assert!(names.contains(&"copy.1999.mkv".to_string()));
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn anime_aliases_and_extras_keep_distinct_videos() {
    let mut files = [
        "/anime/Spy x Family S2 - 01.mkv",
        "/anime/Spy x Family 2nd Season - 02.mkv",
        "/anime/Spy x Family Season 2 - 02.mkv",
        "/anime/Spy x Family - NCOP 02.mkv",
        "/anime/Spy x Family - NCED 02a.mkv",
        "/anime/Spy x Family - NCED 02b.mkv",
    ]
    .map(|path| file(path, 1));
    triage(&mut files);
    assert!(files.iter().all(|f| f.cluster == files[0].cluster));
    assert_eq!(files[0].parsed.season, Some(2));
    assert_eq!(files[1].video_id(), files[2].video_id());
    assert_eq!(
        files
            .iter()
            .map(LocalFile::video_id)
            .collect::<HashSet<_>>()
            .len(),
        5
    );
    assert_eq!(parse_name("Heat - 1995"), p("Heat", Some(1995), None, None));
    assert_eq!(parse_name("Special Correspondents").kind(), "movie");
    assert_eq!(
        parse_path(Path::new("/Mixed/Severance.S01E01.mkv")).title,
        "Severance"
    );
}

#[test]
fn mixed_subfolders_and_different_arcs_do_not_merge() {
    let root = std::env::temp_dir().join(format!("rlex-mixed-{}", std::process::id()));
    let folder = root.join("Weekend");
    std::fs::create_dir_all(&folder).unwrap();
    for name in ["One Piece - 1122.mkv", "Spy x Family - 01.mkv"] {
        std::fs::write(folder.join(name), b"x").unwrap();
    }
    let files = scan(std::slice::from_ref(&root), &Library::default());
    assert_ne!(files[0].cluster, files[1].cluster);
    std::fs::remove_dir_all(root).unwrap();
    let mut arcs = [
        file(
            "/tv/Demon Slayer/Kimetsu no Yaiba - Mugen Train - 01.mkv",
            1,
        ),
        file(
            "/tv/Demon Slayer/Kimetsu no Yaiba - Katanakaji no Sato-hen - 01.mkv",
            1,
        ),
    ];
    triage(&mut arcs);
    assert_eq!(arcs[0].meta_id(), arcs[1].meta_id());
    assert_ne!(arcs[0].video_id(), arcs[1].video_id());
    let shared = arcs.each_ref().map(receive);
    assert_ne!(shared[0].video_id(), shared[1].video_id());
    for (local, peer) in arcs.iter().zip(&shared) {
        assert_eq!(local.video_id(), peer.video_id());
        assert!(peer.parsed.alt_title.is_none());
    }
}

fn receive(file: &LocalFile) -> LocalFile {
    serde_json::from_slice::<LocalFile>(&serde_json::to_vec(file).unwrap())
        .unwrap()
        .distrusted()
        .unwrap()
}

#[test]
fn shared_arc_is_bounded_and_sanitized() {
    let mut local = file("/tv/Show/Other - Arc - 01.mkv", 1);
    local.parsed.alt_title = Some(format!("Other - A:\u{202e}\n/{}", "B".repeat(500)));
    let peer = receive(&local);
    assert_eq!(peer.video_id(), local.video_id());
    assert_eq!(
        peer.parsed.shared_arc.unwrap(),
        format!("a{}", "b".repeat(127))
    );
    assert!(peer.parsed.alt_title.is_none());
}

#[test]
fn season_only_copies_group_by_season_across_peers() {
    let mut files = vec![
        file("/tv/Show S2.mkv", 1),
        file("/tv/Show Season 2 1080p.mkv", 2),
        file("/tv/Show S3.mkv", 1),
    ];
    triage(&mut files);
    let shared = files.iter().map(receive).collect::<Vec<_>>();
    for (local, peer) in files.iter().zip(&shared) {
        assert_eq!(local.video_id(), peer.video_id());
    }
    let library = Library {
        files,
        shared,
        ..Default::default()
    };
    let titles = library.titles();
    assert_eq!(titles.len(), 1);
    let videos = titles[0].videos();
    assert_eq!(videos.len(), 2);
    assert_eq!(videos[0].season, Some(2));
    assert_eq!(videos[0].versions.len(), 4);
    assert_eq!(videos[1].season, Some(3));
    assert_eq!(videos[1].versions.len(), 2);
}

#[test]
fn rescan_moves_local_resume_to_the_new_episode_key() {
    use crate::watch::{PlayItem, WatchState};
    let mut one = file("/anime/One Piece - 1122.mkv", 5);
    let mut after = Library {
        files: vec![one.clone()],
        ..Default::default()
    };
    triage(&mut after.files);
    one.parsed = p("One Piece - 1122", None, None, None);
    one.cluster = "movie:onepiece1122".into();
    let mut watch = WatchState::default();
    watch.record(
        &PlayItem {
            meta_id: one.meta_id(),
            video_id: one.video_id(),
            name: one.parsed.title.clone(),
            kind: "movie".into(),
            poster: None,
            episode_label: None,
        },
        90.,
        600.,
    );
    let before = Library {
        files: vec![one],
        ..Default::default()
    };
    assert!(after.carry_progress(&before, &mut watch));
    assert_eq!(watch.resume_position(&after.files[0].video_id()), Some(90.));
    assert_eq!(watch.entries.len(), 1);
    assert!(!after.carry_progress(&after, &mut watch));
}

#[test]
fn rescan_keeps_match_when_parser_improves_cluster() {
    let root = std::env::temp_dir().join(format!("rlex-rescan-{}", std::process::id()));
    let path = root.join("One Piece - 1122.mkv");
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(&path, b"video").unwrap();
    let previous = Library {
        files: vec![LocalFile {
            path: path.clone(),
            size: 5,
            modified: 0,
            parsed: p("One Piece - 1122", None, None, None),
            quality: Quality::default(),
            cluster: "movie:onepiece1122".into(),
            matched: Some(Match {
                id: "tt0388629".into(),
                kind: "series".into(),
                name: "One Piece".into(),
                poster: None,
                background: None,
                year: None,
            }),
            remote: None,
        }],
        ..Default::default()
    };
    let files = scan(std::slice::from_ref(&root), &previous);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].parsed.episode, Some(1122));
    assert_eq!(files[0].matched.as_ref().unwrap().id, "tt0388629");
    assert_eq!(files[0].parsed.title, "One Piece");
    std::fs::remove_dir_all(root).ok();
}

fn meta(id: &str, name: &str, year: &str) -> Meta {
    serde_json::from_value(serde_json::json!({
        "id": id, "type": "movie", "name": name, "releaseInfo": year
    }))
    .unwrap()
}

#[test]
fn matches_anime_using_episode_and_folder_evidence() {
    let results = [
        meta("tt11737520", "One Piece", "2023"),
        meta("tt0388629", "One Piece", "1999"),
    ];
    assert_eq!(
        best_match(&parse_name("One Piece - 1122"), &results)
            .unwrap()
            .id,
        "tt0388629"
    );
    let show = parse_path(Path::new(
        "/tv/Demon Slayer/Kimetsu no Yaiba - Katanakaji no Sato-hen - 01.mkv",
    ));
    let results = [
        meta("tt1", "Demon Slayer: Pillar Training", "2024"),
        meta("tt9335498", "Demon Slayer: Kimetsu no Yaiba", "2019"),
    ];
    assert!(best_match(&show, &results[..1]).is_none());
    assert_eq!(best_match(&show, &results).unwrap().id, "tt9335498");
}

#[test]
fn matches_conservatively() {
    let results = vec![
        meta("tt1", "The Matrix Reloaded", "2003"),
        meta("tt0133093", "The Matrix", "1999"),
    ];
    let want = p("The Matrix", Some(1999), None, None);
    assert_eq!(best_match(&want, &results).unwrap().id, "tt0133093");

    let wrong_year = p("The Matrix", Some(2021), None, None);
    assert!(best_match(&wrong_year, &results).is_none());

    let unrelated = p("Home Video", None, None, None);
    assert!(best_match(&unrelated, &results).is_none());

    let longer = vec![meta("tt2", "The McKinney Family Home Video", "2024")];
    let home_video = p("Home Video", Some(2023), None, None);
    assert!(best_match(&home_video, &longer).is_none());

    let prefixed = vec![meta(
        "tt2364582",
        "Marvel's Agents of S.H.I.E.L.D.",
        "2013–2020",
    )];
    let shield = p("Agents of SHIELD", Some(2013), None, None);
    assert_eq!(best_match(&shield, &prefixed).unwrap().id, "tt2364582");
}


#[test]
fn older_cluster_matches_are_reresolved_with_matcher_v2() {
    let mut old = file("/tv/Show/Spinoff - 01.mkv", 1);
    old.matched = Some(Match {
        id: "tt-main".into(),
        kind: "series".into(),
        name: "Main Show".into(),
        poster: None,
        background: None,
        year: None,
    });
    let mut library = Library {
        files: vec![old],
        matcher: 1,
        ..Default::default()
    };
    library.misses.insert("series:spinoff".into());
    library.upgrade_matcher();
    assert_eq!(library.matcher, MATCHER_VERSION);
    assert!(library.misses.is_empty());
    assert!(library.files[0].matched.is_none());
}

#[test]
fn video_ids_follow_stremio() {
    let mut episode = file("/tv/X/Season 2/X.S02E05.mkv", 1);
    episode.matched = Some(Match {
        id: "tt9".into(),
        kind: "series".into(),
        name: "X".into(),
        poster: None,
        background: None,
        year: None,
    });
    assert_eq!(episode.video_id(), "tt9:2:5");
    assert_eq!(episode.episode_label().as_deref(), Some("S2 E5"));

    let mut unmatched = file("/tv/Y/Season 1/Y.S01E03.mkv", 1);
    triage(std::slice::from_mut(&mut unmatched));
    assert_eq!(unmatched.meta_id(), "local:series:y");
    assert_eq!(unmatched.video_id(), "local:series:y:1:3");
}

/// Scans a temporary folder and matches it on the real Cinemeta:
/// `cargo test -p rlex-core -- --ignored live_match`.
mod live_tests {
    use super::*;

    #[tokio::test]
    #[ignore = "needs the network"]
    async fn live_match() {
        env_logger::builder().is_test(true).try_init().ok();
        let root = std::env::temp_dir().join(format!("rlex-library-{}", std::process::id()));
        for name in [
            "TV/Breaking Bad/Season 1/Breaking.Bad.S01E01.720p.BluRay.mkv",
            "TV/Breaking Bad/Season 1/Breaking.Bad.S01E02.720p.BluRay.mkv",
            "Movies/The.Matrix.1999.1080p.BluRay.x264.mkv",
            "Movies/Inception (2010)/Inception.mkv",
            "Home/Birthday Party 2023.mp4",
            "Movies/The.Matrix.1999.1080p.BluRay.x264.sample.mkv",
            // Another copy of S01E02, named and filed differently.
            "Downloads/breaking.bad.s01e02.1080p.web.h264.mkv",
        ] {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"").unwrap();
        }

        let mut library = Library {
            files: scan(std::slice::from_ref(&root), &Library::default()),
            ..Default::default()
        };
        assert_eq!(library.files.len(), 6, "the sample is skipped");
        let matched = match_files(&addons::Client::new(), &mut library).await;
        assert_eq!(matched, 5);

        let ids: HashMap<String, String> = library
            .files
            .iter()
            .map(|f| (f.file_name(), f.video_id()))
            .collect();
        assert_eq!(ids["Breaking.Bad.S01E02.720p.BluRay.mkv"], "tt0903747:1:2");
        assert_eq!(ids["The.Matrix.1999.1080p.BluRay.x264.mkv"], "tt0133093");
        assert_eq!(ids["Inception.mkv"], "tt1375666");
        assert!(ids["Birthday Party 2023.mp4"].starts_with("local:"));
        assert_eq!(library.misses.len(), 1);
        assert_eq!(library.titles().len(), 4);

        let episode = library.files_for("tt0903747", Some("tt0903747:1:2"));
        assert_eq!(episode.len(), 2, "both copies are sources for S01E02");
        assert_eq!(episode[0].quality.label(), "1080p · WEB-DL · H.264");
        std::fs::remove_dir_all(root).ok();
    }
}

mod prop_tests {
    use super::*;
    use tear_pbt::prelude::*;

    #[tear_pbt::test]
    fn prop_plain_strips_control_and_bidi_is_bounded_and_idempotent() {
        let ch = gens::one_of([
            gens::char(),
            gens::constant_from([
                '\0', '\n', '\r', '\t', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202e}', '\u{2066}',
                '\u{2069}',
            ]),
        ]);
        let input = gens::string_of(ch, 0..=48);
        let limit = gens::usize_range(0..=32);

        property((input, limit), |_cx, (s, most)| {
            let cleaned = plain(&s, most);
            prop_assert!(cleaned.chars().count() <= most);
            prop_assert!(cleaned.chars().all(|c| !c.is_control()
                && !matches!(
                    c,
                    '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )));
            prop_assert_eq!(plain(&cleaned, most), cleaned);
        })
        .check();
    }

    #[tear_pbt::test]
    fn prop_distrusted_keeps_distinct_arcs_and_seasons_apart() {
        let arc = gens::alphanumeric().min_len(1).max_len(16);
        let ep = gens::u32_range(1..=50);
        let season = gens::u32_range(1..=10);

        property((arc.clone(), arc, ep, season), |_cx, (a, b, ep, season)| {
            let make = |parsed: Parsed| LocalFile {
                path: PathBuf::from("Shows/Episode.mkv"),
                size: 1024,
                modified: 100,
                parsed,
                quality: Quality::default(),
                cluster: "show".into(),
                matched: Some(Match {
                    id: "tt9335498".into(),
                    kind: "series".into(),
                    name: "Show".into(),
                    poster: None,
                    background: None,
                    year: None,
                }),
                remote: None,
            };

            let f_a = make(Parsed {
                title: "Show".into(),
                episode: Some(ep),
                alt_title: Some(format!("Show - {a}")),
                ..Default::default()
            })
            .distrusted()
            .unwrap();
            let f_b = make(Parsed {
                title: "Show".into(),
                episode: Some(ep),
                alt_title: Some(format!("Show - {b}")),
                ..Default::default()
            })
            .distrusted()
            .unwrap();

            prop_assert!(f_a.parsed.alt_title.is_none());
            if a.eq_ignore_ascii_case(&b) {
                prop_assert_eq!(f_a.video_id(), f_b.video_id());
            } else {
                prop_assert_ne!(f_a.video_id(), f_b.video_id());
            }

            let s1 = make(Parsed {
                title: "Show".into(),
                season: Some(season),
                ..Default::default()
            })
            .distrusted()
            .unwrap();
            let s2 = make(Parsed {
                title: "Show".into(),
                season: Some(season + 1),
                ..Default::default()
            })
            .distrusted()
            .unwrap();
            prop_assert_ne!(s1.video_id(), s2.video_id());
        })
        .check();
    }
}
