//! The Settings tabs, driven headlessly.

use rune::{Key, KeyEvent, Mods, Runtime};

use super::SettingsTab;
use crate::app::{Action, App, Page};
use crate::tests::{press, runtime, settle};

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

/// Saving goes to the data folder, so this runs itself again with a throwaway
/// one. Only Linux lets the environment move it.
#[test]
#[cfg(target_os = "linux")]
fn quick_play_switches_toggle_and_are_saved() {
    const CHILD: &str = "RLEX_TEST_THROWAWAY_DATA";
    let Some(data) = std::env::var_os(CHILD) else {
        let data = std::env::temp_dir().join(format!("rlex-settings-{}", std::process::id()));
        let (_, module) = module_path!().split_once("::").unwrap();
        let test = format!("{module}::quick_play_switches_toggle_and_are_saved");
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test.as_str()])
            .env("XDG_DATA_HOME", &data)
            .env(CHILD, &data)
            .output()
            .unwrap();
        // Nothing there when the child failed before saving: its output says why.
        std::fs::remove_dir_all(&data).ok();
        let out = String::from_utf8_lossy(&run.stdout);
        assert!(run.status.success() && out.contains("1 passed"), "{out}");
        return;
    };
    let saved = |key: &str| {
        let file = std::path::Path::new(&data).join("rlex/settings.json");
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        json[key].as_bool().unwrap()
    };
    let mut rt = runtime();
    // The test backend saves nothing; this run's data folder is its own.
    rlex_core::store::set_writable();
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
