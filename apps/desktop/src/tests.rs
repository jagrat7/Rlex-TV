//! The interface driven headlessly: real views, keys and presses, on an
//! empty backend (nothing read from disk, nothing fetched).

use rune::{Env, Key, KeyEvent, Mods, Runtime};

use crate::app::{Action, App, Bg, DetailTarget, Load, Page, on_key, play, poll, view};
use rlex_core::addons::Meta;
use rlex_core::cast::Person;
use rlex_core::state::Core;
use rlex_player::{Player, Status, Track, TrackKind};

pub(crate) fn runtime() -> Runtime<App> {
    let mut rt = Runtime::new(
        App::with(Core::empty(), Bg::detached()),
        view,
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.on_key = Some(on_key);
    rt.poll = Some(poll);
    rt.frame(0.0);
    rt
}

pub(crate) fn settle(rt: &mut Runtime<App>) {
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
}

pub(crate) fn key(rt: &mut Runtime<App>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    settle(rt);
}

fn local(name: &str) -> DetailTarget {
    DetailTarget {
        kind: "movie".into(),
        id: format!("local:/films/{name}.mkv"),
        name: name.into(),
        poster: None,
    }
}

#[test]
fn typing_over_the_page_searches_and_escape_goes_back() {
    let mut rt = runtime();
    key(&mut rt, Key::Text("d".into()));
    assert_eq!(rt.state.nav.page, Page::Search);
    assert_eq!(rt.state.search.edit.text, "d");
    // The box has the keyboard now, so Esc is the field's: it clears it.
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.nav.page, Page::Home);
    assert!(rt.state.search.edit.text.is_empty());
}

#[test]
fn escape_closes_the_top_sheet_and_back_returns_from_settings() {
    let mut rt = runtime();
    rt.update(|s, tx| {
        s.act(Action::Open(local("One")), tx);
        s.act(Action::Open(local("Two")), tx);
    });
    settle(&mut rt);
    assert!(rt.find("sheet-layer").is_some());
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.nav.details.len(), 1);
    assert_eq!(rt.state.nav.details[0].target.name, "One");

    // "Add a source to play" parks the sheet on Settings; Back brings it back.
    rt.update(|s, tx| s.act(Action::AddSource, tx));
    settle(&mut rt);
    assert_eq!(rt.state.nav.page, Page::Settings);
    assert!(rt.state.nav.details.is_empty());
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.nav.page, Page::Home);
    assert_eq!(rt.state.nav.details.len(), 1);
}

#[test]
fn pressing_a_poster_opens_its_details() {
    let mut rt = runtime();
    let meta: Meta =
        serde_json::from_value(serde_json::json!({"id": "tt1", "type": "movie", "name": "First"}))
            .unwrap();
    rt.update(move |s, _| {
        s.sync_home();
        s.home.rows[0].items = Load::Ready(vec![meta]);
    });
    settle(&mut rt);
    let (x, y) = rt
        .find("home-0/scroll/#0/0/poster")
        .expect("the first poster is built");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(&mut rt);
    let opened = rt.state.nav.details.last().map(|d| d.target.id.clone());
    assert_eq!(opened.as_deref(), Some("tt1"));
}

#[test]
fn a_sheet_scrolls_with_the_toasts_over_it() {
    let mut rt = series_with(Load::Ready(vec![person("Ann", true)]));
    rt.set_viewport((960.0, 600.0), 1.0);
    rt.update(|s, _| s.toast_info("A note"));
    settle(&mut rt);
    rt.wheel(480.0, 300.0, -200.0);
    settle(&mut rt);
    assert!(rt.state.nav.details[0].scrolled.get() > 0.0);
}

/// A series sheet with two episodes and `cast`, as if both had loaded.
fn series_with(cast: Load<Vec<Person>>) -> Runtime<App> {
    let mut rt = runtime();
    let meta: Meta = serde_json::from_value(serde_json::json!({
        "id": "tt1", "type": "series", "name": "Show", "cast": ["Named Only"],
        "videos": [{"id": "tt1:1:1", "season": 1, "episode": 1, "title": "One"},
                   {"id": "tt1:1:2", "season": 1, "episode": 2, "title": "Two"}],
    }))
    .unwrap();
    rt.update(move |s, _| {
        s.open_detail(DetailTarget::from_meta(&meta));
        let d = s.nav.details.last_mut().unwrap();
        d.season = Some(1);
        d.info = crate::app::detail::Info::Ready(Box::new(meta));
        d.cast = Some(cast);
    });
    settle(&mut rt);
    rt
}

fn person(name: &str, portrait: bool) -> Person {
    Person {
        name: name.into(),
        role: Some("Someone".into()),
        portrait: portrait.then(|| "http://127.0.0.1:1/none.jpg".into()),
    }
}

fn labels(rt: &Runtime<App>) -> Vec<String> {
    rt.elements()
        .iter()
        .filter_map(|e| e.label.clone())
        .collect()
}

#[test]
fn the_cast_is_one_tab_stop_after_the_episodes_and_searches() {
    let people = ["Ann", "Bob", "Cy"].map(|name| person(name, name == "Ann"));
    let mut rt = series_with(Load::Ready(people.into()));
    let focused = |rt: &Runtime<App>| {
        let elements = rt.elements();
        let at = elements.iter().find(|e| e.focused);
        at.map(|e| e.path.clone()).unwrap_or_default()
    };
    let mut order = Vec::new();
    for _ in 0..40 {
        key(&mut rt, Key::Tab);
        order.push(focused(&rt));
        if order.last().unwrap().contains("cast") {
            break;
        }
    }
    let episode = order.iter().position(|p| p.contains("ep-tt1:1:2"));
    assert!(episode.is_some_and(|at| at < order.len() - 1), "{order:?}");
    assert!(order.last().unwrap().ends_with("Ann"), "{order:?}");
    // Arrows go along the cast and stop at its ends.
    key(&mut rt, Key::Left);
    assert!(focused(&rt).ends_with("Ann"));
    for _ in 0..3 {
        key(&mut rt, Key::Right);
    }
    assert!(focused(&rt).ends_with("Cy"));
    key(&mut rt, Key::Tab);
    assert!(!focused(&rt).contains("cast"));
    rt.key(KeyEvent {
        key: Key::Tab,
        mods: Mods {
            shift: true,
            ..Mods::default()
        },
    });
    settle(&mut rt);
    key(&mut rt, Key::Enter);
    assert_eq!(rt.state.nav.page, Page::Search);
    assert!(rt.state.nav.details.is_empty());
    assert!(["Ann", "Bob", "Cy"].contains(&rt.state.search.query()));
    // Back is the title they were pressed on.
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.nav.page, Page::Home);
    assert_eq!(rt.state.nav.details[0].target.name, "Show");
}

#[test]
fn without_portraits_the_cast_is_a_line_of_names() {
    let line = |cast| {
        let rt = series_with(cast);
        let strip = labels(&rt).iter().any(|l| l == "Cast");
        let texts: Vec<_> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        (strip, texts)
    };
    for (cast, shown) in [
        (Load::Ready(vec![person("Ann", false)]), "Ann (Someone)"),
        (Load::Ready(Vec::new()), "Named Only"),
        (Load::Failed("offline".into()), "Named Only"),
    ] {
        let (strip, texts) = line(cast);
        assert!(!strip);
        assert!(texts.iter().any(|t| t == shown), "{texts:?}");
    }
}

#[test]
fn continue_watching_uses_independent_movie_and_show_preferences() {
    fn target(kind: &str, id: &str) -> DetailTarget {
        DetailTarget {
            kind: kind.into(),
            id: id.into(),
            name: id.into(),
            poster: None,
        }
    }

    let mut movie_rt = runtime();
    movie_rt.update(|s, _| {
        s.core.watch.record(
            &play::play_item(&target("movie", "movie"), None),
            10.0,
            100.0,
        );
        s.core.settings.quick_play_movies = true;
        s.core.settings.quick_play_shows = false;
    });
    settle(&mut movie_rt);
    press(&mut movie_rt, "home-continue/scroll/#0/0/poster");
    assert!(movie_rt.state.nav.details.is_empty());
    assert!(movie_rt.state.is_starting("movie"));

    let mut show_rt = runtime();
    show_rt.update(|s, _| {
        let show = target("series", "show");
        let video = rlex_core::addons::Video {
            id: "show:1:1".into(),
            title: None,
            name: None,
            season: Some(1),
            episode: Some(1),
            number: None,
            released: None,
            thumbnail: None,
            overview: None,
            description: None,
            rating: None,
        };
        s.core
            .watch
            .record(&play::play_item(&show, Some(&video)), 10.0, 100.0);
        s.core.settings.quick_play_movies = true;
        s.core.settings.quick_play_shows = false;
    });
    settle(&mut show_rt);
    press(&mut show_rt, "home-continue/scroll/#0/0/poster");
    assert_eq!(
        show_rt
            .state
            .nav
            .details
            .last()
            .map(|d| d.target.id.as_str()),
        Some("show")
    );
}

#[test]
fn async_show_metadata_reveals_resumed_episode_in_selected_season() {
    let mut rt = runtime();
    let meta: Meta = serde_json::from_value(serde_json::json!({
        "id": "show", "type": "series", "name": "Long show",
        "videos": (1..=18)
            .map(|episode| serde_json::json!({
                "id": format!("show:2:{episode}"), "season": 2, "episode": episode
            }))
            .chain((1..=18).map(|episode| serde_json::json!({
                "id": format!("show:1:{episode}"), "season": 1, "episode": episode
            })))
            .collect::<Vec<_>>()
    }))
    .unwrap();
    rt.update(|s, tx| {
        let target = DetailTarget {
            kind: "series".into(),
            id: "show".into(),
            name: "Long show".into(),
            poster: None,
        };
        s.open_detail(target);
        let id = s.nav.details[0].id;
        let item = play::play_item(&s.nav.details[0].target, Some(&meta.videos[0]));
        s.core.watch.record(&item, 10.0, 100.0);
        s.meta_loaded(id, meta, tx);
    });
    settle(&mut rt);
    let elements = rt.elements();
    let rect = |key: String| {
        elements
            .iter()
            .find(|element| element.key.as_deref() == Some(key.as_str()))
            .unwrap_or_else(|| panic!("{key} is built"))
            .rect
    };
    let sheet = rect(format!("detail-{}", rt.state.nav.details[0].id));
    let episode = rect("ep-show:2:1".into());
    assert!(episode[1] >= sheet[1] && episode[1] + episode[3] <= sheet[1] + sheet[3]);
    assert_eq!(rt.state.nav.details[0].season, Some(2));
}

#[test]
fn every_page_builds_with_nothing_loaded() {
    let mut rt = runtime();
    for page in [Page::Library, Page::Settings, Page::Search, Page::Home] {
        rt.update(move |s, tx| s.act(Action::Go(page), tx));
        settle(&mut rt);
        assert!(rt.find(page.key()).is_some(), "{page:?} shows");
    }
}

pub(crate) fn playing() -> Runtime<App> {
    let mut rt = runtime();
    rt.update(|s, tx| {
        s.open_detail(local("One"));
        let player = Player::silent(Status {
            position: 100.0,
            duration: 600.0,
            volume: 50.0,
            tracks: [(TrackKind::Audio, 1, true), (TrackKind::Sub, 1, false)]
                .map(|(kind, id, selected)| Track {
                    id,
                    kind,
                    title: None,
                    lang: Some("eng".into()),
                    selected,
                    forced: false,
                })
                .into(),
            ..Status::default()
        });
        s.show_player(player, play::play_item(&local("One"), None), tx);
    });
    settle(&mut rt);
    assert_eq!(sent(&rt), ["set sub-pos 85"]);
    rt
}

pub(crate) fn sent(rt: &Runtime<App>) -> Vec<String> {
    rt.state.player.as_ref().unwrap().player.sent()
}

pub(crate) fn press(rt: &mut Runtime<App>, path: &str) {
    let (x, y) = rt
        .find(path)
        .unwrap_or_else(|| panic!("{path} is on screen"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

#[test]
fn keys_drive_the_player_and_not_the_page() {
    let mut rt = playing();
    for (pressed, command) in [
        (Key::Text(" ".into()), "cycle pause"),
        (Key::Right, "seek 10.00 relative+exact"),
        (Key::Left, "seek -10.00 relative+exact"),
        (Key::Up, "set volume 55"),
        (Key::Text("m".into()), "set mute yes"),
    ] {
        key(&mut rt, pressed);
        assert_eq!(sent(&rt), [command]);
    }
    key(&mut rt, Key::Text("d".into()));
    assert!(sent(&rt).is_empty());
    assert_eq!(rt.state.nav.page, Page::Home);
}

#[test]
fn escape_leaves_the_player_where_it_started_and_keeps_your_place() {
    let mut rt = playing();
    key(&mut rt, Key::Text("c".into()));
    assert!(rt.find("tracks").is_some());
    key(&mut rt, Key::Escape);
    assert!(rt.find("tracks").is_none());
    rt.update(|s, tx| {
        let player = s.player.as_ref().unwrap().player.clone();
        player.set_status(|status| status.position = 103.0);
        s.player_changed(tx);
    });
    key(&mut rt, Key::Escape);
    assert!(rt.state.player.is_none());
    assert_eq!(rt.state.nav.details.len(), 1);
    let id = local("One").id;
    assert_eq!(rt.state.core.watch.resume_position(&id), Some(103.0));
}

#[test]
fn the_position_is_saved_every_few_seconds() {
    let mut rt = playing();
    let id = local("One").id;
    for (position, saved) in [(103.0, None), (105.0, Some(105.0)), (108.0, Some(105.0))] {
        rt.update(move |s, tx| {
            let player = s.player.as_ref().unwrap().player.clone();
            player.set_status(|status| status.position = position);
            s.player_changed(tx);
        });
        assert_eq!(rt.state.core.watch.resume_position(&id), saved);
    }
}

#[test]
fn a_video_that_ends_closes_and_one_that_fails_says_why() {
    for (ended, toasts) in [(Ok(()), false), (Err("it's offline.".to_string()), true)] {
        let mut rt = playing();
        rt.update(move |s, tx| {
            let player = s.player.as_ref().unwrap().player.clone();
            player.set_status(|status| {
                status.position = 599.0;
                status.ended = Some(ended);
            });
            s.player_changed(tx);
        });
        settle(&mut rt);
        assert!(rt.state.player.is_none());
        assert_eq!(rt.find("toast-2").is_some(), toasts);
        assert!(rt.state.core.watch.get(&local("One").id).unwrap().watched);
    }
}

#[test]
fn controls_go_when_the_mouse_rests_and_stay_while_paused() {
    let mut rt = playing();
    let rest = |rt: &mut Runtime<App>| {
        for _ in 0..300 {
            rt.frame(1.0 / 60.0);
        }
    };
    assert!(rt.find("player-bottom").is_some());
    rest(&mut rt);
    assert!(rt.find("player-bottom").is_none());
    assert_eq!(sent(&rt), ["set sub-pos 100"]);
    rt.pointer_move(400.0, 300.0);
    settle(&mut rt);
    assert!(rt.find("player-bottom").is_some());
    assert_eq!(sent(&rt), ["set sub-pos 85"]);

    rt.update(|s, tx| {
        let player = s.player.as_ref().unwrap().player.clone();
        player.set_status(|status| status.paused = true);
        s.player_changed(tx);
    });
    rest(&mut rt);
    assert!(rt.find("player-bottom").is_some());
}

#[test]
fn the_mouse_seeks_pauses_and_picks_tracks() {
    let mut rt = playing();
    press(&mut rt, "seek");
    assert_eq!(
        sent(&rt),
        [
            "seek 300.00 absolute+keyframes",
            "seek 300.00 absolute+exact"
        ]
    );
    press(&mut rt, "Mute (M)");
    assert_eq!(sent(&rt), ["set mute yes"]);
    key(&mut rt, Key::Text(" ".into()));
    assert_eq!(sent(&rt), ["cycle pause"]);
    press(&mut rt, "Audio and subtitles (C)");
    press(&mut rt, "track-Sub-Some(1)");
    assert_eq!(sent(&rt), ["set sid 1"]);
}

#[test]
fn keys_pick_a_track() {
    let mut rt = playing();
    key(&mut rt, Key::Text("c".into()));
    for pressed in [
        Key::Down,
        Key::Tab,
        Key::Down,
        Key::Down,
        Key::Up,
        Key::Enter,
    ] {
        key(&mut rt, pressed);
    }
    assert_eq!(sent(&rt), ["set sid no"]);
    key(&mut rt, Key::Down);
    key(&mut rt, Key::Enter);
    assert_eq!(sent(&rt), ["set sid 1"]);
}

#[test]
fn a_refused_seek_keeps_the_place_you_were_at() {
    let mut rt = playing();
    let id = local("One").id;
    press(&mut rt, "seek");
    assert_eq!(rt.state.core.watch.resume_position(&id), None);
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    key(&mut rt, Key::Escape);
    let entry = rt.state.core.watch.get(&id);
    assert!(entry.is_none_or(|e| e.position <= 100.0 && !e.watched));
}

#[test]
fn rewinding_to_the_start_forgets_the_old_place() {
    let mut rt = playing();
    let id = local("One").id;
    for position in [110.0, 0.0] {
        rt.update(move |s, tx| {
            let player = s.player.as_ref().unwrap().player.clone();
            player.set_status(|status| status.position = position);
            s.player_changed(tx);
        });
    }
    key(&mut rt, Key::Escape);
    assert_eq!(rt.state.core.watch.get(&id).unwrap().position, 0.0);
}

#[test]
fn a_long_track_list_scrolls_to_the_highlighted_one() {
    let mut rt = playing();
    rt.update(|s, tx| {
        let player = s.player.as_ref().unwrap().player.clone();
        player.set_status(|status| {
            let sub = status.tracks[1].clone();
            status
                .tracks
                .extend((2..=18).map(|id| Track { id, ..sub.clone() }));
        });
        s.player_changed(tx);
    });
    key(&mut rt, Key::Text("c".into()));
    let inside = |rt: &Runtime<App>, row: &str| {
        let elements = rt.elements();
        let rect = |key: &str| {
            let found = elements.iter().find(|e| e.key.as_deref() == Some(key));
            found.unwrap_or_else(|| panic!("{key} is built")).rect
        };
        let ([_, top, _, height], [_, y, _, h]) = (rect("tracks"), rect(row));
        y >= top && y + h <= top + height
    };
    assert!(!inside(&rt, "track-Sub-Some(18)"));
    for _ in 0..20 {
        key(&mut rt, Key::Down);
    }
    assert!(inside(&rt, "track-Sub-Some(18)"));
    assert!(!inside(&rt, "track-Sub-None"));
    key(&mut rt, Key::Enter);
    assert_eq!(sent(&rt), ["set sid 18"]);
}

fn play_tracks(rt: &mut Runtime<App>, tracks: &[(TrackKind, i64, &str, bool)]) {
    let tracks = tracks.iter().map(|&(kind, id, lang, selected)| Track {
        id,
        kind,
        title: None,
        lang: Some(lang.into()),
        selected,
        forced: false,
    });
    let status = Status {
        duration: 600.0,
        tracks: tracks.collect(),
        ..Status::default()
    };
    rt.update(|s, tx| {
        s.close_player(tx);
        let item = play::play_item(&local("Two"), None);
        s.show_player(Player::silent(status), item, tx);
    });
    settle(rt);
}

#[test]
fn the_next_video_plays_with_the_audio_and_subtitles_chosen_before() {
    use TrackKind::{Audio, Sub};
    let raised = "set sub-pos 85";
    let first = [
        (Audio, 1, "jpn", true),
        (Audio, 2, "eng", false),
        (Sub, 1, "eng", true),
    ];
    let mut rt = runtime();
    play_tracks(&mut rt, &first);
    assert_eq!(sent(&rt), [raised]);
    press(&mut rt, "Audio and subtitles (C)");
    press(&mut rt, "track-Audio-Some(2)");
    press(&mut rt, "track-Sub-None");
    assert_eq!(sent(&rt), ["set aid 2", "set sid no"]);

    // Neither language is here, and there's nothing to turn off.
    play_tracks(&mut rt, &[(Audio, 1, "fre", true)]);
    assert_eq!(sent(&rt), [raised]);

    let reordered = [
        (Audio, 1, "en", false),
        (Audio, 2, "ja", true),
        (Sub, 1, "ja", false),
        (Sub, 2, "en", true),
    ];
    play_tracks(&mut rt, &reordered);
    assert_eq!(sent(&rt), [raised, "set aid 1", "set sid no"]);
    rt.update(|s, tx| s.player_changed(tx));
    assert!(sent(&rt).is_empty());
}

#[test]
fn tracks_that_turn_up_late_are_followed_until_one_is_picked_by_hand() {
    use TrackKind::{Audio, Sub};
    let mut rt = runtime();
    let both = [
        (Audio, 1, "eng", true),
        (Sub, 1, "eng", false),
        (Sub, 2, "fre", false),
    ];
    play_tracks(&mut rt, &both);
    press(&mut rt, "Audio and subtitles (C)");
    press(&mut rt, "track-Sub-Some(2)");

    let add = |rt: &mut Runtime<App>, id: i64| {
        rt.update(move |s, tx| {
            let player = s.player.as_ref().unwrap().player.clone();
            player.set_status(|status| {
                let sub = status.tracks.last().unwrap().clone();
                let lang = Some("fre".into());
                status.tracks.push(Track { id, lang, ..sub });
            });
            s.player_changed(tx);
        });
    };
    play_tracks(&mut rt, &both[..2]);
    sent(&rt);
    add(&mut rt, 2);
    assert_eq!(sent(&rt), ["set sid 2"]);
    press(&mut rt, "Audio and subtitles (C)");
    press(&mut rt, "track-Sub-Some(1)");
    assert_eq!(sent(&rt), ["set sid 1"]);
    add(&mut rt, 3);
    assert!(sent(&rt).is_empty());
}

#[test]
fn top_filters_intersect_and_clear_at_minimum_window_size() {
    let mut rt = runtime();
    rt.set_viewport((960.0, 600.0), 1.0);
    rt.update(|s,_| {
        let titles: Vec<Meta> = serde_json::from_value(serde_json::json!([
            {"type":"movie","name":"Movie","id":"m","genre":["Drama"]},
            {"type":"series","name":"Show","id":"s","genres":["Drama"]},
            {"type":"series","name":"Cartoon","id":"c","genres":["Animation","Action"],"country":"US"},
            {"type":"series","name":"Anime show","id":"a","genres":["Animation","Action"],"country":"Japan"},
            {"type":"movie","name":"Anime film","id":"f","genre":["Anime","Comedy"]}
        ])).unwrap();
        s.home.rows = vec![crate::app::home::Shelf {
            catalog: s.core.home_catalogs().remove(0),
            items: Load::Ready(titles),
        }];
    });
    settle(&mut rt);
    let fits = |rt: &Runtime<App>, panel: &str| {
        let ([x, y, w, h], _) = rt.presented(panel).unwrap();
        assert!(x >= 0.0 && x + w <= 960.0 && y >= 0.0 && y + h <= 600.0);
    };
    press(&mut rt, "filter-category");
    fits(&rt, "category-panel");
    press(&mut rt, "choice-Movies");
    // One press on the other button swaps the panels.
    press(&mut rt, "filter-genre");
    assert!(rt.find("category-panel").is_none());
    fits(&rt, "genre-panel");
    press(&mut rt, "choice-Drama");
    key(&mut rt, Key::Escape);
    assert!(rt.find("genre-panel").is_none());
    let first = "filtered-0/scroll/#0/0/poster";
    let second = "filtered-0/scroll/#0/1/poster";
    let choose = |rt: &mut Runtime<App>, choice: &str| {
        let category = [
            "choice-All",
            "choice-Movies",
            "choice-TV Shows",
            "choice-Anime",
        ];
        press(
            rt,
            if category.contains(&choice) {
                "filter-category"
            } else {
                "filter-genre"
            },
        );
        press(rt, choice);
        key(rt, Key::Escape);
    };
    let opens = |rt: &mut Runtime<App>, id: &str| {
        assert!(rt.find(second).is_none());
        press(rt, first);
        assert_eq!(rt.state.nav.details[0].target.id, id);
        key(rt, Key::Escape);
    };
    assert_eq!(rt.state.home.filters.title(), "Drama movies");
    opens(&mut rt, "m");
    choose(&mut rt, "choice-TV Shows");
    assert!(rt.find(second).is_some());
    choose(&mut rt, "choice-Action");
    assert!(rt.find("filtered-0/scroll/#0/3/poster").is_some());
    assert!(rt.find("filtered-0/scroll/#0/4/poster").is_none());
    choose(&mut rt, "choice-Action");
    choose(&mut rt, "choice-Movies");
    opens(&mut rt, "s");
    choose(&mut rt, "choice-TV Shows");
    assert_eq!(rt.state.home.filters.title(), "Drama");
    choose(&mut rt, "choice-Anime");
    assert!(rt.find("filtered-0").is_none());
    choose(&mut rt, "choice-Action");
    opens(&mut rt, "a");
    choose(&mut rt, "choice-All genres");
    assert!(rt.find(second).is_some());
    choose(&mut rt, "choice-All");
    assert!(rt.find("billboard").is_some());
    // Only Home is filtered, and leaving it closes the panel.
    press(&mut rt, "filter-genre");
    rt.update(|s, tx| s.act(Action::Go(Page::Library), tx));
    settle(&mut rt);
    assert!(rt.find("filters").is_none() && rt.find("genre-panel").is_none());
}

#[test]
fn downloads_shortcut_reveals_settings_transfers() {
    let mut rt = runtime();
    rt.set_viewport((960.0, 600.0), 1.0);
    key(&mut rt, Key::Command('3'));
    assert_eq!(rt.state.nav.page, Page::Settings);
    let ([_, y, _, h], _) = rt.presented("downloads").unwrap();
    assert!(
        y >= crate::app::topbar::BAR_H && y + h <= 601.0,
        "transfers at {y} with height {h}"
    );
    key(&mut rt, Key::Command('2'));
    assert_eq!(rt.state.nav.page, Page::Library);
    key(&mut rt, Key::Command(','));
    assert_eq!(rt.state.nav.page, Page::Settings);
}

/// The backend is another crate, built without `cfg(test)`, so nothing there
/// knows it's under test unless the test backend says so.
#[test]
fn the_test_backend_never_saves() {
    let _rt = runtime();
    let name = "test-probe.json";
    rlex_core::store::save(name, &1).unwrap();
    let path = rlex_core::store::data_dir().join(name);
    let written = path.exists();
    if written {
        std::fs::remove_file(&path).unwrap();
    }
    assert!(!written, "the test backend wrote {}", path.display());
}
