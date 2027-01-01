//! Home's catalog shelves: two lines each, one when there's too little to
//! fill them, the catalogs in an order that's new every launch and then
//! stays put.

use std::collections::BTreeSet;

use rune::Runtime;

use super::*;
use crate::tests::{key, press, runtime, settle};

/// `count` films; the first four are comedies.
fn films(count: usize) -> Vec<Meta> {
    let film = |i| {
        serde_json::json!({
            "id": format!("tt{i}"), "type": "movie", "name": format!("Film {i}"),
            "genres": [if i < 4 { "Comedy" } else { "Drama" }],
            "background": "http://127.0.0.1:1/none.jpg",
        })
    };
    serde_json::from_value((0..count).map(film).collect()).unwrap()
}

/// Home with `count` films in every catalog.
fn home(count: usize, seed: Option<u64>) -> Runtime<App> {
    let mut rt = runtime();
    rt.update(move |s, _| {
        s.home.seed = seed;
        s.sync_home();
        for row in &mut s.home.rows {
            row.items = Load::Ready(films(count));
        }
    });
    settle(&mut rt);
    rt
}

/// Where the posters of catalog `row` are, by title, in the page's order.
fn posters(rt: &Runtime<App>, row: usize) -> Vec<(String, [f32; 4])> {
    let strips = [format!("home-{row}"), format!("filtered-{row}")];
    rt.elements()
        .into_iter()
        .filter(|e| strips.iter().any(|strip| e.path.contains(strip.as_str())))
        .filter_map(|e| Some((e.label?, e.rect)))
        .filter(|(label, _)| label.starts_with("Film "))
        .collect()
}

fn names(rt: &Runtime<App>, row: usize) -> Vec<String> {
    posters(rt, row).into_iter().map(|(name, _)| name).collect()
}

/// How many lines the posters of the first catalog are in.
fn lines(rt: &Runtime<App>) -> usize {
    let tops: BTreeSet<_> = posters(rt, 0)
        .iter()
        .map(|(_, rect)| rect[1].round() as i32)
        .collect();
    tops.len()
}

/// The catalogs' headings from the top down.
fn headings(rt: &Runtime<App>) -> Vec<String> {
    let titles = ["Popular", "Top rated"];
    rt.elements()
        .into_iter()
        .filter_map(|e| e.text)
        .filter(|text| titles.iter().any(|t| text.starts_with(t)))
        .collect()
}

fn choose(rt: &mut Runtime<App>, choice: &str) {
    press(rt, "filters");
    press(rt, choice);
    key(rt, rune::Key::Escape);
}

#[test]
fn a_full_catalog_has_two_lines_that_scroll_together() {
    let mut rt = home(200, None);
    let before = posters(&rt, 0);
    let (top, below) = (before[0].1, before[1].1);
    assert_eq!(lines(&rt), 2);
    assert_eq!(top[0], below[0], "the lines are in columns");
    assert!(below[1] >= top[1] + top[3], "{top:?} {below:?}");
    assert!(before.len() < 200, "only the cards within reach are built");

    press(&mut rt, "home-0/next");
    for _ in 0..4 {
        settle(&mut rt);
    }
    let after = posters(&rt, 0);
    assert!(after[0].1[0] < top[0] - 500.0, "a press pages it");
    assert_eq!(after[0].1[0], after[1].1[0], "both lines move");
}

#[test]
fn a_list_too_short_for_two_lines_has_one() {
    for (count, expected) in [(1, 1), (6, 1), (10, 1), (11, 2), (50, 2)] {
        assert_eq!(lines(&home(count, None)), expected, "{count} titles");
    }
    // A wider window needs more to fill it.
    let mut rt = home(14, None);
    assert_eq!(lines(&rt), 2);
    rt.set_viewport((1920.0, 1080.0), 1.0);
    settle(&mut rt);
    assert_eq!(lines(&rt), 1);

    let mut rt = home(50, None);
    choose(&mut rt, "choice-Comedy");
    assert_eq!((names(&rt, 0).len(), lines(&rt)), (4, 1));
    choose(&mut rt, "choice-Comedy");
    choose(&mut rt, "choice-Drama");
    assert_eq!(lines(&rt), 2);
}

#[test]
fn nothing_moves_when_a_catalog_arrives() {
    let mut rt = home(50, None);
    let below = |rt: &Runtime<App>| posters(rt, 1)[0].1;
    let loaded = below(&rt);
    rt.update(|s, _| s.home.rows[0].items = Load::Loading);
    settle(&mut rt);
    assert!(posters(&rt, 0).is_empty());
    let loading = below(&rt);
    assert!(
        (loading[1] - loaded[1]).abs() < 1.0,
        "{loading:?} {loaded:?}"
    );
}

#[test]
fn a_launch_shuffles_the_shelves_but_not_their_titles() {
    let sources = [
        "Popular movies",
        "Popular series",
        "Top rated movies",
        "Top rated series",
    ];
    let ranked: Vec<_> = (0..20).map(|i| format!("Film {i}")).collect();
    assert_eq!(headings(&home(20, None)), sources);
    let mut orders = BTreeSet::new();
    for seed in 0..20 {
        let rt = home(20, Some(seed));
        for row in 0..sources.len() {
            assert_eq!(names(&rt, row), ranked, "the source's ranking stays");
        }
        let mut shown = headings(&rt);
        orders.insert(shown.clone());
        shown.sort();
        assert_eq!(shown, sources, "every shelf is there once");
    }
    assert!(orders.len() > 5, "{orders:?}");
    let first: BTreeSet<_> = orders.iter().map(|order| &order[0]).collect();
    assert_eq!(first.len(), sources.len(), "any of them can be first");
}

#[test]
fn the_order_holds_until_the_next_launch() {
    let mut rt = home(20, Some(1));
    let order = |rt: &Runtime<App>| (headings(rt), names(rt, 0));
    let first = order(&rt);
    assert_ne!(first.0, headings(&home(20, None)));
    choose(&mut rt, "choice-Movies");
    assert_eq!(order(&rt), first);
    choose(&mut rt, "choice-All");
    assert_eq!(order(&rt), first);
    for page in [Page::Library, Page::Home] {
        rt.update(move |s, tx| s.act(Action::Go(page), tx));
        settle(&mut rt);
    }
    assert_eq!(order(&rt), first);
    // A source coming or going loads every catalog again.
    rt.update(|s, _| {
        s.home.rows.pop();
        s.sync_home();
        for row in &mut s.home.rows {
            row.items = Load::Ready(films(20));
        }
    });
    settle(&mut rt);
    assert_eq!(order(&rt), first);
}

#[test]
fn the_billboard_waits_for_the_best_known_catalog_and_keeps_its_title() {
    let mut rt = runtime();
    rt.update(|s, _| {
        s.home.seed = Some(5);
        s.sync_home();
    });
    let featured = |rt: &Runtime<App>| rt.state.home.featured().map(|m| m.id.clone());
    rt.update(|s, _| s.home.rows[1].items = Load::Ready(films(20)));
    assert_eq!(featured(&rt), None);
    rt.update(|s, _| s.home.rows[0].items = Load::Ready(films(20)));
    let first = featured(&rt);
    assert!(first.is_some());
    rt.update(|s, _| {
        for row in &mut s.home.rows[1..] {
            row.items = Load::Ready(films(30));
        }
    });
    assert_eq!(featured(&rt), first);
}
