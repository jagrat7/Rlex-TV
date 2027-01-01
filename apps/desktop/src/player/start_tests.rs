//! One video starting at a time, and none of them in the way of the next.

use std::sync::Arc;
use std::time::{Duration, Instant};

use rune::{Env, Runtime};

use crate::app::{App, Bg, DetailTarget, Page, play, settings::SettingsTab, view};
use crate::tests::{press, settle};
use rlex_core::library::LocalFile;
use rlex_core::services::FoundStream;
use rlex_core::watch::PlayItem;

/// A P2P engine that never answers, and results held until [`land`].
fn stalled() -> Runtime<App> {
    let mut app = App::with(rlex_core::store::Store::temporary().read_only(), Bg::held());
    app.p2p.stall_engine();
    let mut rt = Runtime::new(app, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn target(id: &str) -> DetailTarget {
    DetailTarget {
        kind: "movie".into(),
        id: id.into(),
        name: id.into(),
        poster: None,
    }
}

fn item(id: &str) -> PlayItem {
    play::play_item(&target(id), None)
}

fn p2p(hash: &str) -> FoundStream {
    FoundStream {
        source: "Source".into(),
        stream: serde_json::from_value(serde_json::json!({"infoHash": hash})).unwrap(),
    }
}

/// A file that's gone, so what comes of playing it is an error that names it
/// rather than a player, which would need libmpv.
fn gone(name: &str) -> LocalFile {
    serde_json::from_value(serde_json::json!({
        "path": format!("/nowhere/{name}.mkv"), "size": 1, "modified": 0, "parsed": {}, "matched": null
    }))
    .unwrap()
}

/// Hands results back until `done`.
fn land(rt: &mut Runtime<App>, what: &str, done: impl Fn(&Runtime<App>) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(rt) {
        assert!(Instant::now() < deadline, "waiting for {what}");
        for update in rt.state.bg.take_updates() {
            rt.update(update);
        }
        settle(rt);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn press_label(rt: &mut Runtime<App>, label: &str) {
    let elements = rt.elements();
    let mut named = elements
        .iter()
        .filter(|e| e.label.as_deref() == Some(label));
    let [x, y, w, h] = named.next().expect(label).rect;
    let (x, y) = (x + w / 2.0, y + h / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn says(rt: &Runtime<App>, words: &str) -> bool {
    let elements = rt.elements();
    let mut texts = elements.iter().filter_map(|e| e.text.as_deref());
    texts.any(|text| text.contains(words))
}

// Regression: v0.0.16, where a P2P stream without peers stopped everything else
// from playing until Rlex was restarted.
#[test]
fn a_hung_p2p_start_gives_way_to_a_local_file() {
    let mut rt = stalled();
    rt.update(|s, _| s.play_stream(p2p(&"ab".repeat(20)), item("Stuck")));
    settle(&mut rt);
    assert!(says(&rt, "Finding peers for “Stuck”"));

    rt.update(|s, _| s.play_file(gone("local"), item("Local")));
    settle(&mut rt);
    assert!(!says(&rt, "Finding peers"));
    land(&mut rt, "the file to be tried", |rt| {
        says(rt, "/nowhere/local.mkv")
    });
    assert!(rt.state.starting.is_none());
}

#[test]
fn a_hung_p2p_start_gives_way_to_another_stream() {
    let mut rt = stalled();
    let (first, second) = (p2p(&"ab".repeat(20)), p2p(&"cd".repeat(20)));
    let keys = [first.stream.dedupe_key(), second.stream.dedupe_key()];
    rt.update(move |s, _| {
        s.play_stream(first, item("One"));
        s.play_stream(second, item("Two"));
    });
    settle(&mut rt);
    assert_eq!(keys.map(|key| rt.state.is_starting(&key)), [false, true]);
    assert!(says(&rt, "Finding peers for “Two”"));
}

#[test]
fn cancel_ends_a_start_from_a_page_a_sheet_and_downloads() {
    let places: [fn(&mut App); 3] = [
        |_| {},
        |s| s.open_detail(target("Sheet")),
        |s| {
            s.nav.page = Page::Settings;
            s.settings.tab = SettingsTab::Downloads;
        },
    ];
    for place in places {
        let mut rt = stalled();
        rt.update(move |s, _| {
            place(s);
            s.play_stream(p2p(&"ab".repeat(20)), item("Stuck"));
        });
        settle(&mut rt);
        assert!(says(&rt, "Finding peers for “Stuck”"));
        assert!(!says(&rt, "Nothing downloading"));
        press(&mut rt, "cancel-start");
        assert!(rt.state.starting.is_none());
        assert!(!says(&rt, "Finding peers"));
        let sheets = rt.state.nav.details.len();
        rt.update(|s, _| s.toast_info("A note"));
        settle(&mut rt);
        press_label(&mut rt, "Dismiss");
        assert!(!says(&rt, "A note"));
        assert_eq!(rt.state.nav.details.len(), sheets);
        if sheets > 0 {
            press_label(&mut rt, "Close");
            assert!(
                rt.state.nav.details.is_empty(),
                "the sheet is still in reach"
            );
        }
    }
}

#[test]
fn work_is_stopped_and_a_late_result_is_dropped_unseen() {
    let mut rt = stalled();
    let held = Arc::new(());
    let work = held.clone();
    rt.update(move |s, _| {
        assert!(s.begin_start("one"));
        s.run_start(
            async move {
                std::future::pending::<()>().await;
                drop(work);
            },
            |_, (), _| unreachable!(),
        );
    });
    assert_eq!(Arc::strong_count(&held), 2);
    rt.update(|s, _| s.cancel_start());
    land(&mut rt, "the work to stop", |_| {
        Arc::strong_count(&held) == 1
    });

    // One that finishes just before it's superseded, as a player would open.
    let opened = held.clone();
    rt.update(move |s, _| {
        assert!(s.begin_start("two"));
        s.run_start(async move { opened }, |s, _, _| {
            s.toast_error("too late");
        });
    });
    rt.state.bg.settle(Duration::from_secs(20));
    rt.update(|s, _| {
        assert!(s.begin_start("three"));
        s.run_start(async {}, |s, (), _| s.toast_info("in time"));
    });
    land(&mut rt, "the newer one", |rt| says(rt, "in time"));
    assert!(!says(&rt, "too late"));
    assert_eq!(Arc::strong_count(&held), 1);
}

#[test]
fn pressing_what_is_starting_again_lets_it_go_on() {
    let mut rt = stalled();
    rt.update(|s, _| {
        assert!(s.begin_start("one"));
        s.run_start(async {}, |s, (), _| s.toast_info("started"));
        assert!(!s.begin_start("one"));
    });
    land(&mut rt, "the first press", |rt| says(rt, "started"));
}

#[test]
fn a_start_that_never_plays_leaves_the_history_alone() {
    let mut rt = stalled();
    rt.update(|s, _| {
        s.history.record(&item("Seen"), 100., 100.);
        s.play_file(gone("seen"), item("Seen"));
    });
    land(&mut rt, "it to fail", |rt| rt.state.starting.is_none());
    assert!(rt.state.history.watch().get("Seen").unwrap().watched);
}
