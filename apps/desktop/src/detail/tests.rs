//! Details sheets driven headlessly.

use std::collections::HashMap;

use rune::{Key, Runtime};

use crate::app::detail::Info;
use crate::app::detail::match_dialog::MatchDialog;
use crate::app::{App, DetailTarget, Load};
use crate::tests::{key, press, runtime, settle};
use rlex_core::addons::Meta;
use rlex_core::cast::Person;
use rlex_core::episode_ratings::EpisodeRatings;
use rlex_core::library::{Library, LocalFile, Match, MatchSuggestion, parse_name};
use rlex_core::playback::PictureQuality;

/// A series with `seasons` seasons of `episodes` each.
fn show(seasons: u32, episodes: u32) -> Meta {
    let videos: Vec<_> = (1..=seasons)
        .flat_map(|s| (1..=episodes).map(move |e| (s, e)))
        .map(|(s, e)| {
            serde_json::json!({
                "id": format!("tt1:{s}:{e}"), "season": s, "episode": e,
                "title": format!("Part {e}"), "released": "2008-01-20"
            })
        })
        .collect();
    serde_json::from_value(serde_json::json!({
        "id": "tt1", "type": "series", "name": "Show", "videos": videos
    }))
    .unwrap()
}

/// `meta`'s sheet, as if it had just loaded, in a window tall enough to
/// show all of a short one.
fn opened(meta: Meta) -> Runtime<App> {
    let mut rt = runtime();
    rt.set_viewport((1280.0, 2400.0), 1.0);
    open(&mut rt, meta);
    rt
}

fn open(rt: &mut Runtime<App>, meta: Meta) {
    rt.update(move |s, tx| {
        s.open_detail(DetailTarget::from_meta(&meta));
        let id = s.nav.details.last().unwrap().id;
        s.meta_loaded(id, meta, tx);
    });
    settle(rt);
}

/// Scores every video of the open sheet, climbing from 6.0.
fn rate(rt: &mut Runtime<App>) {
    rt.update(|s, _| {
        let d = s.nav.details.last_mut().unwrap();
        let scores: HashMap<_, _> = d
            .meta()
            .unwrap()
            .videos
            .iter()
            .enumerate()
            .map(|(i, v)| (v.id.clone(), 6.0 + (i % 30) as f32 / 10.0))
            .collect();
        let ratings = EpisodeRatings {
            source: "TVmaze".into(),
            scores,
        };
        s.catalog.episode_ratings_fetched("tt1", Ok(Some(ratings)));
    });
    settle(rt);
}

fn file(path: &str, cluster: &str) -> LocalFile {
    let name = path.rsplit('/').next().unwrap();
    LocalFile {
        path: path.into(),
        size: 1,
        modified: 0,
        parsed: parse_name(name),
        quality: Default::default(),
        cluster: cluster.into(),
        matched: None,
        place: Default::default(),
        remote: None,
    }
}

/// The sheet of the library's one title, with `files` on this computer.
fn library_sheet(files: Vec<LocalFile>) -> Runtime<App> {
    let mut rt = runtime();
    rt.set_viewport((1280.0, 1400.0), 1.0);
    rt.update(move |s, _| {
        s.take_library(Library {
            files,
            ..Default::default()
        });
        let title = s.collection.library().titles().remove(0);
        s.open_detail(DetailTarget::from_title(&title));
    });
    settle(&mut rt);
    rt
}

fn has(rt: &Runtime<App>, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| !e.exiting && e.key.as_deref() == Some(key))
}

/// Everything on screen that says "watched".
fn watched_words(rt: &Runtime<App>) -> Vec<String> {
    rt.elements()
        .into_iter()
        .flat_map(|e| [e.label, e.text])
        .flatten()
        .filter(|s| s.to_lowercase().contains("watched"))
        .collect()
}

#[test]
fn a_show_never_watched_opens_at_the_top_of_its_first_season() {
    let mut rt = runtime();
    open(&mut rt, show(3, 18));
    let d = &rt.state.nav.details[0];
    assert_eq!(d.season, Some(1));
    assert_eq!(d.scrolled.get(), 0.0);
    assert!(has(&rt, "ep-tt1:1:1") && !has(&rt, "ep-tt1:3:1"));
}

#[test]
fn no_detail_offers_to_mark_anything_watched() {
    // A finished movie with its sources out.
    let movie: Meta =
        serde_json::from_value(serde_json::json!({"id": "tt2", "type": "movie", "name": "Film"}))
            .unwrap();
    let mut rt = runtime();
    rt.update(|s, _| {
        let target = DetailTarget::from_meta(&movie);
        s.history
            .record(&crate::app::play::play_item(&target, None), 99.0, 100.0);
    });
    open(&mut rt, movie);
    rt.update(|s, _| s.nav.details.last_mut().unwrap().show_sources = true);
    settle(&mut rt);
    assert!(has(&rt, "sources"));
    assert_eq!(watched_words(&rt), Vec::<String>::new());

    // A series, with an episode's sources folded out.
    let mut rt = opened(show(1, 3));
    rt.update(|s, _| {
        let id = s.nav.details[0].id;
        s.select_episode(id, "tt1:1:2".into());
    });
    settle(&mut rt);
    assert!(has(&rt, "ep-tt1:1:2-open"));
    assert_eq!(watched_words(&rt), Vec::<String>::new());

    // Files that matched nothing: a movie, then a show.
    for (path, cluster) in [
        ("/films/Home Video.mkv", "movie:homevideo"),
        ("/shows/Trip S01E01.mkv", "series:trip"),
    ] {
        let rt = library_sheet(vec![file(path, cluster)]);
        assert!(has(&rt, "local"));
        assert_eq!(watched_words(&rt), Vec::<String>::new());
    }
}

#[test]
fn a_finished_episode_says_so_without_a_control() {
    let mut rt = opened(show(1, 3));
    rt.update(|s, _| {
        let target = s.nav.details[0].target.clone();
        let video = s.nav.details[0].meta().unwrap().videos[1].clone();
        let item = crate::app::play::play_item(&target, Some(&video));
        s.history.record(&item, 99.0, 100.0);
    });
    settle(&mut rt);
    assert_eq!(watched_words(&rt), ["Watched"]);
    let elements = rt.elements();
    let mark = elements
        .iter()
        .find(|e| e.key.as_deref() == Some("watched"))
        .unwrap();
    assert!(!mark.focusable && mark.role != "button");
}

#[test]
fn the_heatmap_sits_under_the_cast_and_a_cell_reveals_its_episode() {
    let mut rt = opened(show(2, 12));
    rt.set_viewport((1280.0, 4000.0), 1.0);
    rt.update(|s, _| {
        s.nav.details[0].cast = Some(Load::Ready(vec![Person {
            name: "Ada".into(),
            role: None,
            portrait: Some("https://example.invalid/ada.jpg".into()),
        }]));
    });
    settle(&mut rt);
    // No section until there are scores.
    assert!(!has(&rt, "heatmap"));
    rate(&mut rt);
    assert!(!has(&rt, "tab-list") && !has(&rt, "tab-ratings"));
    assert!(has(&rt, "ep-tt1:1:1") && has(&rt, "seasons"));
    let top = |key: &str| {
        let elements = rt.elements();
        let found = elements.iter().find(|e| e.key.as_deref() == Some(key));
        found.unwrap_or_else(|| panic!("{key} is built")).rect[1]
    };
    assert!(top("episodes") < top("cast") && top("cast") < top("ratings"));

    press(&mut rt, "cell-tt1:2:5");
    let d = &rt.state.nav.details[0];
    assert_eq!(d.season, Some(2));
    assert!(d.episode.is_none() && d.streams.is_none());
    assert!(has(&rt, "ep-tt1:2:5") && has(&rt, "heatmap"));

    // In a window too short for the list, it scrolls to the episode.
    rt.set_viewport((1280.0, 800.0), 1.0);
    rt.update(|_, tx| tx.scroll_into_view("cell-tt1:2:12"));
    settle(&mut rt);
    press(&mut rt, "cell-tt1:2:12");
    let sheet = format!("detail-{}", rt.state.nav.details[0].id);
    let rect = |key: &str| {
        let elements = rt.elements();
        let found = elements.iter().find(|e| e.key.as_deref() == Some(key));
        found.unwrap_or_else(|| panic!("{key} is built")).rect
    };
    let ([_, top, _, height], [_, y, _, h]) = (rect(&sheet), rect("ep-tt1:2:12"));
    assert!(
        y >= top && y + h <= top + height,
        "{y}+{h} in {top}+{height}"
    );
}

#[test]
fn a_long_shows_seasons_stay_folded_until_pressed() {
    // Over 200 episodes, with short seasons so the scores are in the window.
    let mut rt = opened(show(21, 10));
    rt.set_viewport((1280.0, 4000.0), 1.0);
    rate(&mut rt);
    assert!(has(&rt, "summary-1") && has(&rt, "summary-3"));
    assert!(!has(&rt, "cell-tt1:1:1"));

    press(&mut rt, "summary-2");
    assert!(has(&rt, "cell-tt1:2:10"));
    assert!(!has(&rt, "cell-tt1:1:1") && !has(&rt, "cell-tt1:3:1"));

    press(&mut rt, "summary-2");
    assert!(!has(&rt, "cell-tt1:2:1"));
}

#[test]
fn find_match_searches_and_escape_closes_it() {
    let mut rt = library_sheet(vec![file(
        "/films/Home Video (2010).mkv",
        "movie:homevideo",
    )]);
    press(&mut rt, "match");
    assert!(has(&rt, "match-dialog"));
    let MatchDialog::Open(search) = &rt.state.nav.details[0].match_dialog else {
        panic!("the dialog is open");
    };
    assert_eq!(search.query.text, "Home Video");
    assert!(matches!(search.found, Load::Loading));

    // Esc is the dialog's, not the sheet's, with the keyboard in the box.
    key(&mut rt, Key::Escape);
    assert!(!has(&rt, "match-dialog"));
    assert_eq!(rt.state.nav.details.len(), 1);

    // And with it elsewhere.
    press(&mut rt, "match");
    key(&mut rt, Key::Tab);
    key(&mut rt, Key::Escape);
    assert!(!has(&rt, "match-dialog"));
    assert_eq!(rt.state.nav.details.len(), 1);
}

#[test]
fn choosing_a_match_swaps_the_sheet_and_fix_match_undoes_it() {
    let mut rt = library_sheet(vec![file(
        "/films/Home Video (2010).mkv",
        "movie:homevideo",
    )]);
    press(&mut rt, "match");
    rt.update(|s, _| {
        let MatchDialog::Open(search) = &mut s.nav.details[0].match_dialog else {
            panic!("the dialog is open");
        };
        search.found = Load::Ready(vec![MatchSuggestion {
            matched: home_video(),
            reason: Some("TVmaze lists it by another name".into()),
        }]);
    });
    settle(&mut rt);
    assert!(says(&rt, "another name"), "why it's offered");
    press(&mut rt, "match-tt7");
    assert_eq!(rt.state.nav.details.len(), 1);
    assert_eq!(rt.state.nav.details[0].target.id, "tt7");
    assert!(!has(&rt, "match-dialog"));
    let matched = rt.state.collection.library().files[0].matched.as_ref();
    assert_eq!(matched.map(|m| m.id.as_str()), Some("tt7"));

    // The matched movie's sources offer to fix it.
    rt.update(|s, _| {
        let d = &mut s.nav.details[0];
        let meta = serde_json::json!({"id": "tt7", "type": "movie", "name": "Home Video"});
        d.info = Info::Ready(Box::new(serde_json::from_value(meta).unwrap()));
        d.show_sources = true;
    });
    settle(&mut rt);
    press(&mut rt, "match");
    press(&mut rt, "Keep unmatched");
    assert!(rt.state.collection.library().files[0].matched.is_none());
    assert_eq!(rt.state.nav.details[0].target.id, "local:movie:homevideo");
    let rules = &rt.state.collection.library().rules;
    assert!(rules.len() == 1 && rules[0].to.is_none());

    // The dialog says so, and an automatic match takes the choice back.
    press(&mut rt, "match");
    assert!(says(&rt, "You chose to keep this unmatched"));
    rt.update(|s, _| {
        let mut trial = Library {
            files: s.collection.library().files.clone(),
            ..Library::default()
        };
        trial.files[0].matched = Some(home_video());
        let id = s.nav.details[0].id;
        s.use_automatic_match(id, trial);
    });
    settle(&mut rt);
    assert_eq!(rt.state.nav.details[0].target.id, "tt7");
    assert!(rt.state.collection.library().rules.is_empty());
}

#[test]
fn an_automatic_lookup_that_fails_leaves_the_users_choice() {
    let mut rt = library_sheet(vec![file("/films/Home Video.mkv", "movie:homevideo")]);
    press(&mut rt, "match");
    press(&mut rt, "Keep unmatched");
    rt.update(|s, _| {
        let trial = Library {
            files: s.collection.library().files.clone(),
            ..Library::default()
        };
        let id = s.nav.details[0].id;
        s.use_automatic_match(id, trial);
    });
    settle(&mut rt);
    assert!(says(&rt, "Couldn't look up an automatic match"));
    assert_eq!(rt.state.collection.library().rules.len(), 1);
}

fn home_video() -> Match {
    Match {
        id: "tt7".into(),
        kind: "movie".into(),
        name: "Home Video".into(),
        year: Some("2010".into()),
        poster: None,
        background: None,
    }
}

fn says(rt: &Runtime<App>, words: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| e.text.as_deref().is_some_and(|t| t.contains(words)))
}

#[test]
fn emptying_the_box_takes_the_results_away() {
    let mut rt = library_sheet(vec![file("/films/Home Video.mkv", "movie:homevideo")]);
    press(&mut rt, "match");
    // All of what's there is selected.
    key(&mut rt, Key::Backspace);
    let MatchDialog::Open(search) = &rt.state.nav.details[0].match_dialog else {
        panic!("the dialog is open");
    };
    assert_eq!(search.query.text, "");
    assert!(matches!(&search.found, Load::Ready(found) if found.is_empty()));
}

/// A name that isn't UTF-8 can't be written to the library file.
#[cfg(target_os = "linux")]
#[test]
fn a_match_that_cant_be_saved_changes_nothing() {
    use std::os::unix::ffi::OsStrExt as _;

    let mut unsaveable = file("/films/Home Video.mkv", "movie:homevideo");
    unsaveable.path = std::ffi::OsStr::from_bytes(b"/films/\xff/Home Video.mkv").into();
    let mut rt = library_sheet(vec![unsaveable]);
    press(&mut rt, "match");
    press(&mut rt, "Keep unmatched");
    assert!(rt.state.collection.library().rules.is_empty());
    assert!(has(&rt, "match-dialog"));
    assert!(says(&rt, "Couldn't save the match"));
}

#[test]
fn files_on_other_computers_alone_have_no_match_button() {
    let mut rt = runtime();
    rt.update(|s, _| {
        s.collection
            .set_shared("test", vec![file("/films/Theirs.mkv", "movie:theirs")]);
        let title = s.collection.library().titles().remove(0);
        s.open_detail(DetailTarget::from_title(&title));
    });
    settle(&mut rt);
    assert!(has(&rt, "local") && !has(&rt, "match"));
}

fn matched_with(id: &str) -> Option<Match> {
    Some(Match {
        id: id.into(),
        kind: "series".into(),
        name: "Show".into(),
        year: None,
        poster: None,
        background: None,
    })
}

/// Offers one title in the open dialog, and a show's seasons.
fn offer(rt: &mut Runtime<App>, found: Match, seasons: Option<Meta>) {
    rt.update(|s, _| {
        let d = s.nav.details.last_mut().unwrap();
        let MatchDialog::Open(search) = &mut d.match_dialog else {
            panic!("the dialog is open");
        };
        search.seasons = seasons.map(|meta| (found.clone(), Load::Ready(Box::new(meta))));
        search.found = Load::Ready(vec![MatchSuggestion {
            matched: found,
            reason: None,
        }]);
    });
    settle(rt);
}

fn sheet(rt: &Runtime<App>) -> &str {
    &rt.state.nav.details.last().unwrap().target.id
}

/// v0.0.16 refused, however long the scan took.
#[test]
fn a_match_chosen_during_a_scan_is_made_and_stays() {
    let mut rt = library_sheet(vec![file("/films/Home Video.mkv", "movie:homevideo")]);
    let scanned = rt.state.collection.begin_scan(false).unwrap();
    press(&mut rt, "match");
    offer(&mut rt, home_video(), None);
    press(&mut rt, "match-tt7");
    assert_eq!(sheet(&rt), "tt7");
    rt.update(|s, _| s.take_library(scanned));
    assert_eq!(rt.state.collection.library().files[0].meta_id(), "tt7");
}

/// The sheet's title is gone once the scan has matched its files, and the
/// dialog over it still matches them.
#[test]
fn a_sheet_and_its_dialog_follow_their_files_through_a_scan() {
    let scanned = |id: &str| {
        let mut found = file("/tv/Trip/Trip - 01.mkv", "series:trip");
        found.matched = matched_with(id);
        Library {
            files: vec![found],
            ..Library::default()
        }
    };
    let unmatched = || vec![file("/tv/Trip/Trip - 01.mkv", "series:trip")];
    let mut rt = library_sheet(unmatched());
    rt.update(|s, _| s.take_library(scanned("tt1")));
    assert_eq!(sheet(&rt), "tt1");

    // Left alone with the dialog up.
    let mut rt = library_sheet(unmatched());
    press(&mut rt, "match");
    rt.update(|s, _| s.take_library(scanned("tt1")));
    settle(&mut rt);
    assert!(has(&rt, "match-dialog"));
    offer(&mut rt, matched_with("tt9").unwrap(), None);
    press(&mut rt, "match-tt9");
    assert_eq!(sheet(&rt), "tt9");

    // Closed without choosing, the sheet catches up.
    let mut rt = library_sheet(unmatched());
    press(&mut rt, "match");
    rt.update(|s, _| s.take_library(scanned("tt1")));
    settle(&mut rt);
    press(&mut rt, "Cancel");
    assert_eq!(sheet(&rt), "tt1");
}

#[test]
fn one_file_moves_to_the_season_chosen_for_it() {
    let mut rt = library_sheet(vec![
        file("/tv/Trip/Trip - 01.mkv", "series:trip"),
        file("/tv/Trip/Stray - 14.mkv", "series:trip"),
    ]);
    // Episodes in order, so the stray is the last.
    let last = rt
        .elements()
        .into_iter()
        .rfind(|e| e.key.as_deref() == Some("move"))
        .unwrap();
    let [x, y, w, h] = last.rect;
    rt.pointer_down(x + w / 2.0, y + h / 2.0);
    rt.pointer_up(x + w / 2.0, y + h / 2.0);
    settle(&mut rt);
    assert!(says(&rt, "Applies to 1 file"));
    offer(&mut rt, matched_with("tt1").unwrap(), Some(show(2, 12)));
    press(&mut rt, "to-season-2");
    let ids: Vec<_> = rt
        .state
        .collection
        .library()
        .files
        .iter()
        .map(LocalFile::video_id)
        .collect();
    // Counted from the show's first episode, 14 is season two's second.
    assert_eq!(ids, ["local:series:trip:1:1", "tt1:2:2"]);
    assert_eq!(sheet(&rt), "tt1");
    assert!(says(&rt, "Matched 1 file with Show, season 2"));
}

/// There was only the error, and no way back to choose another title.
#[test]
fn a_title_that_wont_load_still_shows_its_files_and_fix_match() {
    let mut stray = file("/tv/Trip/Trip - 01.mkv", "series:trip");
    stray.matched = matched_with("tt404");
    let mut rt = library_sheet(vec![stray]);
    rt.update(|s, _| s.nav.details[0].info = Info::Failed("no metadata for tt404".into()));
    settle(&mut rt);
    assert!(says(&rt, "Couldn't load details"));
    assert!(says(&rt, "Trip - 01.mkv"));
    press(&mut rt, "match");
    assert!(has(&rt, "match-dialog"));
}

#[test]
fn the_sheet_opens_on_the_files_that_were_matched() {
    let opened_with = |name: &str| {
        let mut rt = library_sheet(vec![file(name, "series:trip")]);
        press(&mut rt, "match");
        offer(&mut rt, matched_with("tt1").unwrap(), None);
        press(&mut rt, "match-tt1");
        rt.update(|s, tx| {
            let id = s.nav.details[0].id;
            s.meta_loaded(id, show(2, 12), tx);
        });
        settle(&mut rt);
        let season = rt.state.nav.details[0].season;
        (season, has(&rt, "local"))
    };
    assert_eq!(opened_with("/tv/Trip - 99.mkv"), (Some(1), true));
    // Season two's first.
    assert_eq!(opened_with("/tv/Trip - 13.mkv"), (Some(2), false));
}

fn shared_episode(computer: &str, episode: u32) -> LocalFile {
    let mut episode = file(&format!("/tv/Show - {episode:02}.mkv"), "series:show");
    episode.matched = matched_with("tt1");
    episode.remote = Some(std::sync::Arc::new(rlex_core::sharing::Remote {
        computer: computer.into(),
        token: computer.into(),
        address: "127.0.0.1:7575".into(),
    }));
    episode
}

#[test]
fn a_peer_arriving_after_the_sheet_opens_updates_the_episode_and_both_shelves() {
    let mut rt = opened(show(2, 2));
    press(&mut rt, "season-2");
    assert!(!has(&rt, "on-disk"));
    rt.update(|s, _| s.take_shared("Den", vec![shared_episode("Den", 3)]));
    settle(&mut rt);
    assert!(has(&rt, "on-disk"));
    assert!(says(&rt, "On Den"));
    assert_eq!(
        rt.state
            .collection
            .local_files("tt1", Some("tt1:2:1"))
            .len(),
        1
    );
    rt.update(|s, _| {
        s.take_shared(
            "Office",
            vec![shared_episode("Office", 3), shared_episode("Office", 4)],
        )
    });
    settle(&mut rt);
    assert!(says(&rt, "On Den, Office"));
    key(&mut rt, Key::Escape);
    assert!(says(&rt, "New in your library"));
    assert!(says(&rt, "On Den, Office") && says(&rt, "2 episodes"));
    rt.update(|s, tx| s.act(crate::app::Action::Go(crate::app::Page::Library), tx));
    settle(&mut rt);
    assert!(says(&rt, "My Library"));
    assert!(says(&rt, "On Den, Office") && says(&rt, "2 episodes"));
    rt.update(|s, _| {
        s.take_shared("Office", Vec::new());
        let mut mine = file("/tv/Show.S02E01.mkv", "series:show");
        mine.matched = matched_with("tt1");
        s.take_library(Library {
            files: vec![mine],
            ..Default::default()
        });
    });
    settle(&mut rt);
    assert!(says(&rt, "On disk + Den") && says(&rt, "1 episode"));
    rt.update(|s, _| s.take_shared("Den", Vec::new()));
    settle(&mut rt);
    assert!(!says(&rt, "Den"));
}

#[test]
fn continue_watching_and_next_up_use_the_location_of_the_exact_episode() {
    let mut rt = runtime();
    rt.set_viewport((1280.0, 1800.0), 1.0);
    let meta = show(1, 2);
    let item = crate::app::play::play_item(&DetailTarget::from_meta(&meta), meta.videos.get(1));
    rt.update(|s, _| {
        s.history.record(&item, 300.0, 3600.0);
        s.take_shared("Den", vec![shared_episode("Den", 1)]);
    });
    settle(&mut rt);
    let badges = |rt: &Runtime<App>| {
        rt.elements()
            .iter()
            .filter(|e| !e.exiting && e.text.as_deref() == Some("On Den"))
            .count()
    };
    assert!(says(&rt, "Continue watching"));
    assert_eq!(badges(&rt), 1, "only the library card");
    rt.update(|s, _| s.take_shared("Den", vec![shared_episode("Den", 2)]));
    settle(&mut rt);
    assert_eq!(badges(&rt), 2, "the resume card now has a copy too");
    open(&mut rt, meta);
    let app = &rt.state;
    let Some((super::Primary::Video(next), label)) = app.primary(&app.nav.details[0]) else {
        panic!("the sheet should offer to play the shared episode");
    };
    assert_eq!(next.video_id, item.video_id);
    assert!(label.starts_with("Resume"));
    let best = &app
        .collection
        .local_files(&next.meta_id, Some(&next.video_id))[0];
    assert_eq!(best.remote.as_ref().unwrap().computer, "Den");
    assert!(
        best.target()
            .starts_with("http://127.0.0.1:7575/file?path=")
    );
}

/// The places the open sheet's copies are in, from the top.
fn copies_listed(rt: &Runtime<App>, names: &[&str]) -> Vec<String> {
    let mut found: Vec<_> = rt
        .elements()
        .into_iter()
        .filter_map(|e| Some((e.rect[1], e.text?)))
        .filter_map(|(y, text)| {
            let name = names.iter().find(|name| text.starts_with(**name))?;
            Some((y, name.to_string()))
        })
        .collect();
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    found.into_iter().map(|(_, name)| name).collect()
}

#[test]
fn the_best_copy_follows_the_picture_quality_asked_for() {
    const SMALL_4K: &str = "Show.S01E01.2160p.mkv";
    const LARGE_HD: &str = "Show.S01E01.1080p.mkv";
    let copy = |name: &str, size: u64, matched: Option<Match>| {
        let mut copy = file(&format!("/tv/{name}"), "series:show");
        copy.size = size;
        copy.quality = rlex_core::library::parse_quality(name);
        copy.matched = matched;
        copy
    };
    let files = |matched: Option<Match>| {
        vec![
            copy(SMALL_4K, 1_000_000_000, matched.clone()),
            copy(LARGE_HD, 8_000_000_000, matched),
        ]
    };
    let names = [SMALL_4K, LARGE_HD];
    let listed_both_ways = |rt: &mut Runtime<App>, id: &str, video: &str| {
        for (quality, order) in [
            (PictureQuality::Any, [SMALL_4K, LARGE_HD]),
            (PictureQuality::High, [LARGE_HD, SMALL_4K]),
        ] {
            rt.update(|s, _| s.prefs.set_picture_quality(quality).unwrap());
            settle(rt);
            assert_eq!(copies_listed(rt, &names), order, "{id} at {quality:?}");
            let played = rt.state.ordered_local_files(id, Some(video), Some(3600));
            assert_eq!(played[0].file_name(), order[0]);
            assert!(says(rt, "Best"));
        }
    };

    let mut meta = show(1, 1);
    meta.runtime = Some("60 min".into());
    let mut rt = runtime();
    rt.set_viewport((1280.0, 1400.0), 1.0);
    rt.update(|s, _| {
        s.take_library(Library {
            files: files(matched_with("tt1")),
            ..Default::default()
        })
    });
    open(&mut rt, meta);
    rt.update(|s, _| {
        let d = s.nav.details.last_mut().unwrap();
        d.show_sources = false;
        d.episode = Some("tt1:1:1".into());
    });
    settle(&mut rt);
    listed_both_ways(&mut rt, "tt1", "tt1:1:1");

    rt.update(|s, _| s.nav.details.last_mut().unwrap().show_sources = true);
    settle(&mut rt);
    listed_both_ways(&mut rt, "tt1", "tt1:1:1");
}
