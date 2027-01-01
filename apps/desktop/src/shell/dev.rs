//! Named scenes, so every page can be rendered and checked headlessly:
//!
//! ```sh
//! cargo run -- --snap home.png --scene home --at 1
//! cargo run -- --tree detail.json --scene series --at 1
//! cargo run -- --list-scenes
//! ```
//!
//! A headless run reads the real library and history but never saves them,
//! and waits in `poll` for network answers, so what it shows is what a
//! window would a moment after launch.

use crate::app::settings::SettingsTab;
use crate::app::{App, DetailTarget, Page, play};

/// A scene: its name, and what it does to the state a launch starts with.
type Scene = (&'static str, fn(&mut App));

pub const SCENES: &[Scene] = &[
    ("home", |_| {}),
    ("library", |s| s.nav.page = Page::Library),
    ("downloads", |s| {
        s.nav.page = Page::Settings;
        s.settings.tab = SettingsTab::Downloads;
    }),
    ("settings", |s| s.nav.page = Page::Settings),
    ("search", |s| {
        let rows =
            rlex_core::runtime::get().block_on(s.catalog.search(s.prefs.sources(), "star wars"));
        s.nav.page = Page::Search;
        s.search.show("star wars", rows);
    }),
    ("movie", |s| {
        s.open_detail(target("movie", "tt1375666", "Inception"))
    }),
    ("series", |s| {
        s.open_detail(target("series", "tt0903747", "Breaking Bad"));
        if let Some(d) = s.nav.details.last_mut() {
            d.preselect = Some("tt0903747:1:2".into());
        }
    }),
    ("stacked", |s| {
        s.open_detail(target("movie", "tt1375666", "Inception"));
        s.open_detail(target("movie", "tt0816692", "Interstellar"));
    }),
    ("remove", |s| {
        s.nav.page = Page::Settings;
        s.settings.tab = SettingsTab::Downloads;
        s.downloads.confirm = Some((0, "Big Buck Bunny".into()));
    }),
    ("player", |s| {
        let item = play::play_item(&target("movie", "local:clip", "Test clip"), None);
        s.launch("assets/test/clip.mkv".into(), item);
    }),
    ("toasts", |s| {
        s.toast_success("Added Example Source");
        s.toast_error("Couldn't play: No source has a stream for this yet.");
    }),
];

fn target(kind: &str, id: &str, name: &str) -> DetailTarget {
    DetailTarget {
        kind: kind.into(),
        id: id.into(),
        name: name.into(),
        poster: None,
    }
}
