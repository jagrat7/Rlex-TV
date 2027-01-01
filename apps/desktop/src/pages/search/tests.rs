//! Search results, driven headlessly: how the grid fills the window, and
//! getting around it.

use rune::{Key, Runtime};

use super::FIELD;
use crate::app::topbar::BAR_H;
use crate::app::{App, Meta, Page};
use crate::tests::{key, runtime, settle};
use rlex_core::services::CatalogRow;

const MARGIN: f32 = 32.0;

fn titles(kind: &str, count: usize) -> Vec<Meta> {
    (0..count)
        .map(|i| {
            serde_json::from_value(serde_json::json!({
                "id": format!("{kind}-{i}"), "type": kind, "name": format!("{kind} {i}")
            }))
            .unwrap()
        })
        .collect()
}

fn results(window: (f32, f32), movies: usize, series: usize) -> Runtime<App> {
    let mut rt = runtime();
    rt.set_viewport(window, 1.0);
    let row = |title: &str, items| CatalogRow {
        title: title.into(),
        items,
    };
    let rows = vec![
        row("Movies", titles("movie", movies)),
        row("Series", titles("series", series)),
    ];
    rt.update(move |s, _| {
        s.nav.page = Page::Search;
        s.search.show("anything", Ok(rows));
        s.search.edit.focused = true;
    });
    settle(&mut rt);
    rt
}

/// The posters built, as `(name, rect)`, in reading order.
fn cards(rt: &Runtime<App>) -> Vec<(String, [f32; 4])> {
    rt.elements()
        .iter()
        .filter(|e| e.path.contains("search-lines") && e.role == "button")
        .filter_map(|e| Some((e.label.clone()?, e.rect)))
        .filter(|(label, _)| label.starts_with("movie ") || label.starts_with("series "))
        .collect()
}

#[test]
fn results_wrap_to_fill_the_width_at_every_window_size() {
    for (w, h) in [
        (800.0, 600.0),
        (960.0, 600.0),
        (1920.0, 1080.0),
        (2560.0, 1440.0),
    ] {
        let rt = results((w, h), 40, 3);
        let cards = cards(&rt);
        let first_line: Vec<_> = cards
            .iter()
            .filter(|(_, r)| r[1] == cards[0].1[1])
            .collect();
        let (left, right) = (first_line[0].1, first_line.last().unwrap().1);
        assert!((left[0] - MARGIN).abs() < 1.0, "{w}: {left:?}");
        assert!(
            (right[0] + right[2] - (w - MARGIN)).abs() < 1.0,
            "{w}: {right:?}"
        );
        assert!(
            first_line
                .iter()
                .all(|(_, r)| r[2] >= 156.0 && r[2] < 200.0)
        );
        // The next title starts the line below, at the left margin.
        let (name, next) = &cards[first_line.len()];
        assert_eq!(*name, format!("movie {}", first_line.len()));
        assert!((next[0] - MARGIN).abs() < 1.0 && next[1] > left[1] + left[3]);
        assert!(
            cards.iter().any(|(_, r)| r[1] + r[3] > h - 60.0),
            "{w}: reaches the bottom"
        );
    }
}

#[test]
fn tab_goes_through_every_result_and_space_opens_one() {
    let mut rt = results((960.0, 600.0), 12, 7);
    assert!(rt.find(FIELD).is_some());
    let mut seen = Vec::new();
    for _ in 0..80 {
        key(&mut rt, Key::Tab);
        let elements = rt.elements();
        let Some(at) = elements.iter().find(|e| e.focused) else {
            continue;
        };
        let name = at.label.clone().unwrap_or_default();
        if name.starts_with("movie ") || name.starts_with("series ") {
            let [_, y, _, h] = at.rect;
            assert!(y + h > BAR_H && y < 600.0, "{name} is on screen at {y}");
            seen.push(name);
        }
        if seen.last().is_some_and(|name| name == "series 6") {
            break;
        }
    }
    let all: Vec<_> = (0..12)
        .map(|i| format!("movie {i}"))
        .chain((0..7).map(|i| format!("series {i}")))
        .collect();
    assert_eq!(seen, all);
    key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.nav.details[0].target.id, "series-6");
}

#[test]
fn another_query_starts_at_the_top() {
    let mut rt = results((1280.0, 800.0), 60, 10);
    let top = cards(&rt)[0].clone();
    rt.update(|_, tx| tx.scroll_to_instant(Page::Search.key(), 0.0, 900.0));
    settle(&mut rt);
    assert_ne!(cards(&rt)[0], top);
    rt.update(|s, tx| {
        s.search.edit.replace_text("something else");
        s.search_changed(tx);
        assert!(s.search.latest.is_pending());
        let rows = vec![CatalogRow {
            title: "Movies".into(),
            items: titles("movie", 60),
        }];
        s.search.show("something else", Ok(rows));
        // Regression: #40, the search under way later replaced what's shown.
        assert!(!s.search.latest.is_busy());
    });
    settle(&mut rt);
    assert_eq!(cards(&rt)[0], top);
}
