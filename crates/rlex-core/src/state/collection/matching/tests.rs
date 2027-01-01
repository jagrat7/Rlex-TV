use super::*;
use crate::library::{Library, Quality, triage};
use crate::store;
use tear_pbt::prelude::*;

/// Files as a scan of `/tv` would list them, unmatched.
fn collection(paths: &[&str]) -> LibraryService {
    collection_in(&store::Store::temporary().read_only(), paths)
}

fn collection_in(store: &store::Store, paths: &[&str]) -> LibraryService {
    let file = |path: &&str| LocalFile {
        path: path.into(),
        size: 1,
        modified: 0,
        parsed: crate::library::parse_name(Path::new(path).file_stem().unwrap().to_str().unwrap()),
        quality: Quality::default(),
        cluster: String::new(),
        matched: None,
        place: Place::default(),
        remote: None,
    };
    let mut collection = LibraryService::load(store);
    collection.library.files = paths.iter().map(file).collect();
    triage(&mut collection.library.files);
    collection
}

fn title(id: &str, kind: &str) -> Match {
    Match {
        id: id.into(),
        kind: kind.into(),
        name: format!("Title {id}"),
        poster: None,
        background: None,
        year: None,
    }
}

fn right() -> Match {
    title("tt2", "series")
}

/// A show with this many episodes in each season, from the first.
fn catalog(id: &str, seasons: &[u32]) -> Meta {
    let videos: Vec<_> = (1u32..)
        .zip(seasons)
        .flat_map(|(s, &count)| (1..=count).map(move |e| (s, e)))
        .map(|(s, e)| serde_json::json!({"id": format!("{id}:{s}:{e}"), "season": s, "episode": e}))
        .collect();
    serde_json::from_value(serde_json::json!({
        "id": id, "type": "series", "name": "Show", "videos": videos
    }))
    .unwrap()
}

fn paths(paths: &[&str]) -> HashSet<PathBuf> {
    paths.iter().map(PathBuf::from).collect()
}

/// This computer's files of a title.
fn files_of(collection: &LibraryService, meta_id: &str) -> HashSet<PathBuf> {
    let files = collection
        .library
        .files
        .iter()
        .filter(|f| f.meta_id() == meta_id);
    files.map(|f| f.path.clone()).collect()
}

fn choose(
    history: &mut WatchService,
    collection: &mut LibraryService,
    files: &HashSet<PathBuf>,
    to: Option<&Match>,
    season: Option<u32>,
) {
    let rules = collection.new_match_rules(files, to, season);
    collection.apply_match_rules(history, rules).unwrap();
}

fn ids(collection: &LibraryService) -> Vec<String> {
    collection
        .library
        .files
        .iter()
        .map(LocalFile::video_id)
        .collect()
}

fn folders(rules: &[MatchRule]) -> Vec<&str> {
    let mut folders: Vec<_> = rules.iter().map(|r| r.folder.to_str().unwrap()).collect();
    folders.sort_unstable();
    folders
}

#[test]
fn manual_rules_apply_move_progress_and_clear() {
    let store = store::Store::temporary();
    let mut collection = collection_in(&store, &["/tv/Wrong/Spinoff - 01.mkv"]);
    let mut history = WatchService::load(&store);
    let all = files_of(&collection, "local:series:spinoff");
    let old = play_item(&collection.library.files[0]);
    history.record(&old, 120.0, 1000.0);

    let rules = collection.new_match_rules(&all, Some(&right()), None);
    assert_eq!(folders(&rules), ["/tv/Wrong"]);
    collection.apply_match_rules(&mut history, rules).unwrap();
    let mut collection = LibraryService::load(&store);
    let mut history = WatchService::load(&store);
    assert_eq!(collection.library.files[0].meta_id(), "tt2");
    assert!(history.watch.get("tt2:1:1").is_some());
    assert!(history.watch.get(&old.video_id).is_none());
    assert_eq!(collection.rules_for(&all).len(), 1);

    collection
        .use_automatic_match(&mut history, &all, &Library::default())
        .unwrap();
    let collection = LibraryService::load(&store);
    let history = WatchService::load(&store);
    assert!(collection.library.files[0].matched.is_none());
    assert!(history.watch.get("tt2:1:1").is_none());
    assert!(history.watch.get(&old.video_id).is_some());
    assert!(collection.library.rules.is_empty());
}

#[test]
fn a_rule_covers_the_show_and_no_other_title() {
    // Both seasons, so a third one too.
    let shows = collection(&[
        "/tv/Show/Season 1/Show S01E01.mkv",
        "/tv/Show/Season 2/Show S02E01.mkv",
        "/tv/Other/Other S01E01.mkv",
    ]);
    let rules = shows.new_match_rules(&files_of(&shows, "local:series:show"), None, None);
    assert_eq!(folders(&rules), ["/tv/Show"]);
    let one = collection(&["/tv/Show/Season 1/Show S01E01.mkv"]);
    let rules = one.new_match_rules(&files_of(&one, "local:series:show"), None, None);
    assert_eq!(folders(&rules), ["/tv/Show"]);

    // Two shows of one name, one of them in two places.
    let mut same = collection(&[
        "/tv/A/Who S01E01.mkv",
        "/tv/B/Who S02E01.mkv",
        "/tv/C/Who S01E01.mkv",
        "/tv/B/Who S05E01.mkv",
    ]);
    let mut history = WatchService::load(&same.store);
    let early = paths(&["/tv/A/Who S01E01.mkv", "/tv/B/Who S02E01.mkv"]);
    let rules = same.new_match_rules(&early, Some(&right()), None);
    assert_eq!(folders(&rules), ["/tv/A", "/tv/B/Who S02E01.mkv"]);
    same.apply_match_rules(&mut history, rules).unwrap();
    let ids: Vec<_> = same.library.files.iter().map(LocalFile::meta_id).collect();
    assert_eq!(ids, ["tt2", "tt2", "local:series:who", "local:series:who"]);
}

/// The newest choice decides, though one made earlier was about a folder
/// further in.
#[test]
fn matching_a_whole_show_overrules_an_earlier_choice_for_one_season() {
    let second = "/tv/Show/Season 2/Show S02E01.mkv";
    let mut collection = collection(&["/tv/Show/Season 1/Show S01E01.mkv", second]);
    let mut history = WatchService::load(&collection.store);
    let wrong = title("tt9", "series");
    choose(
        &mut history,
        &mut collection,
        &paths(&[second]),
        Some(&wrong),
        None,
    );
    assert_eq!(ids(&collection), ["local:series:show:1:1", "tt9:2:1"]);

    let all = collection
        .library
        .files
        .iter()
        .map(|f| f.path.clone())
        .collect();
    choose(&mut history, &mut collection, &all, Some(&right()), None);
    assert_eq!(ids(&collection), ["tt2:1:1", "tt2:2:1"]);
    assert_eq!(folders(&collection.library.rules), ["/tv/Show"]);
}

#[test]
fn strays_join_a_show_already_in_the_library() {
    let mut collection = collection(&[
        "/tv/Show/Season 1/Show S01E01.mkv",
        "/downloads/Romaji - 25.mkv",
        "/downloads/Romaji - 26.mkv",
        "/downloads/Romaji - OAD 01.mkv",
    ]);
    let mut history = WatchService::load(&collection.store);
    collection.library.files[0].matched = Some(right());
    let watched = play_item(&collection.library.files[1]);
    history.watch.record(&watched, 120.0, 1000.0);

    let strays = files_of(&collection, "local:series:romaji");
    choose(&mut history, &mut collection, &strays, Some(&right()), None);
    collection.line_up(&mut history, &catalog("tt2", &[24, 12]));
    assert_eq!(
        ids(&collection),
        ["tt2:1:1", "tt2:2:1", "tt2:2:2", "tt2:0:oad01"]
    );
    assert_eq!(history.watch.resume_position("tt2:2:1"), Some(120.0));
    assert_eq!(history.watch.entries.len(), 1);
    assert_eq!(collection.library.titles().len(), 1);

    // Back out again, and only they go.
    collection
        .use_automatic_match(&mut history, &strays, &Library::default())
        .unwrap();
    assert_eq!(ids(&collection)[0], "tt2:1:1");
    assert_eq!(files_of(&collection, "local:series:romaji"), strays);
    assert_eq!(
        history.watch.resume_position(&watched.video_id),
        Some(120.0)
    );
}

#[test]
fn files_go_in_the_season_chosen_for_them() {
    let special = "/tv/Show/Show - OAD 02.mkv";
    let mut collection = collection(&[
        "/tv/Show/Show - 25.mkv",
        "/tv/Show/Show - 26.mkv",
        special,
        "/tv/Show/Show - NCOP 01.mkv",
    ]);
    let mut history = WatchService::load(&collection.store);
    let all = files_of(&collection, "local:series:show");
    choose(&mut history, &mut collection, &all, Some(&right()), Some(2));
    collection.line_up(&mut history, &catalog("tt2", &[24, 12]));
    // An opening is never an episode, and 2 isn't counted from season one's.
    assert_eq!(
        ids(&collection),
        ["tt2:2:1", "tt2:2:2", "tt2:2:2", "tt2:0:ncop01"]
    );
    assert_eq!(
        collection.library.files[0].episode_label().as_deref(),
        Some("S2 E1")
    );

    // The special on its own, among the specials.
    choose(
        &mut history,
        &mut collection,
        &paths(&[special]),
        Some(&right()),
        Some(0),
    );
    assert_eq!(
        ids(&collection),
        ["tt2:2:1", "tt2:2:2", "tt2:0:2", "tt2:0:ncop01"]
    );
}

#[test]
fn an_episode_is_the_film_the_user_says_it_is() {
    let mut collection = collection(&["/tv/Show/Show - OVA 1.mkv"]);
    let mut history = WatchService::load(&collection.store);
    history
        .watch
        .record(&play_item(&collection.library.files[0]), 120.0, 1000.0);
    let all = files_of(&collection, "local:series:show");
    choose(
        &mut history,
        &mut collection,
        &all,
        Some(&title("tt7", "movie")),
        None,
    );
    assert_eq!(ids(&collection), ["tt7"]);
    assert_eq!(collection.local_files("tt7", None).len(), 1);
    // The film's own Play resumes it.
    assert_eq!(history.watch.resume_position("tt7"), Some(120.0));
}

#[test]
fn choices_made_during_a_scan_outlast_it() {
    let mut collection = collection(&["/tv/A/Aaa - 01.mkv", "/tv/B/Bbb - 01.mkv"]);
    let mut history = WatchService::load(&collection.store);
    let [a, b] = ["local:series:aaa", "local:series:bbb"].map(|id| files_of(&collection, id));
    choose(
        &mut history,
        &mut collection,
        &b,
        Some(&title("tt9", "series")),
        None,
    );

    let scanned = collection.begin_scan(false).unwrap();
    choose(&mut history, &mut collection, &a, Some(&right()), Some(2));
    collection.line_up(&mut history, &catalog("tt2", &[3, 3]));
    let mut found = Library {
        files: vec![collection.library.files[1].clone()],
        ..Default::default()
    };
    found.files[0].matched = Some(title("tt5", "series"));
    collection
        .use_automatic_match(&mut history, &b, &found)
        .unwrap();
    assert_eq!(ids(&collection), ["tt2:2:1", "tt5:1:1"]);

    // The scan ends with what it began with, twice: found, then matched.
    collection.set_library(&mut history, scanned.clone());
    assert_eq!(ids(&collection), ["tt2:2:1", "tt5:1:1"]);
    collection.finish_scan(&mut history, scanned);
    assert!(!collection.scanning());
    assert_eq!(ids(&collection), ["tt2:2:1", "tt5:1:1"]);
}

/// Without a network: every name here is one already looked up in vain.
#[tokio::test]
async fn a_choice_for_some_files_doesnt_spread_to_the_rest_on_a_rescan() {
    let mut collection = collection(&["/tv/Show/Show S01E01.mkv", "/tv/Show/Show S02E01.mkv"]);
    let mut history = WatchService::load(&collection.store);
    let second = paths(&["/tv/Show/Show S02E01.mkv"]);
    choose(&mut history, &mut collection, &second, Some(&right()), None);
    collection
        .library
        .misses
        .insert("series:show\u{1f}show".to_string());
    crate::library::match_files(&crate::addons::Client::new(), &mut collection.library).await;
    assert_eq!(ids(&collection), ["local:series:show:1:1", "tt2:2:1"]);
}

#[test]
fn going_back_to_automatic_keeps_the_choice_for_the_other_files() {
    let mut collection = collection(&["/tv/Show/Show S01E01.mkv", "/tv/Show/Show S02E01.mkv"]);
    let mut history = WatchService::load(&collection.store);
    let all = files_of(&collection, "local:series:show");
    choose(&mut history, &mut collection, &all, Some(&right()), None);
    let first = paths(&["/tv/Show/Show S01E01.mkv"]);
    collection
        .use_automatic_match(&mut history, &first, &Library::default())
        .unwrap();
    assert_eq!(ids(&collection), ["local:series:show:1:1", "tt2:2:1"]);
    crate::library::apply_rules(
        &mut collection.library.files,
        &collection.library.rules.clone(),
    );
    assert_eq!(ids(&collection), ["local:series:show:1:1", "tt2:2:1"]);
}

/// A path that isn't UTF-8 can't be written to `matches.json`.
#[cfg(target_os = "linux")]
#[test]
fn rules_that_cant_be_saved_change_nothing() {
    use std::os::unix::ffi::OsStrExt as _;
    let mut collection = collection(&["/tv/Spinoff - 01.mkv"]);
    let mut history = WatchService::load(&collection.store);
    let all = files_of(&collection, "local:series:spinoff");
    let old = play_item(&collection.library.files[0]);
    history.watch.record(&old, 120.0, 1000.0);
    let unsaveable = MatchRule::new(
        std::ffi::OsStr::from_bytes(b"/tv/\xff").into(),
        "Spinoff",
        Some(right()),
    );
    let mut rules = collection.new_match_rules(&all, Some(&right()), None);
    rules.push(unsaveable.clone());
    assert!(collection.apply_match_rules(&mut history, rules).is_err());
    assert!(collection.library.rules.is_empty());
    assert!(collection.library.files[0].matched.is_none());
    assert!(history.watch.get(&old.video_id).is_some());

    // The same for taking one away while another can't be written.
    let rule = MatchRule::new("/tv".into(), "Spinoff", Some(right()));
    collection.library.rules = vec![rule, unsaveable];
    collection.library.files[0].matched = Some(right());
    assert!(
        collection
            .use_automatic_match(&mut history, &all, &Library::default())
            .is_err()
    );
    assert_eq!(collection.library.rules.len(), 2);
    assert_eq!(collection.library.files[0].meta_id(), "tt2");
}

/// Whatever is chosen for whichever files, those files get it, no others
/// change, a rescan says the same, and each file's progress stays its own.
#[tear_pbt::test]
fn prop_a_choice_is_for_exactly_the_files_it_was_made_for() {
    const PATHS: [&str; 8] = [
        "/tv/Show/Season 1/Show - 01.mkv",
        "/tv/Show/Season 1/Show - 02.mkv",
        "/tv/Show/Season 2/Show S02E01.mkv",
        "/tv/Show/Extras/Show - OVA 1.mkv",
        "/tv/Show/Spinoff - 01.mkv",
        "/tv/Show - 03.mkv",
        "/downloads/Show - 04.mkv",
        "/downloads/Film (2010).mkv",
    ];
    // Which files, which title (none for "keep unmatched"), and which season.
    let choice = gens::tuple((
        gens::unique_vec(gens::usize_range(0..=7), 1..=8),
        gens::usize_range(0..=3),
        gens::usize_range(0..=3),
    ));
    property(gens::vec(choice, 1..=5), |_cx, choices| {
        let mut collection = collection(&PATHS);
        let mut history = WatchService::load(&collection.store);
        // Positions no two files share, to know them by.
        for (i, file) in collection.library.files.clone().iter().enumerate() {
            history
                .watch
                .record(&play_item(file), 100.0 + i as f64, 1000.0);
        }
        for (picked, to, season) in choices {
            let files: HashSet<PathBuf> = picked.iter().map(|&i| PATHS[i].into()).collect();
            let to = [
                None,
                Some(right()),
                Some(title("tt3", "series")),
                Some(title("tt7", "movie")),
            ][to]
                .clone();
            let season = to
                .as_ref()
                .filter(|to| to.kind == "series" && season > 0)
                .map(|_| season as u32 - 1);
            let before = collection.library.files.clone();
            choose(&mut history, &mut collection, &files, to.as_ref(), season);
            for (was, is) in before.iter().zip(&collection.library.files) {
                if files.contains(&is.path) {
                    prop_assert_eq!(&is.matched, &to);
                    prop_assert_eq!(is.place.season, season);
                } else {
                    prop_assert_eq!(&is.matched, &was.matched);
                    prop_assert_eq!(&is.place, &was.place);
                }
            }
            let mut rescanned = collection.library.files.clone();
            for file in &mut rescanned {
                file.matched = None;
                file.place = Place::default();
            }
            crate::library::apply_rules(&mut rescanned, &collection.library.rules);
            for (now, again) in collection.library.files.iter().zip(&rescanned) {
                prop_assert_eq!(now.video_id(), again.video_id());
            }
            for file in &collection.library.files {
                prop_assert!(history.watch.get(&file.video_id()).is_some());
            }
        }
        // All of it undone.
        let all: HashSet<PathBuf> = PATHS.iter().map(PathBuf::from).collect();
        collection
            .use_automatic_match(&mut history, &all, &Library::default())
            .unwrap();
        prop_assert!(collection.library.rules.is_empty());
        prop_assert!(collection.library.files.iter().all(|f| f.matched.is_none()));
    })
    .check();
}
