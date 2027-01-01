//! The Settings tabs, driven headlessly.

use rune::{Key, KeyEvent, Mods, Runtime};

use super::SettingsTab;
use crate::app::{Action, App, Page};
use crate::tests::{key, press, runtime, runtime_in, settle};
use rlex_core::playback::{MinResolution, PictureQuality};
use rlex_core::services::PreferencesService;
use rlex_core::store::Store;
use rlex_core::tracks::language_choices;

fn command(rt: &mut Runtime<App>, key: char) {
    rt.key(KeyEvent {
        key: Key::Command(key),
        mods: Mods::default(),
    });
    settle(rt);
}

fn open_settings(rt: &mut Runtime<App>) {
    rt.update(|s, tx| s.act(Action::Go(Page::Settings), tx));
    settle(rt);
}

fn rect(rt: &Runtime<App>, key: &str) -> [f32; 4] {
    rt.presented(key)
        .unwrap_or_else(|| panic!("{key} is on screen"))
        .0
}

#[test]
fn every_tab_shows_its_own_pane_beside_a_rail_or_under_a_strip() {
    // Something only that tab's pane has.
    let panes = [
        (SettingsTab::Library, "Add folder"),
        (SettingsTab::Playback, "Movies/switch"),
        (SettingsTab::Sources, "Add"),
        (SettingsTab::Computers, "Share this library/switch"),
        (SettingsTab::Downloads, "downloads"),
        (SettingsTab::Ratings, "Test"),
    ];
    for (width, wide) in [(1280.0, true), (800.0, true), (700.0, false)] {
        let mut rt = runtime();
        rt.set_viewport((width, 800.0), 1.0);
        open_settings(&mut rt);
        assert_eq!(rt.find("settings-rail").is_some(), wide, "{width}");
        assert_eq!(rt.find("settings-strip").is_some(), !wide, "{width}");
        for (tab, _) in panes {
            press(&mut rt, &tab.key());
            assert_eq!(rt.state.settings.tab, tab);
            for (other, only) in panes {
                assert_eq!(rt.find(only).is_some(), other == tab, "{only} on {tab:?}");
            }
            let pane = rect(&rt, "settings-pane");
            assert!(pane[0] >= 0.0 && pane[0] + pane[2] <= width, "{pane:?}");
            for item in SettingsTab::ALL {
                let [x, y, w, h] = rect(&rt, &item.key());
                assert!(x >= 0.0 && x + w <= width, "{item:?} fits {width}");
                if wide {
                    assert!(x + w <= pane[0], "{item:?} is left of the pane");
                } else {
                    assert!(y + h <= pane[1], "{item:?} is above the pane");
                }
            }
        }
    }
}

#[test]
fn shortcuts_and_add_a_source_open_their_tabs_from_the_top() {
    let mut rt = runtime();
    rt.set_viewport((960.0, 360.0), 1.0);
    open_settings(&mut rt);
    assert_eq!(rt.state.settings.tab, SettingsTab::Library);
    let top = rect(&rt, "settings")[1];
    let scroll_down = |rt: &mut Runtime<App>| {
        rt.update(|_, tx| tx.scroll_to_instant(Page::Settings.key(), 0.0, 80.0));
        settle(rt);
        assert!(rect(rt, "settings")[1] < top);
    };

    // Another tab starts at its top.
    press(&mut rt, &SettingsTab::Ratings.key());
    scroll_down(&mut rt);
    press(&mut rt, &SettingsTab::Downloads.key());
    assert_eq!(rect(&rt, "settings")[1], top);

    // Ctrl+comma comes back to the tab and place left.
    scroll_down(&mut rt);
    command(&mut rt, '2');
    command(&mut rt, ',');
    assert_eq!(rt.state.settings.tab, SettingsTab::Downloads);
    assert!(rect(&rt, "settings")[1] < top);

    command(&mut rt, '2');
    rt.update(|s, tx| s.act(Action::AddSource, tx));
    settle(&mut rt);
    assert_eq!(rt.state.nav.page, Page::Settings);
    assert_eq!(rt.state.settings.tab, SettingsTab::Sources);
    assert_eq!(rect(&rt, "settings")[1], top);

    command(&mut rt, '2');
    command(&mut rt, '3');
    assert_eq!(rt.state.nav.page, Page::Settings);
    assert_eq!(rt.state.settings.tab, SettingsTab::Downloads);
    assert_eq!(rect(&rt, "settings")[1], top);
}

#[test]
fn quick_play_switches_toggle_and_are_saved() {
    let store = Store::temporary();
    let saved = |key: &str| {
        let file = store.root().join("settings.json");
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        json[key].as_bool().unwrap()
    };
    let mut rt = runtime_in(store.clone());
    open_settings(&mut rt);
    press(&mut rt, &SettingsTab::Playback.key());
    for (row, key) in [
        ("Movies", "quick_play_movies"),
        ("TV shows", "quick_play_shows"),
    ] {
        let kind = if row == "Movies" { "movie" } else { "series" };
        let before = rt.state.quick_play_enabled(kind);
        for now in [!before, before] {
            press(&mut rt, &format!("{row}/switch"));
            assert_eq!(rt.state.quick_play_enabled(kind), now);
            assert_eq!(saved(key), now);
        }
    }
}

const CHOICES: [&str; 3] = ["Minimum resolution", "Picture quality", "Default language"];

fn playback_tab(store: Store, width: f32) -> Runtime<App> {
    let mut rt = runtime_in(store);
    rt.set_viewport((width, 800.0), 1.0);
    open_settings(&mut rt);
    press(&mut rt, &SettingsTab::Playback.key());
    rt
}

fn open_list(rt: &mut Runtime<App>, title: &str) {
    press(rt, &format!("{title}-trigger"));
    assert!(list_open(rt, title), "{title}");
}

fn list_open(rt: &Runtime<App>, title: &str) -> bool {
    rt.find(&format!("{title}-content")).is_some()
}

fn choose(rt: &mut Runtime<App>, title: &str, name: &str) {
    open_list(rt, title);
    press(rt, &format!("{title}-option-{name}"));
    assert!(!list_open(rt, title), "choosing closes {title}");
}

/// What the closed control of `title` reads.
fn shown(rt: &Runtime<App>, title: &str) -> String {
    let inside = format!("{title}-trigger/");
    let texts: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.path.contains(&inside))
        .filter_map(|e| e.text)
        .collect();
    texts.concat()
}

#[test]
fn playback_choices_are_saved_as_they_are_made_and_come_back() {
    for width in [1280.0, 700.0] {
        let store = Store::temporary();
        let saved = || PreferencesService::load(&store).settings().clone();
        let mut rt = playback_tab(store.clone(), width);
        assert_eq!(
            CHOICES.map(|c| shown(&rt, c)),
            ["Any", "Any", "Default"],
            "{width}"
        );

        for resolution in MinResolution::ALL.into_iter().rev() {
            choose(&mut rt, "Minimum resolution", resolution.label());
            assert_eq!(saved().min_resolution, resolution);
            assert_eq!(saved().picture_quality, PictureQuality::Any);
        }
        choose(&mut rt, "Minimum resolution", "1080p");
        for quality in PictureQuality::ALL.into_iter().rev() {
            choose(&mut rt, "Picture quality", quality.label());
            assert_eq!(saved().picture_quality, quality);
            assert_eq!(saved().min_resolution, MinResolution::P1080);
        }
        choose(&mut rt, "Picture quality", "High");
        choose(&mut rt, "Default language", "Arabic");
        assert_eq!(saved().default_language.as_deref(), Some("ar"));

        // Typing finds a language further down, and doesn't start a search.
        open_list(&mut rt, "Default language");
        key(&mut rt, Key::Text("f".into()));
        key(&mut rt, Key::Text("r".into()));
        key(&mut rt, Key::Enter);
        assert_eq!(rt.state.nav.page, Page::Settings);
        assert_eq!(saved().default_language.as_deref(), Some("fr"));

        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(store.root().join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(json["min_resolution"], "1080p");
        assert_eq!(json["picture_quality"], "high");
        assert_eq!(json["default_language"], "fr");

        let mut rt = playback_tab(store.clone(), width);
        assert_eq!(
            CHOICES.map(|c| shown(&rt, c)),
            ["1080p", "High", "French"],
            "{width}"
        );
        open_list(&mut rt, "Default language");
        key(&mut rt, Key::Home);
        key(&mut rt, Key::Enter);
        assert_eq!(saved().default_language, None);
        assert_eq!(shown(&rt, "Default language"), "Default");
    }
}

#[test]
fn a_choice_that_cant_be_saved_says_why() {
    let store = Store::temporary();
    std::fs::create_dir(store.root().join("settings.json")).unwrap();
    let mut rt = playback_tab(store, 1280.0);
    let said = |rt: &Runtime<App>| {
        let mut texts = rt.elements().into_iter().filter_map(|e| e.text);
        texts.any(|text| text.contains("settings.json"))
    };
    assert!(!said(&rt));
    choose(&mut rt, "Picture quality", "Best");
    assert!(said(&rt));
}

#[test]
fn an_open_list_closes_on_escape_a_press_outside_and_leaving() {
    let mut rt = playback_tab(Store::temporary(), 1280.0);
    for title in CHOICES {
        open_list(&mut rt, title);
        key(&mut rt, Key::Escape);
        assert!(!list_open(&rt, title), "{title} on Escape");

        open_list(&mut rt, title);
        rt.pointer_down(20.0, 780.0);
        rt.pointer_up(20.0, 780.0);
        settle(&mut rt);
        assert!(!list_open(&rt, title), "{title} on a press outside");
        assert_eq!(rt.state.settings.tab, SettingsTab::Playback);

        open_list(&mut rt, title);
        command(&mut rt, '3');
        assert!(!list_open(&rt, title), "{title} on another tab");
        press(&mut rt, &SettingsTab::Playback.key());
        assert!(!list_open(&rt, title), "{title} back on its tab");

        open_list(&mut rt, title);
        command(&mut rt, '2');
        assert_eq!(rt.state.nav.page, Page::Library);
        command(&mut rt, ',');
        assert!(!list_open(&rt, title), "{title} back on its page");
    }
    let saved = rt.state.prefs.settings();
    assert!(saved.playback_quality().is_default() && saved.default_language.is_none());
}

#[test]
fn playback_choices_and_their_lists_fit_the_window() {
    let longest = language_choices()
        .into_iter()
        .max_by_key(|(_, name)| name.len())
        .unwrap();
    let last = *language_choices().last().unwrap();
    for (width, height) in [(1280.0, 800.0), (700.0, 800.0), (960.0, 600.0)] {
        for (code, name) in [longest, last] {
            let mut rt = playback_tab(Store::temporary(), width);
            rt.set_viewport((width, height), 1.0);
            rt.update(|s, _| s.prefs.set_default_language(Some(code)).unwrap());
            settle(&mut rt);

            let pane = rect(&rt, "settings-pane");
            let mut above = pane[1];
            for title in CHOICES {
                let [x, y, w, h] = rect(&rt, title);
                let control = rect(&rt, &format!("{title}-trigger"));
                assert!(y >= above && x >= pane[0] && x + w <= pane[0] + pane[2]);
                assert!(control[0] >= x + w / 2.0 && control[0] + control[2] <= x + w);
                assert!(control[1] >= y && control[1] + control[3] <= y + h);
                above = y + h;
            }

            for title in CHOICES {
                open_list(&mut rt, title);
                let [x, y, w, h] = rect(&rt, &format!("{title}-content"));
                assert!(x >= 0.0 && x + w <= width, "{title} at {width}");
                assert!(y >= 0.0 && y + h <= height, "{title} at {width}x{height}");
                assert!(h <= 320.0, "{title} scrolls instead of growing");
                if title == "Default language" {
                    let [_, top, _, tall] = rect(&rt, &format!("{title}-option-{name}"));
                    assert!(top >= y && top + tall <= y + h, "{name} is in view");
                }
                key(&mut rt, Key::Escape);
            }
        }
    }
}

#[test]
fn every_playback_choice_has_one_name_to_press() {
    let mut rt = playback_tab(Store::temporary(), 1280.0);
    let named = |rt: &Runtime<App>, role: &str| -> Vec<String> {
        rt.elements()
            .into_iter()
            .filter(|e| !e.exiting && e.role == role)
            .filter_map(|e| e.accessible_name)
            .collect()
    };
    assert_eq!(named(&rt, "combobox"), CHOICES);
    assert!(named(&rt, "option").is_empty());

    let languages: Vec<_> = std::iter::once("Default")
        .chain(language_choices().into_iter().map(|(_, name)| name))
        .collect();
    let lists = [
        MinResolution::ALL.map(MinResolution::label).to_vec(),
        PictureQuality::ALL.map(PictureQuality::label).to_vec(),
        languages,
    ];
    for (title, list) in CHOICES.into_iter().zip(lists) {
        open_list(&mut rt, title);
        assert_eq!(named(&rt, "listbox"), [title]);
        assert_eq!(named(&rt, "option"), list);
        key(&mut rt, Key::Escape);
    }
}
